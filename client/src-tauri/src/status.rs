//! 全局运行状态（被控端、主窗口开没开），托盘菜单和主窗口的"本机"据此刷新（主窗口看的是 [`HostView`]）。
//!
//! 被控端和控制端不互斥：被控端一直运行（本进程里，或者 Windows 安装版的系统服务里），打开主窗口时本机照样能被控制。

use std::sync::Arc;

use airhand_link::ServerState;
use airhand_link::host::terminal::LocalTerm;
use airhand_proto::signal::Peer;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppStatus {
    /// 控制台开着：控制端服务（控制台的身份）在运行。和被控端无关，被控端一直运行
    pub console: bool,
    /// 被控端
    pub host: HostStatus,
    /// Windows 安装版：被控端运行在系统服务里（见 [`crate::winsvc`]）；被控端在本进程里运行时为 `None`
    pub service: Option<ServiceStatus>,
    /// Windows 仅为当前用户安装（见 `winsvc::user`）：登录时自动启动打开了没有。
    /// 为所有用户安装、调试构建直接运行时为 `None`
    #[cfg(windows)]
    pub user_autostart: Option<bool>,
    /// macOS：登录时自动启动（见 [`crate::login_item`]）。不是从 App 运行（开发时直接运行可执行文件）、
    /// 或者还没查到时为 `None`
    #[cfg(target_os = "macos")]
    pub(crate) login_item: Option<crate::login_item::State>,
    /// 自动更新（见 [`crate::update`]）：托盘菜单和控制台的设置里显示
    pub update: crate::update::UpdateStatus,
}

/// 被控端的状态。Windows 安装版由系统服务里的被控端经命名管道发给托盘（见 `winsvc::ipc`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStatus {
    pub server: ServerState,
    /// 控制码（已连接时有效）
    pub code: Option<u32>,
    /// 正在控制本机的控制端
    pub controllers: Vec<Controller>,
    /// 配对码（6 位数字，见 `airhand_proto::handshake` 的"配对"）。`None`：还不知道（被控端还没启动、托盘还没连上服务里的被控端）
    #[serde(default)]
    pub pairing: Option<String>,
    /// 有人多次输错配对码，配对暂停了：本机用户换一个配对码才恢复
    #[serde(default)]
    pub pairing_locked: bool,
    /// 配对过的控制端有几个
    #[serde(default)]
    pub paired: usize,
    /// 远程控制结束后锁屏（托盘菜单里切换，见 `host::ending`）。`None`：还不知道（被控端还没启动、
    /// 托盘还没连上服务里的被控端、服务里的被控端是旧版本），托盘里不显示这一项
    #[serde(default)]
    pub lock_on_end: Option<bool>,
    /// 不自动睡眠（macOS，菜单栏图标的菜单里切换，见 `host::power`）。`None`：这个平台没有这一项（Windows、Linux）、
    /// 被控端还没启动，菜单里不显示这一项
    #[serde(default)]
    pub prevent_sleep: Option<bool>,
    /// 允许远程终端（托盘菜单里切换，见 `host::terminal`）。`None`：还不知道（被控端还没启动、托盘还没连上服务里的
    /// 被控端、服务里的被控端是旧版本），托盘里不显示这一项
    #[serde(default)]
    pub remote_terminal: Option<bool>,
    #[serde(default)]
    pub view_only: Option<bool>,
    /// 本机仍在运行的终端（包含没有控制端连着的）。不包含输出和接回凭证。
    #[serde(default)]
    pub terminals: Vec<LocalTerm>,
    /// Windows 被控端的 USB 键鼠偏好。其他平台、旧版服务没有此设置。
    #[serde(default)]
    pub usb_keyboard_mouse: Option<bool>,
    /// Windows 虚拟显示器选卡。None：不可用或旧版被控端；空字符串：自动选择。
    #[serde(default)]
    pub virtual_display_gpu: Option<String>,
    /// Windows、macOS：被控端的防窥策略，Windows 还可选择防窥方式。
    #[serde(default)]
    pub privacy_settings: Option<PrivacySettings>,
    /// Windows：远程声音里不包括的程序（设置 → 本机，见 `host::audio::exclude`）。`None`：这个系统不能排除、
    /// 旧版服务、被控端还没启动，设置里不显示这一项
    #[serde(default)]
    pub audio_exclude: Option<AudioExclude>,
    /// Windows：允许语音通话（设置 → 本机，见 `host::call`）。`None`：这个平台不能通话、旧版服务、被控端还没启动，
    /// 设置里不显示这一项
    #[serde(default)]
    pub voice_call: Option<bool>,
    /// Windows：当前正在进行的语音通话状态（被控端浮窗和主窗口"本机"卡片显示）
    #[serde(default)]
    pub call: Option<HostCall>,
    /// Windows：被控端语音通话的音量与设备偏好（设置 → 本机和浮窗里修改）
    #[serde(default)]
    pub call_prefs: Option<HostCallPrefs>,
}

/// 正在进行的语音通话（被控端视角）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCall {
    pub session_id: u64,
    pub peer_name: String,
    /// 接通时刻的 UNIX 毫秒时间戳
    pub started_at_ms: u64,
    #[serde(default)]
    pub mic_muted: bool,
    #[serde(default)]
    pub mic_error: Option<String>,
    #[serde(default)]
    pub speaker_error: Option<String>,
}

/// 被控端语音通话的播放音量与设备偏好
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCallPrefs {
    /// 被控端听到的控制端说话音量（百分比 0–200，默认 100）
    #[serde(default = "default_volume")]
    pub speaker_volume: u8,
    /// 选定的录音设备 WASAPI ID；`None` 表示跟随系统默认
    #[serde(default)]
    pub mic_device: Option<String>,
    /// 选定的播放设备 WASAPI ID；`None` 表示跟随系统默认
    #[serde(default)]
    pub speaker_device: Option<String>,
}

fn default_volume() -> u8 {
    100
}

impl Default for HostCallPrefs {
    fn default() -> Self {
        Self {
            speaker_volume: 100,
            mic_device: None,
            speaker_device: None,
        }
    }
}

/// 远程声音里不包括哪个程序
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioExclude {
    /// 程序的文件名（例如 `QQ.exe`）；`None`：都包括
    pub app: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacySettings {
    /// 旧版 Windows 服务只支持更换防窥方式。
    #[serde(default)]
    pub policy: Option<crate::config::PrivacyPolicy>,
    /// `None`：这个系统不能选择隐私屏保。
    pub saver: Option<bool>,
    /// 旧版服务没有这项，不能让托盘显示它无法保存的选项。
    #[serde(default, rename = "saverUsb")]
    pub saver_usb: Option<bool>,
    pub image: bool,
    /// 更换图片后 `image` 仍为 true，设置页也要知道保存的结果。图片本身不放进状态。
    pub revision: u32,
    pub failed: bool,
}

impl Default for HostStatus {
    fn default() -> Self {
        Self {
            server: ServerState::Connecting,
            code: None,
            controllers: Vec::new(),
            pairing: None,
            pairing_locked: false,
            paired: 0,
            lock_on_end: None,
            prevent_sleep: None,
            remote_terminal: None,
            view_only: None,
            terminals: Vec::new(),
            usb_keyboard_mouse: None,
            virtual_display_gpu: None,
            privacy_settings: None,
            audio_exclude: None,
            voice_call: None,
            call: None,
            call_prefs: None,
        }
    }
}

/// Windows 安装版：系统服务里的被控端
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceStatus {
    /// 托盘连上了服务里的被控端（没连上时 [`AppStatus::host`] 没有意义）
    pub connected: bool,
    /// 服务在运行（没连上的话：被控端正在启动，或者在另一个用户的会话里）
    pub running: bool,
    /// 本会话不是控制台会话：被控端在屏幕前的另一个用户那里运行（快速切换用户、远程桌面）
    pub elsewhere: bool,
    /// 开机自动启动
    pub autostart: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Controller {
    pub session_id: u64,
    pub peer: Peer,
    /// 端到端握手之后才有：安全码（控制端显示的是同一个，见 `airhand_proto::handshake`）
    #[serde(default)]
    pub safety: Option<String>,
    /// 开的是远程终端（不看画面，见 `host::terminal`）
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub application: bool,
    #[serde(default)]
    pub extension: bool,
    #[serde(default)]
    pub view_only: bool,
    /// 控制端在握手里报的系统名称（例如 "macOS 15.3.1"、"Android 15"），旧版服务不传
    #[serde(default)]
    pub os: String,
}

pub type StatusHub = Arc<watch::Sender<AppStatus>>;

pub fn new_hub() -> StatusHub {
    Arc::new(watch::Sender::new(AppStatus::default()))
}

// ───────────────────────────── 主窗口的"本机" ─────────────────────────────

/// 主窗口里"本机"那一块（主页的控制码、配对码、谁在控制本机，设置里本机的选项）显示的。
/// 主窗口打开时取一次（`host_state` 命令），之后有变化时发 `host-changed` 事件（见 `crate::run`）。
/// 和界面之间的 JSON 是 camelCase（见 `client/src/lib/api.ts` 的 `HostState`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    /// 本机有被控端（调试构建只当控制端时没有：主窗口里不显示"本机"）
    pub available: bool,
    /// 被控端在不在运行：`running`；Windows 安装版的服务没在运行 `stopped`、正在启动 `starting`、
    /// 在屏幕前的另一个用户那里运行 `elsewhere`（这三种时下面的状态没有意义）
    pub runtime: &'static str,
    pub server: ServerState,
    /// 控制码（6 位数字，连上服务器时才有）
    pub code: Option<String>,
    pub pairing: Option<String>,
    pub pairing_locked: bool,
    pub paired: usize,
    pub controllers: Vec<ControllerView>,
    /// 开机 / 登录时自动启动。`None`：这里没有这一项（Linux、调试构建）
    pub autostart: Option<AutostartView>,
    pub lock_on_end: Option<bool>,
    pub remote_terminal: Option<bool>,
    pub view_only: Option<bool>,
    #[cfg(target_os = "linux")]
    pub wayland_mode: Option<crate::config::wayland::Mode>,
    pub terminals: Vec<LocalTerm>,
    pub usb_keyboard_mouse: Option<bool>,
    pub virtual_display_gpu: Option<String>,
    pub privacy_settings: Option<PrivacySettings>,
    pub audio_exclude: Option<AudioExclude>,
    pub voice_call: Option<bool>,
    pub call: Option<HostCall>,
    pub call_prefs: Option<HostCallPrefs>,
    pub prevent_sleep: Option<bool>,
    /// macOS：远程控制时暂停隔空投送
    pub pause_awdl: Option<AwdlView>,
    /// macOS：还没授予的权限（都授予了、不是 macOS 时为 `None`）
    pub permissions: Option<Permissions>,
    /// Windows：被标记成了 Windows To Go，用不了硬件编码
    pub windows_to_go: bool,
    /// Windows：仅为当前用户安装（不能控制锁屏和 UAC）
    pub user_install: bool,
    /// macOS：可以在设置或托盘菜单里卸载（是从 App 运行的）
    pub can_uninstall: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControllerView {
    pub id: u64,
    pub name: String,
    /// 控制端的系统名称，界面据此显示系统标志；不知道时为空
    pub os: String,
    pub ip: String,
    pub safety: Option<String>,
    pub terminal: bool,
    pub application: bool,
    pub extension: bool,
    pub view_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutostartView {
    pub on: bool,
    /// 能不能切换（Windows 安装版没连上服务里的被控端时不能；macOS 不在"应用程序"文件夹里时不能）
    pub enabled: bool,
    /// macOS：`notInstalled`（先拖进"应用程序"文件夹）、`needsApproval`（要在系统设置里允许）
    pub note: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AwdlView {
    pub on: bool,
    /// 正在安装组件（等用户输入管理员密码）
    pub busy: bool,
    /// 正暂停着
    pub paused: bool,
    /// 打开着却没做成：`missing`（组件不见了）、`outdated`（要更新）、`failed`（没能暂停），点一下重新安装
    pub problem: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    /// 缺"屏幕与系统录音"
    pub screen: bool,
    /// 缺"辅助功能"
    pub input: bool,
}

impl HostView {
    /// `hosting`：本机有被控端（本进程里的，或者 Windows 安装版服务里的）
    pub fn of(st: &AppStatus, hosting: bool) -> Self {
        let h = &st.host;
        let runtime = match st.service {
            Some(s) if s.connected => "running",
            Some(s) if !s.running => "stopped",
            Some(s) if s.elsewhere => "elsewhere",
            Some(_) => "starting",
            None => "running",
        };
        let code = match (&h.server, h.code) {
            (ServerState::Connected, Some(c)) => Some(format!("{c:06}")),
            _ => None,
        };
        Self {
            available: hosting,
            runtime,
            server: h.server.clone(),
            code,
            pairing: h.pairing.clone(),
            pairing_locked: h.pairing_locked,
            paired: h.paired,
            controllers: h
                .controllers
                .iter()
                .map(|c| ControllerView {
                    id: c.session_id,
                    name: c.peer.name.clone(),
                    os: c.os.clone(),
                    ip: c.peer.ip.to_string(),
                    safety: c.safety.clone(),
                    terminal: c.terminal,
                    application: c.application,
                    extension: c.extension,
                    view_only: c.view_only,
                })
                .collect(),
            autostart: autostart(st),
            lock_on_end: h.lock_on_end,
            remote_terminal: h.remote_terminal,
            view_only: h.view_only,
            #[cfg(target_os = "linux")]
            wayland_mode: (hosting && crate::host::wayland::active())
                .then(crate::config::wayland::current),
            terminals: h.terminals.clone(),
            usb_keyboard_mouse: h.usb_keyboard_mouse,
            virtual_display_gpu: h.virtual_display_gpu.clone(),
            privacy_settings: h.privacy_settings,
            audio_exclude: h.audio_exclude.clone(),
            voice_call: h.voice_call,
            call: h.call.clone(),
            call_prefs: h.call_prefs.clone(),
            prevent_sleep: h.prevent_sleep,
            pause_awdl: awdl(),
            permissions: permissions(hosting),
            windows_to_go: windows_to_go(),
            user_install: user_install(st),
            can_uninstall: can_uninstall(),
        }
    }
}

#[cfg(windows)]
fn autostart(st: &AppStatus) -> Option<AutostartView> {
    if let Some(on) = st.user_autostart {
        return Some(AutostartView {
            on,
            enabled: true,
            note: None,
        });
    }
    st.service.map(|s| AutostartView {
        on: s.autostart,
        enabled: s.connected,
        note: None,
    })
}

#[cfg(target_os = "macos")]
fn autostart(st: &AppStatus) -> Option<AutostartView> {
    use crate::login_item::State;
    st.login_item.map(|s| AutostartView {
        on: s == State::On,
        enabled: s != State::NotInstalled,
        note: match s {
            State::NotInstalled => Some("notInstalled"),
            State::NeedsApproval => Some("needsApproval"),
            State::On | State::Off => None,
        },
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn autostart(_: &AppStatus) -> Option<AutostartView> {
    None
}

#[cfg(target_os = "macos")]
pub(crate) fn awdl() -> Option<AwdlView> {
    use crate::awdl::Installed;
    let v = crate::awdl::view();
    let problem = match (v.installed, &v.error) {
        _ if !v.enabled || v.busy => None,
        (Installed::No, _) => Some("missing"),
        (Installed::Outdated, _) => Some("outdated"),
        (Installed::Yes, Some(_)) => Some("failed"),
        (Installed::Yes, None) => None,
    };
    Some(AwdlView {
        on: v.enabled,
        busy: v.busy,
        paused: v.paused,
        problem,
    })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn awdl() -> Option<AwdlView> {
    None
}

#[cfg(target_os = "macos")]
fn permissions(hosting: bool) -> Option<Permissions> {
    if !hosting {
        return None;
    }
    let p = crate::host::macos::permissions();
    (!p.screen || !p.input).then_some(Permissions {
        screen: !p.screen,
        input: !p.input,
    })
}

#[cfg(not(target_os = "macos"))]
fn permissions(_: bool) -> Option<Permissions> {
    None
}

#[cfg(windows)]
fn windows_to_go() -> bool {
    crate::host::encoder::windows_to_go()
}

#[cfg(not(windows))]
fn windows_to_go() -> bool {
    false
}

#[cfg(windows)]
fn user_install(st: &AppStatus) -> bool {
    st.user_autostart.is_some()
}

#[cfg(not(windows))]
fn user_install(_: &AppStatus) -> bool {
    false
}

#[cfg(target_os = "macos")]
pub(crate) fn can_uninstall() -> bool {
    crate::login_item::bundle().is_some()
}

#[cfg(not(target_os = "macos"))]
fn can_uninstall() -> bool {
    false
}
