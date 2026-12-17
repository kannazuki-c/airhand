//! 通话时录本机的麦克风（默认的通信录音设备，系统换成 48 kHz 立体声 float，见 `audio::wasapi::Recording`），
//! 放进 [`MicRing`]，环回采集的线程取走混进发给通话的控制端的声音里。只在通话期间录。
//!
//! 默认录音设备是 Airhand 自己的虚拟麦克风（控制端的声音）时不录它：那是控制端自己的声音，录回去他就听到自己了。
//! 打不开（没有麦克风、被停用）时隔一会儿再试，原因告诉控制端（通话不断，见 [`super::combine`]）；
//! 默认录音设备换了（插上耳机）就换过去。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{info, warn};

use super::MicRing;
use crate::host::audio::wasapi::Recording;
use crate::host::mic::wasapi::is_virtual_mic;

/// 打不开时隔这么久再试
const REOPEN: Duration = Duration::from_secs(1);
/// 隔多久看一次默认录音设备换了没有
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
    let mut failures = 0u32;
    let mut pcm = Vec::new();
    while !stop.load(Ordering::Acquire) {
        if rec.is_none() && Instant::now() >= retry {
            match Recording::open(is_virtual_mic) {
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
            if r.device_changed(is_virtual_mic) {
                info!("default microphone changed, switching");
                rec = None;
                retry = Instant::now();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
