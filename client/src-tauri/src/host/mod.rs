//! 被控端服务：保持与服务器的连接（自动重连、取回原控制码），并为每个控制端请求启动会话。

mod annotation;
#[cfg(windows)]
mod application;
pub(crate) mod audio;
pub(crate) mod call;
pub(crate) mod camera;
pub mod capture;
pub(crate) mod clock;
mod cursor;
#[cfg(windows)]
pub(crate) mod desktop;
mod device_action;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) mod dock;
pub mod encoder;
pub(crate) mod ending;
pub(crate) mod gamepad;
pub mod gate;
mod input;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod mic;
mod pace;
mod pipeline;
mod power;
#[cfg(target_os = "macos")]
pub(crate) mod sck;
mod session;
pub(crate) mod terminal;
#[cfg(windows)]
mod user_process;
pub mod virtual_display;
#[cfg(target_os = "linux")]
pub(crate) mod wayland;
#[cfg(target_os = "linux")]
pub(crate) mod x11;

use std::sync::{Arc, Mutex, MutexGuard};

use airhand_link::ServerState;
use airhand_link::files::LocalFs;
use airhand_link::host::HostEvents;
use airhand_proto::signal::Reclaim;

use gate::DesktopGate;
use tauri::async_runtime::JoinHandle;
use tokio::sync::mpsc;
use tracing::{info, warn};

pub use airhand_link::host::HostCmd;

use crate::config;
use crate::status::StatusHub;

/// 在"每显示器 DPI 感知"上下文中执行（线程级）。
///
/// DXGI 返回的是物理像素坐标，而 DPI 未感知的线程调用 `GetSystemMetrics` 等 API 会得到
/// 缩放后的逻辑坐标，两者混用会导致鼠标位置错位。所有涉及坐标的调用都包在这里面。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn dpi_aware<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let r = f();
        if !old.is_invalid() {
            SetThreadDpiAwarenessContext(old);
        }
        r
    }
    #[cfg(not(windows))]
    f()
}

/// 整个被控端缺少的系统权限：`(屏幕与系统录音, 辅助功能)`，true = 缺少。Wayland 的授权是每会话独立的。
pub(crate) fn missing_permissions() -> (bool, bool) {
    #[cfg(target_os = "macos")]
    {
        let p = macos::permissions();
        (!p.screen, !p.input)
    }
    #[cfg(not(target_os = "macos"))]
    {
        (false, false)
    }
}

/// 走 Wi-Fi、AWDL 开着（只有 macOS 看，见 `crate::awdl::hint`）：告诉控制端画面可能周期性地卡顿
pub(crate) fn awdl_hint() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::awdl::hint()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 本机复制的文件交给谁读（公告给控制端，它粘贴时来取）：一般是本进程直接读（[`LocalFs`]）；
/// Windows 服务里的被控端是 SYSTEM，交给托盘以登录的用户的身份读（见 `winsvc::clip`），没有托盘就不公告。
/// 一个都不在了（剪贴板里的路径都没了）时也不公告
pub(crate) async fn clip_provider(
    paths: Vec<std::path::PathBuf>,
) -> Option<Arc<dyn airhand_link::files::Provider>> {
    #[cfg(windows)]
    if crate::winsvc::is_agent() {
        return crate::winsvc::clip::provider(paths).await;
    }
    let local = tokio::task::spawn_blocking(move || LocalFs::new(&paths))
        .await
        .ok()?;
    (!local.is_empty()).then(|| Arc::new(local) as Arc<dyn airhand_link::files::Provider>)
}

/// 托盘菜单里切换"结束远程后锁屏"（见 [`ending`]）：写进 config.toml，马上生效，托盘里跟着变。
/// 写不进去就不改（不然重新启动之后又变回去，和菜单里看到的不一样）。要写文件：不在主线程、异步任务里调用
pub(crate) fn set_lock_on_end(hub: &StatusHub, on: bool) {
    match config::save_lock_on_end(on) {
        Ok(()) => {
            ending::set_lock_on_end(on);
            info!(
                on,
                "locking the screen when the remote control ends: changed"
            );
        }
        Err(e) => warn!("can't change locking the screen when the remote control ends: {e:#}"),
    }
    // 勾选项被点击时系统已经翻转了勾选状态：没改成也要按现在的刷新一次
    let on = ending::lock_on_end();
    hub.send_modify(|s| s.host.lock_on_end = Some(on));
}

/// 设置 → 本机里选的"远程声音里不包括"（见 [`audio::exclude`]）：写进 config.toml，马上生效（采集线程过一会儿换）。
/// 写不进去就不改。要写文件：不在主线程、异步任务里调用
#[cfg(windows)]
pub(crate) fn set_audio_exclude(hub: &StatusHub, app: Option<String>) {
    let app = app.filter(|a| audio::exclude::valid(a)).map(|a| a.trim().to_string());
    match config::save_audio_exclude(app.as_deref()) {
        Ok(()) => {
            info!(?app, "leaving a program out of the remote sound: changed");
            audio::exclude::set(app);
        }
        Err(e) => warn!("can't change the program left out of the remote sound: {e:#}"),
    }
    let app = audio::exclude::current();
    hub.send_modify(|s| s.host.audio_exclude = Some(crate::status::AudioExclude { app }));
}

/// 设置 → 本机里切换"允许语音通话"（见 [`call`]）：写进 config.toml，马上生效（不允许了：正在进行的通话挂断）。
/// 写不进去就不改。要写文件：不在主线程、异步任务里调用
#[cfg(windows)]
pub(crate) fn set_voice_call(hub: &StatusHub, on: bool) {
    match config::save_voice_call(on) {
        Ok(()) => {
            call::set_allowed(on);
            info!(on, "voice calls: changed");
        }
        Err(e) => warn!("can't change whether voice calls are allowed: {e:#}"),
    }
    let on = call::allowed();
    hub.send_modify(|s| s.host.voice_call = Some(on));
}

/// 被控端语音通话的音量与设备偏好（见 [`call`]）：写进 config.toml，马上生效（通话中立刻热切换）
#[cfg(windows)]
pub(crate) fn set_call_prefs(hub: &StatusHub, prefs: crate::status::HostCallPrefs) {
    match config::save_voice_call_prefs(&prefs) {
        Ok(()) => {
            call::apply_prefs(prefs);
            info!("voice call preferences saved");
        }
        Err(e) => warn!("can't save voice call preferences: {e:#}"),
    }
    let cur = call::prefs();
    hub.send_modify(|s| s.host.call_prefs = Some(cur));
}

/// 同时控制桌面的会话共用键鼠。只在创建新的一套时读取，不在改设置时插拔设备。
#[cfg(windows)]
static USB_KEYBOARD_MOUSE: std::sync::LazyLock<Mutex<bool>> =
    std::sync::LazyLock::new(|| Mutex::new(config::settings().usb_keyboard_mouse));

#[cfg(windows)]
fn usb_keyboard_mouse() -> bool {
    *USB_KEYBOARD_MOUSE.lock().unwrap()
}

#[cfg(windows)]
pub(crate) fn set_usb_keyboard_mouse(hub: &StatusHub, on: bool) {
    // 多个托盘可以同时修改：按保存顺序更新偏好和界面。
    let mut preference = USB_KEYBOARD_MOUSE.lock().unwrap();
    if let Err(e) = config::save_usb_keyboard_mouse(on) {
        warn!("can't save the USB keyboard and mouse setting: {e:#}");
        return;
    }
    *preference = on;
    hub.send_modify(|s| s.host.usb_keyboard_mouse = Some(on));
}

/// 菜单栏图标的菜单里切换"不自动睡眠"（macOS，见 [`power`]）：写进 config.toml，马上生效，菜单里跟着变。
/// 写不进去就不改（理由同 [`set_lock_on_end`]）。要写文件：不在主线程、异步任务里调用
pub(crate) fn set_prevent_sleep(hub: &StatusHub, on: bool) {
    match config::save_prevent_sleep(on) {
        Ok(()) => {
            power::set_prevent_sleep(on);
            info!(on, "preventing automatic sleep: changed");
        }
        Err(e) => warn!("can't change preventing automatic sleep: {e:#}"),
    }
    let on = power::prevent_sleep();
    hub.send_modify(|s| s.host.prevent_sleep = Some(on));
}

/// 采集失败是不是因为缺少系统权限（这种情况由会话用 `Notice::MissingPermissions` 单独说明）。
pub(crate) fn missing_permission(e: &anyhow::Error) -> bool {
    #[cfg(target_os = "macos")]
    {
        e.chain().any(|c| c.is::<macos::PermissionDenied>())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = e;
        false
    }
}

/// 本机的控制码和取回它用的密钥（服务器分配的，固定不变，见 `airhand_proto::signal` 的"固定控制码"）。克隆出来的是同一份。
///
/// 同一个进程里被控端停下再启动时（托盘进程里被控端一直运行，现在只有测试这样做；以前 macOS / Linux 打开控制台时
/// 被控端会停下）要接着用现在的控制码，所以服务器分配、更换控制码、换密钥时都记在这里，
/// 不能再从 [`config::settings`] 拿：那是进程启动时读到的内容，之后的变化都不在里面——拿着它去取回，
/// 刚装好（还没有控制码）时每次都会领到一个新的，更换过控制码时又会把换掉的旧控制码取回来。
/// 只在内存里：配置文件写不进去时，这次运行里也不会丢
#[derive(Clone, Default)]
pub struct HostCode(Arc<Mutex<Option<Option<Reclaim>>>>);

impl HostCode {
    /// 现在的控制码，`None`：还没有（让服务器分配一个）。第一次用时从配置文件读。不在创建时读：
    /// Windows 安装版的托盘也有一份但用不到，它解不开服务保存的密钥
    fn current(&self) -> Option<Reclaim> {
        *self.lock().get_or_insert_with(|| config::settings().code())
    }

    fn set(&self, code: Option<Reclaim>) {
        *self.lock() = Some(code);
    }

    fn lock(&self) -> MutexGuard<'_, Option<Option<Reclaim>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct HostService {
    task: JoinHandle<()>,
    cmd: mpsc::UnboundedSender<HostCmd>,
    gate: Arc<DesktopGate>,
    /// 被控端运行期间按"不自动睡眠"不让电脑空闲睡眠（macOS，见 [`power`]）
    _hosting: power::Hosting,
}

impl HostService {
    /// 启动被控端，状态写进 `hub` 的 [`AppStatus::host`](crate::status::AppStatus::host)。
    /// `code`：取回哪个控制码；同一个进程里停下再启动的被控端要用同一个 [`HostCode`]
    pub fn start(hub: StatusHub, code: HostCode) -> Self {
        clock::init();
        let lock_on_end = Some(ending::lock_on_end());
        // 不自动睡眠只有 macOS 有（菜单里只在知道现在的设置时显示）
        let prevent_sleep = cfg!(target_os = "macos").then(power::prevent_sleep);
        let remote_terminal = Some(terminal::allowed());
        #[cfg(windows)]
        let usb_keyboard_mouse = Some(usb_keyboard_mouse());
        #[cfg(not(windows))]
        let usb_keyboard_mouse = None;
        #[cfg(windows)]
        let virtual_display_gpu =
            virtual_display::available().then(virtual_display::gpu::preference);
        #[cfg(not(windows))]
        let virtual_display_gpu = None;
        #[cfg(windows)]
        let audio_exclude = audio::exclude::supported()
            .then(|| crate::status::AudioExclude { app: audio::exclude::current() });
        #[cfg(not(windows))]
        let audio_exclude = None;
        let voice_call = call::supported().then(call::allowed);
        let call_prefs = call::supported().then(call::prefs);
        let call_ui = call::current_ui();
        #[cfg(any(windows, target_os = "macos"))]
        let privacy_settings = Some(virtual_display::settings::current());
        #[cfg(not(any(windows, target_os = "macos")))]
        let privacy_settings = None;
        hub.send_if_modified(|s| {
            let changed = s.host.lock_on_end != lock_on_end
                || s.host.prevent_sleep != prevent_sleep
                || s.host.remote_terminal != remote_terminal
                || s.host.usb_keyboard_mouse != usb_keyboard_mouse
                || s.host.virtual_display_gpu != virtual_display_gpu
                || s.host.privacy_settings != privacy_settings
                || s.host.audio_exclude != audio_exclude
                || s.host.voice_call != voice_call
                || s.host.call_prefs != call_prefs
                || s.host.call != call_ui;
            s.host.lock_on_end = lock_on_end;
            s.host.prevent_sleep = prevent_sleep;
            s.host.remote_terminal = remote_terminal;
            s.host.usb_keyboard_mouse = usb_keyboard_mouse;
            s.host.virtual_display_gpu = virtual_display_gpu;
            s.host.privacy_settings = privacy_settings;
            s.host.audio_exclude = audio_exclude;
            s.host.voice_call = voice_call;
            s.host.call_prefs = call_prefs;
            s.host.call = call_ui;
            changed
        });
        let gate = DesktopGate::load(hub.clone());
        let (cmd, rx) = mpsc::unbounded_channel();
        let task = tauri::async_runtime::spawn(run(hub, gate.clone(), code, rx));
        Self {
            task,
            cmd,
            gate,
            _hosting: power::hosting(),
        }
    }

    pub fn send(&self, c: HostCmd) {
        let _ = self.cmd.send(c);
    }

    /// 本机的身份、配对码、配对过的控制端（托盘菜单里换配对码、忘掉配对过的控制端）
    pub fn gate(&self) -> &Arc<DesktopGate> {
        &self.gate
    }

    /// 向被控端发命令的另一个入口（系统服务里的被控端经命名管道收到托盘的命令）
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn commands(&self) -> mpsc::UnboundedSender<HostCmd> {
        self.cmd.clone()
    }
}

impl Drop for HostService {
    fn drop(&mut self) {
        // 中止任务会依次释放会话、QUIC 连接（自动向服务器发送关闭帧）
        self.task.abort();
        terminal::kill_all();
    }
}

async fn run(
    hub: StatusHub,
    gate: Arc<DesktopGate>,
    code: HostCode,
    mut cmds: mpsc::UnboundedReceiver<HostCmd>,
) {
    // 上次意外退出时虚拟显示器还启用着、防窥撤下的本机显示器还没放回来：先恢复，再接会话
    let _ = tokio::task::spawn_blocking(virtual_display::recover).await;
    let events = Arc::new(TrayStatus {
        hub,
        gate: gate.clone(),
        code: code.clone(),
    });
    let mut links = config::watch_link();
    let host_terms = terminal::host();
    let mut terminals = host_terms.subscribe();
    let mut call_ui = call::ui_changes();
    loop {
        let link = links.borrow_and_update().clone();
        {
            // 现在的控制码（第一次启动时是 config.toml 里保存的）：第一次连接就取回它
            let reclaim = code.current();
            // 换服务器时要把这一轮整个丢掉：命令经一个每轮新建的通道转过去
            let (tx, rx) = mpsc::unbounded_channel();
            let gate = gate.clone();
            let host = airhand_link::host::run(
                link,
                config::persistent(),
                reclaim,
                events.clone(),
                move |inc| {
                    let gate = gate.clone();
                    async move {
                        let _ = session::run(inc, gate).await;
                    }
                },
                rx,
            );
            tokio::pin!(host);
            loop {
                tokio::select! {
                    // 不会结束（一直重连）
                    () = &mut host => break,
                    Ok(()) = terminals.changed() => {
                        let list = host_terms.list();
                        events.hub.send_if_modified(|s| {
                            if s.host.terminals == list {
                                return false;
                            }
                            s.host.terminals = list;
                            true
                        });
                    }
                    Ok(()) = call_ui.changed() => {
                        let ui = call_ui.borrow_and_update().clone();
                        events.hub.send_if_modified(|s| {
                            if s.host.call == ui {
                                return false;
                            }
                            s.host.call = ui;
                            true
                        });
                    }
                    Some(cmd) = cmds.recv() => {
                        let _ = tx.send(cmd);
                    }
                    // 控制台里换了服务器设置（见 config::set_server）
                    Ok(()) = links.changed() => {
                        info!("the relay server settings changed, reconnecting the host");
                        break;
                    }
                }
            }
        }
        // 旧的连接和它上面的会话已经随着上面那一轮结束了：托盘里的控制码、正在控制本机的控制端都清掉，
        // 用新的设置重新连接（控制码照样先试着取回）
        events.offline();
    }
}

/// 被控端的状态写进托盘的 [`StatusHub`]，控制码记在 [`HostCode`] 里，并保存在 config.toml 里
struct TrayStatus {
    hub: StatusHub,
    gate: Arc<DesktopGate>,
    code: HostCode,
}

/// 保存控制码（找不到配置文件的位置时什么也不做）。写不进去只是下次启动时换一个控制码，不影响这次运行
async fn save_code(code: Option<Reclaim>) {
    let r = tokio::task::spawn_blocking(move || config::save_code(code)).await;
    if let Ok(Err(e)) = r {
        warn!("can't save the control code: {e:#}");
    }
}

impl HostEvents for TrayStatus {
    fn server(&self, state: ServerState) {
        self.hub.send_if_modified(|st| {
            let changed = st.host.server != state;
            st.host.server = state;
            changed
        });
    }

    async fn registered(&self, code: Reclaim, changed: bool) {
        // 先记下来再保存：保存的时候被控端被停下（任务在这里被中止）也不丢
        self.code.set(Some(code));
        if changed {
            save_code(Some(code)).await;
        }
        self.hub.send_modify(|s| s.host.code = Some(code.code));
    }

    async fn released(&self) {
        self.code.set(None);
        save_code(None).await;
    }

    fn ended(&self, session_id: u64) {
        self.hub
            .send_modify(|s| s.host.controllers.retain(|c| c.session_id != session_id));
    }

    fn offline(&self) {
        self.hub.send_modify(|s| {
            s.host.code = None;
            s.host.controllers.clear();
        });
    }

    fn kicked(&self, cmd: HostCmd) {
        // 包括已经断开的终端
        terminal::kill_all();
        // 更换控制码：配对码也换一个，配对过的控制端全部忘掉（被断开的人不能拿着旧的配对连回来）
        if cmd == HostCmd::NewCode {
            self.gate.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 服务器分配、换了密钥、放弃（更换控制码）都记进 [`HostCode`]：被控端停下再启动时取回的是现在的控制码，
    /// 不是进程启动时配置文件里的（测试里没有配置文件：一开始没有控制码）
    #[tokio::test]
    async fn restarted_host_reclaims_the_current_code() {
        let code = HostCode::default();
        assert_eq!(code.current(), None);
        let hub = crate::status::new_hub();
        let events = TrayStatus {
            hub: hub.clone(),
            gate: DesktopGate::load(hub.clone()),
            code: code.clone(),
        };
        // 托盘里只有一份，被控端每次启动拿的是它的克隆
        let next_start = code.clone();

        let first = Reclaim {
            code: 123_456,
            secret: [1; 16],
        };
        events.registered(first, true).await;
        assert_eq!(next_start.current(), Some(first));
        assert_eq!(hub.borrow().host.code, Some(123_456));

        // 断开所有控制端之后服务器换了密钥
        let rekeyed = Reclaim {
            secret: [2; 16],
            ..first
        };
        events.registered(rekeyed, true).await;
        assert_eq!(next_start.current(), Some(rekeyed));

        // 更换控制码：先放弃旧的（这时停下的话，再启动时领一个新的，不会取回旧的），再领到新的
        events.released().await;
        assert_eq!(next_start.current(), None);
        let second = Reclaim {
            code: 654_321,
            secret: [3; 16],
        };
        events.registered(second, true).await;
        assert_eq!(next_start.current(), Some(second));
    }
}
