//! 通话时把控制端的声音放到本机的默认输出上（WASAPI 共享模式，48 kHz 立体声 float，系统换成设备的格式），
//! 写进去的每个采样都记进 [`Reference`]（还有大约什么时候被系统取走），环回采集那边据此把它减掉（见 [`super::echo`]）。
//!
//! * 能用原始模式（`AUDCLNT_STREAMOPTIONS_RAW`）就用：不经过声卡驱动的音效（均衡、环绕、响度均衡），录回来的更接近
//!   写进去的；驱动不支持就照常打开；
//! * 不让 Windows 因为"有通话"压低别的声音（`SetDuckingPreference`）；
//! * 默认输出换了（插上别的耳机）就换过去；设备里的放空了（这个线程被耽搁太久）告诉 [`Reference`] 断过了。
//!
//! 解码、抖动缓冲、按时往里写都是虚拟麦克风那一套（[`mic::render`]），这里只是另一个 [`Output`]。

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::Interface;

use super::echo::Reference;
use crate::host::audio::wasapi::{Com, device_id, float_stereo, opt_out_of_ducking};
use crate::host::mic::{self, Format, Output, Sample};

/// 设备缓冲 100 ms（实际只往里写 `mic::AHEAD_MS`）
const BUFFER_HNS: i64 = 1_000_000;
/// 隔多久看一次默认输出换了没有
const DEVICE_CHECK: Duration = Duration::from_secs(1);
const FORMAT: Format = Format {
    sample: Sample::F32,
    channels: 2,
    rate: airhand_proto::media::AUDIO_SAMPLE_RATE,
    block_align: 8,
};

/// 打开默认输出（[`mic::render`] 的打开函数）
pub(super) fn open(reference: &Arc<Reference>) -> Result<Result<Box<dyn Output>, mic::Status>> {
    let stream = Stream::open()?;
    // 新开的流：之前量的取走时间不算数了
    reference.discontinuity();
    Ok(Ok(Box::new(Speaker {
        written: reference.written(),
        opened: reference.written(),
        stream,
        reference: reference.clone(),
        checked: Instant::now(),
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
    fn open() -> Result<Self> {
        let com = Com::init()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("can't create MMDeviceEnumerator")?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("no default audio output device")?;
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

    fn default_changed(&self) -> bool {
        unsafe {
            match self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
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
    reference: Arc<Reference>,
    /// 一共写了多少帧（[`Reference`] 的序号）
    written: u64,
    /// 打开这个流时写到哪儿了：之后设备里放空了才算断粮
    opened: u64,
    checked: Instant,
}

impl Output for Speaker {
    fn format(&self) -> Format {
        FORMAT
    }

    fn buffered(&mut self) -> Result<(usize, usize)> {
        if self.checked.elapsed() >= DEVICE_CHECK {
            self.checked = Instant::now();
            if self.stream.default_changed() {
                tracing::info!("default audio output changed, moving the voice call");
                self.stream = Stream::open()?;
                self.reference.discontinuity();
                self.opened = self.written;
            }
        }
        let padding = unsafe { self.stream.client.GetCurrentPadding()? };
        if padding == 0 && self.written > self.opened {
            // 放空了：设备放了一段静音，之后写的都晚了
            self.reference.discontinuity();
        }
        // 设备里还排着 padding 帧：系统正要取走的是这个序号
        self.reference
            .consumed(self.written.saturating_sub(padding as u64), Instant::now());
        Ok((padding as usize, self.stream.size as usize))
    }

    fn write(&mut self, frames: usize, fill: &mut dyn FnMut(&mut [u8])) -> Result<()> {
        unsafe {
            let p = self.stream.render.GetBuffer(frames as u32)?;
            let bytes = std::slice::from_raw_parts_mut(p, frames * FORMAT.block_align);
            fill(bytes);
            // 左右声道一样：记左声道
            self.reference.push(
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
