//! 通话时把控制端的声音放到本机选定的输出设备（或默认输出）上（WASAPI 共享模式，48 kHz 立体声 float，系统换成设备的格式），
//! 写进去的每个采样（按当前通话音量缩放后）都记进 [`Reference`]（还有大约什么时候被系统取走），
//! 环回采集那边据此把它减掉（见 [`super::echo`]）。
//!
//! * 能用原始模式（`AUDCLNT_STREAMOPTIONS_RAW`）就用：不经过声卡驱动的音效（均衡、环绕、响度均衡），录回来的更接近
//!   写进去的；驱动不支持就照常打开；
//! * 不让 Windows 因为"有通话"压低别的声音（`SetDuckingPreference`）；
//! * 用户切换设备或默认输出换了（插上别的耳机）就立即换过去；设备里的放空了（这个线程被耽搁太久）告诉 [`Reference`] 断过了。
//!
//! 解码、抖动缓冲、按时往里写都是虚拟麦克风那一套（[`mic::render`]），这里只是另一个 [`Output`]。

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::Interface;

use super::Tap;
use crate::host::audio::wasapi::{
    Com, device_id, float_stereo, open_render_device, opt_out_of_ducking,
};
use crate::host::mic::{self, Format, Output, Sample};

/// 设备缓冲 100 ms（实际只往里写 `mic::AHEAD_MS`）
const BUFFER_HNS: i64 = 1_000_000;
/// 隔多久看一次目标输出换了没有
const DEVICE_CHECK: Duration = Duration::from_secs(1);
const FORMAT: Format = Format {
    sample: Sample::F32,
    channels: 2,
    rate: airhand_proto::media::AUDIO_SAMPLE_RATE,
    block_align: 8,
};

/// 打开选定的输出设备（[`mic::render`] 的打开函数）；`play_join` 为 true 时在开头混入柔和的接通提示音
pub(super) fn open(tap: &Arc<Tap>, play_join: bool) -> Result<Result<Box<dyn Output>, mic::Status>> {
    let rev = super::prefs_rev();
    let pref = super::speaker_device_pref();
    let stream = Stream::open(pref.as_deref())?;
    tap.set_speaker_device(Some(stream.device_id.clone()));
    // 新开的流：之前量的取走时间不算数了
    tap.reference.discontinuity();
    let intro = if play_join {
        super::chime::join_samples()
    } else {
        Vec::new()
    };
    Ok(Ok(Box::new(Speaker {
        written: tap.reference.written(),
        opened: tap.reference.written(),
        stream,
        tap: tap.clone(),
        prefs_rev: rev,
        checked: Instant::now(),
        intro,
        intro_pos: 0,
    })))
}

struct Stream {
    enumerator: IMMDeviceEnumerator,
    device_id: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
    _com: Com,
}

impl Stream {
    fn open(preferred: Option<&str>) -> Result<Self> {
        let com = Com::init()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("can't create MMDeviceEnumerator")?;
            let device = open_render_device(&enumerator, preferred)?;
            let device_id = device_id(&device)?;
            let client = match Self::init(&device, true) {
                Ok(c) => c,
                Err(e) => {
                    tracing::debug!("raw mode unavailable ({e}), opening the output normally");
                    Self::init(&device, false).context("can't open the audio output")?
                }
            };
            opt_out_of_ducking(&client);
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            tracing::info!(
                device = device_id,
                "playing the voice call on the audio output"
            );
            Ok(Self {
                enumerator,
                device_id,
                client,
                render,
                size,
                _com: com,
            })
        }
    }

    /// `raw`：试试原始模式（初始化失败的 IAudioClient 不能再用，所以每次新激活一个）
    unsafe fn init(device: &IMMDevice, raw: bool) -> Result<IAudioClient> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            if raw {
                let props = AudioClientProperties {
                    cbSize: size_of::<AudioClientProperties>() as u32,
                    bIsOffload: false.into(),
                    eCategory: AudioCategory_Other,
                    Options: AUDCLNT_STREAMOPTIONS_RAW,
                };
                client
                    .cast::<IAudioClient2>()?
                    .SetClientProperties(&props)?;
            }
            let want = float_stereo(FORMAT.rate);
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_HNS,
                0,
                (&raw const want).cast(),
                None,
            )?;
            Ok(client)
        }
    }

    fn target_changed(&self, preferred: Option<&str>) -> bool {
        unsafe {
            match open_render_device(&self.enumerator, preferred) {
                Ok(d) => device_id(&d).map_or(true, |id| id != self.device_id),
                Err(_) => true,
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Speaker {
    stream: Stream,
    tap: Arc<Tap>,
    /// 一共写了多少帧（[`Reference`] 的序号）
    written: u64,
    /// 打开这个流时写到哪儿了：之后设备里放空了才算断粮
    opened: u64,
    prefs_rev: u64,
    checked: Instant,
    /// 通话首次接通时混入的接通提示音采样（单声道 48 kHz）
    intro: Vec<f32>,
    intro_pos: usize,
}

impl Output for Speaker {
    fn format(&self) -> Format {
        FORMAT
    }

    fn buffered(&mut self) -> Result<(usize, usize)> {
        let rev = super::prefs_rev();
        let rev_changed = rev != self.prefs_rev;
        if rev_changed || self.checked.elapsed() >= DEVICE_CHECK {
            self.prefs_rev = rev;
            self.checked = Instant::now();
            let pref = super::speaker_device_pref();
            if self.stream.target_changed(pref.as_deref()) {
                tracing::info!("voice call audio output changed, moving playback");
                self.stream = Stream::open(pref.as_deref())?;
                self.tap
                    .set_speaker_device(Some(self.stream.device_id.clone()));
                super::clear_echo_offset();
                self.tap.reference.discontinuity();
                self.opened = self.written;
            }
        }
        let padding = unsafe { self.stream.client.GetCurrentPadding()? };
        if padding == 0 && self.written > self.opened {
            // 放空了：设备放了一段静音，之后写的都晚了
            self.tap.reference.discontinuity();
        }
        // 设备里还排着 padding 帧：系统正要取走的是这个序号
        self.tap
            .reference
            .consumed(self.written.saturating_sub(padding as u64), Instant::now());
        Ok((padding as usize, self.stream.size as usize))
    }

    fn write(&mut self, frames: usize, fill: &mut dyn FnMut(&mut [u8])) -> Result<()> {
        unsafe {
            let p = self.stream.render.GetBuffer(frames as u32)?;
            let bytes = std::slice::from_raw_parts_mut(p, frames * FORMAT.block_align);
            fill(bytes);
            let gain = super::speaker_volume() as f32 / 100.0;
            let has_intro = self.intro_pos < self.intro.len();
            if (gain - 1.0).abs() > f32::EPSILON || has_intro {
                let chime_gain = gain.min(1.5);
                for f in bytes.chunks_exact_mut(FORMAT.block_align) {
                    let intro_v = if self.intro_pos < self.intro.len() {
                        let s = self.intro[self.intro_pos] * chime_gain;
                        self.intro_pos += 1;
                        s
                    } else {
                        0.0
                    };
                    let l = (f32::from_le_bytes([f[0], f[1], f[2], f[3]]) * gain + intro_v)
                        .clamp(-1.0, 1.0);
                    let r = (f32::from_le_bytes([f[4], f[5], f[6], f[7]]) * gain + intro_v)
                        .clamp(-1.0, 1.0);
                    f[0..4].copy_from_slice(&l.to_le_bytes());
                    f[4..8].copy_from_slice(&r.to_le_bytes());
                }
            }
            // 左右声道一样：记最终写进设备的左声道（含音量缩放和接通音，既保回声消除精准又借接通音快速预热对齐）
            self.tap.reference.push(
                bytes
                    .chunks_exact(FORMAT.block_align)
                    .map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]])),
            );
            self.stream.render.ReleaseBuffer(frames as u32, 0)?;
        }
        self.written += frames as u64;
        Ok(())
    }
}
