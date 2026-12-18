//! 从环回采集的声音里减掉被控端自己放出去的控制端的声音（语音通话，见 [`super`]）。
//!
//! 通话时被控端在本机的输出上放控制端的声音，环回采集（[`crate::host::audio`]）又把它录了回去，控制端就会听到
//! 自己。被控端放的每个采样都记着（[`Reference`]），从发给这个控制端的声音里原样减掉：那台电脑上别的声音一点不受
//! 影响，不压低、不按"谁在说话"开关。
//!
//! 从放出去到录回来全是数字的：同一个声卡的时钟，中间只有系统混音（乘上音量）、可能还有一次采样率转换，所以
//! 能对齐到采样、减得很干净：
//!
//! * 对齐：放的一方记下每个采样大约什么时候被系统取走（[`Reference::consumed`]），环回采集的每一块有系统给的
//!   采集时间，两边一比就知道环回的哪个采样对着参考的哪个。这只是粗估（取走的时间按系统的周期跳，设备还有
//!   固定的延迟），所以再用互相关在 ±[`SEARCH_RANGE`] 里找准（先抽取找大概，再在原采样率上找准），记下和粗估的差
//!   （设备的固定延迟），之后靠数采样保持对齐。时间戳突然对不上了（放的一方断粮、换了设备、环回重开）就按新的
//!   时间戳挪过去，再找一次；对上之后也隔一会儿再找一次确认；
//! * 音量和细微差别：对齐的位置前后 [`TAPS`] 个抽头的维纳滤波（参考的自相关、和环回的互相关按
//!   [`FILTER_SECS`] 指数平均，解正规方程），吸收音量、重采样带来的零点几个采样的延迟和滤波；外面再乘一个跟得快的
//!   增益（[`GAIN_SECS`]），系统音量突然变了也马上跟上。不用 NLMS：游戏声音比说话还响的时候，NLMS 的步长
//!   小了跟不上、大了失调噪声比要减的回声还大；按统计量直接解出来的滤波器在同样的平均时间里误差小得多；
//! * 参考是静音（控制端没说话）的时候一个采样都不改；还没对上的时候也不改（宁可听到一点自己，也不乱减）。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

use airhand_proto::media::AUDIO_SAMPLE_RATE;
use tracing::debug;

const RATE: f64 = AUDIO_SAMPLE_RATE as f64;
/// 参考保留这么多（3 秒）：够找对齐（窗口 + 搜索范围）用
const REF_CAPACITY: usize = AUDIO_SAMPLE_RATE as usize * 3;
/// 放的一方量到的取走时间和推算的差这么多以内算正常抖动（系统按周期取，10 ms 一跳），慢慢跟上；更多就是断过了
const CLOCK_TOLERANCE: f64 = 0.02;
/// 每量一次往量到的方向挪这么多（平均掉按周期跳的抖动）
const CLOCK_SMOOTH: f64 = 0.05;

/// 维纳滤波的抽头数：对齐的位置前后各一半
pub const TAPS: usize = 16;
const HALF: usize = TAPS / 2;
/// 滤波器统计量的平均时间（只算参考有声音的时候）。越长越准（不相干的游戏声音平均掉得越多），跟得越慢
pub const FILTER_SECS: f64 = 3.0;
/// 快增益的平均时间：系统音量变了这么久就跟上
pub const GAIN_SECS: f64 = 0.3;
/// 参考这一块的平均功率超过这个（约 -80 dBFS）才算有声音
const ACTIVE_POWER: f64 = 1e-8;
/// 解滤波器时往"只有一个抽头"拉的力度（相对参考的功率）：说话的声音高频很少，那些方向上的统计量几乎全是
/// 别的声音带来的噪声，不拉的话滤波器在那里乱长，噪声比要减的回声还大
const PRIOR: f64 = 1e-2;

/// 找对齐用最近这么长的环回（0.5 秒）
const SEARCH_WINDOW: usize = AUDIO_SAMPLE_RATE as usize / 2;
/// 留着最近这么多环回（减之前的）
const HISTORY: usize = SEARCH_WINDOW;
/// 在粗估前后这么远（400 ms）里找：涵盖常见 USB / 无线耳机更大的播放缓冲延迟
pub const SEARCH_RANGE: usize = AUDIO_SAMPLE_RATE as usize * 2 / 5;
/// 找大概的时候先抽取：8 倍（6 kHz，说话的声音大部分都在）
const DECIMATE: usize = 8;
/// 在原采样率上前后这么多个采样里找准
const REFINE: i64 = 12;
/// 找准时用最近这么长的环回（0.25 秒）
const REFINE_WINDOW: usize = AUDIO_SAMPLE_RATE as usize / 4;
/// 互相关的峰（归一化）至少这么高，而且是各个延迟上的均方根的这么多倍，才算找到了
const MIN_PEAK: f64 = 0.1;
const PEAK_OVER_RMS: f64 = 6.0;
/// 还没确认的时候参考有声音累计这么久就找一次
const FIRST_SEARCH: usize = AUDIO_SAMPLE_RATE as usize * 2 / 5;
/// 确认过之后参考有声音累计这么久再找一次（对齐有没有悄悄变了）
const VERIFY_SEARCH: usize = AUDIO_SAMPLE_RATE as usize * 2;
/// 时间戳推算的对齐和现在用的差这么多（15 ms）就是断过了，按时间戳挪过去
const JUMP: f64 = 0.015 * RATE;
/// 粗估的平滑
const COARSE_SMOOTH: f64 = 0.05;

/// 两个时刻之差（秒，`a` 早于 `b` 时为负）
fn secs(a: Instant, b: Instant) -> f64 {
    if a >= b {
        (a - b).as_secs_f64()
    } else {
        -(b - a).as_secs_f64()
    }
}

// ───────────────────────────── 参考 ─────────────────────────────

/// 参考的时钟：序号 `r` 的采样大约在 `base + (r - r0) / 48000` 被系统取走
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    base: Instant,
    r0: f64,
}

impl Clock {
    /// `t` 时刻系统取走的是哪个序号的采样
    fn index_at(&self, t: Instant) -> f64 {
        self.r0 + secs(t, self.base) * RATE
    }
}

/// 被控端放出去的控制端的声音（48 kHz；放的时候左右声道一样，记一个声道），按序号排着，带着它们什么时候被系统
/// 取走。放的线程写，环回采集的线程读
pub struct Reference {
    inner: Mutex<RefInner>,
}

struct RefInner {
    samples: VecDeque<f32>,
    /// `samples[0]` 的序号
    start: u64,
    clock: Option<Clock>,
    /// 时钟重新开始过几次（断粮、换设备）：环回那边据此重新对一次
    epoch: u64,
    /// 下一次量的时候不平滑，直接重新开始（知道断过了）
    reset: bool,
}

impl Default for Reference {
    fn default() -> Self {
        Self::new()
    }
}

impl Reference {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RefInner {
                samples: VecDeque::with_capacity(REF_CAPACITY),
                start: 0,
                clock: None,
                epoch: 0,
                reset: false,
            }),
        }
    }

    /// 接着放的采样（就是写进设备的）
    #[cfg_attr(not(any(test, windows)), allow(dead_code))] // 放声音的一方只有 Windows 有
    pub fn push(&self, samples: impl IntoIterator<Item = f32>) {
        let mut r = self.inner.lock().unwrap();
        r.samples.extend(samples);
        let extra = r.samples.len().saturating_sub(REF_CAPACITY);
        if extra > 0 {
            r.samples.drain(..extra);
            r.start += extra as u64;
        }
    }

    /// 一共放了多少个（下一个的序号）
    #[cfg_attr(not(any(test, windows)), allow(dead_code))] // 放声音的一方只有 Windows 有
    pub fn written(&self) -> u64 {
        let r = self.inner.lock().unwrap();
        r.start + r.samples.len() as u64
    }

    /// 放的一方量到：`at` 时刻系统正要取走序号 `index` 的采样（写了多少减去设备里还排着的）
    #[cfg_attr(not(any(test, windows)), allow(dead_code))] // 放声音的一方只有 Windows 有
    pub fn consumed(&self, index: u64, at: Instant) {
        let mut r = self.inner.lock().unwrap();
        let reset = r.reset;
        r.reset = false;
        match &mut r.clock {
            Some(c) if !reset => {
                let err = index as f64 - c.index_at(at);
                if err.abs() <= CLOCK_TOLERANCE * RATE {
                    c.r0 += err * CLOCK_SMOOTH;
                    return;
                }
            }
            _ => {}
        }
        let first = r.clock.is_none();
        r.clock = Some(Clock {
            base: at,
            r0: index as f64,
        });
        if !first {
            r.epoch += 1;
        }
    }

    /// 断过了（设备里的放空了、换了设备）：之前的时钟不算数了，下一次量的直接用
    #[cfg_attr(not(any(test, windows)), allow(dead_code))] // 放声音的一方只有 Windows 有
    pub fn discontinuity(&self) {
        self.inner.lock().unwrap().reset = true;
    }

    fn clock(&self) -> Option<(Clock, u64)> {
        let r = self.inner.lock().unwrap();
        r.clock.map(|c| (c, r.epoch))
    }

    /// 从序号 `from` 开始的 `out.len()` 个采样（没有的是 0）。返回里面有没有不是 0 的
    fn read(&self, from: i64, out: &mut [f32]) -> bool {
        out.fill(0.0);
        let r = self.inner.lock().unwrap();
        let start = r.start as i64;
        let end = start + r.samples.len() as i64;
        let lo = from.max(start);
        let hi = (from + out.len() as i64).min(end);
        if lo >= hi {
            return false;
        }
        let dst = &mut out[(lo - from) as usize..(hi - from) as usize];
        for (d, s) in dst.iter_mut().zip(
            r.samples
                .range((lo - start) as usize..(hi - start) as usize),
        ) {
            *d = *s;
        }
        dst.iter().any(|v| *v != 0.0)
    }
}

// ───────────────────────────── 消除 ─────────────────────────────

/// 一个声道的滤波器
#[derive(Clone)]
struct Filter {
    w: [f64; TAPS],
    /// 环回和参考的互相关（指数平均）
    p: [f64; TAPS],
    /// 快增益：乘在滤波器的输出上
    gain: f64,
    sxy: f64,
    syy: f64,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            w: [0.0; TAPS],
            p: [0.0; TAPS],
            gain: 1.0,
            sxy: 0.0,
            syy: 0.0,
        }
    }
}

/// 从环回采集的声音（48 kHz 立体声交错）里减掉 [`Reference`]。在环回采集的线程里一块一块地调用 [`Canceller::process`]
pub struct Canceller {
    /// 下一个环回采样的序号（自己数的）
    next: u64,
    /// 环回的序号 `l` 对着参考的 `l - lag`；`None`：还没对上，不减
    lag: Option<i64>,
    /// 找到过的 `lag` 减去时间戳推算的（设备的固定延迟，采样）
    offset: Option<f64>,
    /// 用找对齐确认过 `lag`（否则是按时间戳挪过来的，尽快再找）
    verified: bool,
    /// 时间戳推算的 `lag`（平滑过的）
    coarse: Option<f64>,
    /// 连着几块的推算和平滑的差很多（可能是断过了）
    strays: u32,
    epoch: u64,
    /// 参考的自相关（两个声道共用）
    auto: [f64; TAPS],
    filters: [Filter; 2],
    /// 最近的环回（减之前的，左右声道），找对齐用
    history: VecDeque<[f32; 2]>,
    /// 上次找对齐之后参考有声音的采样数
    active: usize,
    /// 连续找不到对齐峰的次数：避免旧缓存 offset 偏出搜索窗口后永久失锁
    misses: u32,
    /// 本次运行是否因失锁清掉了旧 offset（通知外层同步清空全局缓存）
    cleared_offset: bool,
    scratch: Vec<f32>,
}

impl Canceller {
    /// `offset`：上一次通话找到的设备固定延迟（[`Canceller::offset`]），有的话一开始就按它对齐，不用等找
    pub fn new(offset: Option<f64>) -> Self {
        Self {
            next: 0,
            lag: None,
            offset,
            verified: false,
            coarse: None,
            strays: 0,
            epoch: 0,
            auto: [0.0; TAPS],
            filters: [Filter::default(), Filter::default()],
            history: VecDeque::with_capacity(HISTORY + 4800),
            active: 0,
            misses: 0,
            cleared_offset: false,
            scratch: Vec::new(),
        }
    }

    /// 找到的设备固定延迟（下一次通话接着用）
    pub fn offset(&self) -> Option<f64> {
        self.offset.filter(|_| self.verified)
    }

    /// 如果刚才因为失锁清掉了旧的 offset 缓存，返回一次 true 让外层清掉全局缓存
    pub fn take_cleared_offset(&mut self) -> bool {
        std::mem::take(&mut self.cleared_offset)
    }

    /// 现在对齐了没有（确认过）
    #[cfg(test)]
    pub fn aligned(&self) -> Option<i64> {
        self.lag.filter(|_| self.verified)
    }

    /// 处理一块环回（48 kHz 立体声交错，原地减掉），`captured`：第一帧的采集时间
    pub fn process(&mut self, reference: &Reference, pcm: &mut [f32], captured: Instant) {
        let n = pcm.len() / 2;
        if n == 0 {
            return;
        }
        let l0 = self.next;
        self.next += n as u64;
        self.track(reference, l0, captured);
        self.history.extend(pcm.as_chunks::<2>().0.iter().copied());
        let extra = self.history.len().saturating_sub(HISTORY);
        self.history.drain(..extra);
        // 对上了用对上的；没对上按时间戳推算的位置看参考有没有声音（够了就去找）
        let center = self.lag.or_else(|| {
            self.coarse
                .map(|c| (c + self.offset.unwrap_or(0.0)).round() as i64)
        });
        let Some(center) = center else { return };
        let mut u = std::mem::take(&mut self.scratch);
        u.resize(n + TAPS - 1, 0.0);
        let nonzero = reference.read(l0 as i64 - center - HALF as i64, &mut u);
        let power = u[HALF..HALF + n]
            .iter()
            .map(|v| (*v as f64).powi(2))
            .sum::<f64>()
            / n as f64;
        let active = power > ACTIVE_POWER;
        if active {
            self.active += n;
        }
        // 参考全是 0：一个采样都不改
        if nonzero && self.lag.is_some() {
            self.cancel(pcm, &u, active);
        }
        self.scratch = u;
        let need = if self.verified {
            VERIFY_SEARCH
        } else {
            FIRST_SEARCH
        };
        if self.active >= need {
            self.active = 0;
            self.search(reference, center);
        }
    }

    /// 按时间戳推算对齐；推算的突然变了很多（断过了）就挪过去
    fn track(&mut self, reference: &Reference, l0: u64, captured: Instant) {
        let Some((clock, epoch)) = reference.clock() else {
            return;
        };
        let raw = l0 as f64 - clock.index_at(captured);
        let restarted = epoch != self.epoch;
        self.epoch = epoch;
        let c = match self.coarse {
            Some(c) if !restarted && (raw - c).abs() < JUMP => {
                self.strays = 0;
                c + (raw - c) * COARSE_SMOOTH
            }
            // 偶尔一块的时间戳不准（线程被耽搁）不算，连着几块都这样才是真的变了
            Some(_) if !restarted && self.strays < 2 => {
                self.strays += 1;
                return;
            }
            _ => {
                self.strays = 0;
                raw
            }
        };
        self.coarse = Some(c);
        if restarted {
            // 放的一方断过：可能只差几毫秒，时间戳看不出来，尽快再找一次
            self.verified = false;
        }
        if let Some(off) = self.offset {
            let want = (c + off).round() as i64;
            if self.lag.is_none_or(|l| ((l - want) as f64).abs() > JUMP) {
                debug!(lag = want, "echo: moved with the timestamps");
                self.lag = Some(want);
                self.verified = false;
                self.active = 0;
                self.reset_filters();
            }
        }
    }

    fn reset_filters(&mut self) {
        self.auto = [0.0; TAPS];
        self.filters = [Filter::default(), Filter::default()];
    }

    /// `u`：这一块对应的参考，前后各多 [`HALF`] 个（`u[i + k]` 是第 `i` 帧的第 `k` 个抽头）
    fn cancel(&mut self, pcm: &mut [f32], u: &[f32], active: bool) {
        let n = pcm.len() / 2;
        if active {
            let decay = (-(n as f64) / (FILTER_SECS * RATE)).exp();
            for (d, a) in self.auto.iter_mut().enumerate() {
                *a = *a * decay + dot(&u[..n], &u[d..d + n]);
            }
            for (c, f) in self.filters.iter_mut().enumerate() {
                for (k, p) in f.p.iter_mut().enumerate() {
                    let s: f64 = (0..n)
                        .map(|i| pcm[2 * i + c] as f64 * u[i + k] as f64)
                        .sum();
                    *p = *p * decay + s;
                }
            }
            self.solve();
        }
        let gain_decay = (-(n as f64) / (GAIN_SECS * RATE)).exp();
        for (c, f) in self.filters.iter_mut().enumerate() {
            let (mut sxy, mut syy) = (0.0, 0.0);
            for i in 0..n {
                let y: f64 =
                    f.w.iter()
                        .zip(&u[i..i + TAPS])
                        .map(|(w, r)| w * *r as f64)
                        .sum();
                let x = pcm[2 * i + c] as f64;
                pcm[2 * i + c] = (x - f.gain * y) as f32;
                sxy += x * y;
                syy += y * y;
            }
            if active {
                f.sxy = f.sxy * gain_decay + sxy;
                f.syy = f.syy * gain_decay + syy;
                if f.syy > ACTIVE_POWER * GAIN_SECS * RATE {
                    f.gain = (f.sxy / f.syy).clamp(0.0, 4.0);
                }
            }
        }
    }

    /// 解正规方程（参考的自相关是 Toeplitz 矩阵），带着往纯延迟拉的先验（[`PRIOR`]）
    fn solve(&mut self) {
        let a0 = self.auto[0];
        if a0 <= 1e-12 {
            return;
        }
        let mut m = [[0.0f64; TAPS]; TAPS];
        for (j, row) in m.iter_mut().enumerate() {
            for (k, v) in row.iter_mut().enumerate() {
                *v = self.auto[j.abs_diff(k)];
            }
            row[j] += a0 * PRIOR + 1e-12;
        }
        let Some(l) = cholesky(m) else { return };
        for f in &mut self.filters {
            // 往最强的那个抽头（找到的对齐可能差一两个采样）上单独一个增益拉：岭回归，先验是纯延迟 + 增益
            let mut rhs = f.p;
            if let Some((k, pk)) =
                f.p.iter()
                    .copied()
                    .enumerate()
                    .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            {
                rhs[k] += PRIOR * pk;
            }
            f.w = cholesky_solve(&l, &rhs);
        }
    }

    /// 在 `center` 前后 [`SEARCH_RANGE`] 里找对齐：找到了就用它（变了的话按最近的声音重新算滤波器）
    fn search(&mut self, reference: &Reference, center: i64) {
        let w = SEARCH_WINDOW;
        if self.history.len() < w {
            return;
        }
        let s = SEARCH_RANGE as i64;
        let l_start = self.next as i64 - w as i64;
        let x: Vec<f32> = self
            .history
            .range(self.history.len() - w..)
            .map(|f| (f[0] + f[1]) * 0.5)
            .collect();
        // r[j] 是参考的序号 l_start - center - s + j：环回的 x[i] 在延迟 λ 时对着 r[i + center + s - λ]
        let mut r = vec![0.0f32; w + 2 * s as usize];
        let from = l_start - center - s;
        if !reference.read(from, &mut r) {
            return;
        }
        let Some(rough) = coarse_peak(&x, &r) else {
            self.misses = self.misses.saturating_add(1);
            debug!(center, misses = self.misses, "echo: no alignment found");
            // 带着旧 offset 搜不到（例如换过设备或延迟跳变偏出了搜索窗口）：
            // 立即放弃旧 offset 和未验证的 lag，退回以时间戳原值（offset=0）盲搜，避免永久失效
            if self.offset.is_some() && (!self.verified || self.misses >= 2) {
                debug!("echo: discarding stale offset and retrying blind search");
                self.offset = None;
                self.lag = None;
                self.verified = false;
                self.misses = 0;
                self.cleared_offset = true;
                self.reset_filters();
            }
            return;
        };
        self.misses = 0;
        let rough = center + s - rough as i64;
        // 原采样率上找准：用窗口的后一段
        let (mut best, mut best_v) = (rough, f64::MIN);
        for lag in rough - REFINE..=rough + REFINE {
            let shift = center + s - lag;
            let mut num = 0.0;
            let mut er = 0.0;
            let mut ok = true;
            for i in w - REFINE_WINDOW..w {
                let j = i as i64 + shift;
                if j < 0 || j as usize >= r.len() {
                    ok = false;
                    break;
                }
                let v = r[j as usize] as f64;
                num += x[i] as f64 * v;
                er += v * v;
            }
            if !ok || er <= 0.0 {
                continue;
            }
            let v = num / er.sqrt();
            if v > best_v {
                (best, best_v) = (lag, v);
            }
        }
        if self.lag.is_none_or(|l| (l - best).abs() > 2) {
            debug!(lag = best, was = ?self.lag, "echo: aligned");
            self.lag = Some(best);
            self.seed(reference);
        }
        self.verified = true;
        if let Some(c) = self.coarse {
            self.offset = Some(best as f64 - c);
        }
    }

    /// 刚对上：按最近的一段声音直接算出滤波器（不用等慢慢平均）
    fn seed(&mut self, reference: &Reference) {
        let Some(lag) = self.lag else { return };
        let w = SEARCH_WINDOW.min(self.history.len());
        let l_start = self.next as i64 - w as i64;
        let mut u = vec![0.0f32; w + TAPS - 1];
        reference.read(l_start - lag - HALF as i64, &mut u);
        self.reset_filters();
        for (d, a) in self.auto.iter_mut().enumerate() {
            *a = dot(&u[..w], &u[d..d + w]);
        }
        let x: Vec<[f32; 2]> = self
            .history
            .range(self.history.len() - w..)
            .copied()
            .collect();
        for (c, f) in self.filters.iter_mut().enumerate() {
            for (k, p) in f.p.iter_mut().enumerate() {
                *p = x
                    .iter()
                    .zip(&u[k..k + w])
                    .map(|(x, r)| x[c] as f64 * *r as f64)
                    .sum();
            }
        }
        self.solve();
    }
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).map(|(a, b)| *a as f64 * *b as f64).sum()
}

/// 每 [`DECIMATE`] 个加起来（简单的低通 + 抽取：两边一样处理，互相关的峰还在原来的位置）
fn decimate(v: &[f32]) -> Vec<f64> {
    v.chunks_exact(DECIMATE)
        .map(|c| c.iter().map(|v| *v as f64).sum())
        .collect()
}

/// 抽取之后的归一化互相关：`x` 对着 `r[m * DECIMATE ..]` 时最像，返回 `m * DECIMATE`；峰不够突出时 `None`
fn coarse_peak(x: &[f32], r: &[f32]) -> Option<usize> {
    let xd = decimate(x);
    let rd = decimate(r);
    let nx = xd.len();
    if rd.len() < nx {
        return None;
    }
    let ex: f64 = xd.iter().map(|v| v * v).sum();
    if ex <= 0.0 {
        return None;
    }
    let mut er: f64 = rd[..nx].iter().map(|v| v * v).sum();
    let lags = rd.len() - nx + 1;
    let mut ncc = Vec::with_capacity(lags);
    for m in 0..lags {
        if m > 0 {
            er += rd[m + nx - 1] * rd[m + nx - 1] - rd[m - 1] * rd[m - 1];
        }
        let c: f64 = xd.iter().zip(&rd[m..m + nx]).map(|(a, b)| a * b).sum();
        ncc.push(if er > 1e-20 {
            c / (ex * er).sqrt()
        } else {
            0.0
        });
    }
    let (peak_at, peak) = ncc
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let rms = (ncc.iter().map(|v| v * v).sum::<f64>() / lags as f64).sqrt();
    (peak >= MIN_PEAK && peak >= PEAK_OVER_RMS * rms).then_some(peak_at * DECIMATE)
}

/// 对称正定矩阵的 Cholesky 分解（下三角）
fn cholesky(m: [[f64; TAPS]; TAPS]) -> Option<[[f64; TAPS]; TAPS]> {
    let mut l = [[0.0f64; TAPS]; TAPS];
    for i in 0..TAPS {
        for j in 0..=i {
            let s: f64 = (0..j).map(|k| l[i][k] * l[j][k]).sum();
            if i == j {
                let d = m[i][i] - s;
                if d <= 0.0 {
                    return None;
                }
                l[i][i] = d.sqrt();
            } else {
                l[i][j] = (m[i][j] - s) / l[j][j];
            }
        }
    }
    Some(l)
}

fn cholesky_solve(l: &[[f64; TAPS]; TAPS], b: &[f64; TAPS]) -> [f64; TAPS] {
    let mut y = [0.0f64; TAPS];
    for i in 0..TAPS {
        let s: f64 = (0..i).map(|k| l[i][k] * y[k]).sum();
        y[i] = (b[i] - s) / l[i][i];
    }
    let mut x = [0.0f64; TAPS];
    for i in (0..TAPS).rev() {
        let s: f64 = (i + 1..TAPS).map(|k| l[k][i] * x[k]).sum();
        x[i] = (y[i] - s) / l[i][i];
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 可重复的伪随机数（-1..1）
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        }
    }

    /// 像说话的声音：一段一段（音节）的基频在变的谐波 + 一点气声，中间有停顿；均方根约 0.1
    fn voice(len: usize, seed: u64) -> Vec<f32> {
        let mut rng = Rng(seed);
        let mut out = Vec::with_capacity(len);
        let mut phase = 0f64;
        let mut lp = 0f32;
        for n in 0..len {
            let t = n as f64 / RATE;
            // 每 0.25 秒一个音节，说 0.18 秒停 0.07 秒
            let syl = (t * 4.0).fract();
            let env = if syl < 0.72 {
                (syl / 0.72 * std::f64::consts::PI).sin()
            } else {
                0.0
            };
            let f0 = 120.0 + 40.0 * (t * 1.3).sin() + 25.0 * (t * 7.0).sin();
            phase += 2.0 * std::f64::consts::PI * f0 / RATE;
            let mut v = 0.0;
            for h in 1..12 {
                v += (phase * h as f64).sin() / h as f64;
            }
            lp = lp * 0.7 + rng.next() * 0.3;
            out.push(((v * 0.18) as f32 + lp * 0.06) * env as f32);
        }
        out
    }

    /// 像游戏声音 / 音乐：和弦 + 宽带噪声，一直在响；均方根约 `rms`
    fn music(len: usize, rms: f32, seed: u64) -> Vec<[f32; 2]> {
        let mut rng = Rng(seed);
        (0..len)
            .map(|n| {
                let t = n as f64 / RATE;
                let chord = [220.0, 277.2, 329.6, 440.0]
                    .iter()
                    .map(|f| (2.0 * std::f64::consts::PI * f * t).sin())
                    .sum::<f64>() as f32
                    * 0.25;
                let l = chord * 0.7 + rng.next() * 0.9;
                let r = chord * 0.7 + rng.next() * 0.9;
                [l * rms, r * rms]
            })
            .collect()
    }

    fn rms(v: impl Iterator<Item = f32>) -> f64 {
        let (s, n) = v.fold((0f64, 0usize), |(s, n), x| (s + (x as f64).powi(2), n + 1));
        (s / n.max(1) as f64).sqrt()
    }

    /// 模拟一次通话：参考（控制端的声音）按设备的节奏放出去、量取走的时间（按 10 ms 一跳、线程晚醒几毫秒），
    /// 环回按 10 ms 一块录回来，里面是游戏声音 + 乘了增益、晚了 `latency` 的参考
    struct Sim {
        base: Instant,
        reference: Reference,
        voice: Vec<f32>,
        music: Vec<[f32; 2]>,
        /// 环回的采样 `l` 对着参考的 `l - lag[段]`：(从哪个环回采样开始, lag)
        lags: Vec<(usize, i64)>,
        /// 左右声道的增益：(从哪个环回采样开始, 增益)
        gains: Vec<(usize, [f32; 2])>,
        rng: Rng,
    }

    const BLOCK: usize = 480;

    impl Sim {
        fn new(secs: f64, latency: f64) -> Self {
            let len = (secs * RATE) as usize;
            Self {
                base: Instant::now(),
                reference: Reference::new(),
                voice: voice(len + AUDIO_SAMPLE_RATE as usize, 7),
                music: music(len, 0.1, 11),
                // 环回比参考晚开始 0.4 秒，参考在设备里的固定延迟 latency
                lags: vec![(0, -((0.4 - latency) * RATE) as i64)],
                gains: vec![(0, [0.5, 0.45])],
                rng: Rng(3),
            }
        }

        fn lag(&self, l: usize) -> i64 {
            self.lags.iter().rev().find(|(at, _)| *at <= l).unwrap().1
        }

        fn gain(&self, l: usize) -> [f32; 2] {
            self.gains.iter().rev().find(|(at, _)| *at <= l).unwrap().1
        }

        /// 放的一方：参考第 `k` 个 10 ms 写进设备，按 10 ms 一跳量取走的时间
        fn render(&mut self, k: usize, gap: i64) {
            let r0 = k * BLOCK;
            self.reference
                .push(self.voice[r0..r0 + BLOCK].iter().copied());
            let late = Duration::from_micros((self.rng.next().abs() * 5000.0) as u64);
            // 取走序号 r 的时刻：base + r / 48000（断过之后整体晚了 gap 个采样）
            let consumed = (r0 as i64 - gap).max(0) as u64;
            let t = self.base + Duration::from_secs_f64(r0 as f64 / RATE) + late;
            self.reference.consumed(consumed, t);
        }

        /// 环回的第 `k` 块：(录到的, 其中的游戏声音, 其中的回声)
        fn loopback(&mut self, k: usize) -> (Vec<f32>, Vec<f32>, Vec<f32>, Instant) {
            let mut pcm = Vec::with_capacity(BLOCK * 2);
            let mut bg = Vec::with_capacity(BLOCK * 2);
            let mut echo = Vec::with_capacity(BLOCK * 2);
            for l in k * BLOCK..(k + 1) * BLOCK {
                let r = l as i64 - self.lag(l);
                let v = if r >= 0 { self.voice[r as usize] } else { 0.0 };
                let g = self.gain(l);
                for c in 0..2 {
                    let e = v * g[c];
                    bg.push(self.music[l][c]);
                    echo.push(e);
                    pcm.push(self.music[l][c] + e);
                }
            }
            // 环回的采集时间：环回比参考晚开始 0.4 秒，加一点时间戳的抖动
            let jitter = Duration::from_micros((self.rng.next().abs() * 200.0) as u64);
            let t = self.base + Duration::from_secs_f64(0.4 + (k * BLOCK) as f64 / RATE) + jitter;
            (pcm, bg, echo, t)
        }
    }

    /// 回声剩下多少（dB，相对回声本身）：减完的 - 游戏声音 vs 回声
    fn residual_db(out: &[f32], bg: &[f32], echo: &[f32]) -> f64 {
        let left = rms(out.iter().zip(bg).map(|(o, b)| o - b));
        20.0 * (left / rms(echo.iter().copied())).log10()
    }

    fn run(
        sim: &mut Sim,
        blocks: std::ops::Range<usize>,
        c: &mut Canceller,
        gap: i64,
    ) -> [Vec<f32>; 3] {
        let (mut outs, mut bgs, mut echoes) = (Vec::new(), Vec::new(), Vec::new());
        for k in blocks {
            // 参考比环回早 0.4 秒开始写（还要提前写进设备一点）
            sim.render(k + 40 + 4, gap);
            let (mut pcm, bg, echo, t) = sim.loopback(k);
            c.process(&sim.reference, &mut pcm, t);
            outs.extend(pcm);
            bgs.extend(bg);
            echoes.extend(echo);
        }
        [outs, bgs, echoes]
    }

    fn prime(sim: &mut Sim) {
        for k in 0..44 {
            sim.render(k, 0);
        }
    }

    /// 游戏声音和回声一样响（还有一路噪声）：对上之后回声减掉 30 dB 以上，游戏声音不受影响
    #[test]
    fn cancels_a_delayed_scaled_voice_under_music() {
        let mut sim = Sim::new(6.0, 0.023);
        prime(&mut sim);
        let mut c = Canceller::new(None);
        let [out, bg, echo] = run(&mut sim, 0..600, &mut c, 0);
        let want = sim.lag(0);
        assert!(
            c.aligned().is_some_and(|l| (l - want).abs() <= 2),
            "aligned {:?}, want {want}",
            c.aligned()
        );
        // 后 2 秒（回声和游戏声音差不多响）
        let tail = out.len() - 2 * AUDIO_SAMPLE_RATE as usize * 2;
        let echo_vs_music =
            20.0 * (rms(echo[tail..].iter().copied()) / rms(bg[tail..].iter().copied())).log10();
        let db = residual_db(&out[tail..], &bg[tail..], &echo[tail..]);
        println!("echo vs music {echo_vs_music:.1} dB, residual {db:.1} dB");
        assert!(echo_vs_music > -6.0);
        assert!(db < -30.0, "residual {db:.1} dB");
    }

    /// 放的一方断粮了一下（参考晚了 30 ms，时间戳看得出来），之后又悄悄差了 2 ms（时间戳看不出来）、
    /// 系统音量调大了一半：都重新对上
    #[test]
    fn follows_delay_and_volume_changes() {
        let mut sim = Sim::new(16.0, 0.031);
        prime(&mut sim);
        let mut c = Canceller::new(None);
        run(&mut sim, 0..300, &mut c, 0);
        assert!(c.aligned().is_some());
        // 断粮：之后放出去的都晚了 30 ms
        let gap = (0.03 * RATE) as i64;
        let at = 300 * BLOCK;
        let lag = sim.lag(at);
        sim.lags.push((at, lag + gap));
        sim.reference.discontinuity();
        let [out, bg, echo] = run(&mut sim, 300..700, &mut c, gap);
        let tail = out.len() - AUDIO_SAMPLE_RATE as usize * 2;
        let db = residual_db(&out[tail..], &bg[tail..], &echo[tail..]);
        println!("after the gap: residual {db:.1} dB");
        assert!(db < -30.0, "after the gap: residual {db:.1} dB");
        assert!(
            c.aligned().is_some_and(|l| (l - lag - gap).abs() <= 2),
            "{:?}",
            c.aligned()
        );

        // 悄悄差了 96 个采样（2 ms，超出滤波器的抽头），音量调大
        let at = 700 * BLOCK;
        sim.lags.push((at, lag + gap + 96));
        sim.gains.push((at, [0.75, 0.675]));
        let [out, bg, echo] = run(&mut sim, 700..1500, &mut c, gap);
        let tail = out.len() - AUDIO_SAMPLE_RATE as usize * 2;
        let db = residual_db(&out[tail..], &bg[tail..], &echo[tail..]);
        println!("after a silent shift and a volume change: residual {db:.1} dB");
        assert!(db < -30.0, "residual {db:.1} dB");
        assert!(
            c.aligned().is_some_and(|l| (l - lag - gap - 96).abs() <= 2),
            "{:?}",
            c.aligned()
        );
    }

    /// 只是音量变了：快增益几百毫秒就跟上
    #[test]
    fn follows_a_volume_change_quickly() {
        let mut sim = Sim::new(8.0, 0.012);
        prime(&mut sim);
        let mut c = Canceller::new(None);
        run(&mut sim, 0..400, &mut c, 0);
        sim.gains.push((400 * BLOCK, [0.8, 0.72]));
        let [out, bg, echo] = run(&mut sim, 400..500, &mut c, 0);
        // 变了 0.5 秒之后
        let from = 50 * BLOCK * 2;
        let db = residual_db(&out[from..], &bg[from..], &echo[from..]);
        println!("0.5 s after the volume change: residual {db:.1} dB");
        assert!(db < -20.0, "residual {db:.1} dB");
    }

    /// 控制端没说话（参考一直是静音）：一个采样都不改；还没有参考的时候也不改
    #[test]
    fn silent_reference_leaves_the_sound_unchanged() {
        let mut sim = Sim::new(3.0, 0.02);
        sim.voice.fill(0.0);
        let mut c = Canceller::new(Some(1234.0));
        // 还没放过东西
        let (mut pcm, ..) = sim.loopback(0);
        let before = pcm.clone();
        c.process(&sim.reference, &mut pcm, sim.base);
        assert_eq!(pcm, before);
        prime(&mut sim);
        for k in 1..250 {
            sim.render(k + 43, 0);
            let (mut pcm, _, _, t) = sim.loopback(k);
            let before = pcm.clone();
            c.process(&sim.reference, &mut pcm, t);
            assert_eq!(pcm, before, "block {k}");
        }
    }

    /// 参考有声音、可环回里没有它（本机静音时环回不录 Airhand 自己的声音）：找不到对齐，不减
    #[test]
    fn absent_echo_is_not_subtracted() {
        let mut sim = Sim::new(4.0, 0.02);
        sim.gains[0].1 = [0.0, 0.0];
        prime(&mut sim);
        let mut c = Canceller::new(None);
        let [out, bg, _] = run(&mut sim, 0..400, &mut c, 0);
        assert_eq!(c.aligned(), None);
        assert_eq!(out, bg);
    }

    #[test]
    fn reference_reads_and_clock() {
        let r = Reference::new();
        r.push([1.0, 2.0, 3.0]);
        let mut out = [9.0; 5];
        assert!(r.read(-1, &mut out));
        assert_eq!(out, [0.0, 1.0, 2.0, 3.0, 0.0]);
        assert!(!r.read(3, &mut out));
        assert_eq!(r.written(), 3);
        r.push(std::iter::repeat_n(0.5, REF_CAPACITY));
        assert_eq!(r.written(), 3 + REF_CAPACITY as u64);
        let mut out = [0.0; 2];
        r.read(2, &mut out);
        assert_eq!(out, [0.0, 0.5], "dropped the oldest");

        let base = Instant::now();
        r.consumed(1000, base);
        let (c, epoch) = r.clock().unwrap();
        assert_eq!(epoch, 0);
        assert!((c.index_at(base + Duration::from_millis(10)) - 1480.0).abs() < 1e-6);
        // 10 ms 以内的抖动只挪一点；跳了 30 ms 是断过了
        r.consumed(1480, base + Duration::from_millis(15));
        let (c, epoch) = r.clock().unwrap();
        assert_eq!(epoch, 0);
        assert!((c.index_at(base) - 1000.0).abs() < 240.0 * CLOCK_SMOOTH + 1e-6);
        r.consumed(1960, base + Duration::from_millis(50));
        assert_eq!(r.clock().unwrap().1, 1);
        // 知道断过：直接用
        r.discontinuity();
        r.consumed(2000, base + Duration::from_millis(51));
        let (c, epoch) = r.clock().unwrap();
        assert_eq!(epoch, 2);
        assert!((c.index_at(base + Duration::from_millis(51)) - 2000.0).abs() < 1e-6);
    }
}
