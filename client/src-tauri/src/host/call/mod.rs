//! 语音通话（协议见 `airhand_proto::session` 的"语音通话"）：远程会话里直接通话，不用另开通话软件。
//!
//! 被控端的用户在设置 → 本机里允许了（[`allowed`]，默认不允许：要录这台电脑的麦克风）之后，控制端可以发起通话：
//!
//! * 控制端的麦克风（照常走 `ControllerMsg::Mic` 和声音数据报，交到会话的 [`MicInput`]）不放进虚拟麦克风，
//!   而是解码、抖动缓冲（和虚拟麦克风同一套，见 [`mic::render`]）之后放到本机选定的输出上（Windows：[`speaker`]）；
//! * 录本机选定的麦克风（[`microphone`]），混进发给**这个**控制端的声音里（见 `audio` 的通话那一路），别的控制端收到的
//!   声音里没有；麦克风只在通话期间录；
//! * 本机放出去的控制端的声音会被环回采集录回去：被控端记着自己放的每个采样（[`echo::Reference`]），当通话播放设备与
//!   系统环回采集为同一输出设备时，从发给这个控制端的声音里原样减掉（[`echo::Canceller`]）；选了非默认输出设备时跳过抵消。
//! * 同一时刻只和一个会话通话（[`start`]，别的会话看到的是 `Busy`）；会话结束、切到仅观看、本机关掉了允许、
//!   或本机用户主动挂断（[`hang_up`]）时通话结束（丢掉 [`CallLease`]）。
//!
//! 只有 Windows 有（别的平台说 `Unsupported`）。

#[cfg(windows)]
mod chime;
pub(crate) mod echo;
#[cfg(windows)]
mod microphone;
#[cfg(windows)]
mod speaker;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use airhand_proto::media::AUDIO_SAMPLE_RATE;
use airhand_proto::session::{CallState, MicState};
use tokio::sync::watch;
use tracing::info;

use super::mic::{self, MicInput};
use crate::status::{HostCall, HostCallPrefs};

/// 告诉控制端的状态：状态和给排查问题用的技术信息（英文）
pub type Status = (CallState, Option<String>);

/// [`CallLease::changed`] 报告的事件
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseEvent {
    /// 播放或录音设备状态变化
    Status(Status),
    /// 本机用户在浮窗 / 本机卡片 / 托盘里主动点了挂断
    HangUp,
}

/// 允许语音通话：启动时按 config.toml 的 `voice_call`，设置里切换的马上生效（[`set_allowed`]）
static ALLOWED: LazyLock<watch::Sender<bool>> = LazyLock::new(|| {
    #[cfg(windows)]
    let on = crate::config::settings().voice_call;
    #[cfg(not(windows))]
    let on = false;
    watch::Sender::new(on)
});
/// 现在是哪个会话在通话
static OWNER: LazyLock<watch::Sender<Option<u64>>> = LazyLock::new(|| watch::Sender::new(None));
/// 正在通话的那一路，环回采集的线程从这里拿（见 `audio`）
static TAP: Mutex<Option<Arc<Tap>>> = Mutex::new(None);
/// 上一次通话找到的回声的固定延迟（见 [`echo::Canceller::offset`]）：下一次一开始就能减，不用先等找
static ECHO_OFFSET: Mutex<Option<f64>> = Mutex::new(None);

/// 被控端语音通话的音量与设备偏好（启动时从 config.toml 读取）
static PREFS: LazyLock<Mutex<HostCallPrefs>> = LazyLock::new(|| {
    #[cfg(windows)]
    let p = crate::config::settings().voice_call_prefs.clone();
    #[cfg(not(windows))]
    let p = HostCallPrefs::default();
    SPEAKER_VOLUME.store(p.speaker_volume.min(200), Ordering::Relaxed);
    Mutex::new(p)
});
/// 被控端通话播放音量（0–200%，热路径无锁读取）
static SPEAKER_VOLUME: AtomicU8 = AtomicU8::new(100);
/// 设备偏好变更版本号：切换设备时自增，通知 speaker / microphone 线程立即重开
static PREFS_REV: AtomicU64 = AtomicU64::new(0);
/// 当前通话中被控端是否主动闭麦
static MIC_MUTED: AtomicBool = AtomicBool::new(false);
/// 被控端主动挂断的信号计数器
static HANGUP_SEQ: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));
/// 给被控端界面（浮窗、主窗口"本机"卡片、托盘）看的实时通话状态
static CALL_UI: LazyLock<watch::Sender<Option<HostCall>>> =
    LazyLock::new(|| watch::Sender::new(None));

pub fn supported() -> bool {
    cfg!(windows)
}

/// 现在允不允许语音通话
pub fn allowed() -> bool {
    *ALLOWED.borrow()
}

/// 允许 / 不允许语音通话（保存进 config.toml 的是调用的一方，见 `host::set_voice_call`）。
/// 不允许了：正在进行的通话由会话结束（它们看着 [`allowed_changes`]）
pub fn set_allowed(on: bool) {
    ALLOWED.send_replace(on);
}

/// 允不允许变了
pub fn allowed_changes() -> watch::Receiver<bool> {
    ALLOWED.subscribe()
}

/// 通话的会话变了（别的会话看到的 `Busy` 可能变成能通话了）
pub fn owner_changes() -> watch::Receiver<Option<u64>> {
    OWNER.subscribe()
}

/// 被控端通话 UI 状态
pub fn current_ui() -> Option<HostCall> {
    CALL_UI.borrow().clone()
}

/// 被控端通话 UI 状态变化订阅（由 `host::run` 同步到 `StatusHub`）
pub fn ui_changes() -> watch::Receiver<Option<HostCall>> {
    CALL_UI.subscribe()
}

/// 当前被控端通话偏好（音量 + 录制/播放设备）
pub fn prefs() -> HostCallPrefs {
    PREFS.lock().unwrap().clone()
}

/// 更新被控端通话偏好（由 `host::set_call_prefs` 写完 config.toml 后调用）
pub fn apply_prefs(prefs: HostCallPrefs) {
    let prefs = HostCallPrefs {
        speaker_volume: prefs.speaker_volume.min(200),
        mic_device: crate::config::clean_device_id(prefs.mic_device),
        speaker_device: crate::config::clean_device_id(prefs.speaker_device),
    };
    SPEAKER_VOLUME.store(prefs.speaker_volume, Ordering::Relaxed);
    let device_changed = {
        let mut guard = PREFS.lock().unwrap();
        let changed =
            guard.mic_device != prefs.mic_device || guard.speaker_device != prefs.speaker_device;
        *guard = prefs;
        changed
    };
    if device_changed {
        PREFS_REV.fetch_add(1, Ordering::Release);
    }
}

/// 当前被控端通话播放音量（0–200%，热路径调用）
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn speaker_volume() -> u8 {
    // 确保第一次访问时已从 config 初始化
    let _ = &*PREFS;
    SPEAKER_VOLUME.load(Ordering::Relaxed)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn mic_device_pref() -> Option<String> {
    PREFS.lock().unwrap().mic_device.clone()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn speaker_device_pref() -> Option<String> {
    PREFS.lock().unwrap().speaker_device.clone()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn prefs_rev() -> u64 {
    PREFS_REV.load(Ordering::Acquire)
}

/// 被控端当前是否闭麦
pub fn mic_muted() -> bool {
    MIC_MUTED.load(Ordering::Relaxed)
}

/// 切换被控端闭麦状态（马上生效，并同步浮窗和主窗口）
pub fn set_mic_muted(muted: bool) {
    MIC_MUTED.store(muted, Ordering::Relaxed);
    CALL_UI.send_if_modified(|c| {
        let Some(call) = c.as_mut() else {
            return false;
        };
        if call.mic_muted == muted {
            return false;
        }
        call.mic_muted = muted;
        true
    });
}

/// 被控端主动挂断当前通话
pub fn hang_up() {
    if OWNER.borrow().is_some() {
        HANGUP_SEQ.send_modify(|n| *n = n.wrapping_add(1));
    }
}

/// 会话 `session_id` 没在通话时告诉控制端的状态
pub fn state(session_id: u64) -> CallState {
    if !supported() {
        CallState::Unsupported
    } else if !allowed() {
        CallState::NotAllowed
    } else if OWNER.borrow().is_some_and(|o| o != session_id) {
        CallState::Busy
    } else {
        CallState::Ready
    }
}

/// 环回采集的线程要的东西（见 `audio` 的通话那一路）
pub(crate) struct Tap {
    /// 发给这个会话的声音换成通话那一路
    pub session_id: u64,
    /// 本机放出去的控制端的声音（从环回里减掉）
    pub reference: Arc<echo::Reference>,
    /// 本机麦克风录到的（混进去）
    pub mic: Arc<MicRing>,
    /// 控制端要求的对方人声混音增益（百分比 0–200）
    pub voice_gain: AtomicU8,
    /// 通话播放线程当前实际打开的输出设备 ID（与系统环回不同时可跳过回声消除）
    speaker_device: Mutex<Option<String>>,
}

impl Tap {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_speaker_device(&self, id: Option<String>) {
        *self.speaker_device.lock().unwrap() = id;
    }

    /// 环回采集的输出设备是否与通话播放设备一致（还没打开完成时按一致处理，避免漏回声）
    pub(crate) fn matches_speaker_device(&self, loopback_device_id: &str) -> bool {
        self.speaker_device
            .lock()
            .unwrap()
            .as_deref()
            .is_none_or(|id| id == loopback_device_id)
    }
}

/// 正在通话的那一路
pub(crate) fn tap() -> Option<Arc<Tap>> {
    TAP.lock().unwrap().clone()
}

pub(crate) fn echo_offset() -> Option<f64> {
    *ECHO_OFFSET.lock().unwrap()
}

pub(crate) fn remember_echo_offset(offset: f64) {
    *ECHO_OFFSET.lock().unwrap() = Some(offset);
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn clear_echo_offset() {
    *ECHO_OFFSET.lock().unwrap() = None;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// 开始通话：占着通话，开始放控制端的声音、录本机的麦克风。不能通话时是告诉控制端的状态
/// （`Unsupported`、`NotAllowed`、`Busy`，开不了线程时 `Failed`）
pub fn start(
    session_id: u64,
    peer_name: String,
    voice_gain: u8,
    input: &Arc<MicInput>,
) -> Result<CallLease, CallState> {
    if !supported() {
        return Err(CallState::Unsupported);
    }
    if !allowed() {
        return Err(CallState::NotAllowed);
    }
    let mut mine = false;
    OWNER.send_if_modified(|o| match *o {
        None => {
            *o = Some(session_id);
            mine = true;
            true
        }
        Some(_) => false,
    });
    if !mine {
        return Err(CallState::Busy);
    }
    MIC_MUTED.store(false, Ordering::Relaxed);
    let tap = Arc::new(Tap {
        session_id,
        reference: Arc::new(echo::Reference::new()),
        mic: Arc::new(MicRing::default()),
        voice_gain: AtomicU8::new(voice_gain.min(200)),
        speaker_device: Mutex::new(None),
    });
    // 打开设备之前就算接通了（之后打不开再说 Failed）：控制端接通了才开始发声音
    let (speaker_tx, speaker) = watch::channel((MicState::Preparing, None));
    let (mic_tx, microphone) = watch::channel(None);
    let stop = Arc::new(AtomicBool::new(false));
    let mut hangup = HANGUP_SEQ.subscribe();
    let _ = hangup.borrow_and_update();
    let lease = CallLease {
        session_id,
        input: input.clone(),
        stop: stop.clone(),
        tap: tap.clone(),
        speaker,
        microphone,
        hangup,
    };
    #[cfg(windows)]
    {
        // 确保首次通话前已加载配置文件中的音量与设备偏好
        let _ = &*PREFS;
        let (tx, rx) = std::sync::mpsc::sync_channel(mic::QUEUE);
        input.set_call(Some(tx));
        let speaker_tap = tap.clone();
        let out_stop = stop.clone();
        // 仅新通话首次打开输出时播接通提示音，中途设备重连/切换时不重复播
        let play_join = std::sync::atomic::AtomicBool::new(true);
        let spawned = std::thread::Builder::new()
            .name("airhand-call-out".into())
            .spawn(move || {
                mic::render(rx, &out_stop, &speaker_tx, || {
                    let with_chime = play_join.swap(false, Ordering::AcqRel);
                    speaker::open(&speaker_tap, with_chime)
                });
            });
        let ring = tap.mic.clone();
        let spawned = spawned.and_then(|_| {
            std::thread::Builder::new()
                .name("airhand-call-mic".into())
                .spawn(move || microphone::run(&stop, &ring, &mic_tx))
        });
        if let Err(e) = spawned {
            tracing::warn!("can't start the voice call threads: {e}");
            // 丢掉 lease：停下已经开了的线程，放开通话
            return Err(CallState::Failed);
        }
    }
    #[cfg(not(windows))]
    let _ = (speaker_tx, mic_tx);
    *TAP.lock().unwrap() = Some(tap);
    CALL_UI.send_replace(Some(HostCall {
        session_id,
        peer_name,
        started_at_ms: now_ms(),
        mic_muted: false,
        mic_error: None,
        speaker_error: None,
    }));
    info!(session_id, "voice call started");
    Ok(lease)
}

/// 一个会话在通话（[`start`]）。丢掉时挂断：停止放声音、录麦克风，控制端的麦克风回到虚拟麦克风，别的会话能通话了
pub struct CallLease {
    session_id: u64,
    input: Arc<MicInput>,
    stop: Arc<AtomicBool>,
    tap: Arc<Tap>,
    /// 放控制端的声音的线程的状态（[`mic::render`] 报的）
    speaker: watch::Receiver<mic::Status>,
    /// 录本机麦克风的线程：打不开的原因（`None`：正常）
    microphone: watch::Receiver<Option<String>>,
    /// 被控端主动挂断信号
    hangup: watch::Receiver<u64>,
}

impl CallLease {
    /// 现在的状态
    pub fn status(&self) -> Status {
        combine(&self.speaker.borrow(), &self.microphone.borrow())
    }

    /// 实时更新控制端希望的对方人声混音增益（百分比 0–200）
    pub fn set_voice_gain(&self, pct: u8) {
        self.tap.voice_gain.store(pct.min(200), Ordering::Relaxed);
    }

    fn sync_ui(&self) {
        let spk = self.speaker.borrow();
        let speaker_error = match &*spk {
            (MicState::Ready | MicState::Preparing, _) => None,
            (_, detail) => detail.clone().or_else(|| Some("audio output failed".into())),
        };
        let mic_error = self.microphone.borrow().clone();
        let session_id = self.session_id;
        CALL_UI.send_if_modified(|c| {
            let Some(call) = c.as_mut().filter(|c| c.session_id == session_id) else {
                return false;
            };
            if call.mic_error == mic_error && call.speaker_error == speaker_error {
                return false;
            }
            call.mic_error = mic_error;
            call.speaker_error = speaker_error;
            true
        });
    }

    /// 等到状态可能变了（打开了设备、打不开、设备没了、或被控端主动挂断）（取消安全）
    pub async fn changed(&mut self) -> LeaseEvent {
        tokio::select! {
            Ok(()) = self.hangup.changed() => {
                let _ = self.hangup.borrow_and_update();
                LeaseEvent::HangUp
            }
            Ok(()) = self.speaker.changed() => {
                self.sync_ui();
                LeaseEvent::Status(self.status())
            }
            Ok(()) = self.microphone.changed() => {
                self.sync_ui();
                LeaseEvent::Status(self.status())
            }
            // 所有发送端都退出了（不应该发生）：不会再变
            else => std::future::pending::<LeaseEvent>().await,
        }
    }
}

/// 放不了控制端的声音：`Failed`（控制端这时不发声音，等恢复）。本机的麦克风打不开（没有麦克风、只有 Airhand 的虚拟
/// 麦克风）不算断：控制端说的照样放，detail 说明为什么听不到这边
fn combine(speaker: &mic::Status, microphone: &Option<String>) -> Status {
    match speaker {
        (MicState::Ready | MicState::Preparing, _) => (CallState::Active, microphone.clone()),
        (_, detail) => (CallState::Failed, detail.clone()),
    }
}

impl Drop for CallLease {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // 放声音的线程收不到包了（通道断开）就退出；控制端的麦克风回到虚拟麦克风
        self.input.set_call(None);
        {
            let mut tap = TAP.lock().unwrap();
            if tap.as_ref().is_some_and(|t| Arc::ptr_eq(t, &self.tap)) {
                *tap = None;
            }
        }
        let id = self.session_id;
        let mine = OWNER.send_if_modified(|o| {
            let mine = *o == Some(id);
            if mine {
                *o = None;
            }
            mine
        });
        if mine {
            MIC_MUTED.store(false, Ordering::Relaxed);
            CALL_UI.send_if_modified(|c| {
                if c.as_ref().is_some_and(|call| call.session_id == id) {
                    *c = None;
                    true
                } else {
                    false
                }
            });
            #[cfg(all(windows, not(test)))]
            chime::play_hangup(speaker_device_pref(), speaker_volume());
        }
        info!(session_id = id, "voice call ended");
    }
}

// ───────────────────────────── 本机的麦克风 ─────────────────────────────

/// 先攒这么多（30 ms）再开始往外取：录音的一方一次给一个周期，取的一方（环回采集）按自己的节奏要
const MIC_TARGET: usize = AUDIO_SAMPLE_RATE as usize / 1000 * 30 * 2;
/// 积压超过这么多（150 ms，两个设备的时钟有一点差、环回卡了一下）就丢掉旧的，只留 [`MIC_TARGET`]：延迟不会越积越多
const MIC_MAX: usize = AUDIO_SAMPLE_RATE as usize / 1000 * 150 * 2;

/// 本机麦克风录到的声音（48 kHz 立体声交错），录音线程放进来，环回采集的线程按它录到的长度取走混进去
#[derive(Default)]
pub(crate) struct MicRing {
    inner: Mutex<MicBuf>,
}

#[derive(Default)]
struct MicBuf {
    queue: VecDeque<f32>,
    /// 在攒（刚开始，或者取空了）：攒够之前给静音
    filling: bool,
}

impl MicRing {
    #[cfg_attr(not(any(test, windows)), allow(dead_code))] // 录音的一方只有 Windows 有
    pub fn push(&self, pcm: &[f32]) {
        let mut b = self.inner.lock().unwrap();
        b.queue.extend(pcm);
        if b.queue.len() > MIC_MAX {
            let extra = b.queue.len() - MIC_TARGET;
            b.queue.drain(..extra);
        }
    }

    /// 取 `frames` 帧放进 `out`（换掉原来的内容）；不够的是静音
    pub fn pull(&self, frames: usize, out: &mut Vec<f32>) {
        out.clear();
        let mut b = self.inner.lock().unwrap();
        if b.filling && b.queue.len() >= MIC_TARGET {
            b.filling = false;
        }
        if !b.filling {
            let n = (frames * 2).min(b.queue.len());
            out.extend(b.queue.drain(..n));
            if n < frames * 2 {
                b.filling = true;
            }
        }
        out.resize(frames * 2, 0.0);
    }

    /// 换了麦克风：之前的不要了
    #[cfg_attr(not(any(test, windows)), allow(dead_code))]
    pub fn clear(&self) {
        let mut b = self.inner.lock().unwrap();
        b.queue.clear();
        b.filling = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_ring_buffers_and_drops_the_backlog() {
        let ring = MicRing::default();
        ring.clear();
        let mut out = Vec::new();
        // 还没攒够：静音
        ring.push(&vec![0.5; MIC_TARGET - 2]);
        ring.pull(10, &mut out);
        assert_eq!(out, vec![0.0; 20]);
        ring.push(&[0.5, 0.5]);
        ring.pull(10, &mut out);
        assert_eq!(out, vec![0.5; 20]);
        // 取空了：剩下的给出去，不够的是静音，然后重新攒
        let left = MIC_TARGET / 2 - 10;
        ring.pull(left + 5, &mut out);
        assert_eq!(&out[..left * 2], &vec![0.5; left * 2][..]);
        assert_eq!(&out[left * 2..], &[0.0; 10]);
        ring.push(&[0.25; 4]);
        ring.pull(1, &mut out);
        assert_eq!(out, [0.0, 0.0]);
        // 积压太多：只留 MIC_TARGET
        ring.push(&vec![0.1; MIC_MAX]);
        assert_eq!(ring.inner.lock().unwrap().queue.len(), MIC_TARGET);
    }

    #[test]
    fn mic_problems_dont_end_the_call() {
        let ok = (MicState::Ready, None);
        assert_eq!(combine(&ok, &None), (CallState::Active, None));
        assert_eq!(
            combine(&(MicState::Preparing, None), &Some("no microphone".into())),
            (CallState::Active, Some("no microphone".into()))
        );
        assert_eq!(
            combine(&(MicState::Failed, Some("no audio output".into())), &None),
            (CallState::Failed, Some("no audio output".into()))
        );
    }

    /// 同一时刻只和一个会话通话；不允许的时候谁都不能通话
    #[test]
    fn one_call_at_a_time() {
        let was = allowed();
        if !supported() {
            assert_eq!(state(1), CallState::Unsupported);
            assert!(start(1, "PC".into(), 100, &Arc::default()).is_err());
            return;
        }
        // 只测占用和状态，不开设备：直接占着 OWNER
        set_allowed(false);
        assert_eq!(state(901), CallState::NotAllowed);
        assert_eq!(
            start(901, "PC".into(), 100, &Arc::default()).err(),
            Some(CallState::NotAllowed)
        );
        set_allowed(true);
        OWNER.send_replace(Some(901));
        assert_eq!(state(901), CallState::Ready);
        assert_eq!(state(902), CallState::Busy);
        assert_eq!(
            start(902, "PC".into(), 100, &Arc::default()).err(),
            Some(CallState::Busy)
        );
        OWNER.send_replace(None);
        assert_eq!(state(902), CallState::Ready);
        set_allowed(was);
    }
}
