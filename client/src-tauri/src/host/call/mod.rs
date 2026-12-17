//! 语音通话（协议见 `airhand_proto::session` 的"语音通话"）：远程会话里直接通话，不用另开通话软件。
//!
//! 被控端的用户在设置 → 本机里允许了（[`allowed`]，默认不允许：要录这台电脑的麦克风）之后，控制端可以发起通话：
//!
//! * 控制端的麦克风（照常走 `ControllerMsg::Mic` 和声音数据报，交到会话的 [`MicInput`]）不放进虚拟麦克风，
//!   而是解码、抖动缓冲（和虚拟麦克风同一套，见 [`mic::render`]）之后放到本机的默认输出上（Windows：[`speaker`]）；
//! * 录本机的麦克风（[`microphone`]），混进发给**这个**控制端的声音里（见 `audio` 的通话那一路），别的控制端收到的
//!   声音里没有；麦克风只在通话期间录；
//! * 本机放出去的控制端的声音会被环回采集录回去：被控端记着自己放的每个采样（[`echo::Reference`]），从发给这个
//!   控制端的声音里原样减掉（[`echo::Canceller`]）。控制端听得到这台电脑上的所有声音和对方说话，听不到自己；
//! * 同一时刻只和一个会话通话（[`start`]，别的会话看到的是 `Busy`）；会话结束、切到仅观看、本机关掉了允许时
//!   通话结束（丢掉 [`CallLease`]）。
//!
//! 只有 Windows 有（别的平台说 `Unsupported`）。

pub(crate) mod echo;
#[cfg(windows)]
mod microphone;
#[cfg(windows)]
mod speaker;

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};

use airhand_proto::media::AUDIO_SAMPLE_RATE;
use airhand_proto::session::{CallState, MicState};
use tokio::sync::watch;
use tracing::info;

use super::mic::{self, MicInput};

/// 告诉控制端的状态：状态和给排查问题用的技术信息（英文）
pub type Status = (CallState, Option<String>);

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

/// 开始通话：占着通话，开始放控制端的声音、录本机的麦克风。不能通话时是告诉控制端的状态
/// （`Unsupported`、`NotAllowed`、`Busy`，开不了线程时 `Failed`）
pub fn start(session_id: u64, input: &Arc<MicInput>) -> Result<CallLease, CallState> {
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
    let tap = Arc::new(Tap {
        session_id,
        reference: Arc::new(echo::Reference::new()),
        mic: Arc::new(MicRing::default()),
    });
    // 打开设备之前就算接通了（之后打不开再说 Failed）：控制端接通了才开始发声音
    let (speaker_tx, speaker) = watch::channel((MicState::Preparing, None));
    let (mic_tx, microphone) = watch::channel(None);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lease = CallLease {
        session_id,
        input: input.clone(),
        stop: stop.clone(),
        tap: tap.clone(),
        speaker,
        microphone,
    };
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::sync_channel(mic::QUEUE);
        input.set_call(Some(tx));
        let reference = tap.reference.clone();
        let out_stop = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("airhand-call-out".into())
            .spawn(move || {
                mic::render(rx, &out_stop, &speaker_tx, || speaker::open(&reference));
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
    info!(session_id, "voice call started");
    Ok(lease)
}

/// 一个会话在通话（[`start`]）。丢掉时挂断：停止放声音、录麦克风，控制端的麦克风回到虚拟麦克风，别的会话能通话了
pub struct CallLease {
    session_id: u64,
    input: Arc<MicInput>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    tap: Arc<Tap>,
    /// 放控制端的声音的线程的状态（[`mic::render`] 报的）
    speaker: watch::Receiver<mic::Status>,
    /// 录本机麦克风的线程：打不开的原因（`None`：正常）
    microphone: watch::Receiver<Option<String>>,
}

impl CallLease {
    /// 现在的状态
    pub fn status(&self) -> Status {
        combine(&self.speaker.borrow(), &self.microphone.borrow())
    }

    /// 等到状态可能变了（打开了设备、打不开、设备没了……），返回现在的状态（取消安全）
    pub async fn changed(&mut self) -> Status {
        tokio::select! {
            Ok(()) = self.speaker.changed() => {}
            Ok(()) = self.microphone.changed() => {}
            // 两个线程都退出了（不应该发生）：不会再变
            else => std::future::pending::<()>().await,
        }
        self.status()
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
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        // 放声音的线程收不到包了（通道断开）就退出；控制端的麦克风回到虚拟麦克风
        self.input.set_call(None);
        {
            let mut tap = TAP.lock().unwrap();
            if tap.as_ref().is_some_and(|t| Arc::ptr_eq(t, &self.tap)) {
                *tap = None;
            }
        }
        let id = self.session_id;
        OWNER.send_if_modified(|o| {
            let mine = *o == Some(id);
            if mine {
                *o = None;
            }
            mine
        });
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
            assert!(start(1, &Arc::default()).is_err());
            return;
        }
        // 只测占用和状态，不开设备：直接占着 OWNER
        set_allowed(false);
        assert_eq!(state(901), CallState::NotAllowed);
        assert_eq!(
            start(901, &Arc::default()).err(),
            Some(CallState::NotAllowed)
        );
        set_allowed(true);
        OWNER.send_replace(Some(901));
        assert_eq!(state(901), CallState::Ready);
        assert_eq!(state(902), CallState::Busy);
        assert_eq!(start(902, &Arc::default()).err(), Some(CallState::Busy));
        OWNER.send_replace(None);
        assert_eq!(state(902), CallState::Ready);
        set_allowed(was);
    }
}
