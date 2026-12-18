//! 通话时录本机选定的（或默认的通信）麦克风（系统换成 48 kHz 立体声 float，见 `audio::wasapi::Recording`），
//! 放进 [`MicRing`]，环回采集的线程取走混进发给通话的控制端的声音里。只在通话期间录。
//!
//! 自动避开 Airhand 自己的虚拟麦克风（控制端的声音）：录回去控制端就听到自己了。
//! 打不开（没有麦克风、被停用）时隔一会儿再试，原因告诉控制端（通话不断，见 [`super::combine`]）；
//! 用户切换偏好设备或默认录音设备换了（插上耳机）就立即换过去。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{info, warn};

use super::MicRing;
use crate::host::audio::wasapi::Recording;
use crate::host::mic::wasapi::is_virtual_mic;

/// 打不开时隔这么久再试
const REOPEN: Duration = Duration::from_secs(1);
/// 隔多久看一次目标录音设备换了没有
const DEVICE_CHECK: Duration = Duration::from_secs(1);

pub(super) fn run(stop: &AtomicBool, ring: &MicRing, status: &watch::Sender<Option<String>>) {
    let set = |s: Option<String>| {
        status.send_if_modified(|now| {
            let changed = *now != s;
            *now = s;
            changed
        });
    };
    crate::host::capture::raise_priority();
    let mut rec: Option<Recording> = None;
    let mut retry = Instant::now();
    let mut checked = Instant::now();
    let mut prefs_rev = super::prefs_rev();
    let mut failures = 0u32;
    let mut pcm = Vec::new();
    while !stop.load(Ordering::Acquire) {
        let rev = super::prefs_rev();
        if rev != prefs_rev {
            prefs_rev = rev;
            let pref = super::mic_device_pref();
            if rec
                .as_ref()
                .is_none_or(|r| r.device_changed(pref.as_deref(), is_virtual_mic))
            {
                info!("voice call microphone preference changed, switching");
                rec = None;
                retry = Instant::now();
            }
        }
        if rec.is_none() && Instant::now() >= retry {
            let pref = super::mic_device_pref();
            match Recording::open_device(pref.as_deref(), is_virtual_mic) {
                Ok(r) => {
                    failures = 0;
                    set(None);
                    ring.clear();
                    checked = Instant::now();
                    rec = Some(r);
                }
                Err(e) => {
                    failures += 1;
                    if failures == 1 || failures.is_multiple_of(30) {
                        warn!("can't open the microphone for the voice call: {e:#}");
                    }
                    set(Some(crate::host::capture::wire_detail(&e)));
                    retry = Instant::now() + REOPEN;
                }
            }
        }
        if let Some(r) = &mut rec {
            pcm.clear();
            match r.read(&mut pcm) {
                Ok(()) => ring.push(&pcm),
                Err(e) => {
                    info!("the microphone stopped, reopening: {e:#}");
                    rec = None;
                    retry = Instant::now() + Duration::from_millis(200);
                }
            }
        }
        if let Some(r) = &rec
            && checked.elapsed() >= DEVICE_CHECK
        {
            checked = Instant::now();
            let pref = super::mic_device_pref();
            if r.device_changed(pref.as_deref(), is_virtual_mic) {
                info!("microphone changed, switching");
                rec = None;
                retry = Instant::now();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
