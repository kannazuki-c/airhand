//! Airhand 客户端：同一个二进制既是被控端也是控制端。
//!
//! * **被控端**一直运行（托盘图标），关掉主窗口也不停；
//! * **主窗口**把两件事放在一起：主页上一边是本机的控制码、配对码和谁在控制本机，一边是输入对方的控制码去控制它，
//!   下面是我的设备；连上之后每台电脑一个标签。设置（外观、本机的选项、服务器、更新）也在主窗口里，托盘菜单只留随手要用的。
//!   用户打开 Airhand 时打开主窗口，登录时自动启动的（[`BACKGROUND_ARG`]）只在托盘里；已经在运行时再打开一次，
//!   运行着的那一个打开主窗口（见 [`single_instance`]）。被控端和控制端不互斥，主窗口开着时本机照样能被控制；
//! * Windows 需要安装：为所有用户安装时被控端作为系统服务运行（见 `winsvc`），托盘只负责显示和操作；
//!   仅为当前用户安装时（见 `winsvc::user`）没有系统服务，和调试构建直接运行时一样，被控端在本进程里运行。
//!   macOS / Linux 的被控端一直在本进程里运行；
//! * macOS 的登录时自动启动是系统的登录项（见 [`login_item`]），第一次从"应用程序"文件夹运行时默认打开；
//! * 配置和数据只有一个 `config.toml`（见 [`config`]）：服务器设置、本机的控制码、控制台的"我的设备"
//!   （见 [`devices`]）。Windows 在安装目录，macOS 在 `~/Library/Application Support/app.airhand.client/`，
//!   Linux 在 `~/.config/airhand/`；被删掉了会自动重新生成。其余运行时产生的文件退出时删除（见 [`ephemeral`]）；
//! * 界面支持中文 / 英文，默认跟随系统语言，选过的记在 `config.toml` 里（见 [`i18n`]）；
//! * macOS 可以在远程控制时暂停 AWDL（隔空投送等用的 Wi-Fi 直连），走 Wi-Fi 时不再周期性地卡顿（见 `awdl`）；
//! * 自动检查更新（GitHub Releases，正式版 / 预发布版两个通道），托盘菜单、控制台里一键更新（见 [`update`]）。

// 最先声明：其它模块都要用到 `tr!`
#[macro_use]
mod i18n;
#[cfg(target_os = "macos")]
mod awdl;
mod clipboard;
mod clipfiles;
mod config;
mod console;
mod devices;
#[cfg(test)]
mod e2e;
mod ephemeral;
mod fullscreen;
pub mod host;
mod host_call_window;
#[cfg(target_os = "macos")]
mod login_item;
mod pointer;
mod popout;
mod single_instance;
pub mod status;
mod sysinfo;
mod theme;
mod tray;
#[cfg(target_os = "macos")]
mod uninstall;
mod update;
#[cfg(windows)]
mod winsvc;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use airhand_link::Problem;
use airhand_link::secure::Identity;
use serde::Serialize;
use tauri::webview::{PermissionKind, PermissionResponse};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tracing::{info, warn};

use host::{HostCmd, HostCode, HostService};
use i18n::Lang;
use status::StatusHub;

const CONSOLE: &str = "main";

/// 登录时自动启动用的命令行参数：只在托盘里运行，不打开主窗口（Windows 的 Run 项带着它，见 `winsvc`）
pub(crate) const BACKGROUND_ARG: &str = "--background";

/// 正在退出（或卸载）：不再弹提示（见 `clipfiles::macos`）
static EXITING: AtomicBool = AtomicBool::new(false);

pub struct AppState {
    hub: StatusHub,
    services: Mutex<Services>,
    console_opening: AtomicBool,
    webview_dirs: Mutex<Vec<PathBuf>>,
    /// Windows 安装版：被控端在系统服务里运行（托盘只负责显示和操作）
    #[cfg_attr(not(windows), allow(dead_code))]
    service_mode: bool,
    /// 控制台连过来的 WebSocket 地址（第一次要的时候开始监听，见 [`console`]）
    console: tokio::sync::OnceCell<String>,
    /// 自动更新（启动时开始；这个构建没有更新源时没有，见 [`update`]）
    updater: std::sync::OnceLock<update::Updater>,
    /// 主窗口的外观（见 [`theme`]）
    theme: Mutex<theme::Theme>,
    /// 控制台关闭再打开时沿用上次的光标设置。
    software_cursor: AtomicBool,
    /// 主题色和首页背景（见 [`set_look`]）：控制台关闭再打开时注入。`None`：没选过
    look: Mutex<(Option<String>, Option<String>)>,
    /// 控制端的音频偏好（远程总音量、对方人声、设备选择）：控制台关闭再打开时注入
    controller_audio: Mutex<config::ControllerAudioPrefs>,
    /// 被控端独立通话浮窗：正在异步创建、是否置顶、临时数据目录
    host_call_opening: AtomicBool,
    host_call_pinned: AtomicBool,
    host_call_dir: Mutex<Option<PathBuf>>,
}

#[cfg(windows)]
impl AppState {
    /// 为所有用户安装时，配置文件只能由服务写。不能把未连接误报成保存成功。
    fn send_to_service(&self, msg: winsvc::ipc::ToAgent) -> Result<(), Problem> {
        let connected = self.hub.borrow().service.is_some_and(|s| s.connected);
        match &self.services.lock().unwrap().host {
            Some(Hosting::Service(link)) if connected => {
                link.send(msg);
                Ok(())
            }
            _ => Err(Problem::failed(
                "the Airhand service isn't reachable from this session",
            )),
        }
    }
}

#[derive(Default)]
struct Services {
    host: Option<Hosting>,
    /// 控制台开着时：控制台的身份（端到端加密）。控制端服务每个控制台连接一个，在 [`console`] 里
    controller: Option<Identity>,
}

/// 被控端在哪里运行
enum Hosting {
    /// 本进程里
    InProcess(HostService),
    /// Windows 安装版：系统服务里，托盘经命名管道和它通信
    #[cfg(windows)]
    Service(winsvc::ipc::AgentLink),
}

/// 对配对的操作（主窗口）
#[derive(Debug, Clone, Copy)]
enum PairingCmd {
    /// 换一个配对码（暂停了的配对随之恢复）
    NewCode,
    /// 忘掉所有配对过的控制端
    Forget,
}

impl Hosting {
    fn send(&self, cmd: HostCmd) {
        match self {
            Hosting::InProcess(h) => h.send(cmd),
            #[cfg(windows)]
            Hosting::Service(link) => link.send(match cmd {
                HostCmd::KickAll => winsvc::ipc::ToAgent::KickAll,
                HostCmd::NewCode => winsvc::ipc::ToAgent::NewCode,
            }),
        }
    }

    /// 托盘菜单里切换"结束远程后锁屏"（见 `host::ending`）。`hub`：本进程里的被控端用的状态（就是托盘的）
    fn set_lock_on_end(&self, hub: &StatusHub, on: bool) {
        match self {
            Hosting::InProcess(_) => {
                let hub = hub.clone();
                // 要写配置文件，不在主线程上做
                std::thread::spawn(move || host::set_lock_on_end(&hub, on));
            }
            #[cfg(windows)]
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetLockOnEnd { on }),
        }
    }

    /// 托盘菜单里切换"允许远程终端"（见 `host::terminal`）。`hub`：本进程里的被控端用的状态（就是托盘的）
    fn set_remote_terminal(&self, hub: &StatusHub, on: bool) {
        match self {
            Hosting::InProcess(_) => {
                let hub = hub.clone();
                // 要写配置文件，不在主线程上做
                std::thread::spawn(move || host::terminal::save_allowed(&hub, on));
            }
            #[cfg(windows)]
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetRemoteTerminal { on }),
        }
    }

    /// 设置 → 本机里选"远程声音里不包括"（Windows，见 `host::audio::exclude`）
    #[cfg(windows)]
    fn set_audio_exclude(&self, hub: &StatusHub, app: Option<String>) {
        match self {
            Hosting::InProcess(_) => {
                let hub = hub.clone();
                std::thread::spawn(move || host::set_audio_exclude(&hub, app));
            }
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetAudioExclude { app }),
        }
    }

    /// 设置 → 本机里切换"允许语音通话"（Windows，见 `host::call`）
    #[cfg(windows)]
    fn set_voice_call(&self, hub: &StatusHub, on: bool) {
        match self {
            Hosting::InProcess(_) => {
                let hub = hub.clone();
                std::thread::spawn(move || host::set_voice_call(&hub, on));
            }
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetVoiceCall { on }),
        }
    }

    /// 被控端主动挂断当前语音通话
    #[cfg(windows)]
    fn hang_up_call(&self) {
        match self {
            Hosting::InProcess(_) => host::call::hang_up(),
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::HangUpCall),
        }
    }

    /// 切换被控端语音通话闭麦
    #[cfg(windows)]
    fn set_call_mic_muted(&self, muted: bool) {
        match self {
            Hosting::InProcess(_) => host::call::set_mic_muted(muted),
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetCallMicMuted { muted }),
        }
    }

    /// 设置被控端语音通话音量与设备偏好
    #[cfg(windows)]
    fn set_call_prefs(&self, hub: &StatusHub, prefs: status::HostCallPrefs) {
        match self {
            Hosting::InProcess(_) => {
                let hub = hub.clone();
                std::thread::spawn(move || host::set_call_prefs(&hub, prefs));
            }
            Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetCallPrefs { prefs }),
        }
    }

    /// 菜单里切换"不自动睡眠"（macOS，见 `host::power`）。`hub`：本进程里的被控端用的状态（就是托盘的）
    fn set_prevent_sleep(&self, hub: &StatusHub, on: bool) {
        match self {
            Hosting::InProcess(_) => {
                let hub = hub.clone();
                // 要写配置文件，不在主线程上做
                std::thread::spawn(move || host::set_prevent_sleep(&hub, on));
            }
            // 服务里的被控端没有这一项（`HostStatus::prevent_sleep` 是 `None`，菜单里不显示）
            #[cfg(windows)]
            Hosting::Service(_) => {}
        }
    }

    fn pairing(&self, cmd: PairingCmd) {
        match self {
            Hosting::InProcess(h) => {
                let gate = h.gate().clone();
                // 要写配置文件，不在主线程上做
                std::thread::spawn(move || match cmd {
                    PairingCmd::NewCode => gate.new_pairing_code(),
                    PairingCmd::Forget => gate.forget_paired(),
                });
            }
            #[cfg(windows)]
            Hosting::Service(link) => link.send(match cmd {
                PairingCmd::NewCode => winsvc::ipc::ToAgent::NewPairingCode,
                PairingCmd::Forget => winsvc::ipc::ToAgent::ForgetPaired,
            }),
        }
    }
}

// ───────────────────────────── 控制台 ─────────────────────────────

/// 启停控制端服务（不涉及窗口）。被控端不受影响：它一直运行（本进程里，或者 Windows 安装版的系统服务里），
/// 控制台开着时本机照样能被控制——以前 macOS / Linux 上打开控制台时被控端停下，忘了关控制台本机就连不上了
fn set_console_service(app: &AppHandle, on: bool) {
    let state = app.state::<AppState>();
    if state.hub.borrow().console == on {
        return;
    }
    info!(console = on, "console service");
    let mut sv = state.services.lock().unwrap();
    // 关掉：控制台连过来的连接和它的会话随之停下（见 console）
    sv.controller = None;
    if on {
        // 控制台的身份（端到端加密）：第一次用时生成，记进 config.toml。
        // 控制端服务在控制台连上来时启动（见 console）
        let (identity, new_key) = config::controller_identity();
        if let Some(key) = new_key {
            save_controller_key(&sv, key);
        }
        sv.controller = Some(identity);
    }
    state.hub.send_modify(|s| s.console = on);
}

/// 记下控制台新生成的身份。Windows 安装版：配置文件由服务里的被控端维护，经命名管道交给它写
#[cfg_attr(not(windows), allow(unused_variables))]
fn save_controller_key(sv: &Services, key: String) {
    #[cfg(windows)]
    if let Some(Hosting::Service(link)) = &sv.host {
        link.send(winsvc::ipc::ToAgent::SaveControllerKey { key });
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = config::save_controller_key(&key) {
            warn!("can't save the console's identity: {e:#}");
        }
    });
}

/// 打开控制台（已经开着的话带到前台）。关掉控制台就是关掉它的窗口（见 [`on_console_destroyed`]）
pub(crate) fn open_console(app: &AppHandle) {
    set_console_service(app, true);
    show_console_window(app);
}

/// macOS：是否在程序坞里显示图标（也决定能不能用 Command+Tab 切换到控制台）。
/// 只有托盘图标时是"辅助程序"，打开控制台时变成普通程序。
#[cfg(target_os = "macos")]
fn show_in_dock(app: &AppHandle, visible: bool) {
    let policy = if visible {
        tauri::ActivationPolicy::Regular
    } else {
        tauri::ActivationPolicy::Accessory
    };
    let _ = app.set_activation_policy(policy);
}

fn show_console_window(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    show_in_dock(app, true);
    if let Some(w) = app.get_webview_window(CONSOLE) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    // 双击后的松键也会请求打开控制台；前一次还在异步建窗时不再创建。
    if app
        .state::<AppState>()
        .console_opening
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    let app = app.clone();
    let state = app.state::<AppState>();
    let theme = *state.theme.lock().unwrap();
    let software_cursor = state.software_cursor.load(Ordering::Relaxed);
    let (accent, backdrop) = state.look.lock().unwrap().clone();
    let audio_prefs = serde_json::to_string(&*state.controller_audio.lock().unwrap())
        .unwrap_or_else(|_| "null".into());
    // Windows 上在主线程同步创建 WebView2 可能死锁，放到异步任务中创建
    tauri::async_runtime::spawn(async move {
        let handle = app.clone();
        let builder =
            WebviewWindowBuilder::new(&app, CONSOLE, WebviewUrl::App("index.html".into()))
                // 把对方的一个显示器放到单独的窗口里（见 popout）
                .on_new_window(move |url, features| popout::on_new_window(&handle, url, features));
        // WebView2 / WebKitGTK 需要一个数据目录（放在临时目录里，用完删除，见 ephemeral）；
        // macOS 的 WKWebView 没有这个概念，隐私模式下不保存网页数据（WebKit 自己在系统临时目录里建的目录见 ephemeral）
        #[cfg(not(target_os = "macos"))]
        let builder = {
            let dir = ephemeral::new_dir();
            app.state::<AppState>()
                .webview_dirs
                .lock()
                .unwrap()
                .push(dir.clone());
            builder.data_directory(dir)
        };
        let builder = builder
            .title(console_title())
            // WebView 数据目录是临时的，建窗时注入当前语言、外观、软件光标和音频偏好。
            .initialization_script(format!(
                "window.__AIRHAND_LANG__ = {:?}; window.__AIRHAND_THEME__ = {:?}; window.__AIRHAND_SOFTWARE_CURSOR__ = {software_cursor}; window.__AIRHAND_ACCENT__ = {}; window.__AIRHAND_BACKDROP__ = {}; window.__AIRHAND_AUDIO_PREFS__ = {audio_prefs};",
                i18n::current().code(),
                theme.code(),
                js_string(accent.as_deref()),
                js_string(backdrop.as_deref()),
            ))
            .inner_size(1240.0, 820.0)
            .min_inner_size(780.0, 540.0)
            .center()
            .incognito(true)
            .disable_drag_drop_handler()
            .theme(theme.native());
        // 网页画出来之前的底色和界面的背景一样。跟随系统、又问不到系统时，窗口建好之后再按窗口的外观定
        let builder = match theme.dark() {
            Some(dark) => builder.background_color(theme::background(dark)),
            None => builder,
        };
        // 无边框：标题栏就是控制台顶部的标签栏（拖动、双击最大化、窗口按钮都由界面处理）。
        // macOS 保留系统的红绿灯按钮，叠在标签栏左侧（垂直居中于 40px 高的标签栏）
        #[cfg(target_os = "macos")]
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(16.0, 22.0));
        #[cfg(not(target_os = "macos"))]
        let builder = builder.decorations(false);
        let built = builder.build();
        match built {
            Ok(w) => {
                #[cfg(windows)]
                fullscreen::keep_window_on_page_fullscreen(&w);
                if theme.dark().is_none()
                    && let Ok(t) = w.theme()
                {
                    let _ = w.set_background_color(Some(theme::background(t == tauri::Theme::Dark)));
                }
                let _ = w.set_focus();
            }
            Err(e) => warn!("can't open the console: {e}"),
        }
        app.state::<AppState>()
            .console_opening
            .store(false, Ordering::Release);
    });
}

fn console_title() -> String {
    "Airhand".into()
}

/// 主窗口里换了外观：窗口本身跟着换（macOS 的标题栏、窗口的底色），记进 config.toml
fn apply_theme(app: &AppHandle, theme: theme::Theme) {
    let state = app.state::<AppState>();
    *state.theme.lock().unwrap() = theme;
    if let Some(w) = app.get_webview_window(CONSOLE) {
        let _ = w.set_theme(theme.native());
        let dark = theme
            .dark()
            .or_else(|| w.theme().ok().map(|t| t == tauri::Theme::Dark));
        if let Some(dark) = dark {
            let _ = w.set_background_color(Some(theme::background(dark)));
        }
    }
    host_call_window::apply_theme(app, theme);
    #[cfg(windows)]
    if state.service_mode {
        if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetTheme { theme });
        }
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = config::save_theme(theme) {
            warn!("can't save the theme: {e:#}");
        }
    });
}

/// 切换界面语言（托盘菜单或控制台），记进配置文件：选过一次之后不再跟随系统语言。
fn set_lang(app: &AppHandle, lang: Lang) {
    let state = app.state::<AppState>();
    if i18n::set(lang) {
        info!(?lang, "switching UI language");
    }
    // 选的和现在的一样也记下：可能只是碰巧和系统语言一样，用户选的是它
    save_language(&state, lang);
    // 总是通知状态循环刷新托盘菜单：勾选项被点击时系统会自动翻转勾选状态，需要重建菜单恢复
    state.hub.send_modify(|_| {});
}

/// 把选的界面语言记进 config.toml。Windows 安装版：配置文件由服务里的被控端维护，经命名管道交给它写
/// （它也换成这个语言：它写进配置文件的说明按这个语言写）
fn save_language(state: &AppState, lang: Lang) {
    #[cfg(windows)]
    if state.service_mode {
        if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetLanguage { lang });
        }
        return;
    }
    #[cfg(not(windows))]
    let _ = state;
    std::thread::spawn(move || {
        if let Err(e) = config::save_language(lang) {
            warn!("can't save the UI language: {e:#}");
        }
    });
}

/// 换更新通道 / 打开、关掉自动检查更新（托盘菜单、控制台），马上生效，记进 config.toml
fn set_update_prefs(app: &AppHandle, channel: Option<update::Channel>, auto_check: Option<bool>) {
    let state = app.state::<AppState>();
    if let Some(u) = state.updater.get() {
        if let Some(c) = channel {
            u.set_channel(c);
        }
        if let Some(on) = auto_check {
            u.set_auto_check(on);
        }
        let (channel, check) = {
            let st = state.hub.borrow();
            (st.update.channel, st.update.auto_check)
        };
        save_update_prefs(&state, channel, check);
    }
    // 勾选项被点击时系统会自动翻转勾选状态：按现在的设置重建菜单
    state.hub.send_modify(|_| {});
}

/// 把更新的设置记进 config.toml。Windows 安装版：配置文件由服务里的被控端维护，经命名管道交给它写
fn save_update_prefs(state: &AppState, channel: update::Channel, check: bool) {
    #[cfg(windows)]
    if state.service_mode {
        if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetUpdate { channel, check });
        }
        return;
    }
    #[cfg(not(windows))]
    let _ = state;
    std::thread::spawn(move || {
        if let Err(e) = config::save_update(channel, check) {
            warn!("can't save the update settings: {e:#}");
        }
    });
}

fn on_console_destroyed(app: &AppHandle) {
    // 关掉控制台：控制端服务和它的会话停下。被控端照常运行
    set_console_service(app, false);
    // 弹出窗口里的画面是控制台画的，控制台没了它们也就没用了
    popout::close_all(app);
    #[cfg(target_os = "macos")]
    {
        // 全屏中被关掉时菜单栏和程序坞还藏着
        fullscreen::reset(app);
        show_in_dock(app, false);
    }
    let dirs: Vec<PathBuf> =
        std::mem::take(&mut *app.state::<AppState>().webview_dirs.lock().unwrap());
    for d in dirs {
        ephemeral::remove_in_background(d);
    }
}

// ───────────────────────────── 操作 ─────────────────────────────

/// 主窗口里对本机（被控端）和 Airhand 本身的操作（`app_action` 命令）。托盘菜单里的几项也走这里。
/// 和界面之间的 JSON 是 `{ "cmd": "setLockOnEnd", "on": true }` 这样（见 `client/src/lib/api.ts` 的 `HostAction`）；
/// 只有某个系统才有的操作在别的系统上什么也不做
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
enum Action {
    /// 断开所有正在控制本机的控制端
    KickAll,
    /// 更换控制码（旧码立即失效，配对也全部作废）
    NewCode,
    /// 换一个配对码（暂停了的配对随之恢复）
    NewPairing,
    /// 忘掉所有配对过的控制端
    ForgetPaired,
    SetLockOnEnd {
        on: bool,
    },
    /// 远程声音里不包括哪个程序（Windows；`null`：都包括）
    SetAudioExclude {
        app: Option<String>,
    },
    /// 允许语音通话（Windows）
    SetVoiceCall {
        on: bool,
    },
    /// 被控端挂断当前语音通话（Windows）
    HangUpCall,
    /// 切换被控端语音通话闭麦（Windows）
    SetCallMicMuted {
        muted: bool,
    },
    /// 设置被控端语音通话音量与设备偏好（Windows）
    SetCallPrefs {
        prefs: status::HostCallPrefs,
    },
    /// 唤出或恢复被控端通话浮窗
    ShowCallWindow,
    SetViewOnly {
        on: bool,
    },
    SetRemoteTerminal {
        on: bool,
    },
    #[cfg(target_os = "linux")]
    SetWaylandMode {
        mode: config::wayland::Mode,
    },
    EndTerminal {
        number: u32,
    },
    #[cfg(windows)]
    SetUsbKeyboardMouse {
        on: bool,
    },
    #[cfg(windows)]
    SetVirtualDisplayGpu {
        gpu: String,
    },
    #[cfg(any(windows, target_os = "macos"))]
    SetPrivacySettings {
        change: host::virtual_display::settings::Change,
    },
    /// macOS：不自动睡眠
    SetPreventSleep {
        on: bool,
    },
    /// 开机 / 登录时自动启动（Windows、macOS）
    SetAutostart {
        on: bool,
    },
    /// macOS：打开“设置 → 本机”或从系统设置切回来时，重新读取登录项
    #[cfg(target_os = "macos")]
    RefreshAutostart,
    /// Windows 安装版：启动被控端服务
    StartService,
    /// macOS：远程控制时暂停隔空投送
    SetPauseAwdl {
        on: bool,
    },
    /// macOS：重新安装暂停隔空投送的组件
    RepairAwdl,
    /// macOS：打开系统设置里对应的隐私页面
    OpenPermission {
        pane: PermissionPane,
    },
    /// macOS：卸载 Airhand（先确认）
    Uninstall,
    /// 退出 Airhand：被控端也停下，本机不能再被控制
    Quit,
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum PermissionPane {
    /// 屏幕与系统录音
    Screen,
    /// 辅助功能
    Input,
}

#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn do_action(app: &AppHandle, action: Action) {
    info!(?action, "app action");
    let state = app.state::<AppState>();
    match action {
        Action::KickAll | Action::NewCode => {
            let cmd = match action {
                Action::KickAll => HostCmd::KickAll,
                _ => HostCmd::NewCode,
            };
            if let Some(h) = &state.services.lock().unwrap().host {
                h.send(cmd);
            }
        }
        Action::NewPairing | Action::ForgetPaired => {
            let cmd = match action {
                Action::NewPairing => PairingCmd::NewCode,
                _ => PairingCmd::Forget,
            };
            if let Some(h) = &state.services.lock().unwrap().host {
                h.pairing(cmd);
            }
        }
        // 被控端改好了（写进配置文件）之后状态跟着变，主窗口的开关随之更新
        Action::SetLockOnEnd { on } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_lock_on_end(&state.hub, on);
            }
        }
        Action::SetViewOnly { on } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                match h {
                    Hosting::InProcess(host) => {
                        let gate = host.gate().clone();
                        std::thread::spawn(move || gate.set_view_only(on));
                    }
                    #[cfg(windows)]
                    Hosting::Service(link) => link.send(winsvc::ipc::ToAgent::SetViewOnly { on }),
                }
            }
        }
        Action::SetRemoteTerminal { on } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_remote_terminal(&state.hub, on);
            }
        }
        #[cfg(windows)]
        Action::SetAudioExclude { app } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_audio_exclude(&state.hub, app);
            }
        }
        #[cfg(not(windows))]
        Action::SetAudioExclude { .. } => {}
        #[cfg(windows)]
        Action::SetVoiceCall { on } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_voice_call(&state.hub, on);
            }
        }
        #[cfg(not(windows))]
        Action::SetVoiceCall { .. } => {}
        #[cfg(windows)]
        Action::HangUpCall => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.hang_up_call();
            }
        }
        #[cfg(not(windows))]
        Action::HangUpCall => {}
        #[cfg(windows)]
        Action::SetCallMicMuted { muted } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_call_mic_muted(muted);
            }
        }
        #[cfg(not(windows))]
        Action::SetCallMicMuted { .. } => {}
        #[cfg(windows)]
        Action::SetCallPrefs { prefs } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_call_prefs(&state.hub, prefs);
            }
        }
        #[cfg(not(windows))]
        Action::SetCallPrefs { .. } => {}
        Action::ShowCallWindow => {
            if state.hub.borrow().host.call.is_some() {
                host_call_window::open(app);
            }
        }
        #[cfg(target_os = "linux")]
        Action::SetWaylandMode { mode } => {
            if state.services.lock().unwrap().host.is_some() && host::wayland::active() {
                let hub = state.hub.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if config::wayland::set(mode).is_ok() {
                        hub.send_modify(|_| {});
                    } else {
                        warn!("can't save the Wayland sharing mode");
                    }
                });
            }
        }
        Action::EndTerminal { number } => match &state.services.lock().unwrap().host {
            Some(Hosting::InProcess(_)) => host::terminal::host().terminate(number),
            #[cfg(windows)]
            Some(Hosting::Service(link)) => link.send(winsvc::ipc::ToAgent::EndTerminal { number }),
            None => {}
        },
        #[cfg(windows)]
        Action::SetUsbKeyboardMouse { on } => match &state.services.lock().unwrap().host {
            Some(Hosting::Service(link)) => {
                link.send(winsvc::ipc::ToAgent::SetUsbKeyboardMouse { on });
            }
            Some(Hosting::InProcess(_)) => {
                let hub = state.hub.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    host::set_usb_keyboard_mouse(&hub, on)
                });
            }
            None => {}
        },
        #[cfg(windows)]
        Action::SetVirtualDisplayGpu { gpu } => match &state.services.lock().unwrap().host {
            Some(Hosting::Service(link)) => {
                link.send(winsvc::ipc::ToAgent::SetVirtualDisplayGpu { gpu });
            }
            Some(Hosting::InProcess(_)) => {
                let hub = state.hub.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    host::virtual_display::gpu::set(&hub, gpu)
                });
            }
            None => {}
        },
        #[cfg(any(windows, target_os = "macos"))]
        Action::SetPrivacySettings { change } => match &state.services.lock().unwrap().host {
            #[cfg(windows)]
            Some(Hosting::Service(link)) => {
                link.send(winsvc::ipc::ToAgent::SetPrivacySettings { change });
            }
            Some(Hosting::InProcess(_)) => {
                let hub = state.hub.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    host::virtual_display::settings::set(&hub, change)
                });
            }
            None => {}
        },
        Action::SetPreventSleep { on } => {
            if let Some(h) = &state.services.lock().unwrap().host {
                h.set_prevent_sleep(&state.hub, on);
            }
        }
        Action::SetAutostart { on } => set_autostart(app, on),
        #[cfg(target_os = "macos")]
        Action::RefreshAutostart => refresh_login_item(state.hub.clone()),
        Action::StartService => {
            #[cfg(windows)]
            std::thread::spawn(|| {
                if let Err(e) = winsvc::start() {
                    warn!("can't start the Airhand service: {e:#}");
                }
            });
        }
        Action::SetPauseAwdl { on } => {
            #[cfg(target_os = "macos")]
            if awdl::enabled() != on {
                awdl::toggle(app);
            }
        }
        Action::RepairAwdl => {
            #[cfg(target_os = "macos")]
            awdl::repair(app);
        }
        Action::OpenPermission { pane } => {
            #[cfg(target_os = "macos")]
            host::macos::open_privacy_settings(match pane {
                PermissionPane::Screen => host::macos::PrivacyPane::ScreenRecording,
                PermissionPane::Input => host::macos::PrivacyPane::Accessibility,
            });
        }
        Action::Uninstall => {
            // 对话框是模态的：等菜单事件或窗口命令处理完，再在主线程上弹出来
            #[cfg(target_os = "macos")]
            if status::can_uninstall() {
                let handle = app.clone();
                dispatch2::DispatchQueue::main().exec_async(move || uninstall_app(&handle));
            }
        }
        Action::Quit => quit(app),
    }
}

/// 开机 / 登录时自动启动
#[cfg_attr(target_os = "linux", allow(unused_variables))]
fn set_autostart(app: &AppHandle, on: bool) {
    #[cfg(windows)]
    {
        let state = app.state::<AppState>();
        let user = state.hub.borrow().user_autostart.is_some();
        if user {
            // 仅为当前用户安装：登录时自动启动是本用户的启动项，托盘自己改（先写配置文件：它为准）
            let hub = state.hub.clone();
            std::thread::spawn(move || {
                match config::save_autostart(on).and_then(|()| winsvc::user::choose_autostart(on)) {
                    Ok(()) => {
                        info!(on, "autostart changed");
                        hub.send_modify(|s| s.user_autostart = Some(on));
                    }
                    Err(e) => warn!("can't change autostart: {e:#}"),
                }
            });
        } else if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetAutostart { on });
        }
    }
    #[cfg(target_os = "macos")]
    {
        let hub = app.state::<AppState>().hub.clone();
        login_item::run_async(move || match login_item::set(on, true) {
            Ok(s) => {
                info!(state = ?s, "open at login changed");
                record_login_item(s);
                hub.send_modify(|st| st.login_item = Some(s));
            }
            Err(e) => {
                warn!("{e}");
                hub.send_modify(|_| {});
            }
        });
    }
}

/// 退出 Airhand。Windows 安装版：被控端也停止（和直接运行时一样，退出后本机不能再被控制）
fn quit(app: &AppHandle) {
    let state = app.state::<AppState>();
    #[cfg(windows)]
    if state.service_mode
        && let Err(e) = winsvc::stop()
    {
        warn!("can't stop the Airhand service: {e:#}");
    }
    let mut sv = state.services.lock().unwrap();
    sv.host = None;
    sv.controller = None;
    drop(sv);
    app.exit(0);
}

/// 托盘菜单（见 [`tray`]）
pub(crate) fn on_menu(app: &AppHandle, id: &str) {
    match id {
        // 也要启动控制端服务，不能只创建窗口
        "open" | "attention" => open_console(app),
        "copy_code" => {
            if let Some(code) = app.state::<AppState>().hub.borrow().host.code {
                match clipboard::set_text(&format!("{code:06}")) {
                    Ok(()) => info!("control code copied"),
                    Err(e) => warn!("copying failed: {e}"),
                }
            }
        }
        "kick_all" => do_action(app, Action::KickAll),
        "show_call_window" => do_action(app, Action::ShowCallWindow),
        "toggle_call_mic" => {
            let muted = app
                .state::<AppState>()
                .hub
                .borrow()
                .host
                .call
                .as_ref()
                .is_some_and(|c| c.mic_muted);
            do_action(app, Action::SetCallMicMuted { muted: !muted });
        }
        "hang_up_call" => do_action(app, Action::HangUpCall),
        "update_install" => {
            if let Some(u) = app.state::<AppState>().updater.get() {
                u.install();
            }
        }
        #[cfg(target_os = "macos")]
        "repair_awdl" => do_action(app, Action::RepairAwdl),
        #[cfg(target_os = "macos")]
        "receive_files" => {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || clipfiles::macos::choose(&handle));
        }
        #[cfg(target_os = "macos")]
        "cancel_receive" => clipfiles::macos::cancel(),
        #[cfg(target_os = "macos")]
        "uninstall" => do_action(app, Action::Uninstall),
        "quit" => quit(app),
        _ => {
            let state = app.state::<AppState>();
            // 执行前放开状态的读锁：安装隔空投送组件时会立即更新状态。
            let action = tray::toggle_action(&state.hub.borrow(), id);
            if let Some(action) = action {
                do_action(app, action);
                // 系统会自动翻转勾选。先按实际状态刷新，取消安装或保存失败也不会留下错误的勾。
                state.hub.send_modify(|_| {});
            }
        }
    }
}

// ───────────────────────────── 前端命令 ─────────────────────────────

/// 控制台的 `appInfo`（经 WebSocket，见 [`console`]）
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: &'static str,
    server: String,
    pinned: bool,
    hostname: String,
    lang: Lang,
    /// 配置文件（也保存着我的设备）的路径，控制台的菜单里显示
    config_path: Option<String>,
}

fn app_info() -> AppInfo {
    AppInfo {
        version: config::VERSION,
        server: config::link().server.clone(),
        pinned: config::pinned(),
        hostname: sysinfo::host_identity().0,
        lang: i18n::current(),
        config_path: config::path().map(|p| p.display().to_string()),
    }
}

/// 我的设备（配置文件里本账户的）
#[tauri::command]
async fn devices_load() -> Vec<devices::Device> {
    tauri::async_runtime::spawn_blocking(devices::load)
        .await
        .unwrap_or_default()
}

/// 保存我的设备（控制台传来整个列表）
#[tauri::command]
#[cfg_attr(not(windows), allow(unused_variables))]
async fn devices_save(
    state: tauri::State<'_, AppState>,
    devices: Vec<devices::Device>,
) -> Result<(), Problem> {
    let list = tauri::async_runtime::spawn_blocking(move || devices::for_file(devices))
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")))?;
    // Windows 安装版：配置文件在安装目录里，由服务里的被控端维护（托盘没有写权限），经命名管道交给它写
    #[cfg(windows)]
    if state.service_mode {
        return state.send_to_service(winsvc::ipc::ToAgent::SaveDevices { devices: list });
    }
    tauri::async_runtime::spawn_blocking(move || config::save_devices(&list))
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")))
}

/// 中转服务器的设置（控制台的服务器详情里显示、修改）
#[tauri::command]
async fn server_config() -> Result<config::ServerConfig, Problem> {
    // 要读配置文件里记住的证书
    tauri::async_runtime::spawn_blocking(config::server_config)
        .await
        .map_err(Problem::failed)
}

/// 控制台里改了中转服务器的设置：写进 config.toml，本机的被控端和控制台马上用新的设置重新连接（见 [`config::set_server`]）。
/// 返回换好之后的设置。地址、指纹不对时返回错误（控制台先按同样的规则检查过，一般到不了这里）
#[tauri::command]
#[cfg_attr(not(windows), allow(unused_variables))]
async fn set_server_config(
    state: tauri::State<'_, AppState>,
    server: String,
    fingerprint: String,
) -> Result<config::ServerConfig, Problem> {
    let choice = config::ServerChoice::new(&server, &fingerprint)
        .map_err(|e| Problem::failed(format!("{e:#}")))?;
    if config::relays::contains(&config::relays::current(), &choice.server) {
        return Err(Problem::failed("duplicate relay server"));
    }
    // Windows 安装版：配置文件由服务里的被控端维护（托盘没有写权限），经命名管道交给它写、换服务器。
    // 它换好了在状态里告诉托盘，托盘这边（控制台）再换过去（见 winsvc::ipc 的 AgentStatus::server）
    #[cfg(windows)]
    if state.service_mode {
        let mut links = config::watch_link();
        state.send_to_service(winsvc::ipc::ToAgent::SetServer {
            server: choice.server.clone(),
            fingerprint: choice.fingerprint.clone(),
        })?;
        let applied = links.wait_for(|l| config::ServerChoice::of(l) == choice);
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), applied).await,
            Ok(Ok(_))
        ) {
            return Err(Problem::failed(
                "the Airhand service didn't apply the new server settings (see its log)",
            ));
        }
        return server_config().await;
    }
    tauri::async_runtime::spawn_blocking(move || config::set_server(&choice))
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")))?;
    server_config().await
}

/// 只改控制端的附加服务器，不触发主服务器的 watch_link 和被控端重连。
#[tauri::command]
#[cfg_attr(not(windows), allow(unused_variables))]
async fn set_relays(
    state: tauri::State<'_, AppState>,
    mut relays: Vec<config::relays::Relay>,
) -> Result<config::ServerConfig, Problem> {
    config::relays::validate(&mut relays, &config::link().server).map_err(Problem::failed)?;
    #[cfg(windows)]
    if state.service_mode {
        let mut changes = config::relays::watch();
        state.send_to_service(winsvc::ipc::ToAgent::SaveRelays {
            relays: relays.clone(),
        })?;
        let saved = changes.wait_for(|list| {
            list.len() == relays.len() && list.iter().zip(&relays).all(|(a, b)| a.same_settings(b))
        });
        if !matches!(
            tokio::time::timeout(Duration::from_secs(5), saved).await,
            Ok(Ok(_))
        ) {
            return Err(Problem::failed(
                "the Airhand service didn't save the relay servers",
            ));
        }
        return server_config().await;
    }
    tauri::async_runtime::spawn_blocking(move || config::relays::save(relays))
        .await
        .map_err(Problem::failed)?
        .map_err(Problem::failed)?;
    server_config().await
}

/// 主窗口切换界面语言
#[tauri::command]
fn set_language(app: AppHandle, lang: Lang) {
    set_lang(&app, lang);
}

/// 主窗口切换外观（跟随系统 / 浅色 / 深色）
#[tauri::command]
fn set_theme(app: AppHandle, theme: theme::Theme) {
    apply_theme(&app, theme);
}

/// 注入脚本里的字符串（值已经检查过只有字母、数字和 #）；没有时是 `null`
fn js_string(v: Option<&str>) -> String {
    v.map_or_else(|| "null".into(), |v| format!("{v:?}"))
}

/// 主窗口切换主题色或首页背景（两个一起发），记进配置文件。控制台把连续的切换排好队，写完一次再发下一次
#[tauri::command]
async fn set_look(
    state: tauri::State<'_, AppState>,
    accent: String,
    backdrop: String,
) -> Result<(), Problem> {
    if !theme::accent_ok(&accent) || !theme::backdrop_ok(&backdrop) {
        return Err(Problem::failed("unknown accent or backdrop"));
    }
    *state.look.lock().unwrap() = (Some(accent.clone()), Some(backdrop.clone()));
    #[cfg(windows)]
    if state.service_mode {
        if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetLook { accent, backdrop });
            return Ok(());
        }
        return Err(Problem::failed(
            "the Airhand service isn't reachable from this session",
        ));
    }
    tauri::async_runtime::spawn_blocking(move || config::save_look(&accent, &backdrop))
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")))
}

#[tauri::command]
async fn set_software_cursor(state: tauri::State<'_, AppState>, on: bool) -> Result<(), Problem> {
    state.software_cursor.store(on, Ordering::Relaxed);
    #[cfg(windows)]
    if state.service_mode {
        if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetSoftwareCursor { on });
            return Ok(());
        }
        return Err(Problem::failed(
            "the Airhand service isn't reachable from this session",
        ));
    }
    tauri::async_runtime::spawn_blocking(move || config::save_software_cursor(on))
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")))
}

/// 只在打开设置 → 本机时列举显卡，不在主线程或每次刷新被控端状态时做。
#[tauri::command]
async fn virtual_display_gpus() -> Result<Vec<String>, Problem> {
    #[cfg(windows)]
    return tauri::async_runtime::spawn_blocking(host::virtual_display::gpu::names)
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")));
    #[cfg(not(windows))]
    Ok(Vec::new())
}

/// 主窗口里"本机"显示的（之后的变化是 `host-changed` 事件）
#[tauri::command]
fn host_state(state: tauri::State<'_, AppState>) -> status::HostView {
    host_view(&state)
}

fn host_view(state: &AppState) -> status::HostView {
    let hosting = state.services.lock().unwrap().host.is_some();
    status::HostView::of(&state.hub.borrow(), hosting)
}

/// 仅主窗口可查看本机终端，不走控制端 WebSocket，也不向其他窗口广播。
#[tauri::command]
async fn read_terminal(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    number: u32,
    offset: u64,
) -> Result<Option<host::terminal::TerminalChunk>, Problem> {
    if window.label() != CONSOLE {
        return Err(Problem::NoSession);
    }
    #[cfg(windows)]
    if state.service_mode {
        let reply = match &state.services.lock().unwrap().host {
            Some(Hosting::Service(link)) => link.read_terminal(number, offset),
            _ => return Err(Problem::NoSession),
        };
        return tokio::time::timeout(Duration::from_secs(3), reply)
            .await
            .map_err(Problem::failed)?
            .map_err(Problem::failed);
    }
    #[cfg(not(windows))]
    let _ = state;
    Ok(host::terminal::read(number, offset))
}

/// 主窗口里对本机和 Airhand 本身的操作（见 [`Action`]）
#[tauri::command]
fn app_action(app: AppHandle, window: tauri::WebviewWindow, action: Action) {
    // 可能允许免本机确认的共享方式只在本机主窗口里设置。
    #[cfg(target_os = "linux")]
    if matches!(action, Action::SetWaylandMode { .. }) && window.label() != CONSOLE {
        return;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = window;
    do_action(&app, action);
}

/// 控制台和控制端服务之间的 WebSocket 地址：会话、画面、声音都走它，不走 Tauri 的 IPC（见 [`console`]）
#[tauri::command]
async fn console_url(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<String, Problem> {
    state
        .console
        .get_or_try_init(|| console::listen(app.clone()))
        .await
        .cloned()
        .map_err(Problem::failed)
}

/// 正在出声的程序（设置 → 本机的"远程声音里不包括"从里面选；Windows，别的系统是空的）。
/// 主窗口和被控端在同一个登录会话里，直接在这里列
#[tauri::command]
async fn audio_apps() -> Vec<String> {
    #[cfg(windows)]
    return tauri::async_runtime::spawn_blocking(host::audio::exclude::audio_apps)
        .await
        .unwrap_or_default();
    #[cfg(not(windows))]
    Vec::new()
}

/// 枚举本机可用的音频录制与播放设备（Windows，自动过滤 Airhand 虚拟麦克风；非 Windows 返回空列表）
#[cfg(windows)]
#[tauri::command]
async fn host_audio_devices() -> host::audio::wasapi::AudioDevices {
    tauri::async_runtime::spawn_blocking(host::audio::wasapi::list_audio_devices)
        .await
        .unwrap_or_default()
}

#[cfg(not(windows))]
#[derive(serde::Serialize, Default)]
struct EmptyAudioDevices {
    inputs: Vec<()>,
    outputs: Vec<()>,
}

#[cfg(not(windows))]
#[tauri::command]
async fn host_audio_devices() -> EmptyAudioDevices {
    EmptyAudioDevices::default()
}

/// 保存控制端的音频偏好（远程总音量、对方人声、麦克风与播放设备）
#[tauri::command]
async fn save_audio_prefs(
    state: tauri::State<'_, AppState>,
    prefs: config::ControllerAudioPrefs,
) -> Result<(), Problem> {
    let prefs = prefs.sanitized();
    *state.controller_audio.lock().unwrap() = prefs.clone();
    #[cfg(windows)]
    if state.service_mode {
        if let Some(Hosting::Service(link)) = &state.services.lock().unwrap().host {
            link.send(winsvc::ipc::ToAgent::SetControllerAudio { prefs });
            return Ok(());
        }
        return Err(Problem::failed(
            "the Airhand service isn't reachable from this session",
        ));
    }
    tauri::async_runtime::spawn_blocking(move || config::save_controller_audio(&prefs))
        .await
        .map_err(Problem::failed)?
        .map_err(|e| Problem::failed(format!("{e:#}")))
}

#[tauri::command]
fn host_call_set_pin(app: AppHandle, pinned: bool) {
    host_call_window::set_pin(&app, pinned);
}

#[tauri::command]
fn host_call_minimize(app: AppHandle) {
    host_call_window::minimize(&app);
}

#[tauri::command]
fn host_call_resize(app: AppHandle, height: f64) {
    host_call_window::resize(&app, height);
}

#[tauri::command]
fn host_call_show(app: AppHandle) {
    if app.state::<AppState>().hub.borrow().host.call.is_some() {
        host_call_window::open(&app);
    }
}

/// 读取本机剪贴板文本（用于"粘贴到远端"）
#[tauri::command]
fn clipboard_text() -> Result<String, Problem> {
    clipboard::get_text().map_err(|_| Problem::NoClipboardText)
}

/// 控制台窗口进入 / 退出全屏（各系统要额外处理的地方见 [`fullscreen`]）
#[tauri::command]
fn set_fullscreen(window: tauri::WebviewWindow, on: bool) -> Result<(), Problem> {
    fullscreen::set(&window, on).map_err(Problem::failed)
}

/// 控制台窗口是不是全屏（包括 macOS 上自己铺满屏幕的全屏，见 [`fullscreen`]）
#[tauri::command]
fn window_fullscreen(window: tauri::WebviewWindow) -> Result<bool, Problem> {
    fullscreen::is_on(&window).map_err(Problem::failed)
}

/// 把系统指针移到控制台网页里的 (x, y)（物理像素）。移不了时返回错误，界面改为持续滚动（见 [`pointer`]）
#[tauri::command]
fn warp_pointer(window: tauri::WebviewWindow, x: f64, y: f64) -> Result<(), Problem> {
    pointer::warp(&window, x, y).map_err(|e| Problem::failed(format!("{e:#}")))
}

/// 弹出窗口进入 / 退出全屏（控制台调用，按 label 找窗口，见 [`popout`]）
#[tauri::command]
fn popout_set_fullscreen(app: AppHandle, label: String, on: bool) -> Result<(), Problem> {
    match popout::window(&app, &label) {
        Some(w) => {
            fullscreen::mark(&label, on);
            w.set_fullscreen(on).map_err(Problem::failed)
        }
        None => Ok(()),
    }
}

/// 弹出窗口是不是全屏（已经关掉了的算不是）
#[tauri::command]
fn popout_fullscreen(app: AppHandle, label: String) -> Result<bool, Problem> {
    match popout::window(&app, &label) {
        Some(w) => w.is_fullscreen().map_err(Problem::failed),
        None => Ok(false),
    }
}

/// 把弹出窗口拿到前面（最小化了的先还原）
#[tauri::command]
fn popout_focus(app: AppHandle, label: String) -> Result<(), Problem> {
    if let Some(w) = popout::window(&app, &label) {
        let _ = w.unminimize();
        w.set_focus().map_err(Problem::failed)?;
    }
    Ok(())
}

/// 关掉弹出窗口
#[tauri::command]
fn popout_close(app: AppHandle, label: String) -> Result<(), Problem> {
    match popout::window(&app, &label) {
        Some(w) => w.destroy().map_err(Problem::failed),
        None => Ok(()),
    }
}

/// 自动更新的状态（控制台的设置里显示；之后的变化是 `update-changed` 事件）
#[tauri::command]
fn update_status(state: tauri::State<'_, AppState>) -> update::UpdateStatus {
    state.hub.borrow().update.clone()
}

/// 马上检查更新
#[tauri::command]
fn update_check(state: tauri::State<'_, AppState>) {
    if let Some(u) = state.updater.get() {
        u.check();
    }
}

/// 下载、安装找到的新版本（这一份不能自己装时打开发布页面）
#[tauri::command]
fn update_install(state: tauri::State<'_, AppState>) {
    if let Some(u) = state.updater.get() {
        u.install();
    }
}

/// 在浏览器里打开发布页面（新版本的更新说明）
#[tauri::command]
fn update_open_page(state: tauri::State<'_, AppState>) {
    if let Some(u) = state.updater.get() {
        u.open_page();
    }
}

#[tauri::command]
fn update_set_channel(app: AppHandle, channel: update::Channel) {
    set_update_prefs(&app, Some(channel), None);
}

#[tauri::command]
fn update_set_auto_check(app: AppHandle, on: bool) {
    set_update_prefs(&app, None, Some(on));
}

// ───────────────────────────── 入口 ─────────────────────────────

pub fn run() {
    // Windows：安装程序给卸载程序的环境变量不往下传（见 winsvc::forget_installer_env）
    #[cfg(windows)]
    winsvc::forget_installer_env();
    // Windows：安装包和服务管理器用的命令行（--install、--service、--agent……）
    #[cfg(windows)]
    if let Some(code) = winsvc::cli() {
        std::process::exit(code);
    }
    // macOS：被控端起来看、换补屏的虚拟显示器的模式的子进程（见 host::virtual_display）
    #[cfg(target_os = "macos")]
    if let Some(code) = host::virtual_display::cli() {
        std::process::exit(code);
    }
    init_logging();
    // Windows：为所有用户安装的 Airhand 由系统服务运行被控端；仅为当前用户安装的（没有系统服务）和调试构建直接运行时
    // 一样，被控端在本进程里运行。发布版没有安装时不能运行，提示运行安装程序
    #[cfg(windows)]
    let service_mode = winsvc::installed_here();
    #[cfg(windows)]
    let user_install = !service_mode && winsvc::user::installed_here();
    #[cfg(all(windows, not(debug_assertions)))]
    if !service_mode && !user_install {
        winsvc::show_not_installed();
        return;
    }
    // 这台电脑（被别的用户）为所有用户安装了 Airhand：被控端在它的系统服务里运行，仅为当前用户安装的这一份让开
    // （否则两个被控端同时运行）。在占用单实例之前检查：登录时两份一起启动的话，不能挡住为所有用户安装的那份托盘
    #[cfg(windows)]
    if user_install && winsvc::service_present() {
        winsvc::user::step_aside();
        return;
    }
    // 被控端在本进程里运行：双显卡电脑上桌面复制要找对显卡，在用到 DXGI 之前（见 host::capture::ignore_gpu_preference）
    #[cfg(windows)]
    if !service_mode {
        host::capture::ignore_gpu_preference();
    }
    #[cfg(not(windows))]
    let service_mode = false;
    // 自动更新：这一份是怎么装的，决定能不能自己装新版本（见 update::Target）
    #[cfg(windows)]
    let update_target = update::Target::detect(service_mode, user_install);
    #[cfg(not(windows))]
    let update_target = update::Target::detect(service_mode, false);
    // 登录时自动启动的（Windows 的 Run 项带着它）：只在托盘里，不打开主窗口
    let background = std::env::args().skip(1).any(|a| a == BACKGROUND_ARG);
    let Some(instance) = single_instance::acquire(!background) else {
        // 已经有一个实例在运行（托盘里）：请它打开主窗口（用户打开的话），这一个退出
        return;
    };
    // 配置文件由本进程维护（Windows 安装版由服务里的被控端维护，见 winsvc::agent）：
    // 不存在时按默认配置生成，运行中被删掉了也会重新生成
    if !service_mode {
        if let Err(e) = config::ensure_file() {
            warn!("can't create the configuration file: {e:#}");
        }
        config::keep_file();
    }
    // 仅为当前用户安装：按 config.toml 设置登录时自动启动（手动改过配置文件的话以文件为准，也顺带更新程序的位置）
    #[cfg(windows)]
    let user_autostart = user_install.then(|| {
        let on = config::settings().autostart;
        if let Err(e) = winsvc::user::apply_autostart(on) {
            warn!("can't apply the autostart setting: {e:#}");
        }
        on
    });
    enable_dpi_awareness();
    // 先清理上次残留的目录，再创建本次的（同一个前缀）
    ephemeral::sweep_stale();
    #[cfg(target_os = "macos")]
    if let Err(e) = host::mic::cleanup_stale() {
        warn!("removing a stale virtual microphone: {e}");
    }
    #[cfg(target_os = "linux")]
    ephemeral::isolate_caches();
    // Linux：上次被强制结束时留下的剪贴板文件挂载点（FUSE）
    #[cfg(target_os = "linux")]
    clipfiles::linux::sweep_stale();

    let hub = status::new_hub();
    hub.send_modify(|s| s.update = update::initial(&update_target));
    #[cfg(windows)]
    hub.send_modify(|s| s.user_autostart = user_autostart);
    #[cfg(target_os = "macos")]
    clipfiles::macos::init(&hub);
    #[cfg(target_os = "macos")]
    awdl::init(&hub);
    let app = tauri::Builder::default()
        .manage(AppState {
            hub: hub.clone(),
            services: Mutex::default(),
            console_opening: AtomicBool::new(false),
            webview_dirs: Mutex::default(),
            service_mode,
            console: Default::default(),
            updater: Default::default(),
            theme: Mutex::new(config::settings().theme),
            software_cursor: AtomicBool::new(config::settings().software_cursor),
            look: Mutex::new((
                config::settings().accent.clone(),
                config::settings().backdrop.clone(),
            )),
            controller_audio: Mutex::new(config::settings().controller_audio.clone()),
            host_call_opening: AtomicBool::new(false),
            host_call_pinned: AtomicBool::new(true),
            host_call_dir: Mutex::new(None),
        })
        // 控制台的麦克风（把本机的麦克风发给对方，见 client/src/lib/mic.ts）：用户在连接里打开了才会用到，
        // 直接允许，不再弹 WebView 自己的询问（控制台的数据目录是临时的，不然每次打开控制台都要问一遍）
        .on_permission_request(|_, kind| match kind {
            PermissionKind::Microphone => PermissionResponse::Allow,
            _ => PermissionResponse::Default,
        })
        .invoke_handler(tauri::generate_handler![
            console_url,
            set_language,
            set_theme,
            set_look,
            set_software_cursor,
            save_audio_prefs,
            audio_apps,
            host_audio_devices,
            host_call_set_pin,
            host_call_minimize,
            host_call_resize,
            host_call_show,
            host_state,
            read_terminal,
            virtual_display_gpus,
            app_action,
            clipboard_text,
            set_fullscreen,
            window_fullscreen,
            warp_pointer,
            popout_set_fullscreen,
            popout_fullscreen,
            popout_focus,
            popout_close,
            devices_load,
            devices_save,
            server_config,
            set_server_config,
            set_relays,
            update_status,
            update_check,
            update_install,
            update_open_page,
            update_set_channel,
            update_set_auto_check,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            // macOS：第一次从"应用程序"文件夹运行（在 login_item_startup 记下 autostart 之前看）
            #[cfg(target_os = "macos")]
            let first_run = config::autostart_default_pending();
            if tray::available() {
                tray::create(&handle)?;
            }
            #[cfg(target_os = "linux")]
            exit_on_signals(handle.clone());
            // Windows：安装包升级、卸载这一份 Airhand 时让托盘退出（见 winsvc::watch_quit）
            #[cfg(windows)]
            {
                let h = handle.clone();
                winsvc::watch_quit(move || h.exit(0));
            }
            // 仅调试构建：只当控制端，方便开发时调试控制端：直接打开控制台，不启动本进程里的被控端。
            // 同一台机器上调试用的 headless_host 和它读的是同一个配置文件、取回的是同一个控制码，
            // 两个被控端一起登记会在服务器上互相顶替
            let dev_controller =
                cfg!(debug_assertions) && std::env::var_os("AIRHAND_DEV_CONTROLLER").is_some();
            // 被控端一直运行，打开控制台也不停
            let hosting = if service_mode {
                Some(start_service_link(&handle, &hub))
            } else if dev_controller {
                None
            } else {
                Some(Hosting::InProcess(HostService::start(
                    hub.clone(),
                    HostCode::default(),
                )))
            };
            app.state::<AppState>().services.lock().unwrap().host = hosting;
            // 自动更新：macOS / Linux 换好了新版本之后退出（重新打开已经安排好了）；
            // Windows 由安装包停下这一份、装好后重新打开托盘
            let h = handle.clone();
            if let Some(u) = update::start(hub.clone(), update_target, move || h.exit(0)) {
                let _ = app.state::<AppState>().updater.set(u);
            }
            // 用户打开了 Airhand：打开主窗口；登录时自动启动的只在托盘里。macOS 是菜单栏程序，登录时自动启动分辨不出来，
            // 只在第一次运行时打开（之后在访达里再打开一次 Airhand 时打开，见下面的 RunEvent::Reopen）
            #[cfg(not(target_os = "macos"))]
            let show = !background;
            #[cfg(target_os = "macos")]
            let show = !background && first_run;
            if dev_controller || show {
                open_console(&handle);
            }
            #[cfg(target_os = "macos")]
            {
                // 只当控制端时用不到被控端的权限
                if !dev_controller {
                    host::macos::request_permissions();
                }
                watch_permissions(hub.clone());
                login_item_startup(hub.clone());
            }

            // 状态（或界面语言）变化 → 刷新托盘 / 通知主窗口和被控端通话浮窗
            let mut rx = hub.subscribe();
            tauri::async_runtime::spawn(async move {
                let mut lang = None;
                let mut update = None;
                let mut host = None;
                let mut call_session: Option<u64> = None;
                loop {
                    let st = rx.borrow_and_update().clone();
                    tray::refresh(&handle, &st);
                    // 主窗口与被控端通话浮窗的"本机"状态：只在变了的时候发
                    let view = host_view(&handle.state::<AppState>());
                    let next_call = view.call.as_ref().map(|c| c.session_id);
                    if next_call != call_session {
                        if next_call.is_some() {
                            host_call_window::open(&handle);
                        } else {
                            host_call_window::close(&handle);
                        }
                        call_session = next_call;
                    }
                    if host.as_ref() != Some(&view) {
                        let _ = handle.emit_to(CONSOLE, "host-changed", &view);
                        let _ = handle.emit_to(host_call_window::WINDOW, "host-changed", &view);
                        host = Some(view);
                    }
                    let cur = i18n::current();
                    if lang.replace(cur) != Some(cur) {
                        if let Some(w) = handle.get_webview_window(CONSOLE) {
                            let _ = w.set_title(&console_title());
                        }
                        if let Some(w) = handle.get_webview_window(host_call_window::WINDOW) {
                            let _ = w.set_title(&host_call_window::title());
                        }
                        let _ = handle.emit_to(CONSOLE, "lang-changed", cur);
                        let _ = handle.emit_to(host_call_window::WINDOW, "lang-changed", cur);
                    }
                    if update.as_ref() != Some(&st.update) {
                        let _ = handle.emit_to(CONSOLE, "update-changed", &st.update);
                        update = Some(st.update);
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, WindowEvent::Destroyed) {
                if window.label() == CONSOLE {
                    on_console_destroyed(window.app_handle());
                } else if window.label() == host_call_window::WINDOW {
                    host_call_window::on_destroyed(window.app_handle());
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("can't initialize Tauri");
    // 用户又打开了一次 Airhand（这一个已经在托盘里运行）：打开主窗口
    {
        let h = app.handle().clone();
        instance.on_activate(move || {
            let handle = h.clone();
            let _ = h.run_on_main_thread(move || open_console(&handle));
        });
    }
    // 单实例一直占到进程退出。仅为当前用户安装时交给下面的检查：运行中别的用户为所有用户安装了 Airhand 的话，
    // 这一份让开，那时提前放开
    #[cfg(windows)]
    let instance = if user_install {
        watch_service_installed(app.handle().clone(), instance);
        None
    } else {
        Some(instance)
    };
    let _instance = instance;
    // macOS：启动后只有菜单栏图标，程序坞里没有图标；打开主窗口时才显示。
    // 打包的 .app 在 Info.plist 里声明了 LSUIElement，这里是给直接运行的可执行文件用的
    #[cfg(target_os = "macos")]
    let app = {
        let mut app = app;
        app.set_activation_policy(tauri::ActivationPolicy::Accessory);
        app
    };

    app.run(|app, event| match event {
        // 托盘程序：关闭所有窗口时不退出
        RunEvent::ExitRequested {
            code: None, api, ..
        } => api.prevent_exit(),
        // macOS：在访达、启动台里又打开了一次 Airhand（系统不启动第二个，而是告诉这一个）、点了程序坞里的图标
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => open_console(app),
        RunEvent::Exit => {
            EXITING.store(true, Ordering::Release);
            let state = app.state::<AppState>();
            {
                let mut sv = state.services.lock().unwrap();
                sv.host = None;
                sv.controller = None;
            }
            // 还有远程控制就当它结束了：先锁屏（见 host::ending），
            // 再让虚拟显示器恢复原样（被控端在本进程里运行时；没用过它就什么也不做）
            host::ending::shutdown();
            host::virtual_display::shutdown();
            popout::close_all(app);
            if let Some(w) = app.get_webview_window(CONSOLE) {
                let _ = w.destroy();
            }
            let dirs: Vec<PathBuf> = std::mem::take(&mut *state.webview_dirs.lock().unwrap());
            for d in dirs {
                ephemeral::remove_with_retry(&d, Duration::from_secs(3));
            }
            #[cfg(target_os = "macos")]
            if let Err(e) = clipfiles::macos::shutdown() {
                warn!("cleaning up received files: {e}");
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Err(e) = host::mic::shutdown() {
                warn!("stopping the virtual microphone: {e}");
            }
            // Linux：对方复制的文件所在的 FUSE 文件系统。挂载在静态变量里，退出时不会自己卸
            #[cfg(target_os = "linux")]
            clipfiles::linux::shutdown();
            // Linux：托盘图标、GStreamer 缓存所在的目录（内存盘 XDG_RUNTIME_DIR 里），退出时删掉
            #[cfg(target_os = "linux")]
            ephemeral::remove_with_retry(&ephemeral::process_dir(), Duration::from_secs(1));
        }
        _ => {}
    });
}

/// Windows 安装版：被控端在系统服务里运行。打开 Airhand 时服务没有运行就启动它；服务停止后托盘也退出。
#[cfg(windows)]
fn start_service_link(app: &AppHandle, hub: &StatusHub) -> Hosting {
    hub.send_modify(|s| {
        s.service = Some(status::ServiceStatus {
            connected: false,
            running: false,
            elsewhere: false,
            autostart: config::settings().autostart,
        })
    });
    std::thread::spawn(|| {
        if let Err(e) = winsvc::start() {
            warn!("can't start the Airhand service: {e:#}");
        }
    });
    // 剪贴板里的文件：替服务里的被控端（SYSTEM）放进剪贴板、以登录的用户的身份读文件（见 winsvc::clip）
    // 任务一直跑到进程退出（不等它）
    drop(winsvc::clip::start_tray());
    let app = app.clone();
    Hosting::Service(winsvc::ipc::AgentLink::start(hub.clone(), move || {
        app.exit(0)
    }))
}

/// Windows 仅为当前用户安装：每隔一会儿看看这台电脑是不是（被别的用户）为所有用户安装了 Airhand。
/// 装了的话这一份让开（不能两个被控端同时运行），先把占着的、看得到的东西都放掉，再问用户要不要卸载这一份，然后退出：
/// * 停下本进程里的被控端和控制端，不再写配置文件；
/// * 关掉控制台、弹出窗口，拿掉托盘图标：被控端停了，菜单里的控制码、连接状态都不对了；
/// * 放开单实例（`instance`）：问的时候为所有用户安装的那份托盘就能打开了（例如那边安装程序的完成页上点"运行 Airhand"）
#[cfg(windows)]
fn watch_service_installed(app: AppHandle, instance: single_instance::Guard) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(15));
            if winsvc::service_present() {
                break;
            }
        }
        info!("Airhand got installed for all users, this copy steps aside");
        EXITING.store(true, Ordering::Release);
        {
            let state = app.state::<AppState>();
            let mut sv = state.services.lock().unwrap();
            sv.host = None;
            sv.controller = None;
        }
        config::freeze();
        // 窗口和托盘图标要在主线程上关，关完了再往下走（主线程卡住的话最多等几秒）
        let (closed, wait) = std::sync::mpsc::channel();
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            popout::close_all(&handle);
            if let Some(w) = handle.get_webview_window(CONSOLE) {
                let _ = w.destroy();
            }
            tray::remove(&handle);
            let _ = closed.send(());
        });
        let _ = wait.recv_timeout(Duration::from_secs(5));
        instance.release();
        winsvc::user::step_aside();
        app.exit(0);
    });
}

#[cfg(not(windows))]
fn start_service_link(_app: &AppHandle, _hub: &StatusHub) -> Hosting {
    unreachable!("the host only runs as a service on Windows")
}

/// macOS：屏幕录制、辅助功能权限变化时刷新托盘和主页的未授权提示。
#[cfg(target_os = "macos")]
fn watch_permissions(hub: StatusHub) {
    tauri::async_runtime::spawn(async move {
        let mut last = host::macos::permissions();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let now = host::macos::permissions();
            if now != last {
                info!(
                    screen = now.screen,
                    input = now.input,
                    "macOS permissions changed"
                );
                last = now;
                hub.send_modify(|_| {});
            }
        }
    });
}

/// 查询 SMAppService.status 可能让 backgroundtaskmanagementd 重读整个可执行文件（#194）。
/// 不跟着权限轮询，只在用户查看“设置 → 本机”时同步系统里的改动，不重新登记。
#[cfg(target_os = "macos")]
fn refresh_login_item(hub: StatusHub) {
    login_item::run_async(move || {
        let before = hub.borrow().login_item;
        if before.is_none() {
            return;
        }
        let item = login_item::state();
        if item == before {
            return;
        }
        info!(state = ?item, "open at login changed in System Settings");
        if let Some(s) = item {
            record_login_item(s);
        }
        hub.send_modify(|st| st.login_item = item);
    });
}

/// macOS：启动时查一下登录时自动启动的状态。第一次从"应用程序"文件夹运行时（config.toml 里还没有 `autostart`）
/// 和 Windows 一样默认打开，只做这一次：之后用户在菜单或者系统设置里关掉了就一直关着（见 [`login_item`]）。
#[cfg(target_os = "macos")]
fn login_item_startup(hub: StatusHub) {
    use login_item::State;
    login_item::run_async(move || {
        let mut state = login_item::state();
        if config::autostart_default_pending() {
            match state {
                Some(State::Off) => match login_item::set(true, false) {
                    Ok(s) => {
                        info!(state = ?s, "open at login: on by default (first run from the Applications folder)");
                        record_login_item(s);
                        state = Some(s);
                    }
                    // 没记下来：下次启动再试
                    Err(e) => warn!("{e}"),
                },
                // 已经登记过（例如删掉重装）：照现在的记下来，不改
                Some(s @ (State::On | State::NeedsApproval)) => record_login_item(s),
                // 不是 App、还不在"应用程序"文件夹里：放进去之后第一次运行时再做
                Some(State::NotInstalled) | None => {}
            }
        }
        hub.send_modify(|st| st.login_item = state);
    });
}

/// macOS：菜单里的"卸载 Airhand…"。确认之后停掉被控端和控制端、配置文件不再写入，再按顺序清理（见 [`uninstall`]），
/// 最后告诉用户结果并退出
#[cfg(target_os = "macos")]
fn uninstall_app(app: &AppHandle) {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    if !uninstall::confirm(mtm) {
        return;
    }
    info!("uninstalling");
    EXITING.store(true, Ordering::Release);
    let state = app.state::<AppState>();
    {
        // 正在控制本机的连接断开，控制台的会话也断开
        let mut sv = state.services.lock().unwrap();
        sv.host = None;
        sv.controller = None;
    }
    if let Some(w) = app.get_webview_window(CONSOLE) {
        let _ = w.destroy();
    }
    // 还没完全停下的被控端不能再把配置文件写回去，删掉也不再重新生成
    config::freeze();
    // 菜单栏图标要在删偏好设置之前拿掉（见 tray::remove）
    tray::remove(app);
    let plan = uninstall::Plan {
        bundle: login_item::bundle(),
        bundle_id: config::BUNDLE_ID.into(),
        exe_name: std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "airhand".into()),
        config_dir: config::path().and_then(|p| Some(p.parent()?.to_path_buf())),
    };
    let problems = uninstall::run(&plan);
    uninstall::done(mtm, &problems);
    app.exit(0);
}

/// macOS：把登录时自动启动的状态记进 config.toml（只是记录，以系统设置为准）
#[cfg(target_os = "macos")]
fn record_login_item(s: login_item::State) {
    let on = match s {
        login_item::State::On => true,
        login_item::State::Off | login_item::State::NeedsApproval => false,
        login_item::State::NotInstalled => return,
    };
    if let Err(e) = config::save_autostart(on) {
        warn!("can't save the open at login setting: {e:#}");
    }
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("AIRHAND_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,quinn=warn,quinn_proto=warn"));
    // 只输出到 stderr，绝不写日志文件
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Linux：收到 SIGTERM（注销/关机）、SIGINT（终端里按 Ctrl+C）、SIGHUP 时正常退出，照样清理临时目录。
///
/// 信号处理函数里只做一件事：往管道里写一个字节（异步信号安全），由单独的线程读到后通知事件循环退出。
#[cfg(target_os = "linux")]
fn exit_on_signals(app: AppHandle) {
    use std::sync::atomic::{AtomicI32, Ordering};
    static PIPE: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(_: libc::c_int) {
        let fd = PIPE.load(Ordering::Relaxed);
        if fd >= 0 {
            unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
        }
    }

    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return;
    }
    PIPE.store(fds[1], Ordering::Relaxed);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
    std::thread::spawn(move || {
        let mut b = [0u8; 1];
        loop {
            match unsafe { libc::read(fds[0], b.as_mut_ptr().cast(), 1) } {
                1 => break,
                -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {
                    continue;
                }
                _ => return,
            }
        }
        info!("received an exit signal");
        app.exit(0);
    });
}

pub(crate) fn enable_dpi_awareness() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        // 清单中已声明；这里再设置一次以防万一（已设置时会返回错误，忽略即可）
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}
