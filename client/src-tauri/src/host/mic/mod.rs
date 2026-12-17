//! 控制端的麦克风（协议见 `airhand_proto::session` 的"麦克风"）：把控制端发来的声音放进本机的虚拟麦克风，
//! 本机的程序（会议、语音输入）选它做录音设备，就像用着一个本地麦克风。
//!
//! 本机的程序看到的都是录音设备 Airhand Microphone：
//!
//! * Windows：经 airhand-dock 和 usbip-win2 插上的一个 USB 麦克风，系统用自带的驱动（见 [`usb`]）。控制端第一次打开麦克风时
//!   插上，关掉时不拔（选了它的程序不会换成别的麦克风），打开过它的会话都结束了才拔掉（[`ended`]）；
//! * macOS 14.2+ 和 Linux/PipeWire：在打开转发期间发布（见 `native`）。
//!
//! * 同一时刻只给一个会话（[`open`]）：别的会话这时看到的是 `Busy`，空出来之后告诉它们（[`owner_changed`]）；
//! * 控制端打开麦克风时才打开设备、开始播放线程，关掉或者会话结束时（丢掉 [`MicLease`]）停止；
//! * 声音包在会话的读任务里交给 [`MicInput`]（不能等），经有界队列交给播放线程：解码 Opus（丢了的包用 Opus 的
//!   丢包补偿盖过去），抖动缓冲（[`Playout`]）攒够 [`TARGET_MS`] 再开始放，换成设备的格式（[`Format`]）写进去。
//!   没有声音的时候写静音；网络卡住、积压太多时丢掉旧的，延迟不会越积越多。

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod native;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
pub(crate) mod unix_recorder;
#[cfg(target_os = "macos")]
pub(crate) use native::cleanup as cleanup_stale;

#[cfg(windows)]
mod usb;
#[cfg(windows)]
pub(crate) mod wasapi;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use airhand_link::host::MicSink;
use airhand_proto::media::{self, AUDIO_FRAME_MS, AUDIO_SAMPLE_RATE, AudioHeader};
use airhand_proto::session::MicState;
use anyhow::Result;
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// 每包的采样数（48 kHz 单声道 20 ms = 960）
const FRAME: usize = (AUDIO_SAMPLE_RATE / 1000 * AUDIO_FRAME_MS) as usize;
/// 抖动缓冲：攒够这么多再开始放（网络偶尔晚到一两包盖得住）。语音输入、开会都不在乎这点延迟
pub const TARGET_MS: usize = 60;
const TARGET: usize = AUDIO_SAMPLE_RATE as usize / 1000 * TARGET_MS;
/// 积压超过这么多（网络卡了一阵之后一下子到了很多）就丢掉旧的，只留 [`TARGET_MS`]
const MAX: usize = AUDIO_SAMPLE_RATE as usize / 1000 * 200;
/// 连着丢了不超过这么多包时用 Opus 的丢包补偿补上；丢得更多就不补了（补出来的也只是噪音）
const MAX_CONCEAL: u32 = 3;
/// 读任务交给播放线程的包最多排这么多个（约 640 ms），播放线程跟不上（几乎不会）就丢
pub(crate) const QUEUE: usize = 32;
/// 打不开设备时隔这么久再试
const REOPEN: Duration = Duration::from_secs(1);
/// 设备在准备（在等系统发布录音设备）时隔这么久再看，准备好了马上开始
const PREPARING_POLL: Duration = Duration::from_millis(200);
/// 设备里最多先写这么多：够播放线程两次醒来之间用（Windows 的计时器可能要 15.6 ms 才叫醒它）。
/// 不能把设备的缓冲填满：那会把抖动缓冲里的一下子取光，包稍晚一点就断粮，延迟也更大
const AHEAD_MS: usize = 40;

/// 告诉控制端的状态：状态和给排查问题用的技术信息（英文）
pub type Status = (MicState, Option<String>);

// ───────────────────────────── 会话的入口 ─────────────────────────────

/// 读任务交过来的声音包放进这里（[`MicSink`]）：会话一开始就有，打开了麦克风（有 [`MicLease`]）才交给播放线程，
/// 否则丢掉。这个会话在语音通话（见 `host::call`）时交给通话的播放线程（放到本机的输出上），不进虚拟麦克风
#[derive(Default)]
pub struct MicInput {
    tx: Mutex<Option<SyncSender<Vec<u8>>>>,
    call: Mutex<Option<SyncSender<Vec<u8>>>>,
}

impl MicInput {
    /// 开始 / 结束通话：之后的声音包交给 `tx`（`None`：回到虚拟麦克风）
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn set_call(&self, tx: Option<SyncSender<Vec<u8>>>) {
        *self.call.lock().unwrap() = tx;
    }
}

impl MicSink for MicInput {
    fn packet(&self, packet: Vec<u8>) {
        if let Some(tx) = &*self.call.lock().unwrap() {
            let _ = tx.try_send(packet);
            return;
        }
        if let Some(tx) = &*self.tx.lock().unwrap() {
            let _ = tx.try_send(packet);
        }
    }
}

/// 现在是哪个会话在用麦克风
static OWNER: LazyLock<watch::Sender<Option<u64>>> = LazyLock::new(|| watch::Sender::new(None));
/// 上一个播放线程：新的播放线程等它放开设备再开始（设备同时只给一个播放线程写）
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn finish(&mut self) -> std::thread::Result<()> {
        self.stop.store(true, Ordering::Release);
        self.thread.take().map_or(Ok(()), |t| t.join())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The closure owning the previous worker is also dropped if its successor fails to spawn.
        if self.finish().is_err() {
            warn!("microphone thread panicked");
        }
    }
}

struct Workers {
    stopping: bool,
    last: Option<Worker>,
}
static WORKERS: Mutex<Workers> = Mutex::new(Workers {
    stopping: false,
    last: None,
});

pub(super) fn supported() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        native::supported()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    false
}

/// Stop publication before normal exit or uninstall. Dropping HostService cancels its sessions
/// asynchronously, so signal and join the actual output thread and disallow later opens here.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn shutdown() -> Result<()> {
    let mut workers = WORKERS.lock().unwrap();
    if workers.stopping {
        return Ok(());
    }
    workers.stopping = true;
    let joined = workers.last.take().map(|mut w| w.finish());
    #[cfg(target_os = "macos")]
    cleanup_stale()?;
    if matches!(joined, Some(Err(_))) {
        anyhow::bail!("microphone thread panicked");
    }
    Ok(())
}

/// 用麦克风的会话变了（别的会话看到的 `Busy` 可能变成能用了）
pub fn owner_changed() -> watch::Receiver<Option<u64>> {
    OWNER.subscribe()
}

/// 会话 `session_id` 现在能不能用麦克风（不打开设备）：会话开始时、空出来之后告诉控制端。
/// 要列举声音设备，放在阻塞线程里
pub async fn probe(session_id: u64) -> Status {
    if OWNER.borrow().is_some_and(|o| o != session_id) {
        return (MicState::Busy, None);
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(usb::probe)
            .await
            .unwrap_or_else(|e| (MicState::Failed, Some(e.to_string())))
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        tokio::task::spawn_blocking(native::probe)
            .await
            .unwrap_or_else(|e| (MicState::Failed, Some(e.to_string())))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    (MicState::Unsupported, None)
}

/// 控制端打开了麦克风：占用麦克风，开始播放线程。别的会话占着时为 `Err(Busy)`，这个平台不支持时为
/// `Err(Unsupported)`。打开设备在播放线程里做（先是 `Preparing`），结果从 [`MicLease::changed`] 来
pub fn open(session_id: u64, input: &Arc<MicInput>) -> Result<MicLease, MicState> {
    let lease = open_with(
        session_id,
        input,
        (MicState::Preparing, None),
        |rx, stop, status| {
            #[cfg(windows)]
            render(rx, stop, status, usb::open);
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            render(rx, stop, status, || native::open().map(Ok));
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            let _ = (rx, stop, status);
        },
    )?;
    // Windows 的虚拟麦克风插上之后留到这个会话结束（见 [`ended`]）
    #[cfg(windows)]
    usb::hold(session_id);
    Ok(lease)
}

/// 一个会话对虚拟麦克风的占用，和会话一样长。Windows 的虚拟麦克风插上之后留到打开过它的会话都结束：
/// 丢掉这个（会话结束，任务被中止了也算）时开始等它重连，正常结束的接着由 [`ended`] 马上拔掉（见 [`usb`]）。
/// 别的平台丢掉 [`MicLease`] 时就已经收起来了
pub struct MicSession {
    #[cfg_attr(not(windows), allow(dead_code))]
    session_id: u64,
}

impl MicSession {
    pub fn new(session_id: u64) -> Self {
        Self { session_id }
    }
}

impl Drop for MicSession {
    fn drop(&mut self) {
        #[cfg(windows)]
        usb::release(self.session_id);
    }
}

/// 会话结束了（它的 [`MicSession`] 已经丢掉），`normal`：正常结束的（控制端断开、本机断开了它）。
/// Windows：它是最后一个打开过麦克风的会话的话，不等它重连，马上拔掉虚拟麦克风。不阻塞
#[allow(unused_variables)]
pub fn ended(session_id: u64, normal: bool) {
    #[cfg(windows)]
    if normal {
        usb::ended(session_id);
    }
}

fn open_with(
    session_id: u64,
    input: &Arc<MicInput>,
    initial: Status,
    play: fn(Receiver<Vec<u8>>, &AtomicBool, &watch::Sender<Status>),
) -> Result<MicLease, MicState> {
    let mut workers = WORKERS.lock().unwrap();
    if !supported() || workers.stopping {
        return Err(MicState::Unsupported);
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
        return Err(MicState::Busy);
    }
    let (tx, rx) = sync_channel(QUEUE);
    *input.tx.lock().unwrap() = Some(tx);
    let stop = Arc::new(AtomicBool::new(false));
    let (status_tx, status) = watch::channel(initial);
    let previous = workers.last.take();
    let thread_stop = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("airhand-mic".into())
        .spawn(move || {
            drop(previous);
            if !thread_stop.load(Ordering::Acquire) {
                play(rx, &thread_stop, &status_tx);
            }
        });
    match spawned {
        Ok(t) => {
            workers.last = Some(Worker {
                stop: stop.clone(),
                thread: Some(t),
            })
        }
        Err(e) => {
            warn!("can't start the microphone thread: {e}");
            *input.tx.lock().unwrap() = None;
            OWNER.send_replace(None);
            return Err(MicState::Failed);
        }
    }
    info!(session_id, "the controller's microphone is on");
    Ok(MicLease {
        session_id,
        input: input.clone(),
        stop,
        status,
    })
}

/// 一个会话在用麦克风（[`open`]）。丢掉时停止播放、放开设备，别的会话就能用了
pub struct MicLease {
    session_id: u64,
    input: Arc<MicInput>,
    stop: Arc<AtomicBool>,
    status: watch::Receiver<Status>,
}

impl MicLease {
    /// 现在的状态
    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    /// 等到状态有变化（打开了设备、打不开、设备没了……），返回新的状态（取消安全）
    pub async fn changed(&mut self) -> Status {
        // 播放线程退出了（不应该发生）：不会再变
        if self.status.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        self.status.borrow_and_update().clone()
    }
}

impl Drop for MicLease {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        *self.input.tx.lock().unwrap() = None;
        let id = self.session_id;
        OWNER.send_if_modified(|o| {
            let mine = *o == Some(id);
            if mine {
                *o = None;
            }
            mine
        });
        info!(session_id = id, "the controller's microphone is off");
    }
}

// ───────────────────────────── 播放 ─────────────────────────────

/// 采样的格式（Windows 的虚拟麦克风写 16 位，通话放到输出上、macOS 和 Linux 写 float）
#[cfg_attr(not(any(test, windows)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sample {
    F32,
    I16,
}

impl Sample {
    fn size(self) -> usize {
        match self {
            Sample::I16 => 2,
            Sample::F32 => 4,
        }
    }
}

/// 写进设备的格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub sample: Sample,
    pub channels: usize,
    pub rate: u32,
    /// 一帧多少字节（不少于 声道数 × 采样大小，多出来的是填充字节）
    pub block_align: usize,
}

impl Format {
    /// 把一帧（`frame.len() == block_align`）写成 `v`（每个声道一样，填充字节为 0）
    fn write(&self, frame: &mut [u8], v: f32) {
        let v = v.clamp(-1.0, 1.0);
        frame.fill(0);
        let size = self.sample.size();
        for c in 0..self.channels {
            let s = &mut frame[c * size..(c + 1) * size];
            match self.sample {
                Sample::F32 => s.copy_from_slice(&v.to_le_bytes()),
                Sample::I16 => s.copy_from_slice(&((v * 32767.0) as i16).to_le_bytes()),
            }
        }
    }
}

/// 收到的声音：解码、补上丢了的包、抖动缓冲（48 kHz 单声道）
pub(crate) struct Playout {
    decoder: opus::Decoder,
    queue: VecDeque<f32>,
    /// 解码过的最后一包的序号
    last: Option<u32>,
    /// 在攒数据（刚开始，或者断粮了）：攒够 [`TARGET`] 之前放静音
    buffering: bool,
    pcm: Vec<f32>,
}

impl Playout {
    pub fn new() -> Result<Self> {
        Ok(Self {
            decoder: opus::Decoder::new(AUDIO_SAMPLE_RATE, opus::Channels::Mono)?,
            queue: VecDeque::with_capacity(MAX + FRAME * 4),
            last: None,
            buffering: true,
            // 一个 Opus 包最长 120 ms
            pcm: vec![0.0; AUDIO_SAMPLE_RATE as usize / 1000 * 120],
        })
    }

    /// 一个声音包（头 + Opus 包，已经按先后排好、去掉了副本）。前面丢了几包的话先用丢包补偿补上
    pub fn push(&mut self, packet: &[u8]) {
        let (Some(h), Some(data)) = (AudioHeader::decode(packet), media::payload(packet)) else {
            return;
        };
        // 停顿之后的第一包（控制端刚打开麦克风）前面没有丢什么
        if let Some(last) = self.last
            && !h.start
        {
            let lost = h.seq.wrapping_sub(last).wrapping_sub(1);
            if (1..=MAX_CONCEAL).contains(&lost) {
                for _ in 0..lost {
                    self.decode(&[]);
                }
            }
        }
        self.decode(data);
        self.last = Some(h.seq);
        if self.queue.len() > MAX {
            let extra = self.queue.len() - TARGET;
            self.queue.drain(..extra);
            debug!(
                dropped_ms = extra / 48,
                "the microphone fell behind, skipping ahead"
            );
        }
    }

    /// 解一包（空的：丢包补偿，补一包的长度）
    fn decode(&mut self, data: &[u8]) {
        let out = if data.is_empty() {
            &mut self.pcm[..FRAME]
        } else {
            &mut self.pcm[..]
        };
        match self.decoder.decode_float(data, out, false) {
            Ok(n) => self.queue.extend(&self.pcm[..n]),
            Err(e) => debug!("can't decode a microphone packet: {e}"),
        }
    }

    /// 下一个采样（48 kHz）：攒够之前、断粮的时候是静音
    pub fn next(&mut self) -> f32 {
        if self.buffering {
            if self.queue.len() < TARGET {
                return 0.0;
            }
            self.buffering = false;
        }
        match self.queue.pop_front() {
            Some(v) => v,
            None => {
                debug!("the microphone ran dry, buffering again");
                self.buffering = true;
                0.0
            }
        }
    }

    /// 排着的采样数
    #[cfg(test)]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }
}

/// 48 kHz → 设备的采样率（线性插值：说话的声音够用了），一个一个地往外取
pub(crate) struct Resampler {
    /// 每个输出采样在输入上走多远
    step: f64,
    /// 下一个输出在 `prev` 和 `cur` 之间的位置（≥ 1 时要再取一个输入）
    pos: f64,
    prev: f32,
    cur: f32,
}

impl Resampler {
    pub fn new(rate: u32) -> Self {
        Self {
            step: AUDIO_SAMPLE_RATE as f64 / rate as f64,
            pos: 1.0,
            prev: 0.0,
            cur: 0.0,
        }
    }

    pub fn next(&mut self, input: &mut impl FnMut() -> f32) -> f32 {
        while self.pos >= 1.0 {
            self.prev = self.cur;
            self.cur = input();
            self.pos -= 1.0;
        }
        let v = self.prev + (self.cur - self.prev) * self.pos as f32;
        self.pos += self.step;
        v
    }
}

/// 虚拟麦克风的播放端（各平台实现）
pub(crate) trait Output {
    /// 写进去的格式
    fn format(&self) -> Format;
    /// 设备里还排着多少帧没放、一共放得下多少帧
    fn buffered(&mut self) -> Result<(usize, usize)>;
    /// 写 `frames` 帧：`fill` 按 [`Output::format`] 填好这些字节
    fn write(&mut self, frames: usize, fill: &mut dyn FnMut(&mut [u8])) -> Result<()>;
}

/// 播放线程：收包、打开设备（打不开隔一会儿再试）、往设备里写，直到 `stop` 或者会话放开了麦克风。
/// 虚拟麦克风和语音通话（放到本机的输出上，见 `host::call`）都用它。
///
/// `open` 打开播放端：`Ok(Err(status))` 是现在还打不开（缺驱动、设备还在准备……），`status` 告诉控制端为什么；
/// `Err` 是出错了（`Failed`）。过一会儿都再试
pub(crate) fn render(
    rx: Receiver<Vec<u8>>,
    stop: &AtomicBool,
    status: &watch::Sender<Status>,
    open: impl Fn() -> Result<Result<Box<dyn Output>, Status>>,
) {
    let set = |s: Status| {
        status.send_if_modified(|now| {
            let changed = *now != s;
            *now = s;
            changed
        });
    };
    let mut playout = match Playout::new() {
        Ok(p) => p,
        Err(e) => {
            warn!("can't create the Opus decoder: {e:#}");
            set((MicState::Failed, Some(format!("Opus: {e}"))));
            return;
        }
    };
    super::capture::raise_priority();
    let mut out: Option<(Box<dyn Output>, Resampler)> = None;
    let mut retry = Instant::now();
    let mut failures = 0u32;
    while !stop.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(p) => {
                playout.push(&p);
                while let Ok(p) = rx.try_recv() {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    playout.push(&p);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // 会话放开了麦克风
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if out.is_none() && Instant::now() >= retry {
            match open() {
                Ok(Ok(o)) => {
                    let fmt = o.format();
                    info!(?fmt, "the virtual microphone is open");
                    failures = 0;
                    set((MicState::Ready, None));
                    out = Some((o, Resampler::new(fmt.rate)));
                }
                Ok(Err(s)) => {
                    let wait = if s.0 == MicState::Preparing {
                        PREPARING_POLL
                    } else {
                        REOPEN
                    };
                    set(s);
                    retry = Instant::now() + wait;
                }
                Err(e) => {
                    failures += 1;
                    if failures == 1 || failures.is_multiple_of(30) {
                        warn!("can't open the virtual microphone: {e:#}");
                    }
                    set((MicState::Failed, Some(super::capture::wire_detail(&e))));
                    retry = Instant::now() + REOPEN;
                }
            }
        }
        if let Some((o, resampler)) = &mut out
            && let Err(e) = feed(o.as_mut(), resampler, &mut playout)
        {
            // 设备没了、被拔掉了（驱动卸载）：重新找
            info!("the virtual microphone stopped, reopening: {e:#}");
            set((MicState::Failed, Some(super::capture::wire_detail(&e))));
            out = None;
            retry = Instant::now() + Duration::from_millis(200);
        }
    }
}

/// 把设备里排着的补到 [`AHEAD_MS`]（没有声音的时候是静音）
fn feed(o: &mut dyn Output, resampler: &mut Resampler, playout: &mut Playout) -> Result<()> {
    let fmt = o.format();
    let (queued, size) = o.buffered()?;
    let ahead = (fmt.rate as usize * AHEAD_MS / 1000).min(size);
    if queued >= ahead {
        return Ok(());
    }
    let frames = ahead - queued;
    o.write(frames, &mut |buf| {
        for frame in buf.chunks_exact_mut(fmt.block_align) {
            let v = resampler.next(&mut || playout.next());
            fmt.write(frame, v);
        }
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Opus 编好的 20 ms 一包：`freq` Hz 的正弦波（48 kHz 单声道），`seq` 从 1 开始
    fn tone_packets(n: u32, freq: f64) -> Vec<Vec<u8>> {
        let mut enc = opus::Encoder::new(
            AUDIO_SAMPLE_RATE,
            opus::Channels::Mono,
            opus::Application::Voip,
        )
        .unwrap();
        let mut phase = 0f64;
        let mut out = vec![0u8; 1000];
        (1..=n)
            .map(|seq| {
                let pcm: Vec<f32> = (0..FRAME)
                    .map(|_| {
                        let v = phase.sin() as f32 * 0.5;
                        phase += 2.0 * std::f64::consts::PI * freq / AUDIO_SAMPLE_RATE as f64;
                        v
                    })
                    .collect();
                let len = enc.encode_float(&pcm, &mut out).unwrap();
                let h = AudioHeader {
                    seq,
                    start: seq == 1,
                    capture_us: seq as u64 * 20_000,
                };
                media::frame(&h.encode(), &[&out[..len]])[4..].to_vec()
            })
            .collect()
    }

    /// 单频幅度（Goertzel）
    pub(crate) fn goertzel(x: &[f32], rate: f64, freq: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * freq / rate;
        let (mut s1, mut s2) = (0f64, 0f64);
        for &v in x {
            let s = v as f64 + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        (s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2)
            .max(0.0)
            .sqrt()
            * 2.0
            / x.len().max(1) as f64
    }

    #[test]
    fn samples_are_written_in_the_device_format() {
        let f = |sample, channels, block_align| Format {
            sample,
            channels,
            rate: 48_000,
            block_align,
        };
        let mut b = [0xaau8; 8];
        f(Sample::I16, 1, 2).write(&mut b[..2], 1.0);
        assert_eq!(b[..2], i16::MAX.to_le_bytes());
        f(Sample::I16, 2, 4).write(&mut b[..4], -1.0);
        assert_eq!(b[..4], [0x01, 0x80, 0x01, 0x80]);
        f(Sample::I16, 2, 8).write(&mut b, 0.5);
        assert_eq!(
            b,
            [0xff, 0x3f, 0xff, 0x3f, 0, 0, 0, 0],
            "two 16-bit samples and padding"
        );
        f(Sample::F32, 2, 8).write(&mut b, 2.0);
        assert_eq!(b[..4], 1.0f32.to_le_bytes(), "clamped");
        assert_eq!(b[4..], 1.0f32.to_le_bytes());
    }

    #[test]
    fn resampling_keeps_the_rate() {
        let mut r = Resampler::new(44_100);
        let mut taken = 0usize;
        for _ in 0..44_100 {
            r.next(&mut || {
                taken += 1;
                0.25
            });
        }
        assert!((47_990..=48_010).contains(&taken), "{taken}");
        // 同样的采样率：原样（晚一个采样）
        let mut r = Resampler::new(48_000);
        let mut n = 0.0;
        let got: Vec<f32> = (0..4)
            .map(|_| {
                r.next(&mut || {
                    n += 1.0;
                    n
                })
            })
            .collect();
        assert_eq!(got, [0.0, 1.0, 2.0, 3.0]);
    }

    /// 攒够才开始放；断粮了放静音、重新攒；丢了的包用丢包补偿补上（长度一样），不会越来越晚
    #[test]
    fn playout_buffers_conceals_and_catches_up() {
        let packets = tone_packets(40, 1000.0);
        let mut p = Playout::new().unwrap();
        p.push(&packets[0]);
        p.push(&packets[1]);
        // 40 ms：还没攒够
        assert_eq!(p.queued(), 2 * FRAME);
        assert!((0..100).all(|_| p.next() == 0.0));
        p.push(&packets[2]);
        // 60 ms 攒够了：开始放
        let played: Vec<f32> = (0..3 * FRAME).map(|_| p.next()).collect();
        assert!(played.iter().any(|v| v.abs() > 0.1));
        // 断粮：静音，重新攒
        assert_eq!(p.queued(), 0);
        assert_eq!(p.next(), 0.0);
        p.push(&packets[3]);
        assert_eq!(p.next(), 0.0, "buffering again");
        assert_eq!(p.queued(), FRAME);
        // 第 5、6 包丢了：第 7 包到的时候补上两包
        p.push(&packets[6]);
        assert_eq!(p.queued(), 4 * FRAME);
        // 丢太多不补
        p.push(&packets[20]);
        assert_eq!(p.queued(), 5 * FRAME);
        // 静音之后重新开始的一包（start）前面没有丢东西
        let mut fresh = tone_packets(1, 1000.0).remove(0);
        fresh[4..8].copy_from_slice(&100u32.to_le_bytes());
        p.push(&fresh);
        assert_eq!(p.queued(), 6 * FRAME);
        // 积压太多：只留抖动缓冲那么多
        for pk in &packets[21..] {
            p.push(pk);
        }
        assert!(p.queued() <= MAX && p.queued() >= TARGET, "{}", p.queued());
        // 不是声音包的不管
        p.push(&[1, 2, 3]);
    }

    /// 假的设备：和真的一样按时间取走数据，记下写进去的左声道（立体声 44.1 kHz 16 位：采样率、声道都和
    /// 收到的声音不一样）
    struct Fake {
        fmt: Format,
        written: Arc<Mutex<Vec<f32>>>,
        start: Instant,
        done: usize,
    }

    impl Output for Fake {
        fn format(&self) -> Format {
            self.fmt
        }
        fn buffered(&mut self) -> Result<(usize, usize)> {
            let played = (self.start.elapsed().as_secs_f64() * self.fmt.rate as f64) as usize;
            // 断粮的设备放的是静音：播放位置照样往前走
            self.done = self.done.max(played);
            Ok((self.done - played, self.fmt.rate as usize / 10))
        }
        fn write(&mut self, frames: usize, fill: &mut dyn FnMut(&mut [u8])) -> Result<()> {
            self.done += frames;
            let mut buf = vec![0u8; frames * self.fmt.block_align];
            fill(&mut buf);
            let mut w = self.written.lock().unwrap();
            w.extend(
                buf.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32_768.0),
            );
            Ok(())
        }
    }

    static FAKE_WRITTEN: LazyLock<Arc<Mutex<Vec<f32>>>> = LazyLock::new(Arc::default);

    fn fake(written: &Arc<Mutex<Vec<f32>>>) -> Box<dyn Output> {
        Box::new(Fake {
            fmt: Format {
                sample: Sample::I16,
                channels: 2,
                rate: 44_100,
                block_align: 4,
            },
            written: written.clone(),
            start: Instant::now(),
            done: 0,
        })
    }

    fn open_fake() -> Result<Result<Box<dyn Output>, Status>> {
        Ok(Ok(fake(&FAKE_WRITTEN)))
    }

    /// 播放线程：包从队列来，解码、换成设备的采样率和格式写进去；写进去的还是 1 kHz（采样率换对了）
    #[test]
    fn the_render_loop_writes_the_voice_in_the_device_format() {
        let (tx, rx) = sync_channel(QUEUE);
        let stop = AtomicBool::new(false);
        let (status_tx, status) = watch::channel((MicState::Failed, None));
        std::thread::scope(|s| {
            let t = s.spawn(|| render(rx, &stop, &status_tx, open_fake));
            // 和网络上一样每 20 ms 来一包
            let start = Instant::now();
            for (i, p) in tone_packets(40, 1000.0).into_iter().enumerate() {
                let at = start + Duration::from_millis(20 * i as u64);
                std::thread::sleep(at.saturating_duration_since(Instant::now()));
                tx.send(p).unwrap();
            }
            std::thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::Release);
            t.join().unwrap();
        });
        assert_eq!(*status.borrow(), (MicState::Ready, None));
        let w = FAKE_WRITTEN.lock().unwrap();
        // 跳过开头的静音（抖动缓冲）和解码器的前瞻
        let voice: Vec<f32> = w
            .iter()
            .copied()
            .skip_while(|v| v.abs() < 0.05)
            .take(13_000)
            .collect();
        assert!(voice.len() >= 13_000, "{} samples of voice", voice.len());
        // 不是 1 kHz 而是 459 Hz、918 Hz 之类：采样率或者声道没换对
        let at = |f| goertzel(&voice, 44_100.0, f);
        let (tone, other) = (at(1000.0), (at(459.0) + at(700.0) + at(1500.0)) / 3.0);
        assert!(
            tone > 0.15 && tone > other * 20.0,
            "1 kHz {tone:.3}, others {other:.4}"
        );
    }

    static PREPARING_OPENS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static PREPARED_WRITTEN: LazyLock<Arc<Mutex<Vec<f32>>>> = LazyLock::new(Arc::default);

    /// 前两次还在准备（等系统发布录音设备），第三次打开
    fn open_when_prepared() -> Result<Result<Box<dyn Output>, Status>> {
        Ok(match PREPARING_OPENS.fetch_add(1, Ordering::Relaxed) {
            0 => Err((
                MicState::NoDriver,
                Some("usbip-win2 is not installed".into()),
            )),
            1 => Err((MicState::Preparing, None)),
            _ => Ok(fake(&PREPARED_WRITTEN)),
        })
    }

    /// 还打不开的时候告诉控制端为什么，过一会儿再试；在准备的很快再看，准备好了就开始写
    #[test]
    fn the_render_loop_waits_until_the_device_is_ready() {
        let (_tx, rx) = sync_channel(QUEUE);
        let stop = AtomicBool::new(false);
        let (status_tx, mut status) = watch::channel((MicState::Preparing, None));
        status.mark_unchanged();
        let start = Instant::now();
        let mut seen = Vec::new();
        std::thread::scope(|s| {
            let t = s.spawn(|| render(rx, &stop, &status_tx, open_when_prepared));
            while seen.last().is_none_or(|x: &Status| x.0 != MicState::Ready) {
                assert!(start.elapsed() < Duration::from_secs(5), "{seen:?}");
                if status.has_changed().unwrap() {
                    seen.push(status.borrow_and_update().clone());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            stop.store(true, Ordering::Release);
            t.join().unwrap();
        });
        assert_eq!(
            seen,
            [
                (
                    MicState::NoDriver,
                    Some("usbip-win2 is not installed".into())
                ),
                (MicState::Preparing, None),
                (MicState::Ready, None),
            ]
        );
        // 缺驱动的隔 REOPEN 再试，在准备的隔 PREPARING_POLL
        let took = start.elapsed();
        assert!(took >= REOPEN + PREPARING_POLL, "{took:?}");
        assert!(
            took < REOPEN + PREPARING_POLL + Duration::from_millis(500),
            "{took:?}"
        );
        // 没有声音的时候写静音
        let w = PREPARED_WRITTEN.lock().unwrap();
        assert!(!w.is_empty() && w.iter().all(|v| *v == 0.0));
    }

    /// Real OS objects: force a publisher to exit without Drop, then run startup cleanup,
    /// release a normal lease, and exercise the uninstall hook while a second lease is live.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    #[ignore = "publishes a real microphone; needs Core Audio or PipeWire with pactl"]
    async fn native_mic_cleanup() {
        const MODE: &str = "AIRHAND_MIC_CLEANUP_TEST";
        let child = |mode: &str| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "host::mic::tests::native_mic_cleanup",
                "--ignored",
                "--nocapture",
            ])
            .env(MODE, mode);
            if mode == "crash" {
                cmd.env("AIRHAND_TEST_MIC_GROUP", std::process::id().to_string());
            }
            assert!(cmd.status().unwrap().success());
        };
        let objects = |expected| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let n = super::unix_recorder::published_objects();
                if n == expected {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "expected {expected} published objects, found {n}"
                );
                std::thread::sleep(Duration::from_millis(30));
            }
        };
        let input = Arc::new(MicInput::default());
        let ready = || async {
            let mut lease = super::open(7001, &input).unwrap();
            while lease.status().0 == MicState::Preparing {
                tokio::time::timeout(Duration::from_secs(5), lease.changed())
                    .await
                    .unwrap();
            }
            assert_eq!(lease.status(), (MicState::Ready, None));
            objects(if cfg!(target_os = "macos") { 2 } else { 1 });
            lease
        };
        match std::env::var(MODE).as_deref() {
            Ok("crash") => {
                let _live = ready().await;
                std::process::exit(0);
            }
            Ok("check") => {
                child("crash");
                #[cfg(target_os = "macos")]
                {
                    objects(2);
                    super::cleanup_stale().unwrap();
                }
                objects(0);
                drop(ready().await);
                objects(0);
                let _live = ready().await;
                super::shutdown().unwrap();
                objects(0);
                assert_eq!(super::open(7002, &input).err(), Some(MicState::Unsupported));
                super::shutdown().unwrap();
            }
            // Shutdown applies to the entire process. Keep the parent test runner usable.
            _ => child("check"),
        }
    }

    /// 同一时刻只给一个会话；放开之后别的会话能用，等着的会话收到通知
    #[test]
    fn one_session_at_a_time() {
        if !supported() {
            return;
        }
        let mut changed = owner_changed();
        changed.mark_unchanged();
        let input = Arc::new(MicInput::default());
        let open = |id, input: &Arc<_>| open_with(id, input, (MicState::Ready, None), |_, _, _| {});
        let a = open(101, &input).unwrap();
        assert_eq!(open(102, &input).err(), Some(MicState::Busy));
        assert!(changed.has_changed().unwrap());
        changed.mark_unchanged();
        drop(a);
        assert!(changed.has_changed().unwrap());
        assert!(OWNER.borrow().is_none());
        let b = open(102, &input).unwrap();
        // 打开了才把包交给播放线程
        input.packet(vec![1, 2, 3]);
        drop(b);
        assert!(input.tx.lock().unwrap().is_none());
    }
}
