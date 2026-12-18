//! 语音通话自定义提示音（类似 Discord / KOOK 风格的柔和双音）：
//!
//! * 接通音（[`join_samples`]）：上行 C5 → G5，由 `speaker.rs` 在通话首次打开输出时直接混入并记进
//!   `echo::Reference`（既零延迟播给本机用户，又能避免回传给控制端并辅助回声消除快速对齐）；
//! * 挂断音（[`play_hangup`]）：下行 E5 → C5，挂断时在轻量后台线程经当前通话输出设备播完即退。

use std::f64::consts::TAU;
use std::time::Duration;

use airhand_proto::media::AUDIO_SAMPLE_RATE;
use anyhow::Result;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

use crate::host::audio::wasapi::{Com, float_stereo, open_render_device, opt_out_of_ducking};

const RATE: f64 = AUDIO_SAMPLE_RATE as f64;
/// 提示音基础峰值幅度（温和不刺耳）
const BASE_AMP: f64 = 0.22;

/// 合成两段柔和双音（带平滑淡入与自然指数衰减 + 轻微二次泛音），48 kHz 单声道 f32
fn synth_pair(notes: &[(f64, f64)]) -> Vec<f32> {
    let total: usize = notes
        .iter()
        .map(|&(_, ms)| (ms * RATE / 1000.0).round() as usize)
        .sum();
    let mut out = Vec::with_capacity(total);
    for &(freq, ms) in notes {
        let len = (ms * RATE / 1000.0).round() as usize;
        let attack = (0.008 * RATE) as usize;
        for i in 0..len {
            let t = i as f64 / RATE;
            let env = if i < attack {
                i as f64 / attack.max(1) as f64
            } else {
                let u = (i - attack) as f64 / (len.saturating_sub(attack)).max(1) as f64;
                (1.0 - u).powf(1.8)
            };
            // 基波 + 少量柔和二次泛音，比纯正弦更有质感且不尖锐
            let wave = (TAU * freq * t).sin() + 0.18 * (TAU * freq * 2.0 * t).sin();
            out.push((wave * BASE_AMP * env) as f32);
        }
    }
    out
}

/// 接通提示音（上行 C5 → G5，总长约 250 ms）
pub(super) fn join_samples() -> Vec<f32> {
    synth_pair(&[(523.25, 95.0), (783.99, 155.0)])
}

/// 挂断提示音（下行 E5 → C5，总长约 250 ms）
pub(super) fn hangup_samples() -> Vec<f32> {
    synth_pair(&[(659.25, 90.0), (523.25, 160.0)])
}

/// 在后台短线程上播放挂断提示音（不阻塞挂断与会话清理）
#[cfg_attr(test, allow(dead_code))]
pub(super) fn play_hangup(preferred_device: Option<String>, volume_pct: u8) {
    let gain = (volume_pct.clamp(0, 200) as f32 / 100.0).min(1.5);
    if gain <= 0.01 {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("airhand-call-chime".into())
        .spawn(move || {
            let samples = hangup_samples();
            if let Err(e) = play_once(preferred_device.as_deref(), &samples, gain) {
                tracing::debug!("can't play hang-up chime: {e:#}");
            }
        });
}

#[cfg_attr(test, allow(dead_code))]
fn play_once(preferred_device: Option<&str>, samples: &[f32], gain: f32) -> Result<()> {
    let _com = Com::init()?;
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = open_render_device(&en, preferred_device)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let want = float_stereo(AUDIO_SAMPLE_RATE);
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000,
            0,
            (&raw const want).cast(),
            None,
        )?;
        opt_out_of_ducking(&client);
        let size = client.GetBufferSize()? as usize;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;

        let mut pos = 0usize;
        while pos < samples.len() {
            let padding = client.GetCurrentPadding()? as usize;
            let avail = size.saturating_sub(padding);
            let n = avail.min(samples.len() - pos);
            if n > 0 {
                let p = render.GetBuffer(n as u32)? as *mut f32;
                let buf = std::slice::from_raw_parts_mut(p, n * 2);
                for i in 0..n {
                    let v = (samples[pos + i] * gain).clamp(-1.0, 1.0);
                    buf[i * 2] = v;
                    buf[i * 2 + 1] = v;
                }
                render.ReleaseBuffer(n as u32, 0)?;
                pos += n;
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // 等缓冲里剩余采样播完再停止流
        for _ in 0..40 {
            if client.GetCurrentPadding()? == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        let _ = client.Stop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chimes_are_non_empty_and_bounded() {
        for samples in [join_samples(), hangup_samples()] {
            assert!(samples.len() > 8000);
            let peak = samples.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
            assert!(peak > 0.1 && peak <= 0.5, "unexpected chime peak {peak}");
        }
    }
}
