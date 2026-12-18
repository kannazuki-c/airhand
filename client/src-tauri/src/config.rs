//! 配置。
//!
//! * 中转服务器地址和证书指纹的**默认值编译进程序**：构建时用环境变量覆盖，或者修改下面的默认值：
//!
//!   ```powershell
//!   $env:AIRHAND_SERVER="relay.example.com:4433"
//!   $env:AIRHAND_SERVER_FP="<服务器日志中打印的证书 SHA-256 指纹>"
//!   npm run tauri build
//!   ```
//!
//! * **配置文件 `config.toml`**（见 [`Settings`]）：服务器地址和指纹可以手动改，也可以在控制台里改（[`set_server`]，
//!   马上生效：被控端和控制台用新的设置重新连接，见 [`watch_link`]）；还保存着服务器分配的控制码
//!   （固定不变，见 `airhand_proto::signal` 的"固定控制码"）、控制台的"我的设备"（见 [`crate::devices`]），
//!   Windows 上还有开机自动启动（macOS 上是登录时自动启动的记录，见 [`autostart_default_pending`]），
//!   托盘菜单、控制台里选的界面语言（`language`，见 [`crate::i18n`]），托盘菜单里切换的结束远程后锁屏（`lock_on_end`）、允许远程终端（`remote_terminal`）、不自动睡眠（`prevent_sleep`，macOS）、远程控制时暂停隔空投送（`pause_awdl`，macOS），
//!   托盘菜单、控制台里选的更新通道和要不要自动检查更新（`update_channel`、`check_updates`，见 [`crate::update`]）。所有数据都只在这一个文件里。位置（见 [`path`]）：
//!   * Windows：程序所在目录（安装目录）。为所有用户安装时文件由系统服务里的被控端维护（见 [`crate::winsvc`]），
//!     托盘进程没有写权限，控制台保存设备时经命名管道交给它写；仅为当前用户安装时（见 `crate::winsvc::user`）
//!     安装目录在用户自己的目录里，由托盘进程维护；
//!   * macOS：`~/Library/Application Support/app.airhand.client/`；Linux：`~/.config/airhand/`。只有本账户能读写（600）。
//! * 文件由 Airhand 维护，手动修改的内容和注释都会保留；手动改了设置要重新启动 Airhand 才生效。
//! * 文件不存在时（第一次运行、被删掉了）按默认配置重新生成：启动时检查一次，运行中每隔几秒检查一次（[`keep_file`]），
//!   控制码、服务器设置、开机自动启动、界面语言、我的设备、记下的服务器指纹从删掉之前的内容接着用，不会丢。
//! * 没有设置服务器证书指纹时，第一次连上服务器时记下它的指纹（`[server_trust]`，见 [`FileTrust`]），
//!   之后证书变了就拒绝连接。
//! * 端到端加密（见 `airhand_proto::handshake`）：本机作为被控端的身份密钥和配对码（`[host]`）、配对过的控制端
//!   （`[[paired]]`）、控制台的身份密钥（`[controller]`，Windows 上每个账户一把），也都在这个文件里，
//!   密钥和配对码加密保存（见 [`secret`]）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use airhand_link::LinkConfig;
use airhand_link::net::{MemoryTrust, Trust, TrustStore, format_fingerprint, parse_fingerprint};
use airhand_link::secure::Identity;
use airhand_proto::signal::Reclaim;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use toml_edit::{DocumentMut, Item};
use tracing::{error, info, warn};

use crate::i18n::Lang;

pub mod relays;

#[cfg(target_os = "linux")]
pub mod wayland;

/// 编译进程序的中转服务器地址 `host:port`（UDP），`config.toml` 里没有设置时使用。
pub const DEFAULT_SERVER: &str = match option_env!("AIRHAND_SERVER") {
    Some(v) => v,
    None => "127.0.0.1:4433",
};

/// 编译进程序的服务器证书 SHA-256 指纹（64 位十六进制，允许用 `:` 或空白分隔），`config.toml` 里没有设置时使用。
///
/// * 非空：严格校验，指纹不符直接拒绝连接（防中间人）。
/// * 为空：第一次连上服务器时记下它的指纹（`[server_trust]`），之后只认它。
pub const DEFAULT_SERVER_FP: &str = match option_env!("AIRHAND_SERVER_FP") {
    Some(v) => v,
    None => "",
};

// 指纹写错了在编译时就报错，而不是等到运行时连不上服务器（规则与 airhand_link::net::parse_fingerprint 相同）
const _: () = assert!(
    fingerprint_is_valid(DEFAULT_SERVER_FP),
    "AIRHAND_SERVER_FP must be the 64 hex digit fingerprint printed in the server log (`:` and spaces are allowed)"
);

const fn fingerprint_is_valid(s: &str) -> bool {
    let b = s.as_bytes();
    let (mut i, mut digits) = (0, 0);
    while i < b.len() {
        if b[i].is_ascii_hexdigit() {
            digits += 1;
        } else if !(b[i] == b':' || b[i].is_ascii_whitespace()) {
            return false;
        }
        i += 1;
    }
    digits == 0 || digits == 64
}

/// 产品版本
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 配置文件名
#[cfg_attr(test, allow(dead_code))]
pub const FILE_NAME: &str = "config.toml";

/// 与 tauri.conf.json 的 `identifier` 相同：macOS 上配置目录以它命名（Apple 的建议）
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const BUNDLE_ID: &str = "app.airhand.client";

/// 卸载中（见 [`freeze`]）：不再写配置文件，删掉了也不再重新生成
static FROZEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 运行中多久检查一次配置文件还在不在
const KEEP_CHECK: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(3)
};

/// Linux 硬件编码器选择（`hw_encoder`，`config.toml` 可选，也可用环境变量 `AIRHAND_HW_ENCODER` 覆盖）。
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HwEncoderPref {
    /// 自动：优先选正在驱动已连接显示器的那一侧显卡（VA-API / NVENC），缺失时按策略回退
    #[default]
    Auto,
    /// 只使用 VA-API（Intel / AMD）
    Vaapi,
    /// 只使用 NVIDIA NVENC
    Nvenc,
    /// 禁用硬件编码，只使用 OpenH264 软件编码
    Software,
}

#[cfg(target_os = "linux")]
impl HwEncoderPref {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "vaapi" => Some(Self::Vaapi),
            "nvenc" => Some(Self::Nvenc),
            "software" | "cpu" | "off" => Some(Self::Software),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Vaapi => "vaapi",
            Self::Nvenc => "nvenc",
            Self::Software => "software",
        }
    }
}

/// 防窥策略。保留旧版的权限开关：即使同时写了自动开启，禁止也优先。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrivacyPolicy {
    Disabled,
    #[default]
    Manual,
    Automatic,
}

impl PrivacyPolicy {
    fn from_doc(doc: &DocumentMut) -> Self {
        if doc.get("privacy_mode").and_then(Item::as_bool) == Some(false) {
            Self::Disabled
        } else if doc.get("privacy_on_start").and_then(Item::as_bool) == Some(true) {
            Self::Automatic
        } else {
            Self::Manual
        }
    }
}

/// 控制端的音频偏好（远程总音量、通话对方人声音量、麦克风与播放设备）。
/// 桌面控制台用临时目录，关窗 localStorage 会清掉，因此存进 config.toml。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControllerAudioPrefs {
    /// 控制端听到的远程总音量（百分比 0–200，默认 100）
    #[serde(default = "default_audio_pct")]
    pub volume: u8,
    /// 通话时对方人声的混音增益（百分比 0–200，默认 100）
    #[serde(default = "default_audio_pct")]
    pub call_voice_volume: u8,
    /// 控制端麦克风设备 ID（WebView enumerateDevices 的 deviceId）；None 表示跟随系统默认
    #[serde(default)]
    pub mic_device: Option<String>,
    /// 控制端播放设备 ID（setSinkId 的 deviceId）；None 表示跟随系统默认
    #[serde(default)]
    pub speaker_device: Option<String>,
}

fn default_audio_pct() -> u8 {
    100
}

impl Default for ControllerAudioPrefs {
    fn default() -> Self {
        Self {
            volume: 100,
            call_voice_volume: 100,
            mic_device: None,
            speaker_device: None,
        }
    }
}

impl ControllerAudioPrefs {
    pub fn sanitized(mut self) -> Self {
        self.volume = self.volume.min(200);
        self.call_voice_volume = self.call_voice_volume.min(200);
        self.mic_device = clean_device_id(self.mic_device);
        self.speaker_device = clean_device_id(self.speaker_device);
        self
    }
}

pub fn clean_device_id(id: Option<String>) -> Option<String> {
    id.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
}

/// 进程启动时读到的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 中转服务器地址（`server`）。控制台里改了之后以 [`link`] 为准
    pub server: String,
    /// 中转服务器证书指纹（`server_fp`），空字符串表示第一次连接时记下（见 [`FileTrust`]）。同上
    pub server_fp: String,
    /// 开机自动启动（`autostart`，Windows 安装版）。macOS 上以系统设置为准，这一项只是记录（见 [`autostart_default_pending`]）
    pub autostart: bool,
    /// 界面语言（`language`）：主窗口的设置里选过的。`None`：没选过，跟随系统语言
    pub language: Option<Lang>,
    /// 主窗口的外观（`theme`）：跟随系统（默认）/ 浅色 / 深色。模板里没有它：在主窗口的设置里切换时写入（[`save_theme`]）
    pub theme: crate::theme::Theme,
    /// 主窗口的主题色（`accent`）：`"none"` 或 `#rrggbb`。`None`：没选过，界面用默认色。模板里没有它：
    /// 在主窗口的设置里切换时写入（[`save_look`]）
    pub accent: Option<String>,
    /// 首页背景（`backdrop`）：`"plain"` / `"waves"` / `"glow"`。`None`：没选过，纯色。同上
    pub backdrop: Option<String>,
    /// 控制端在远程画面上自行绘制光标，默认用系统指针。
    pub software_cursor: bool,
    /// Windows 被控端是否接入虚拟 USB 键鼠。关闭时只用 SendInput，不影响手柄和麦克风。
    #[cfg(windows)]
    pub usb_keyboard_mouse: bool,
    /// 防窥权限和连接时的默认行为，运行中以 `host::virtual_display` 为准。
    pub privacy_policy: PrivacyPolicy,
    /// Windows：用屏保遮住原桌面，不切换到虚拟显示器。和是否允许防窥是两件事。
    #[cfg(windows)]
    pub privacy_saver: bool,
    /// 仅隐私屏保：允许 USB HID 就绪时放开本机键鼠。必须在被控端明确选择。
    #[cfg(windows)]
    pub privacy_saver_usb: bool,
    /// Windows 虚拟显示器的渲染显卡（DXGI 名称）。之后在设置 → 本机里改了以 `host::virtual_display::gpu` 为准
    #[cfg(windows)]
    pub virtual_display_gpu: Option<String>,
    /// 远程声音里不包括的程序（`audio_exclude`，文件名，例如 `QQ.exe`；Windows 被控端，见 `host::audio::exclude`）。
    /// 模板里没有它：在设置 → 本机里选时写入
    #[cfg(windows)]
    pub audio_exclude: Option<String>,
    /// 允许语音通话（`voice_call`，Windows 被控端，见 `host::call`）：通话时要录这台电脑的麦克风，默认不允许。
    /// 模板里没有它：在设置 → 本机里切换时写入（[`save_voice_call`]，马上生效）
    #[cfg(windows)]
    pub voice_call: bool,
    /// 被控端语音通话的音量与设备偏好（`voice_call_speaker_volume`、`voice_call_mic_device`、`voice_call_speaker_device`）
    #[cfg(windows)]
    pub voice_call_prefs: crate::status::HostCallPrefs,
    /// 控制端音频偏好（`ctrl_audio_volume`、`ctrl_call_voice_volume`、`ctrl_mic_device`、`ctrl_speaker_device`）
    pub controller_audio: ControllerAudioPrefs,
    /// 远程控制结束后锁屏（`lock_on_end`，被控端，见 `host::ending`）。模板里没有它：在设置 → 本机里切换时写入
    /// （[`save_lock_on_end`]，马上生效，不用重新启动）
    pub lock_on_end: bool,
    /// 允许远程终端（`remote_terminal`，被控端，见 `host::terminal`）。模板里没有它：在托盘菜单里切换时写入
    /// （[`save_remote_terminal`]，马上生效）
    pub remote_terminal: bool,
    /// 本机仅允许观看。优先于远程终端等单项授权。
    pub host_view_only: bool,
    /// 远程终端里跑什么 shell（`terminal_shell`，模板里没有它）：Windows 是一整条命令行（例如
    /// `"C:\Program Files\Git\bin\bash.exe" --login -i`），macOS / Linux 是 shell 的路径。没写：用登录的用户平时用的
    pub terminal_shell: Option<String>,
    /// 不自动睡眠（`prevent_sleep`，macOS 被控端，见 `host::power`）。模板里没有它：在菜单栏图标的菜单里切换时写入
    /// （[`save_prevent_sleep`]，马上生效，不用重新启动）
    pub prevent_sleep: bool,
    /// 远程控制时暂停隔空投送（`pause_awdl`，macOS，见 `awdl`）。模板里没有它：在菜单栏图标的菜单里切换时写入
    /// （[`save_pause_awdl`]，马上生效，不用重新启动）
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub pause_awdl: bool,
    /// 更新通道（`update_channel`，见 [`crate::update`]）：正式版（默认）或者预发布版。模板里没有它：在托盘菜单、
    /// 控制台里切换时写入（[`save_update`]，马上生效）
    pub update_channel: crate::update::Channel,
    /// 自动检查更新（`check_updates`）。同上
    pub check_updates: bool,
    #[cfg(target_os = "linux")]
    pub wayland_mode: wayland::Mode,
    /// Linux 硬件编码后端偏好（`hw_encoder`，模板里没有它：默认 `"auto"`）
    #[cfg(target_os = "linux")]
    pub hw_encoder: HwEncoderPref,
    /// Linux VA-API 指定渲染节点路径（`vaapi_device`，例如 `"/dev/dri/renderD128"`，模板里没有它）
    #[cfg(target_os = "linux")]
    pub vaapi_device: Option<String>,
    /// 服务器分配的控制码和加密过的密钥（`[code]`），用 [`Settings::code`] 解开
    saved_code: Option<(i64, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.to_string(),
            server_fp: DEFAULT_SERVER_FP.to_string(),
            autostart: true,
            language: None,
            theme: crate::theme::Theme::System,
            accent: None,
            backdrop: None,
            software_cursor: false,
            #[cfg(windows)]
            usb_keyboard_mouse: true,
            privacy_policy: PrivacyPolicy::Manual,
            #[cfg(windows)]
            privacy_saver: crate::host::virtual_display::saver::supported(),
            #[cfg(windows)]
            privacy_saver_usb: false,
            #[cfg(windows)]
            virtual_display_gpu: None,
            #[cfg(windows)]
            audio_exclude: None,
            #[cfg(windows)]
            voice_call: false,
            #[cfg(windows)]
            voice_call_prefs: crate::status::HostCallPrefs::default(),
            controller_audio: ControllerAudioPrefs::default(),
            lock_on_end: false,
            remote_terminal: true,
            host_view_only: false,
            terminal_shell: None,
            prevent_sleep: false,
            pause_awdl: false,
            update_channel: crate::update::Channel::Stable,
            check_updates: true,
            #[cfg(target_os = "linux")]
            wayland_mode: wayland::Mode::default(),
            #[cfg(target_os = "linux")]
            hw_encoder: HwEncoderPref::Auto,
            #[cfg(target_os = "linux")]
            vaapi_device: None,
            saved_code: None,
        }
    }
}

impl Settings {
    /// 保存的控制码和取回它用的密钥。密钥只有保存它的账户（安装版是服务里的被控端，SYSTEM）解得开，
    /// 解不开（例如配置文件是从别的电脑拷来的）时返回 `None`：让服务器重新分配一个
    pub fn code(&self) -> Option<Reclaim> {
        let (code, secret) = self.saved_code.as_ref()?;
        match (u32::try_from(*code), secret::open(secret)) {
            (Ok(code), Ok(secret)) => Some(Reclaim { code, secret }),
            (_, Err(e)) => {
                warn!("can't use the saved control code ({e:#}), getting a new one");
                None
            }
            _ => {
                warn!("invalid saved control code {code}, getting a new one");
                None
            }
        }
    }
}

/// 配置文件的路径：
/// * Windows：程序所在目录（安装目录）下的 `config.toml`。为所有用户安装时被控端（系统服务）和所有账户共用，
///   仅为当前用户安装时只有这个用户用；
/// * macOS：`~/Library/Application Support/app.airhand.client/config.toml`（Apple 的建议：
///   Application Support 下以 bundle ID 命名的目录）；
/// * Linux：`$XDG_CONFIG_HOME/airhand/config.toml`，默认 `~/.config/airhand/config.toml`（XDG 基础目录规范）。
///
/// 找不到用户目录时（极少见）返回 `None`：这次运行不保存任何东西
pub fn path() -> Option<PathBuf> {
    #[cfg(all(windows, not(test)))]
    {
        let exe = std::env::current_exe().ok()?;
        Some(exe.parent()?.join(FILE_NAME))
    }
    #[cfg(all(not(windows), not(test)))]
    {
        let base = dirs::config_dir()?;
        #[cfg(target_os = "macos")]
        let dir = base.join(BUNDLE_ID);
        #[cfg(not(target_os = "macos"))]
        let dir = base.join("airhand");
        Some(dir.join(FILE_NAME))
    }
    // 测试默认不读写配置文件（每次都是新的控制码）；测试配置文件本身时在那个测试的线程里指定一个临时路径
    #[cfg(test)]
    TEST_PATH.with(|p| p.borrow().clone())
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
/// 测试结束时让 [`keep_file`] 的线程退出
#[cfg(test)]
static STOP_KEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 配置文件现在的内容（不存在、读不了时为 `None`）
pub fn read_text() -> Option<String> {
    std::fs::read_to_string(path()?).ok()
}

/// 控制码会不会保存下来（有配置文件）：保存的话，注册时请服务器一直为它保留（`Register::keep`）
pub fn persistent() -> bool {
    path().is_some()
}

/// 进程启动时读到的配置（之后的修改，例如更换控制码，由各自的模块记在内存里）。
///
/// 第一次用到界面语言时也会读它（[`crate::i18n::current`]），所以读配置时不能用 `tr!`
pub fn settings() -> &'static Settings {
    static SETTINGS: LazyLock<Settings> = LazyLock::new(|| {
        let Some(path) = path() else {
            return Settings::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => parse(&text).unwrap_or_else(|e| {
                error!("{}: {e:#}; using the defaults", path.display());
                Settings::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => {
                error!("can't read {}: {e}; using the defaults", path.display());
                Settings::default()
            }
        }
    });
    &SETTINGS
}

pub fn configured_server(doc: &DocumentMut) -> &str {
    doc.get("server")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SERVER)
}

fn parse(text: &str) -> Result<Settings> {
    let doc: DocumentMut = text.parse()?;
    let mut s = Settings {
        server: configured_server(&doc).to_owned(),
        ..Settings::default()
    };
    if let Some(v) = doc.get("server_fp").and_then(|v| v.as_str()) {
        s.server_fp = v.to_string();
    }
    if let Some(v) = doc.get("autostart").and_then(|v| v.as_bool()) {
        s.autostart = v;
    }
    #[cfg(windows)]
    if let Some(v) = doc.get("usb_keyboard_mouse").and_then(Item::as_bool) {
        s.usb_keyboard_mouse = v;
    }
    s.privacy_policy = PrivacyPolicy::from_doc(&doc);
    #[cfg(windows)]
    if let Some(v) = doc.get("privacy_saver").and_then(Item::as_bool) {
        s.privacy_saver = v;
    }
    #[cfg(windows)]
    if let Some(v) = doc.get("privacy_saver_usb").and_then(Item::as_bool) {
        s.privacy_saver_usb = v;
    }
    #[cfg(windows)]
    if let Some(v) = doc.get("virtual_display_gpu").and_then(Item::as_str)
        && !v.trim().is_empty()
    {
        s.virtual_display_gpu = Some(v.trim().to_string());
    }
    #[cfg(windows)]
    if let Some(v) = doc.get("audio_exclude").and_then(Item::as_str) {
        if crate::host::audio::exclude::valid(v) {
            s.audio_exclude = Some(v.trim().to_string());
        } else {
            warn!("config.toml: audio_exclude {v:?} isn't a program file name, ignoring it");
        }
    }
    #[cfg(windows)]
    if let Some(v) = doc.get("voice_call").and_then(|v| v.as_bool()) {
        s.voice_call = v;
    }
    #[cfg(windows)]
    {
        if let Some(v) = doc
            .get("voice_call_speaker_volume")
            .and_then(Item::as_integer)
            && (0..=200).contains(&v)
        {
            s.voice_call_prefs.speaker_volume = v as u8;
        }
        if let Some(v) = doc.get("voice_call_mic_device").and_then(Item::as_str) {
            s.voice_call_prefs.mic_device = clean_device_id(Some(v.to_string()));
        }
        if let Some(v) = doc.get("voice_call_speaker_device").and_then(Item::as_str) {
            s.voice_call_prefs.speaker_device = clean_device_id(Some(v.to_string()));
        }
    }
    if let Some(v) = doc.get("ctrl_audio_volume").and_then(Item::as_integer)
        && (0..=200).contains(&v)
    {
        s.controller_audio.volume = v as u8;
    }
    if let Some(v) = doc.get("ctrl_call_voice_volume").and_then(Item::as_integer)
        && (0..=200).contains(&v)
    {
        s.controller_audio.call_voice_volume = v as u8;
    }
    if let Some(v) = doc.get("ctrl_mic_device").and_then(Item::as_str) {
        s.controller_audio.mic_device = clean_device_id(Some(v.to_string()));
    }
    if let Some(v) = doc.get("ctrl_speaker_device").and_then(Item::as_str) {
        s.controller_audio.speaker_device = clean_device_id(Some(v.to_string()));
    }
    if let Some(v) = doc.get("lock_on_end").and_then(|v| v.as_bool()) {
        s.lock_on_end = v;
    }
    if let Some(v) = doc.get("remote_terminal").and_then(|v| v.as_bool()) {
        s.remote_terminal = v;
    }
    if let Some(v) = doc.get("host_view_only").and_then(Item::as_bool) {
        s.host_view_only = v;
    }
    if let Some(v) = doc.get("terminal_shell").and_then(|v| v.as_str())
        && !v.trim().is_empty()
    {
        s.terminal_shell = Some(v.trim().to_string());
    }
    if let Some(v) = doc.get("prevent_sleep").and_then(|v| v.as_bool()) {
        s.prevent_sleep = v;
    }
    if let Some(v) = doc.get("pause_awdl").and_then(|v| v.as_bool()) {
        s.pause_awdl = v;
    }
    if let Some(v) = doc.get("update_channel").and_then(|v| v.as_str()) {
        match crate::update::Channel::from_code(v) {
            Some(c) => s.update_channel = c,
            None => warn!("config.toml: unknown update_channel {v:?}, using the stable channel"),
        }
    }
    if let Some(v) = doc.get("check_updates").and_then(|v| v.as_bool()) {
        s.check_updates = v;
    }
    if let Some(v) = doc.get("language").and_then(|v| v.as_str()) {
        s.language = Lang::from_code(v);
        if s.language.is_none() {
            warn!("config.toml: unknown language {v:?}, following the system language");
        }
    }
    if let Some(v) = doc.get("theme").and_then(|v| v.as_str()) {
        match crate::theme::Theme::from_code(v) {
            Some(t) => s.theme = t,
            None => warn!("config.toml: unknown theme {v:?}, following the system"),
        }
    }
    if let Some(v) = doc.get("accent").and_then(|v| v.as_str()) {
        if crate::theme::accent_ok(v) {
            s.accent = Some(v.to_string());
        } else {
            warn!("config.toml: unknown accent {v:?}, using the default");
        }
    }
    if let Some(v) = doc.get("backdrop").and_then(|v| v.as_str()) {
        if crate::theme::backdrop_ok(v) {
            s.backdrop = Some(v.to_string());
        } else {
            warn!("config.toml: unknown backdrop {v:?}, using the plain one");
        }
    }
    if let Some(on) = doc.get("software_cursor").and_then(Item::as_bool) {
        s.software_cursor = on;
    }
    #[cfg(target_os = "linux")]
    {
        s.wayland_mode = wayland::Mode::read(&doc);
        if let Some(v) = doc.get("hw_encoder").and_then(|v| v.as_str()) {
            match HwEncoderPref::parse(v) {
                Some(p) => s.hw_encoder = p,
                None => warn!("config.toml: unknown hw_encoder {v:?}, using auto"),
            }
        }
        if let Some(v) = doc.get("vaapi_device").and_then(|v| v.as_str())
            && !v.trim().is_empty()
        {
            s.vaapi_device = Some(v.trim().to_string());
        }
    }
    if let Some(t) = doc.get("code").and_then(|v| v.as_table_like()) {
        let code = t.get("code").and_then(|v| v.as_integer());
        let secret = t.get("secret").and_then(|v| v.as_str());
        if let (Some(code), Some(secret)) = (code, secret) {
            s.saved_code = Some((code, secret.to_string()));
        }
    }
    Ok(s)
}

/// 现在用的中转服务器设置：启动时按配置文件，之后在控制台里改了就换掉（[`set_server`]、[`apply_server`]）
static LINK: LazyLock<watch::Sender<Arc<LinkConfig>>> = LazyLock::new(|| {
    let s = settings();
    watch::Sender::new(new_link(&s.server, &s.server_fp))
});

fn new_link(server: &str, fp: &str) -> Arc<LinkConfig> {
    let (name, os) = crate::sysinfo::host_identity();
    Arc::new(
        LinkConfig::new(server, fp, name.clone(), os.clone())
            .map(|l| l.with_store(Arc::new(FileTrust::default())))
            .unwrap_or_else(|e| {
                // 指纹写错了：不能因此就不校验证书。用一个不可能对得上的指纹，连接时报"证书指纹不匹配"
                error!("config.toml: invalid server_fp ({e:#}), refusing to connect");
                LinkConfig {
                    server: server.to_string(),
                    trust: Trust::Pinned([0; 32]),
                    name,
                    os,
                }
            }),
    )
}

/// 连接中转服务器用的配置：服务器地址与指纹，加上本机名称（被控端和控制端共用）。
/// 每次连接前取一次：控制台里换了服务器之后就是新的（见 [`watch_link`]）
pub fn link() -> Arc<LinkConfig> {
    LINK.borrow().clone()
}

/// 服务器设置换了的时候收到通知：被控端、控制台据此断开，用新的设置重新连接
pub fn watch_link() -> watch::Receiver<Arc<LinkConfig>> {
    LINK.subscribe()
}

/// 中转服务器的设置：地址和固定的证书指纹（控制台里改的，见 [`set_server`]）。
/// 也经命名管道在托盘和 Windows 服务里的被控端之间传（见 `winsvc::ipc`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerChoice {
    /// `host:port`（UDP）
    pub server: String,
    /// 固定的证书指纹（64 位小写十六进制）；空字符串：不固定，第一次连接时记住服务器的证书（见 [`FileTrust`]）
    pub fingerprint: String,
}

impl ServerChoice {
    /// 检查、整理用户填的：地址去掉两头的空白（规则见 [`check_server`]）；
    /// 指纹可以带 `:` 和空白、大小写都行，整理成 64 位小写十六进制
    pub fn new(server: &str, fingerprint: &str) -> Result<Self> {
        let server = server.trim();
        check_server(server)?;
        let fingerprint = parse_fingerprint(fingerprint)?
            .map(|fp| format_fingerprint(&fp))
            .unwrap_or_default();
        Ok(Self {
            server: server.to_string(),
            fingerprint,
        })
    }

    /// `link` 用的设置
    pub fn of(link: &LinkConfig) -> Self {
        Self {
            server: link.server.clone(),
            fingerprint: match &link.trust {
                Trust::Pinned(fp) => format_fingerprint(fp),
                Trust::FirstUse(_) => String::new(),
            },
        }
    }
}

/// 服务器地址要写成 `host:port`：端口 1~65535，主机名里不能有空白，IPv6 地址写在方括号里
/// （和 Android 的设置、控制台的 `validServer` 一样）
fn check_server(s: &str) -> Result<()> {
    let Some((host, port)) = s.rsplit_once(':') else {
        bail!("the server address must be host:port, got {s:?}");
    };
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("invalid server host {host:?}");
    }
    if port.is_empty()
        || !port.bytes().all(|b| b.is_ascii_digit())
        || !port.parse::<u16>().is_ok_and(|p| p != 0)
    {
        bail!("invalid server port {port:?}");
    }
    let bracketed = host.starts_with('[');
    if bracketed != host.ends_with(']') || (!bracketed && host.contains(':')) {
        bail!("write IPv6 server addresses in brackets, like [2001:db8::1]:4433");
    }
    Ok(())
}

/// 控制台的服务器设置里显示的
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    /// 仅用于控制其他设备；切换它们不会重新注册本机。
    pub relays: Vec<relays::Relay>,
    /// 现在用的地址
    pub server: String,
    /// 固定的证书指纹（64 位小写十六进制），空字符串：没有固定
    pub fingerprint: String,
    /// 没有固定指纹时，第一次连上这个服务器时记住的证书指纹（还没连上过时没有）
    pub remembered: Option<String>,
    /// 编译进程序的地址和指纹（"恢复默认"用）
    pub default_server: String,
    pub default_fingerprint: String,
}

/// 现在的服务器设置（要读配置文件里记住的证书：不在主线程、异步任务里调用）
pub fn server_config() -> ServerConfig {
    let link = link();
    let now = ServerChoice::of(&link);
    let remembered = match &link.trust {
        Trust::FirstUse(store) => store.load(&link.server).map(|fp| format_fingerprint(&fp)),
        Trust::Pinned(_) => None,
    };
    ServerConfig {
        relays: relays::current(),
        server: now.server,
        fingerprint: now.fingerprint,
        remembered,
        default_server: DEFAULT_SERVER.trim().to_string(),
        default_fingerprint: default_fingerprint(),
    }
}

/// 编译进程序的指纹，整理成 64 位小写十六进制（没有就是空字符串）
fn default_fingerprint() -> String {
    parse_fingerprint(DEFAULT_SERVER_FP)
        .ok()
        .flatten()
        .map(|fp| format_fingerprint(&fp))
        .unwrap_or_default()
}

/// 换中转服务器的设置（控制台里改的）：先写进配置文件，写进去了再换（写不进去就不换，不然重新启动之后又变回去），
/// 本进程里的被控端和控制台随之用新的设置重新连接（见 [`watch_link`]）。要写文件：不在主线程、异步任务里调用
pub fn set_server(c: &ServerChoice) -> Result<()> {
    if relays::contains(&relays::current(), &c.server) {
        bail!("duplicate relay server");
    }
    let previous = link();
    edit(|doc| {
        // 旧版设备没有 server 字段。在更换主服务器之前记下原来的归属，不能把凭证带到新服务器。
        if previous.server != c.server
            && let Some(devices) = doc.get_mut("device").and_then(Item::as_array_of_tables_mut)
        {
            for device in devices.iter_mut() {
                if !device.contains_key("server") {
                    device["server"] = toml_edit::value(&previous.server);
                }
            }
        }
        put_server(doc, c);
        Ok(())
    })?;
    apply_server(c);
    Ok(())
}

/// 只换本进程用的，不写配置文件（Windows 安装版的托盘：配置文件由服务里的被控端写，它换好了托盘跟着换，
/// 见 `winsvc::ipc`）。和现在的一样时什么也不做，返回有没有换
pub fn apply_server(c: &ServerChoice) -> bool {
    LINK.send_if_modified(|link| {
        if ServerChoice::of(link) == *c {
            return false;
        }
        info!(
            server = %c.server,
            pinned = !c.fingerprint.is_empty(),
            "relay server settings changed"
        );
        *link = new_link(&c.server, &c.fingerprint);
        true
    })
}

/// 写入 `server` 和 `server_fp`。和编译进程序的一样时去掉这一项：之后跟着程序里的走
fn put_server(doc: &mut DocumentMut, c: &ServerChoice) {
    if c.server == DEFAULT_SERVER.trim() {
        remove_setting(doc, "server");
    } else {
        put_setting(doc, "server", toml_edit::value(&c.server), server_note);
    }
    if c.fingerprint == default_fingerprint() {
        remove_setting(doc, "server_fp");
    } else {
        // 空字符串也要写上：编译进程序的有指纹时，它表示"不固定"
        put_setting(
            doc,
            "server_fp",
            toml_edit::value(&c.fingerprint),
            server_fp_note,
        );
    }
}

/// `server` 前面的说明（控制台里改的时候加上；模板里只有注释掉的示例）
fn server_note() -> String {
    tr!(
        "# 中转服务器地址 host:port（UDP），在主窗口的设置 → 服务器里修改时记下。删掉这一项就用编译进程序的地址\n",
        "# Relay server address host:port (UDP), saved when you change it in the main window's Settings → Server. Delete this line to use the address built into the program\n"
    )
}

/// `server_fp` 前面的说明
fn server_fp_note() -> String {
    tr!(
        "# 中转服务器证书的 SHA-256 指纹，在主窗口的设置 → 服务器里修改时记下。\"\" 表示不固定：第一次连接时记住服务器的证书。删掉这一项就用编译进程序的指纹\n",
        "# SHA-256 fingerprint of the relay server certificate, saved when you change it in the main window's Settings → Server. \"\" means no fixed fingerprint: the server's certificate is remembered on the first connection. Delete this line to use the built-in fingerprint\n"
    )
}

/// 现在是否固定了服务器证书指纹（否则第一次连接时记下，控制台据此说明）
pub fn pinned() -> bool {
    link().pinned()
}

/// 第一次连上服务器时记下的证书指纹：存在 config.toml 的 `[server_trust]` 里（服务器地址 + 指纹，
/// 换了服务器就重新记）。每次连接前重新读文件：Windows 上配置文件由系统服务里的被控端维护，
/// 控制台（用户进程）写不进去，它自己记下的只在内存里，之后用被控端记下的那一个
#[derive(Default)]
struct FileTrust(MemoryTrust);

impl TrustStore for FileTrust {
    fn load(&self, server: &str) -> Option<[u8; 32]> {
        let fp = read_text()
            .as_deref()
            .and_then(|t| saved_trust(t, server))
            .or_else(|| self.0.load(server))?;
        self.0.save(server, fp);
        Some(fp)
    }

    fn save(&self, server: &str, fp: [u8; 32]) {
        self.0.save(server, fp);
        if let Err(e) = edit(|doc| {
            put_trust(doc, server, &fp);
            Ok(())
        }) {
            // Windows 的控制台进程：配置文件在安装目录里，由服务里的被控端记下
            info!("can't save the server certificate fingerprint ({e:#}), keeping it in memory");
        }
    }
}

/// `[server_trust]` 里为 `server` 记下的指纹
fn saved_trust(text: &str, server: &str) -> Option<[u8; 32]> {
    let doc: DocumentMut = text.parse().ok()?;
    let t = doc.get("server_trust")?.as_table_like()?;
    if t.get("server")?.as_str()?.trim() != server {
        return None;
    }
    parse_fingerprint(t.get("fp")?.as_str()?).ok()?
}

fn put_trust(doc: &mut DocumentMut, server: &str, fp: &[u8; 32]) {
    let item = doc.entry("server_trust").or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.decor_mut().set_prefix(format!("\n{}", trust_comment()));
        Item::Table(t)
    });
    if !item.is_table() {
        *item = Item::Table(toml_edit::Table::new());
    }
    item["server"] = toml_edit::value(server);
    item["fp"] = toml_edit::value(format_fingerprint(fp));
}

/// 写在 `[server_trust]` 前面的说明
fn trust_comment() -> String {
    tr!(
        "# 第一次连上中转服务器时记下的证书指纹（没有设置 server_fp 时使用）：之后服务器的证书变了就拒绝连接，防止有人冒充服务器。\n# 服务器确实换了证书时，删掉这一段（或者写上新的 server_fp），然后重新启动 Airhand\n",
        "# Certificate fingerprint remembered on the first connection to the relay server (used when server_fp isn't set): if the server's certificate changes later, Airhand refuses to connect, so nobody can impersonate the server.\n# If the server really got a new certificate, delete this section (or set the new server_fp) and restart Airhand\n"
    )
}

// ───────────────────────────── 写配置 ─────────────────────────────

/// 新建配置文件时的内容（按系统语言写注释）
fn template() -> String {
    let fp = if DEFAULT_SERVER_FP.is_empty() {
        tr!(
            "（未设置，第一次连接时记住服务器的证书）",
            "(none, the server's certificate is remembered on the first connection)"
        )
    } else {
        DEFAULT_SERVER_FP.to_string()
    };
    let server = DEFAULT_SERVER;
    #[cfg(not(windows))]
    {
        template_user(server, &fp)
    }
    #[cfg(windows)]
    {
        template_windows(server, &fp)
    }
}

/// Windows 的模板：文件在安装目录里，由系统服务（仅为当前用户安装时是托盘进程）维护
#[cfg(windows)]
fn template_windows(server: &str, fp: &str) -> String {
    tr!(
        r#"# Airhand 配置文件。修改后要重新启动 Airhand 才生效（托盘菜单"退出 Airhand"，然后再打开 Airhand）。
# 这个文件由 Airhand 维护（保存控制码、开机自动启动、界面语言、主窗口的"我的设备"），手动修改的内容和注释都会保留。
# 不小心删掉了也没关系：Airhand 会按默认配置重新生成，控制码和我的设备不会丢。

# 中转服务器地址 host:port（UDP）。不设置时使用编译进程序的地址：{server}
# 服务器地址和下面的证书指纹也可以在主窗口的设置 → 服务器里修改，马上生效
# server = "relay.example.com:4433"

# 中转服务器证书的 SHA-256 指纹（服务器日志里打印的 64 位十六进制，可以用 : 或空格分隔）。
# 设为 "" 表示不固定指纹：第一次连接时记住服务器的证书（下面的 [server_trust]），之后证书变了就拒绝连接。不设置时使用编译进程序的指纹：{fp}
# server_fp = ""

# 开机自动启动。为所有用户安装时：开机后被控端服务自动运行（登录之前也能被控制），登录后显示托盘图标；
# 仅为当前用户安装时：这个用户登录后自动在托盘里打开 Airhand。主窗口的设置 → 本机里也可以切换
autostart = true

# 控制码：第一次连上服务器时由服务器分配，之后一直使用同一个（重启、掉线、升级都不变）。
# 主窗口主页上的"更换控制码"会换一个新的；删掉 code 和 secret 则下次启动时重新分配。
# secret 是取回这个控制码的凭据，用 Windows DPAPI 加密过，只有这台电脑上的 Airhand 能解开
[code]
"#,
        r#"# Airhand configuration. Restart Airhand after editing it (tray menu "Quit Airhand", then open Airhand again).
# Airhand maintains this file (it saves the control code, the autostart setting, the UI language and the main window's "My devices"); your edits and comments are kept.
# If it gets deleted by accident, Airhand recreates it with the default settings, keeping the control code and your devices.

# Relay server address host:port (UDP). Without it the address built into the program is used: {server}
# The address and the certificate fingerprint below can also be changed in the main window's Settings → Server, taking effect right away
# server = "relay.example.com:4433"

# SHA-256 fingerprint of the relay server certificate (the 64 hex digits printed in the server log, `:` and spaces are allowed).
# "" means no fixed fingerprint: the server's certificate is remembered on the first connection ([server_trust] below) and a different one is refused later. Without it the built-in fingerprint is used: {fp}
# server_fp = ""

# Start with Windows. Installed for all users: the host service runs after boot (the computer can be controlled before anyone signs in),
# and the tray icon shows up after signing in. Installed just for one user: Airhand starts in the tray when that user signs in. Can also be changed in the main window's Settings → This device
autostart = true

# Control code: assigned by the server the first time, then always the same (across restarts, disconnects and upgrades).
# "Change control code" on the main window's home page gets a new one; delete code and secret to get a new one at the next start.
# secret proves to the server that this computer owns the code. It's encrypted with Windows DPAPI, only Airhand on this computer can read it
[code]
"#
    )
}

/// macOS / Linux 的模板：文件在用户自己的目录里，没有开机自动启动
#[cfg(not(windows))]
fn template_user(server: &str, fp: &str) -> String {
    let quit = if cfg!(target_os = "macos") {
        tr!(
            "菜单栏图标的菜单里选\"退出 Airhand\"",
            "\"Quit Airhand\" in the menu bar icon's menu"
        )
    } else {
        tr!("托盘菜单\"退出 Airhand\"", "tray menu \"Quit Airhand\"")
    };
    tr!(
        r#"# Airhand 配置文件。修改后要重新启动 Airhand 才生效（{quit}，然后再打开 Airhand）。
# 这个文件由 Airhand 维护（保存控制码、界面语言和主窗口的"我的设备"），手动修改的内容和注释都会保留。
# 不小心删掉了也没关系：Airhand 会按默认配置重新生成，控制码和我的设备不会丢。
# 里面的控制码能用来控制电脑，所以只有你的账户能读写这个文件（权限 600），不要发给别人。

# 中转服务器地址 host:port（UDP）。不设置时使用编译进程序的地址：{server}
# 服务器地址和下面的证书指纹也可以在主窗口的设置 → 服务器里修改，马上生效
# server = "relay.example.com:4433"

# 中转服务器证书的 SHA-256 指纹（服务器日志里打印的 64 位十六进制，可以用 : 或空格分隔）。
# 设为 "" 表示不固定指纹：第一次连接时记住服务器的证书（下面的 [server_trust]），之后证书变了就拒绝连接。不设置时使用编译进程序的指纹：{fp}
# server_fp = ""

# 本机的控制码：第一次连上服务器时由服务器分配，之后一直使用同一个（重启、掉线、升级都不变）。
# 主窗口主页上的"更换控制码"会换一个新的；删掉 code 和 secret 则下次启动时重新分配。
# secret 是取回这个控制码的凭据
[code]
"#,
        r#"# Airhand configuration. Restart Airhand after editing it ({quit}, then open Airhand again).
# Airhand maintains this file (it saves the control code, the UI language and the main window's "My devices"); your edits and comments are kept.
# If it gets deleted by accident, Airhand recreates it with the default settings, keeping the control code and your devices.
# The control codes in it can be used to control computers, so only your account can read and write it (mode 600). Don't share it.

# Relay server address host:port (UDP). Without it the address built into the program is used: {server}
# The address and the certificate fingerprint below can also be changed in the main window's Settings → Server, taking effect right away
# server = "relay.example.com:4433"

# SHA-256 fingerprint of the relay server certificate (the 64 hex digits printed in the server log, `:` and spaces are allowed).
# "" means no fixed fingerprint: the server's certificate is remembered on the first connection ([server_trust] below) and a different one is refused later. Without it the built-in fingerprint is used: {fp}
# server_fp = ""

# This computer's control code: assigned by the server the first time, then always the same (across restarts, disconnects and upgrades).
# "Change control code" on the main window's home page gets a new one; delete code and secret to get a new one at the next start.
# secret proves to the server that this computer owns the code
[code]
"#
    )
}

/// 写在第一台设备前面的说明
fn devices_comment() -> String {
    #[cfg(windows)]
    let how = tr!(
        "code 用你的 Windows 账户加密过，别的账户、别的电脑解不开；手动添加时直接写 6 位数字。",
        "code is encrypted with your Windows account; other accounts and computers can't read it. To add one by hand, just write the 6 digits."
    );
    #[cfg(not(windows))]
    let how = tr!(
        "code 是对方的控制码，有了它就能控制那台电脑。",
        "code is the remote computer's control code: anyone who has it can control that computer."
    );
    tr!(
        "# 我的设备：主窗口连接过的电脑，连上时自动保存（主页上的\"我的设备\"，最多 50 台）。\n# {how}\n",
        "# My devices: computers the main window has connected to, saved automatically (\"My devices\" on the home page, up to 50).\n# {how}\n"
    )
}

/// 本进程最近一次读到 / 写入的配置文件内容。文件被删掉时从这里接着用控制码、开机自动启动、我的设备（见 [`regenerate`]）。
/// 同时也是读改写配置文件的锁：被控端保存控制码、控制台保存设备可能同时发生
static LAST: Mutex<Option<String>> = Mutex::new(None);

fn last() -> MutexGuard<'static, Option<String>> {
    LAST.lock().unwrap_or_else(|e| e.into_inner())
}

/// 按模板（默认配置）生成配置文件的内容。`before` 是文件被删掉之前的内容：
/// 界面里改的设置和状态接着用——服务器地址和指纹、开机自动启动（Windows）、选过的界面语言、防窥策略、结束远程后锁屏、不自动睡眠、
/// 远程控制时暂停隔空投送、本机的控制码、我的设备。只搬值，模板里的说明和顺序不动
fn regenerate(before: Option<&str>) -> Result<DocumentMut> {
    let mut doc: DocumentMut = template().parse()?;
    let Some(old) = before.and_then(|t| t.parse::<DocumentMut>().ok()) else {
        return Ok(doc);
    };
    // 服务器设置：丢了的话本机就连不上原来的服务器了
    if let Some(v) = old
        .get("server")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        put_setting(&mut doc, "server", toml_edit::value(v), server_note);
    }
    if let Some(v) = old.get("server_fp").and_then(Item::as_str) {
        put_setting(&mut doc, "server_fp", toml_edit::value(v), server_fp_note);
    }
    // Windows 的模板里有；macOS 的模板里没有，之前有的话（已经按默认打开过登录时自动启动）照样加上
    if let Some(on) = old.get("autostart").and_then(Item::as_bool)
        && (doc.contains_key("autostart") || cfg!(target_os = "macos"))
    {
        put_autostart(&mut doc, on);
    }
    if let Some(lang) = old
        .get("language")
        .and_then(Item::as_str)
        .and_then(Lang::from_code)
    {
        put_language(&mut doc, lang);
    }
    if let Some(t) = old
        .get("theme")
        .and_then(Item::as_str)
        .and_then(crate::theme::Theme::from_code)
    {
        put_theme(&mut doc, t);
    }
    let accent = old
        .get("accent")
        .and_then(Item::as_str)
        .filter(|v| crate::theme::accent_ok(v));
    let backdrop = old
        .get("backdrop")
        .and_then(Item::as_str)
        .filter(|v| crate::theme::backdrop_ok(v));
    put_look(&mut doc, accent, backdrop);
    if let Some(on) = old.get("software_cursor").and_then(Item::as_bool) {
        put_software_cursor(&mut doc, on);
    }
    #[cfg(windows)]
    if let Some(on) = old.get("usb_keyboard_mouse").and_then(Item::as_bool) {
        put_usb_keyboard_mouse(&mut doc, on);
    }
    if let Some(on) = old.get("lock_on_end").and_then(Item::as_bool) {
        put_lock_on_end(&mut doc, on);
    }
    if let Some(on) = old.get("remote_terminal").and_then(Item::as_bool) {
        put_remote_terminal(&mut doc, on);
    }
    if let Some(on) = old.get("host_view_only").and_then(Item::as_bool) {
        put_host_view_only(&mut doc, on);
    }
    if old.contains_key("privacy_mode") || old.contains_key("privacy_on_start") {
        put_privacy_policy(&mut doc, PrivacyPolicy::from_doc(&old));
    }
    #[cfg(windows)]
    if let Some(on) = old.get("privacy_saver").and_then(Item::as_bool) {
        put_privacy_saver(&mut doc, on);
    }
    #[cfg(windows)]
    if let Some(on) = old.get("privacy_saver_usb").and_then(Item::as_bool) {
        put_privacy_saver_usb(&mut doc, on);
    }
    #[cfg(windows)]
    if let Some(gpu) = old.get("virtual_display_gpu").and_then(Item::as_str) {
        put_virtual_display_gpu(&mut doc, gpu.trim());
    }
    #[cfg(windows)]
    if let Some(app) = old.get("audio_exclude").and_then(Item::as_str) {
        put_audio_exclude(&mut doc, Some(app));
    }
    #[cfg(windows)]
    if let Some(on) = old.get("voice_call").and_then(Item::as_bool) {
        put_voice_call(&mut doc, on);
    }
    #[cfg(windows)]
    {
        let mut hp = crate::status::HostCallPrefs::default();
        let mut has = false;
        if let Some(v) = old
            .get("voice_call_speaker_volume")
            .and_then(Item::as_integer)
            && (0..=200).contains(&v)
        {
            hp.speaker_volume = v as u8;
            has = true;
        }
        if let Some(v) = old.get("voice_call_mic_device").and_then(Item::as_str) {
            hp.mic_device = clean_device_id(Some(v.to_string()));
            has = true;
        }
        if let Some(v) = old.get("voice_call_speaker_device").and_then(Item::as_str) {
            hp.speaker_device = clean_device_id(Some(v.to_string()));
            has = true;
        }
        if has {
            put_voice_call_prefs(&mut doc, &hp);
        }
    }
    {
        let mut cp = ControllerAudioPrefs::default();
        let mut has = false;
        if let Some(v) = old.get("ctrl_audio_volume").and_then(Item::as_integer)
            && (0..=200).contains(&v)
        {
            cp.volume = v as u8;
            has = true;
        }
        if let Some(v) = old.get("ctrl_call_voice_volume").and_then(Item::as_integer)
            && (0..=200).contains(&v)
        {
            cp.call_voice_volume = v as u8;
            has = true;
        }
        if let Some(v) = old.get("ctrl_mic_device").and_then(Item::as_str) {
            cp.mic_device = clean_device_id(Some(v.to_string()));
            has = true;
        }
        if let Some(v) = old.get("ctrl_speaker_device").and_then(Item::as_str) {
            cp.speaker_device = clean_device_id(Some(v.to_string()));
            has = true;
        }
        if has {
            put_controller_audio(&mut doc, &cp);
        }
    }
    if let Some(on) = old.get("prevent_sleep").and_then(Item::as_bool) {
        put_prevent_sleep(&mut doc, on);
    }
    if let Some(on) = old.get("pause_awdl").and_then(Item::as_bool) {
        put_pause_awdl(&mut doc, on);
    }
    if let Some(c) = old
        .get("update_channel")
        .and_then(Item::as_str)
        .and_then(crate::update::Channel::from_code)
    {
        put_update_channel(&mut doc, c);
    }
    if let Some(on) = old.get("check_updates").and_then(Item::as_bool) {
        put_check_updates(&mut doc, on);
    }
    #[cfg(target_os = "linux")]
    {
        if old.contains_key("wayland_mode") {
            wayland::Mode::read(&old).write(&mut doc);
        }
        if let Some(v) = old
            .get("hw_encoder")
            .and_then(Item::as_str)
            .and_then(HwEncoderPref::parse)
        {
            put_setting(
                &mut doc,
                "hw_encoder",
                toml_edit::value(v.as_str()),
                hw_encoder_note,
            );
        }
        if let Some(v) = old.get("vaapi_device").and_then(Item::as_str)
            && !v.trim().is_empty()
        {
            put_setting(
                &mut doc,
                "vaapi_device",
                toml_edit::value(v.trim()),
                vaapi_device_note,
            );
        }
    }
    if let (Some(from), Some(to)) = (
        old.get("code").and_then(Item::as_table_like),
        doc.get_mut("code").and_then(Item::as_table_like_mut),
    ) {
        for (k, v) in from.iter() {
            to.insert(k, v.clone());
        }
    }
    // 记下的服务器指纹：不重新记（重新记的话，那一次连接就防不了中间人）
    if let Some((server, fp)) = old.get("server_trust").and_then(|t| {
        let server = t.get("server")?.as_str()?.to_string();
        let fp = parse_fingerprint(t.get("fp")?.as_str()?).ok()??;
        Some((server, fp))
    }) {
        put_trust(&mut doc, &server, &fp);
    }
    // 端到端加密的身份、配对码、配对过的控制端：丢了的话控制端会认为本机"身份变了"，配对过的也要重新配对
    for key in ["host", "controller"] {
        if let Some(item) = old.get(key).filter(|i| i.is_table()) {
            doc[key] = item.clone();
        }
    }
    for key in ["paired", "relay", "device"] {
        if let Some(item) = old.get(key).filter(|i| i.is_array_of_tables()) {
            doc[key] = item.clone();
        }
    }
    Ok(doc)
}

/// 修改配置文件（不存在时按默认配置重新生成）。没有配置文件时什么也不做
fn edit(f: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
    match path() {
        Some(path) => edit_at(&path, f),
        None => Ok(()),
    }
}

fn edit_at(path: &Path, f: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
    let mut last = last();
    if FROZEN.load(std::sync::atomic::Ordering::Acquire) {
        return Ok(());
    }
    let mut doc = match std::fs::read_to_string(path) {
        // 用户写坏了的文件不覆盖：这次就不保存了
        Ok(text) => text.parse::<DocumentMut>().map_err(|e| {
            anyhow::anyhow!("{} isn't valid TOML, leaving it alone: {e}", path.display())
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => regenerate(last.as_deref())?,
        Err(e) => return Err(e.into()),
    };
    f(&mut doc)?;
    let text = doc.to_string();
    write(path, &text)?;
    *last = Some(text);
    Ok(())
}

/// 先写临时文件再改名：写到一半断电也不会把配置文件弄坏。目录不存在时创建（macOS / Linux 第一次运行、
/// 整个目录被删掉了）；macOS / Linux 上目录只有本账户能进（700），文件只有本账户能读写（600）
fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        // umask 只会去掉权限，这里再明确设一次
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 配置文件不存在时按默认配置新建，存在时记下它的内容（见 [`keep_file`]）。
/// 维护配置文件的进程启动时调用（Windows 安装版是服务里的被控端，其它情况是托盘进程），安装时也调用
pub fn ensure_file() -> Result<()> {
    let Some(path) = path() else {
        return Ok(());
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            if text.parse::<DocumentMut>().is_ok() {
                *last() = Some(text);
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            edit(|_| Ok(()))?;
            info!("created {}", path.display());
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// 运行中配置文件被删掉了（文件或者整个目录）：几秒之内按默认配置重新生成，控制码、开机自动启动、
/// 我的设备从删掉之前的内容接着用。只在维护配置文件的进程里调用（见 [`ensure_file`]）
pub fn keep_file() {
    let Some(path) = path() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("airhand-config".into())
        .spawn(move || {
            let mut seen = None;
            loop {
                std::thread::sleep(KEEP_CHECK);
                #[cfg(test)]
                if STOP_KEEPING.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                if FROZEN.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                match std::fs::metadata(&path) {
                    Ok(m) => {
                        // 文件变了（包括手动修改）：记下新的内容，删掉之后接着用的是最新的
                        let modified = m.modified().ok();
                        if modified != seen {
                            seen = modified;
                            let mut last = last();
                            if let Ok(text) = std::fs::read_to_string(&path)
                                && text.parse::<DocumentMut>().is_ok()
                            {
                                *last = Some(text);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        seen = None;
                        match edit_at(&path, |_| Ok(())) {
                            Ok(()) => info!("{} was deleted, recreated it", path.display()),
                            Err(e) => warn!("can't recreate {}: {e:#}", path.display()),
                        }
                    }
                    Err(_) => {}
                }
            }
        });
    if let Err(e) = spawned {
        warn!("can't watch the configuration file: {e}");
    }
}

/// 卸载（macOS 菜单里的"卸载 Airhand…"）、Windows 仅为当前用户安装的那一份给为所有用户安装的那份让开时：
/// 从现在起不再写配置文件，配置文件被删掉也不再重新生成。还在运行的东西（例如正在停下来的被控端保存控制码）
/// 也写不回去。返回时，正在写的那一次已经写完
#[cfg(any(target_os = "macos", windows))]
pub fn freeze() {
    let _wait = last();
    FROZEN.store(true, std::sync::atomic::Ordering::Release);
}

/// 保存服务器分配的控制码；`None` 表示放弃了原来的控制码（下次启动时重新分配）
pub fn save_code(code: Option<Reclaim>) -> Result<()> {
    edit(|doc| {
        let table = doc
            .entry("code")
            .or_insert(toml_edit::table())
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("`code` in config.toml must be a table"))?;
        match code {
            Some(r) => {
                table["code"] = toml_edit::value(i64::from(r.code));
                table["secret"] = toml_edit::value(secret::seal(&r.secret)?);
            }
            None => {
                table.remove("code");
                table.remove("secret");
            }
        }
        Ok(())
    })
}

/// 保存开机自动启动的设置（macOS：登录时自动启动的记录）
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn save_autostart(on: bool) -> Result<()> {
    edit(|doc| {
        put_autostart(doc, on);
        Ok(())
    })
}

/// macOS：还没有按默认打开过登录时自动启动（配置文件里还没有 `autostart`）。
///
/// macOS 的模板里没有这一项：第一次从"应用程序"文件夹运行时，Airhand 和 Windows 一样默认打开登录时自动启动，
/// 然后记下 `autostart`，之后再也不会自己打开——用户关掉了就一直关着（见 [`crate::login_item`]）。
/// 配置文件不存在、写坏了时返回 `false`：判断不了，宁可不打开
#[cfg(target_os = "macos")]
pub fn autostart_default_pending() -> bool {
    read_text()
        .and_then(|t| t.parse::<DocumentMut>().ok())
        .is_some_and(|doc| !doc.contains_key("autostart"))
}

/// 写入 `autostart`（macOS 的模板里没有，加上时带一段说明）
fn put_autostart(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "autostart", toml_edit::value(on), autostart_note);
}

/// 保存选的界面语言（托盘菜单、控制台里切换的）
pub fn save_language(lang: Lang) -> Result<()> {
    edit(|doc| {
        put_language(doc, lang);
        Ok(())
    })
}

/// 写入 `language`（模板里没有：没选过就跟随系统语言。加上时带一段说明）
fn put_language(doc: &mut DocumentMut, lang: Lang) {
    put_setting(
        doc,
        "language",
        toml_edit::value(lang.code()),
        language_note,
    );
}

/// 保存主窗口的外观（设置里切换的）
pub fn save_theme(theme: crate::theme::Theme) -> Result<()> {
    edit(|doc| {
        put_theme(doc, theme);
        Ok(())
    })
}

/// 写入 `theme`（模板里没有：默认跟随系统。加上时带一段说明）
fn put_theme(doc: &mut DocumentMut, theme: crate::theme::Theme) {
    put_setting(doc, "theme", toml_edit::value(theme.code()), theme_note);
}

/// `theme` 前面的说明
fn theme_note() -> String {
    tr!(
        "# 主窗口的外观：\"system\"（跟随系统，默认）、\"light\"（浅色）或 \"dark\"（深色），在主窗口的设置里切换时记下\n",
        "# The main window's appearance: \"system\" (follow the system, the default), \"light\" or \"dark\", saved when you switch it in the main window's settings\n"
    )
}

/// 保存主窗口的主题色和首页背景（设置里切换的）。不合法的值不写
pub fn save_look(accent: &str, backdrop: &str) -> Result<()> {
    let accent = Some(accent).filter(|v| crate::theme::accent_ok(v));
    let backdrop = Some(backdrop).filter(|v| crate::theme::backdrop_ok(v));
    edit(|doc| {
        put_look(doc, accent, backdrop);
        Ok(())
    })
}

/// 写入 `accent`、`backdrop`（模板里没有：没选过时界面用默认值。加上时带一段说明）
fn put_look(doc: &mut DocumentMut, accent: Option<&str>, backdrop: Option<&str>) {
    if let Some(v) = accent {
        put_setting(doc, "accent", toml_edit::value(v), accent_note);
    }
    if let Some(v) = backdrop {
        put_setting(doc, "backdrop", toml_edit::value(v), backdrop_note);
    }
}

/// `accent` 前面的说明
fn accent_note() -> String {
    tr!(
        "# 主窗口的主题色：\"none\"（黑白）或 \"#rrggbb\"，在主窗口的设置里切换时记下\n",
        "# The main window's accent color: \"none\" (black and white) or \"#rrggbb\", saved when you switch it in the main window's settings\n"
    )
}

/// `backdrop` 前面的说明
fn backdrop_note() -> String {
    tr!(
        "# 首页背景：\"plain\"（纯色）、\"waves\"（波浪）或 \"glow\"（光晕），在主窗口的设置里切换时记下\n",
        "# The home page backdrop: \"plain\", \"waves\" or \"glow\", saved when you switch it in the main window's settings\n"
    )
}

pub fn save_software_cursor(on: bool) -> Result<()> {
    edit(|doc| {
        put_software_cursor(doc, on);
        Ok(())
    })
}

fn put_software_cursor(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "software_cursor", toml_edit::value(on), || {
        tr!(
            "# 控制端用软件光标代替系统指针（鼠标菜单，默认关闭）\n",
            "# Draw a software cursor instead of the system pointer on the controller (Mouse menu, off by default)\n"
        )
    });
}

#[cfg(windows)]
pub fn save_usb_keyboard_mouse(on: bool) -> Result<()> {
    edit(|doc| {
        put_usb_keyboard_mouse(doc, on);
        Ok(())
    })
}

#[cfg(windows)]
fn put_usb_keyboard_mouse(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "usb_keyboard_mouse", toml_edit::value(on), || {
        tr!(
            "# Windows 被控端优先使用 USB HID 键鼠（默认开启）。关闭后不接入虚拟键鼠，只用 SendInput\n",
            "# Prefer USB HID keyboard and mouse on Windows hosts (on by default). Turn off to use SendInput without attaching a virtual keyboard and mouse\n"
        )
    });
}

/// 虚拟显示器选卡：空字符串是自动选择，`default` 交给驱动，其他值是 DXGI 显卡名称。
#[cfg(windows)]
pub fn save_virtual_display_gpu(gpu: &str) -> Result<()> {
    edit(|doc| {
        put_virtual_display_gpu(doc, gpu);
        Ok(())
    })
}

#[cfg(windows)]
fn put_virtual_display_gpu(doc: &mut DocumentMut, gpu: &str) {
    if gpu.is_empty() {
        remove_setting(doc, "virtual_display_gpu");
    } else {
        put_setting(doc, "virtual_display_gpu", toml_edit::value(gpu), || {
            tr!(
                "# 虚拟显示器的渲染显卡（设置 → 本机）：DXGI 完整名称，\"default\" 交给驱动，删掉这一项自动选择\n",
                "# Virtual display GPU (Settings → This device): full DXGI name, \"default\" for the driver's choice. Delete this line for automatic selection\n"
            )
        });
    }
}

/// 远程声音里不包括哪个程序（设置 → 本机）。`None`：都包括
#[cfg(windows)]
pub fn save_audio_exclude(app: Option<&str>) -> Result<()> {
    edit(|doc| {
        put_audio_exclude(doc, app);
        Ok(())
    })
}

/// 写入 `audio_exclude`（模板里没有：默认都包括。不合理的名字当作都包括）
#[cfg(windows)]
fn put_audio_exclude(doc: &mut DocumentMut, app: Option<&str>) {
    match app.map(str::trim).filter(|a| crate::host::audio::exclude::valid(a)) {
        None => remove_setting(doc, "audio_exclude"),
        Some(app) => put_setting(doc, "audio_exclude", toml_edit::value(app), || {
            tr!(
                "# 远程声音里不包括这个程序（设置 → 本机），例如语音通话软件 \"QQ.exe\"，免得控制端听到自己的回声。删掉这一项都包括\n",
                "# Leave this program out of the remote sound (Settings → This device), e.g. a voice call app \"QQ.exe\" so the controller doesn't hear its own echo. Delete this line to include everything\n"
            )
        }),
    }
}

/// 保存"允许语音通话"（设置 → 本机里切换的）
#[cfg(windows)]
pub fn save_voice_call(on: bool) -> Result<()> {
    edit(|doc| {
        put_voice_call(doc, on);
        Ok(())
    })
}

/// 写入 `voice_call`（模板里没有：默认不允许。加上时带一段说明）
#[cfg(windows)]
fn put_voice_call(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "voice_call", toml_edit::value(on), || {
        tr!(
            "# 允许语音通话：控制端可以在远程会话里直接和这台电脑通话，通话期间会录这台电脑的麦克风，只发给通话的控制端。在设置 → 本机里切换时记下\n",
            "# Allow voice calls: the controller can talk with this computer inside the remote session; during a call this computer's microphone is recorded and sent only to that controller. Saved when you switch it in Settings → This device\n"
        )
    });
}

/// 保存被控端语音通话的音量与设备偏好（设置 → 本机或通话浮窗里修改）
#[cfg(windows)]
pub fn save_voice_call_prefs(prefs: &crate::status::HostCallPrefs) -> Result<()> {
    let prefs = crate::status::HostCallPrefs {
        speaker_volume: prefs.speaker_volume.min(200),
        mic_device: clean_device_id(prefs.mic_device.clone()),
        speaker_device: clean_device_id(prefs.speaker_device.clone()),
    };
    edit(|doc| {
        put_voice_call_prefs(doc, &prefs);
        Ok(())
    })
}

#[cfg(windows)]
fn put_voice_call_prefs(doc: &mut DocumentMut, prefs: &crate::status::HostCallPrefs) {
    if prefs.speaker_volume == 100 {
        remove_setting(doc, "voice_call_speaker_volume");
    } else {
        put_setting(
            doc,
            "voice_call_speaker_volume",
            toml_edit::value(i64::from(prefs.speaker_volume)),
            || {
                tr!(
                    "# 语音通话时本机听到的对方音量（百分比 0–200）\n",
                    "# Voice call playback volume on this computer (0–200%)\n"
                )
            },
        );
    }
    match prefs.mic_device.as_deref() {
        None => remove_setting(doc, "voice_call_mic_device"),
        Some(id) => put_setting(doc, "voice_call_mic_device", toml_edit::value(id), || {
            tr!(
                "# 语音通话时本机使用的麦克风设备 ID（留空则跟随系统默认）\n",
                "# Microphone device ID for voice calls on this computer (empty = system default)\n"
            )
        }),
    }
    match prefs.speaker_device.as_deref() {
        None => remove_setting(doc, "voice_call_speaker_device"),
        Some(id) => put_setting(doc, "voice_call_speaker_device", toml_edit::value(id), || {
            tr!(
                "# 语音通话时本机使用的播放设备 ID（留空则跟随系统默认）\n",
                "# Playback device ID for voice calls on this computer (empty = system default)\n"
            )
        }),
    }
}

/// 保存控制端的音频偏好（远程总音量、对方人声音量、麦克风与播放设备）
pub fn save_controller_audio(prefs: &ControllerAudioPrefs) -> Result<()> {
    let prefs = prefs.clone().sanitized();
    edit(|doc| {
        put_controller_audio(doc, &prefs);
        Ok(())
    })
}

fn put_controller_audio(doc: &mut DocumentMut, prefs: &ControllerAudioPrefs) {
    if prefs.volume == 100 {
        remove_setting(doc, "ctrl_audio_volume");
    } else {
        put_setting(
            doc,
            "ctrl_audio_volume",
            toml_edit::value(i64::from(prefs.volume)),
            || {
                tr!(
                    "# 控制端远程声音总音量（百分比 0–200）\n",
                    "# Controller remote audio master volume (0–200%)\n"
                )
            },
        );
    }
    if prefs.call_voice_volume == 100 {
        remove_setting(doc, "ctrl_call_voice_volume");
    } else {
        put_setting(
            doc,
            "ctrl_call_voice_volume",
            toml_edit::value(i64::from(prefs.call_voice_volume)),
            || {
                tr!(
                    "# 语音通话时对方人声音量（百分比 0–200）\n",
                    "# Remote peer voice volume during a call (0–200%)\n"
                )
            },
        );
    }
    match prefs.mic_device.as_deref() {
        None => remove_setting(doc, "ctrl_mic_device"),
        Some(id) => put_setting(doc, "ctrl_mic_device", toml_edit::value(id), || {
            tr!(
                "# 控制端使用的麦克风设备 ID（留空则跟随系统默认）\n",
                "# Controller microphone device ID (empty = system default)\n"
            )
        }),
    }
    match prefs.speaker_device.as_deref() {
        None => remove_setting(doc, "ctrl_speaker_device"),
        Some(id) => put_setting(doc, "ctrl_speaker_device", toml_edit::value(id), || {
            tr!(
                "# 控制端使用的播放设备 ID（留空则跟随系统默认）\n",
                "# Controller playback device ID (empty = system default)\n"
            )
        }),
    }
}

/// 同一次写入更新权限和自动开启，改防窥方式不经过这里。
#[cfg(any(windows, target_os = "macos"))]
pub fn save_privacy_policy(policy: PrivacyPolicy) -> Result<()> {
    edit(|doc| {
        put_privacy_policy(doc, policy);
        Ok(())
    })
}

fn put_privacy_policy(doc: &mut DocumentMut, policy: PrivacyPolicy) {
    let allowed = policy != PrivacyPolicy::Disabled;
    let automatic = policy == PrivacyPolicy::Automatic;
    put_setting(doc, "privacy_mode", toml_edit::value(allowed), || {
        tr!(
            "# 允许防窥模式（设置 → 本机）。false 同时禁止手动和自动开启\n",
            "# Allow privacy mode (Settings → This device). false blocks both manual and automatic activation\n"
        )
    });
    put_setting(doc, "privacy_on_start", toml_edit::value(automatic), || {
        tr!(
            "# 每次开始远程桌面控制时自动尝试开启防窥，默认关闭\n",
            "# Try to start privacy mode when remote desktop control begins. Off by default\n"
        )
    });
}

#[cfg(windows)]
pub fn save_privacy_saver(on: bool) -> Result<()> {
    edit(|doc| {
        put_privacy_saver(doc, on);
        Ok(())
    })
}

#[cfg(windows)]
fn put_privacy_saver(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "privacy_saver", toml_edit::value(on), || {
        tr!(
            "# Windows 防窥方式：true 隐私屏保（Windows 10 2004 起默认），false 物理屏幕隔离（虚拟显示器）\n",
            "# Windows privacy method: true for the privacy screen (default since Windows 10 2004), false for physical display isolation\n"
        )
    });
}

#[cfg(windows)]
pub fn save_privacy_saver_usb(on: bool) -> Result<()> {
    edit(|doc| {
        put_privacy_saver_usb(doc, on);
        Ok(())
    })
}

#[cfg(windows)]
fn put_privacy_saver_usb(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "privacy_saver_usb", toml_edit::value(on), || {
        tr!(
            "# 隐私屏保优先使用 USB HID 键鼠（默认关闭）。使用时本机键盘鼠标也能操作\n",
            "# Prefer USB HID with the privacy screen (off by default). The local keyboard and mouse also work while in use\n"
        )
    });
}

/// 保存"结束远程后锁屏"（托盘菜单或主窗口的设置里切换的）
pub fn save_lock_on_end(on: bool) -> Result<()> {
    edit(|doc| {
        put_lock_on_end(doc, on);
        Ok(())
    })
}

/// 写入 `lock_on_end`（模板里没有：默认不锁屏。加上时带一段说明）
fn put_lock_on_end(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "lock_on_end", toml_edit::value(on), lock_on_end_note);
}

/// `lock_on_end` 前面的说明
fn lock_on_end_note() -> String {
    tr!(
        "# 远程控制结束后锁屏（控制端断开；断线的话等它重连 30 秒），防窥模式也随之退出。在托盘菜单或设置 → 本机里切换时记下\n",
        "# Lock the screen when the remote control ends (the controller disconnects; if it dropped, after 30 seconds for it to reconnect), which also ends privacy mode. Saved when you switch it in the tray menu or Settings → This device\n"
    )
}

pub fn save_host_view_only(on: bool) -> Result<()> {
    edit(|doc| {
        put_host_view_only(doc, on);
        Ok(())
    })
}

fn put_host_view_only(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "host_view_only", toml_edit::value(on), || {
        tr!(
            "# 仅允许观看本机：禁止远程操作、剪贴板同步、远程终端、应用和扩展屏。\n",
            "# View only: block remote input, clipboard sync, terminals, apps and wireless displays.\n"
        )
    });
}

/// 保存"允许远程终端"（主窗口的设置里切换的）
pub fn save_remote_terminal(on: bool) -> Result<()> {
    edit(|doc| {
        put_remote_terminal(doc, on);
        Ok(())
    })
}

/// 写入 `remote_terminal`（模板里没有：默认允许。加上时带一段说明）
fn put_remote_terminal(doc: &mut DocumentMut, on: bool) {
    put_setting(
        doc,
        "remote_terminal",
        toml_edit::value(on),
        remote_terminal_note,
    );
}

/// `remote_terminal` 前面的说明
fn remote_terminal_note() -> String {
    tr!(
        "# 允许远程终端：配对过的控制端不看画面，以登录的用户的身份在这台电脑上开命令行终端。在主窗口的设置 → 本机里切换时记下。\n# 终端里跑什么 shell 可以用 terminal_shell 改（Windows 是一整条命令行，macOS / Linux 是 shell 的路径），重新启动后生效\n",
        "# Allow remote terminal: paired controllers can open a command-line terminal on this computer as the signed-in user, without the screen. Saved when you switch it in the main window's Settings → This device.\n# Change the shell with terminal_shell (a whole command line on Windows, the shell's path on macOS / Linux); takes effect after a restart\n"
    )
}

/// 保存"不自动睡眠"（菜单栏图标的菜单里切换的，macOS）
pub fn save_prevent_sleep(on: bool) -> Result<()> {
    edit(|doc| {
        put_prevent_sleep(doc, on);
        Ok(())
    })
}

/// 写入 `prevent_sleep`（模板里没有：默认照常睡眠。加上时带一段说明）
fn put_prevent_sleep(doc: &mut DocumentMut, on: bool) {
    put_setting(
        doc,
        "prevent_sleep",
        toml_edit::value(on),
        prevent_sleep_note,
    );
}

/// `prevent_sleep` 前面的说明
fn prevent_sleep_note() -> String {
    tr!(
        "# 不自动睡眠（macOS）：Airhand 作为被控端运行、接着外接电源时，电脑不因为空闲而睡眠，一直能被连接（显示器照常熄灭）。在菜单栏或设置 → 本机里切换时记下\n",
        "# Prevent automatic sleeping (macOS): while Airhand runs as a host on a power adapter, the computer doesn't sleep when idle, so it can always be reached (the display still turns off). Saved when you switch it in the menu bar or Settings → This device\n"
    )
}

/// 保存"远程控制时暂停隔空投送"（菜单栏图标的菜单里切换的，macOS）
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn save_pause_awdl(on: bool) -> Result<()> {
    edit(|doc| {
        put_pause_awdl(doc, on);
        Ok(())
    })
}

/// 写入 `pause_awdl`（模板里没有：默认不暂停。加上时带一段说明）
fn put_pause_awdl(doc: &mut DocumentMut, on: bool) {
    put_setting(doc, "pause_awdl", toml_edit::value(on), pause_awdl_note);
}

/// `pause_awdl` 前面的说明
fn pause_awdl_note() -> String {
    tr!(
        "# 远程控制时暂停隔空投送（macOS）：用 Wi-Fi 联网、被远程控制或者控制别的电脑时暂停 AWDL（隔空投送、隔空播放、随航、通用控制等用的 Wi-Fi 直连），远程控制不再周期性地卡顿，结束后恢复。要装一个小组件，在菜单栏或设置 → 本机里切换时记下\n",
        "# Pause AirDrop during remote control (macOS): while on Wi-Fi and being controlled or controlling another computer, pause AWDL (the Wi-Fi peer-to-peer link of AirDrop, AirPlay, Sidecar, Universal Control and the like) so remote control doesn't stutter now and then; it resumes afterwards. Needs a small helper; saved when you switch it in the menu bar or Settings → This device\n"
    )
}

/// 保存更新的设置：更新通道、要不要自动检查（托盘菜单、控制台里切换的，见 [`crate::update`]）
pub fn save_update(channel: crate::update::Channel, check: bool) -> Result<()> {
    edit(|doc| {
        put_update_channel(doc, channel);
        put_check_updates(doc, check);
        Ok(())
    })
}

/// 写入 `update_channel`（模板里没有：默认正式版。加上时带一段说明）
fn put_update_channel(doc: &mut DocumentMut, channel: crate::update::Channel) {
    put_setting(
        doc,
        "update_channel",
        toml_edit::value(channel.code()),
        update_channel_note,
    );
}

/// 写入 `check_updates`（模板里没有：默认自动检查。加上时带一段说明）
fn put_check_updates(doc: &mut DocumentMut, on: bool) {
    put_setting(
        doc,
        "check_updates",
        toml_edit::value(on),
        check_updates_note,
    );
}

/// `update_channel` 前面的说明
fn update_channel_note() -> String {
    tr!(
        "# 更新通道：\"stable\"（正式版，默认）或 \"prerelease\"（预发布版：也升级到正在测试的 -rc 版本，新功能来得早，可能不稳定）。在主窗口的设置 → 更新里切换时记下。只往新版本升级：换回正式版不会降级\n",
        "# Update channel: \"stable\" (releases, the default) or \"prerelease\" (also the -rc versions being tested: new features sooner, possibly unstable). Saved when you switch it in the main window's Settings → Updates. Updates only go forward: switching back to stable doesn't downgrade\n"
    )
}

/// `check_updates` 前面的说明
fn check_updates_note() -> String {
    tr!(
        "# 自动检查更新（启动后和每 6 小时问一次 GitHub）。发现新版本只提示，点了\"更新\"才下载安装。在主窗口的设置 → 更新里切换时记下\n",
        "# Check for updates automatically (asks GitHub after starting and every 6 hours). A new version is only announced; it's downloaded and installed when you click \"Update\". Saved when you switch it in the main window's Settings → Updates\n"
    )
}

/// `language` 前面的说明
fn language_note() -> String {
    tr!(
        "# 界面语言：\"zh\"（简体中文）或 \"en\"（English），在主窗口的设置里切换时记下。删掉这一项就跟随系统语言\n",
        "# UI language: \"zh\" (Simplified Chinese) or \"en\" (English), saved when you switch it in the main window's settings. Delete this line to follow the system language\n"
    )
}

#[cfg(target_os = "linux")]
fn hw_encoder_note() -> String {
    tr!(
        "# Linux 硬件编码后端：\"auto\"（默认）、\"vaapi\"、\"nvenc\" 或 \"software\"，修改后需重启 Airhand\n",
        "# Linux hardware encoder backend: \"auto\" (default), \"vaapi\", \"nvenc\" or \"software\" (restart Airhand after changing)\n"
    )
}

#[cfg(target_os = "linux")]
fn vaapi_device_note() -> String {
    tr!(
        "# Linux VA-API 指定渲染节点（如 \"/dev/dri/renderD128\"），修改后需重启 Airhand\n",
        "# Linux VA-API render node override (e.g. \"/dev/dri/renderD128\"; restart Airhand after changing)\n"
    )
}

/// 写入文件开头的一项设置（`key = value`）。已经有了就只改值；没有（模板里没有）时加上 `note()` 这段说明，
/// 排在已有的设置后面；一项设置都没有时放在文件开头的说明后面
/// （直接插入的话 toml_edit 会把它排在整个文件的第一行，开头的说明前面）
fn put_setting(doc: &mut DocumentMut, key: &str, value: Item, note: fn() -> String) {
    if let Some(item) = doc.get_mut(key) {
        *item = value;
        return;
    }
    let note = note();
    // 文件开头的说明属于排在最前面的那一项：已经有别的值（例如用户写了 server）时是那个值，
    // 否则是第一个表（模板里的 [code]），这时在最后一个空行处分开，前半段（开头的说明）移到这一项前面
    let has_values = doc.iter().any(|(_, item)| item.is_value());
    let mut prefix = format!("\n{note}");
    if !has_values
        && let Some((_, item)) = doc.iter_mut().find(|(_, item)| item.is_table())
        && let Some(table) = item.as_table_mut()
    {
        let old = table
            .decor()
            .prefix()
            .and_then(|p| p.as_str())
            .unwrap_or_default()
            .to_string();
        let (head, tail) = old
            .rfind("\n\n")
            .map_or((old.as_str(), ""), |i| old.split_at(i + 1));
        prefix = format!("{head}\n{note}");
        table
            .decor_mut()
            .set_prefix(format!("\n{}", tail.trim_start_matches('\n')));
    }
    doc.insert(key, value);
    if let Some(mut key) = doc.as_table_mut().key_mut(key) {
        key.leaf_decor_mut().set_prefix(prefix);
    }
}

/// 去掉文件开头的一项设置（连同它前面的说明）。文件开头的说明属于排在最前面的那一项（见 [`put_setting`]）：
/// 去掉的是它的话，开头的说明（最后一个空行之前的部分）留给新的第一项（下一项设置，没有了就是第一个表）
fn remove_setting(doc: &mut DocumentMut, key: &str) {
    let first = doc
        .iter()
        .find(|(_, item)| item.is_value())
        .is_some_and(|(k, _)| k == key);
    let prefix = doc
        .as_table()
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    if doc.remove(key).is_none() || !first {
        return;
    }
    let Some(i) = prefix.rfind("\n\n") else {
        return;
    };
    let head = &prefix[..=i];
    if head.trim().is_empty() {
        return;
    }
    let join = |old: &str| format!("{head}\n{}", old.trim_start_matches('\n'));
    let next_value = doc
        .iter()
        .find(|(_, item)| item.is_value())
        .map(|(k, _)| k.to_string());
    if let Some(next) = next_value {
        if let Some(mut k) = doc.as_table_mut().key_mut(&next) {
            let old = k
                .leaf_decor()
                .prefix()
                .and_then(|p| p.as_str())
                .unwrap_or_default()
                .to_string();
            k.leaf_decor_mut().set_prefix(join(&old));
        }
    } else if let Some(table) = doc
        .iter_mut()
        .find(|(_, item)| item.is_table())
        .and_then(|(_, item)| item.as_table_mut())
    {
        let old = table
            .decor()
            .prefix()
            .and_then(|p| p.as_str())
            .unwrap_or_default()
            .to_string();
        table.decor_mut().set_prefix(join(&old));
    }
}

/// macOS 上 `autostart` 前面的说明
fn autostart_note() -> String {
    tr!(
        "# 登录时自动启动（\"系统设置 → 通用 → 登录项\"里的\"登录时打开\"）。第一次从\"应用程序\"文件夹运行时默认打开。\n# 以系统设置为准：在菜单栏图标的菜单里切换、或者在系统设置里改，这里都会跟着更新；只改这一项不起作用\n",
        "# Open at login (\"Open at Login\" in System Settings → General → Login Items). Turned on the first time Airhand runs from the Applications folder.\n# System Settings is what counts: switch it in the menu bar icon's menu or in System Settings and this line follows; editing only this line has no effect\n"
    )
}

/// 保存控制台的"我的设备"：整个列表换成 `list`（[`crate::devices::for_file`] 整理过的，`code` 已经加密）
pub fn save_devices(list: &[crate::devices::Device]) -> Result<()> {
    edit(|doc| {
        put_devices(doc, list);
        Ok(())
    })
}

fn put_devices(doc: &mut DocumentMut, list: &[crate::devices::Device]) {
    let mut arr = toml_edit::ArrayOfTables::new();
    for t in list
        .iter()
        .take(crate::devices::MAX_IN_FILE)
        .filter_map(crate::devices::to_table)
    {
        arr.push(t);
    }
    if let Some(first) = arr.get_mut(0) {
        first
            .decor_mut()
            .set_prefix(format!("\n{}", devices_comment()));
    }
    doc.remove("device");
    if !arr.is_empty() {
        doc.insert("device", Item::ArrayOfTables(arr));
    }
}

// ───────────────────────────── 端到端加密的身份和配对 ─────────────────────────────

pub use airhand_link::host::{Paired, PairingState};

/// 本机作为被控端的端到端状态（`[host]` 和 `[[paired]]`）
#[derive(Debug, Default)]
pub struct HostSecurity {
    /// 身份密钥（私钥）；没有、解不开时为 `None`
    pub key: Option<[u8; 32]>,
    /// 配对码（没有、解不开时是空的：换一个新的，配对过的控制端照样记得）、有没有暂停、配对过的控制端
    pub pairing: PairingState,
}
/// 写在 `[host]` 前面的说明
fn host_comment() -> String {
    tr!(
        "# 本机作为被控端的端到端加密身份（key）和配对码（pairing），由 Airhand 维护，都是加密保存的。\n# 删掉 key 会生成新的身份：连过本机的控制端会提示本机的身份变了\n",
        "# This computer's end-to-end encryption identity as a host (key) and its pairing code (pairing). Maintained by Airhand, stored encrypted.\n# Deleting key creates a new identity: controllers that connected before will warn that this computer's identity changed\n"
    )
}

/// 写在第一个 `[[paired]]` 前面的说明
fn paired_comment() -> String {
    tr!(
        "# 配对过的控制端（它们的公钥）：不用配对码就能连本机。删掉一项就是忘掉那个控制端\n",
        "# Paired controllers (their public keys): they can connect without the pairing code. Delete an entry to forget that controller\n"
    )
}

/// 本机作为被控端的端到端状态（每次重新读文件）。密钥解不开（例如配置文件是从别的电脑拷来的）当作没有
pub fn host_security() -> HostSecurity {
    let Some(doc) = read_text().and_then(|t| t.parse::<DocumentMut>().ok()) else {
        return HostSecurity::default();
    };
    host_security_in(&doc)
}

fn host_security_in(doc: &DocumentMut) -> HostSecurity {
    let mut s = HostSecurity::default();
    if let Some(t) = doc.get("host").and_then(Item::as_table_like) {
        let open = |k: &str, kind| {
            let text = t.get(k)?.as_str()?;
            match secret::open_bytes(text, kind) {
                Ok(b) => Some(b),
                Err(e) => {
                    warn!("config.toml: can't read [host] {k} ({e:#})");
                    None
                }
            }
        };
        s.key = open("key", secret::Kind::HostKey).and_then(|b| <[u8; 32]>::try_from(b).ok());
        s.pairing.code = open("pairing", secret::Kind::Pairing)
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|p| airhand_proto::parse_pairing(&p))
            .unwrap_or_default();
        s.pairing.locked = t
            .get("pairing_locked")
            .and_then(Item::as_bool)
            .unwrap_or(false);
    }
    if let Some(arr) = doc.get("paired").and_then(Item::as_array_of_tables) {
        s.pairing.paired = arr
            .iter()
            .filter_map(|t| {
                let key = t.get("key")?.as_str()?.trim().to_ascii_lowercase();
                airhand_link::secure::unhex32(&key)?;
                Some(Paired {
                    key,
                    name: t
                        .get("name")
                        .and_then(Item::as_str)
                        .unwrap_or_default()
                        .chars()
                        .take(64)
                        .collect(),
                    since: match t.get("since") {
                        Some(Item::Value(toml_edit::Value::Datetime(d))) => {
                            crate::devices::to_millis(d.value()).unwrap_or(0)
                        }
                        _ => 0,
                    },
                })
            })
            .collect();
    }
    s
}

/// 保存本机作为被控端的身份密钥
pub fn save_host_key(key: &[u8; 32]) -> Result<()> {
    let sealed = secret::seal_bytes(key, secret::Kind::HostKey)?;
    edit(|doc| {
        host_table(doc)?["key"] = toml_edit::value(sealed);
        Ok(())
    })
}

/// 保存配对状态：配对码和它有没有暂停（`[host]`），配对过的控制端（`[[paired]]`，整个换掉）
pub fn save_pairing_state(s: &PairingState) -> Result<()> {
    let sealed = secret::seal_bytes(s.code.as_bytes(), secret::Kind::Pairing)?;
    edit(|doc| {
        let t = host_table(doc)?;
        t["pairing"] = toml_edit::value(sealed);
        t["pairing_locked"] = toml_edit::value(s.locked);
        put_paired(doc, &s.paired);
        Ok(())
    })
}

fn put_paired(doc: &mut DocumentMut, list: &[Paired]) {
    let mut arr = toml_edit::ArrayOfTables::new();
    for p in list.iter().take(airhand_link::host::pairing::MAX_PAIRED) {
        let mut t = toml_edit::Table::new();
        t["key"] = toml_edit::value(&p.key);
        t["name"] = toml_edit::value(&p.name);
        if let Some(dt) = crate::devices::from_millis(p.since) {
            t["since"] = toml_edit::value(dt);
        }
        arr.push(t);
    }
    if let Some(first) = arr.get_mut(0) {
        first
            .decor_mut()
            .set_prefix(format!("\n{}", paired_comment()));
    }
    #[cfg(target_os = "linux")]
    wayland::keep_grants(doc, &mut arr);
    doc.remove("paired");
    if !arr.is_empty() {
        doc.insert("paired", Item::ArrayOfTables(arr));
    }
}

fn host_table(doc: &mut DocumentMut) -> Result<&mut toml_edit::Table> {
    let item = doc.entry("host").or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.decor_mut().set_prefix(format!("\n{}", host_comment()));
        Item::Table(t)
    });
    item.as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("`host` in config.toml must be a table"))
}

/// 控制台的身份（端到端握手里的静态密钥）：`[controller]` 里这个账户解得开的那一把。
///
/// Windows 上配置文件是所有账户共用的，每个账户一把，用各自的 DPAPI 加密（和我的设备里的控制码一样）。
/// 没有就生成一把，返回要保存的那一项（加密过的）：调用方自己写进去（[`save_controller_key`]），
/// Windows 安装版经命名管道交给服务里的被控端写
pub fn controller_identity() -> (Identity, Option<String>) {
    let doc = read_text().and_then(|t| t.parse::<DocumentMut>().ok());
    let found = doc.as_ref().and_then(|doc| {
        doc.get("controller")?
            .get("keys")?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str())
            .find_map(|s| secret::open_bytes(s, secret::Kind::ControllerKey).ok())
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
    });
    if let Some(k) = found {
        return (Identity::from_private(k), None);
    }
    let id = Identity::generate();
    let sealed = match secret::seal_bytes(id.private(), secret::Kind::ControllerKey) {
        Ok(s) => Some(s),
        Err(e) => {
            warn!("can't encrypt the console's identity ({e:#}), it's only kept until restart");
            None
        }
    };
    (id, sealed)
}

/// `[controller]` 里最多这么多把（Windows 上每个账户一把）
const MAX_CONTROLLER_KEYS: usize = 32;

/// 记下控制台的身份（[`controller_identity`] 返回的那一项）。别的账户的原样保留
pub fn save_controller_key(sealed: &str) -> Result<()> {
    let sealed = sealed.trim();
    anyhow::ensure!(
        !sealed.is_empty() && sealed.len() <= 1024 && !sealed.contains(['\n', '\r']),
        "invalid controller key"
    );
    edit(|doc| {
        let item = doc.entry("controller").or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.decor_mut()
                .set_prefix(format!("\n{}", controller_comment()));
            Item::Table(t)
        });
        let t = item
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("`controller` in config.toml must be a table"))?;
        let mut keys = t
            .get("keys")
            .and_then(Item::as_array)
            .cloned()
            .unwrap_or_default();
        if !keys.iter().any(|v| v.as_str() == Some(sealed)) {
            keys.push(sealed);
        }
        while keys.len() > MAX_CONTROLLER_KEYS {
            keys.remove(0);
        }
        t["keys"] = toml_edit::value(keys);
        Ok(())
    })
}

/// 写在 `[controller]` 前面的说明
fn controller_comment() -> String {
    tr!(
        "# 控制台的端到端加密身份（加密保存，Windows 上每个账户一把）。配对过的电脑靠它认出这个控制台；删掉了就要重新配对\n",
        "# The console's end-to-end encryption identity (stored encrypted, one per account on Windows). Paired computers recognize this console by it; delete it and you'll have to pair again\n"
    )
}

/// 加密保存的东西：取回控制码用的密钥、"我的设备"里的控制码、端到端加密的身份密钥和配对码。
///
/// Windows：config.toml 在安装目录里，本机所有账户都能读，所以用 DPAPI 加密（只有同一个账户能解开：
/// 被控端的密钥是 SYSTEM，设备的控制码是保存它的用户），配置文件被别人读到、拷走也没用。
/// macOS / Linux：文件只有本账户能读（600），不加密。
pub(crate) mod secret {
    use anyhow::{Result, bail};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    #[cfg(windows)]
    const ENTROPY: &[u8] = b"airhand control code secret v1";
    #[cfg(windows)]
    const DEVICE_ENTROPY: &[u8] = b"airhand saved device code v1";

    /// 端到端加密用到的密文：各用各的 DPAPI 熵，不能互相冒充
    #[derive(Debug, Clone, Copy)]
    pub enum Kind {
        /// 本机作为被控端的身份密钥（Windows：SYSTEM 的 DPAPI）
        HostKey,
        /// 配对码（同上）
        Pairing,
        /// 控制台的身份密钥（Windows：用户的 DPAPI）
        ControllerKey,
    }

    #[cfg(windows)]
    fn entropy(kind: Kind) -> &'static [u8] {
        match kind {
            Kind::HostKey => b"airhand host identity v1",
            Kind::Pairing => b"airhand pairing code v1",
            Kind::ControllerKey => b"airhand console identity v1",
        }
    }

    /// 加密保存一段字节（Windows：DPAPI；macOS / Linux：文件只有本账户能读，只是 base64）
    pub fn seal_bytes(data: &[u8], kind: Kind) -> Result<String> {
        #[cfg(windows)]
        {
            Ok(STANDARD.encode(dpapi(data, entropy(kind), true)?))
        }
        #[cfg(not(windows))]
        {
            let _ = kind;
            Ok(STANDARD.encode(data))
        }
    }

    pub fn open_bytes(text: &str, kind: Kind) -> Result<Vec<u8>> {
        let raw = STANDARD.decode(text.trim())?;
        #[cfg(windows)]
        let raw = dpapi(&raw, entropy(kind), false)?;
        #[cfg(not(windows))]
        let _ = kind;
        Ok(raw)
    }

    pub fn seal(secret: &[u8; 16]) -> Result<String> {
        #[cfg(windows)]
        {
            Ok(STANDARD.encode(dpapi(secret, ENTROPY, true)?))
        }
        #[cfg(not(windows))]
        {
            Ok(STANDARD.encode(secret))
        }
    }

    pub fn open(text: &str) -> Result<[u8; 16]> {
        let raw = STANDARD.decode(text.trim())?;
        #[cfg(windows)]
        let raw = dpapi(&raw, ENTROPY, false)?;
        match <[u8; 16]>::try_from(raw.as_slice()) {
            Ok(s) => Ok(s),
            Err(_) => bail!("the secret has the wrong length"),
        }
    }

    /// "我的设备"里的控制码写进文件之前（macOS / Linux 原样）
    pub fn seal_device_code(code: &str) -> Result<String> {
        #[cfg(windows)]
        {
            Ok(STANDARD.encode(dpapi(code.as_bytes(), DEVICE_ENTROPY, true)?))
        }
        #[cfg(not(windows))]
        {
            Ok(code.to_string())
        }
    }

    /// 解开加密过的控制码（6 位数字的不用解，调用方直接用）。macOS / Linux 不加密，这里总是失败
    pub fn open_device_code(text: &str) -> Result<String> {
        #[cfg(windows)]
        {
            let raw = dpapi(&STANDARD.decode(text.trim())?, DEVICE_ENTROPY, false)?;
            Ok(String::from_utf8(raw)?)
        }
        #[cfg(not(windows))]
        {
            bail!("{text:?} isn't a control code")
        }
    }

    #[cfg(windows)]
    fn dpapi(data: &[u8], entropy: &[u8], protect: bool) -> Result<Vec<u8>> {
        use anyhow::Context;
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        };

        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: entropy.len() as u32,
            pbData: entropy.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    windows::core::w!("Airhand"),
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
                .context("CryptProtectData")?;
            } else {
                CryptUnprotectData(
                    &input,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
                .context("CryptUnprotectData (was config.toml copied from another computer?)")?;
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(Some(HLOCAL(out.pbData.cast())));
            Ok(bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 第一次连上服务器时记下的指纹：跟着服务器地址走，再记只改值，文件被删掉重新生成时接着用
    #[test]
    fn server_trust_roundtrip_and_survives_regeneration() {
        let mut doc: DocumentMut = template().parse().unwrap();
        put_trust(&mut doc, "relay.example.com:4433", &[0xab; 32]);
        let text = doc.to_string();
        assert!(text.contains(&trust_comment()));
        assert_eq!(
            saved_trust(&text, "relay.example.com:4433"),
            Some([0xab; 32])
        );
        assert_eq!(saved_trust(&text, "other:4433"), None);
        put_trust(&mut doc, "other:4433", &[1; 32]);
        let text = doc.to_string();
        assert_eq!(text.lines().filter(|l| *l == "[server_trust]").count(), 1);
        assert_eq!(text.matches(trust_comment().as_str()).count(), 1);
        assert_eq!(saved_trust(&text, "other:4433"), Some([1; 32]));
        let again = regenerate(Some(&text)).unwrap().to_string();
        assert_eq!(saved_trust(&again, "other:4433"), Some([1; 32]));
        assert!(parse(&again).is_ok());
    }

    #[test]
    fn fingerprint_check_matches_the_parser() {
        let hex = "ab".repeat(32);
        for s in [
            String::new(),
            hex.clone(),
            ["AB"; 32].join(":"),
            format!(" {hex}\n"),
            "ab".repeat(31),
            format!("sha256: {hex}"),
            "é".into(),
        ] {
            assert_eq!(
                super::fingerprint_is_valid(&s),
                airhand_link::net::parse_fingerprint(&s).is_ok(),
                "{s:?}"
            );
        }
    }

    /// 模板就是默认配置；保存控制码、开关自动启动之后能读回来，用户的修改和注释都还在
    #[test]
    fn template_and_edits_roundtrip() {
        let mut text = template();
        assert_eq!(parse(&text).unwrap(), Settings::default());

        // 用户改了服务器地址，加了自己的注释
        text = text.replacen(
            "# server = \"relay.example.com:4433\"",
            "# 我的服务器\nserver = \"relay.example.com:4433\"",
            1,
        );
        let edit = |text: &str, f: &dyn Fn(&mut DocumentMut) -> Result<()>| {
            let mut doc: DocumentMut = text.parse().unwrap();
            f(&mut doc).unwrap();
            doc.to_string()
        };
        let code = Reclaim {
            code: 123_456,
            secret: [7; 16],
        };
        text = edit(&text, &|doc| {
            let t = doc["code"].as_table_mut().unwrap();
            t["code"] = toml_edit::value(i64::from(code.code));
            t["secret"] = toml_edit::value(secret::seal(&code.secret)?);
            doc["autostart"] = toml_edit::value(false);
            Ok(())
        });
        let s = parse(&text).unwrap();
        assert_eq!(s.server, "relay.example.com:4433");
        assert_eq!(s.code(), Some(code));
        assert!(!s.autostart);
        assert!(text.contains("# 我的服务器"));

        // 放弃控制码：表还在（注释也在），只是没有内容
        text = edit(&text, &|doc| {
            let t = doc["code"].as_table_mut().unwrap();
            t.remove("code");
            t.remove("secret");
            Ok(())
        });
        assert_eq!(parse(&text).unwrap().code(), None);
        assert!(text.contains("[code]"));

        // 别的账户 / 别的电脑加密的密钥打不开：当作没有控制码
        let foreign = "[code]\ncode = 123456\nsecret = \"AAAA\"\n";
        assert_eq!(parse(foreign).unwrap().code(), None);
    }

    #[cfg(windows)]
    #[test]
    fn usb_keyboard_mouse_defaults_on_and_is_independent_of_privacy() {
        assert!(parse(&template()).unwrap().usb_keyboard_mouse);
        let invalid = parse("usb_keyboard_mouse = 'false'").unwrap();
        assert!(invalid.usb_keyboard_mouse);
        let mut doc = regenerate(None).unwrap();
        put_privacy_saver_usb(&mut doc, true);
        for on in [false, true] {
            put_usb_keyboard_mouse(&mut doc, on);
            let text = doc.to_string();
            assert_eq!(text.matches("usb_keyboard_mouse = ").count(), 1);
            assert_eq!(parse(&text).unwrap().usb_keyboard_mouse, on);
            doc = regenerate(Some(&text)).unwrap();
            let saved = parse(&doc.to_string()).unwrap();
            assert_eq!(saved.usb_keyboard_mouse, on);
            assert!(saved.privacy_saver_usb);
        }
    }

    #[cfg(windows)]
    #[test]
    fn voice_call_is_off_by_default_and_survives_regeneration() {
        let mut doc = regenerate(None).unwrap();
        assert!(!doc.to_string().contains("voice_call"));
        assert!(!parse(&doc.to_string()).unwrap().voice_call);
        put_voice_call(&mut doc, true);
        let again = regenerate(Some(&doc.to_string())).unwrap();
        assert!(parse(&again.to_string()).unwrap().voice_call);
        let mut again = again;
        put_voice_call(&mut again, false);
        let text = again.to_string();
        assert_eq!(text.matches("voice_call = ").count(), 1);
        assert!(!parse(&text).unwrap().voice_call);
    }

    #[test]
    fn audio_prefs_survive_regeneration_and_reset_defaults() {
        let mut doc = regenerate(None).unwrap();
        let def = parse(&doc.to_string()).unwrap();
        assert_eq!(def.controller_audio, ControllerAudioPrefs::default());
        let custom = ControllerAudioPrefs {
            volume: 135,
            call_voice_volume: 160,
            mic_device: Some("mic-1".into()),
            speaker_device: Some("spk-2".into()),
        };
        put_controller_audio(&mut doc, &custom);
        let again = regenerate(Some(&doc.to_string())).unwrap();
        assert_eq!(parse(&again.to_string()).unwrap().controller_audio, custom);
        let mut again = again;
        put_controller_audio(&mut again, &ControllerAudioPrefs::default());
        assert!(!again.to_string().contains("ctrl_audio_volume"));
        assert!(!again.to_string().contains("ctrl_mic_device"));

        #[cfg(windows)]
        {
            let hp = crate::status::HostCallPrefs {
                speaker_volume: 145,
                mic_device: Some("{0.0.1.00000000}.{mic}".into()),
                speaker_device: Some("{0.0.0.00000000}.{spk}".into()),
            };
            put_voice_call_prefs(&mut doc, &hp);
            let again = regenerate(Some(&doc.to_string())).unwrap();
            assert_eq!(parse(&again.to_string()).unwrap().voice_call_prefs, hp);
            let mut again = again;
            put_voice_call_prefs(&mut again, &crate::status::HostCallPrefs::default());
            assert!(!again.to_string().contains("voice_call_speaker_volume"));
            assert!(!again.to_string().contains("voice_call_mic_device"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn audio_exclude_is_optional_and_survives_regeneration() {
        let mut doc = regenerate(None).unwrap();
        assert_eq!(parse(&doc.to_string()).unwrap().audio_exclude, None);
        put_audio_exclude(&mut doc, Some("QQ.exe"));
        let again = regenerate(Some(&doc.to_string())).unwrap();
        assert_eq!(parse(&again.to_string()).unwrap().audio_exclude.as_deref(), Some("QQ.exe"));
        let mut again = again;
        put_audio_exclude(&mut again, None);
        assert!(!again.to_string().contains("audio_exclude"));
        assert_eq!(parse("audio_exclude = \"C:\\\\x.exe\"").unwrap().audio_exclude, None);
    }

    #[cfg(windows)]
    #[test]
    fn virtual_display_gpu_is_optional() {
        assert_eq!(parse(&template()).unwrap().virtual_display_gpu, None);
        assert_eq!(
            parse("virtual_display_gpu = '  '")
                .unwrap()
                .virtual_display_gpu,
            None
        );
        let s = parse("virtual_display_gpu = '  NVIDIA GeForce RTX 4080  '").unwrap();
        assert_eq!(
            s.virtual_display_gpu.as_deref(),
            Some("NVIDIA GeForce RTX 4080")
        );

        let mut doc = regenerate(None).unwrap();
        put_virtual_display_gpu(&mut doc, "NVIDIA GeForce RTX 4080");
        let text = doc.to_string();
        assert_eq!(parse(&text).unwrap(), s);
        let mut doc = regenerate(Some(&text)).unwrap();
        assert_eq!(parse(&doc.to_string()).unwrap(), s);
        put_virtual_display_gpu(&mut doc, "default");
        assert_eq!(doc["virtual_display_gpu"].as_str(), Some("default"));
        put_virtual_display_gpu(&mut doc, "");
        assert_eq!(doc.to_string(), template());
    }

    #[test]
    fn privacy_policy_preserves_the_old_permission_and_defaults_to_manual() {
        use PrivacyPolicy::*;
        let policy = |s: &str| parse(s).unwrap().privacy_policy;
        assert_eq!(policy(&template()), Manual);
        assert_eq!(policy("privacy_mode = true"), Manual);
        assert_eq!(policy("privacy_mode = false"), Disabled);
        assert_eq!(policy("privacy_on_start = true"), Automatic);
        assert_eq!(policy("privacy_on_start = 'true'"), Manual);
        let conflict = "privacy_mode = false\nprivacy_on_start = true\n[code]\n";
        assert_eq!(policy(conflict), Disabled);
        assert_eq!(
            policy(&regenerate(Some(conflict)).unwrap().to_string()),
            Disabled
        );

        let mut doc = regenerate(None).unwrap();
        for p in [Automatic, Disabled, Manual] {
            put_privacy_policy(&mut doc, p);
            let text = doc.to_string();
            assert_eq!(text.matches("privacy_mode = ").count(), 1);
            assert_eq!(text.matches("privacy_on_start = ").count(), 1);
            assert_eq!(policy(&text), p);
            assert_eq!(policy(&regenerate(Some(&text)).unwrap().to_string()), p);
        }
    }

    #[cfg(windows)]
    #[test]
    fn privacy_method_does_not_grant_permission() {
        let defaults = parse(&template()).unwrap();
        assert_eq!(
            defaults.privacy_saver,
            crate::sysinfo::windows_build() >= 19041
        );
        assert!(!defaults.privacy_saver_usb);
        let invalid = parse("privacy_saver_usb = 'true'").unwrap();
        assert!(!invalid.privacy_saver_usb);
        let mut doc: DocumentMut = "privacy_mode = false\n[code]\n".parse().unwrap();
        put_privacy_saver(&mut doc, true);
        put_privacy_saver_usb(&mut doc, true);
        let text = doc.to_string();
        let settings = parse(&text).unwrap();
        assert_eq!(settings.privacy_policy, PrivacyPolicy::Disabled);
        assert!(settings.privacy_saver);
        let again = regenerate(Some(&text)).unwrap();
        assert!(parse(&again.to_string()).unwrap().privacy_saver);
        put_privacy_saver(&mut doc, false);
        let again = regenerate(Some(&doc.to_string())).unwrap();
        let settings = parse(&again.to_string()).unwrap();
        assert_eq!(settings.privacy_policy, PrivacyPolicy::Disabled);
        assert!(!settings.privacy_saver);
        assert!(settings.privacy_saver_usb);
        put_privacy_saver_usb(&mut doc, false);
        assert!(!parse(&doc.to_string()).unwrap().privacy_saver_usb);
    }

    /// 远程控制结束后默认不锁屏（模板里没有这一项）；在设置里打开时记下，带一段说明，之后只改值；
    /// 文件被删掉重新生成时接着用
    #[test]
    fn lock_on_end_is_saved() {
        let tpl = template();
        assert!(!tpl.contains("lock_on_end"));
        assert!(!parse(&tpl).unwrap().lock_on_end);

        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_lock_on_end(&mut doc, true);
        let text = doc.to_string();
        let note = lock_on_end_note();
        let note = note.lines().next().unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(at(note) < at("lock_on_end = true"));
        assert!(at("lock_on_end = true") < at("[code]"));
        assert!(parse(&text).unwrap().lock_on_end);

        put_lock_on_end(&mut doc, false);
        let text = doc.to_string();
        assert_eq!(text.matches(note).count(), 1);
        assert_eq!(text.matches("lock_on_end = ").count(), 1);
        assert!(!parse(&text).unwrap().lock_on_end);

        put_lock_on_end(&mut doc, true);
        let again = regenerate(Some(&doc.to_string())).unwrap().to_string();
        assert!(parse(&again).unwrap().lock_on_end);
    }

    #[test]
    fn host_view_only_is_opt_in_and_survives_regeneration() {
        let mut doc: DocumentMut = template().parse().unwrap();
        assert!(!parse(&doc.to_string()).unwrap().host_view_only);
        put_host_view_only(&mut doc, true);
        let again = regenerate(Some(&doc.to_string())).unwrap();
        assert!(parse(&again.to_string()).unwrap().host_view_only);
        put_host_view_only(&mut doc, false);
        assert!(!parse(&doc.to_string()).unwrap().host_view_only);
    }

    /// 远程终端默认允许（模板里没有这一项）；在托盘里关掉时记下，带一段说明；文件被删掉重新生成时接着用。
    /// 手动写的 shell 原样读出来
    #[test]
    fn remote_terminal_is_saved() {
        let tpl = template();
        assert!(!tpl.contains("remote_terminal"));
        let s = parse(&tpl).unwrap();
        assert!(s.remote_terminal);
        assert_eq!(s.terminal_shell, None);

        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_remote_terminal(&mut doc, false);
        let text = doc.to_string();
        let note = remote_terminal_note();
        let note = note.lines().next().unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(at(note) < at("remote_terminal = false"));
        assert!(!parse(&text).unwrap().remote_terminal);
        put_remote_terminal(&mut doc, true);
        assert_eq!(doc.to_string().matches("remote_terminal = ").count(), 1);

        put_remote_terminal(&mut doc, false);
        let again = regenerate(Some(&doc.to_string())).unwrap().to_string();
        assert!(!parse(&again).unwrap().remote_terminal);

        // 顶层的设置要写在表之前
        let shell = format!("terminal_shell = '\"C:\\Git\\bin\\bash.exe\" --login'\n{tpl}");
        assert_eq!(
            parse(&shell).unwrap().terminal_shell.as_deref(),
            Some("\"C:\\Git\\bin\\bash.exe\" --login")
        );
    }

    /// 不自动睡眠默认关（模板里没有这一项）；在菜单里打开时记下，带一段说明，之后只改值；
    /// 文件被删掉重新生成时接着用
    #[test]
    fn prevent_sleep_is_saved() {
        let tpl = template();
        assert!(!tpl.contains("prevent_sleep"));
        assert!(!parse(&tpl).unwrap().prevent_sleep);

        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_prevent_sleep(&mut doc, true);
        let text = doc.to_string();
        let note = prevent_sleep_note();
        let note = note.lines().next().unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(at(note) < at("prevent_sleep = true"));
        assert!(at("prevent_sleep = true") < at("[code]"));
        assert!(parse(&text).unwrap().prevent_sleep);

        put_prevent_sleep(&mut doc, false);
        let text = doc.to_string();
        assert_eq!(text.matches(note).count(), 1);
        assert_eq!(text.matches("prevent_sleep = ").count(), 1);
        assert!(!parse(&text).unwrap().prevent_sleep);

        put_prevent_sleep(&mut doc, true);
        let again = regenerate(Some(&doc.to_string())).unwrap().to_string();
        assert!(parse(&again).unwrap().prevent_sleep);
    }

    /// 远程控制时暂停隔空投送默认关（模板里没有这一项）；在菜单里打开时记下，带一段说明，之后只改值；
    /// 文件被删掉重新生成时接着用
    #[test]
    fn pause_awdl_is_saved() {
        let tpl = template();
        assert!(!tpl.contains("pause_awdl"));
        assert!(!parse(&tpl).unwrap().pause_awdl);

        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_pause_awdl(&mut doc, true);
        let text = doc.to_string();
        let note = pause_awdl_note();
        let note = note.lines().next().unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(at(note) < at("pause_awdl = true"));
        assert!(at("pause_awdl = true") < at("[code]"));
        assert!(parse(&text).unwrap().pause_awdl);

        put_pause_awdl(&mut doc, false);
        let text = doc.to_string();
        assert_eq!(text.matches(note).count(), 1);
        assert_eq!(text.matches("pause_awdl = ").count(), 1);
        assert!(!parse(&text).unwrap().pause_awdl);

        put_pause_awdl(&mut doc, true);
        let again = regenerate(Some(&doc.to_string())).unwrap().to_string();
        assert!(parse(&again).unwrap().pause_awdl);
    }

    /// 更新的设置默认是正式版、自动检查（模板里没有）；切换时记下，带说明，之后只改值；
    /// 文件被删掉重新生成时接着用；认不出来的通道当作正式版
    #[test]
    fn update_settings_are_saved() {
        use crate::update::Channel;
        let tpl = template();
        assert!(!tpl.contains("update_channel") && !tpl.contains("check_updates"));
        let s = parse(&tpl).unwrap();
        assert_eq!((s.update_channel, s.check_updates), (Channel::Stable, true));

        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_update_channel(&mut doc, Channel::Prerelease);
        put_check_updates(&mut doc, false);
        let text = doc.to_string();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(
            at(update_channel_note().lines().next().unwrap())
                < at("update_channel = \"prerelease\"")
        );
        assert!(at("check_updates = false") < at("[code]"));
        let s = parse(&text).unwrap();
        assert_eq!(
            (s.update_channel, s.check_updates),
            (Channel::Prerelease, false)
        );

        put_update_channel(&mut doc, Channel::Stable);
        let text = doc.to_string();
        assert_eq!(text.matches("update_channel = ").count(), 1);
        assert_eq!(parse(&text).unwrap().update_channel, Channel::Stable);

        put_update_channel(&mut doc, Channel::Prerelease);
        let again = parse(&regenerate(Some(&doc.to_string())).unwrap().to_string()).unwrap();
        assert_eq!(
            (again.update_channel, again.check_updates),
            (Channel::Prerelease, false)
        );

        let odd = parse(&format!("update_channel = \"beta\"\n{tpl}")).unwrap();
        assert_eq!(odd.update_channel, Channel::Stable);
    }

    fn device(code: &str) -> crate::devices::Device {
        crate::devices::Device {
            server: String::new(),
            code: code.into(),
            alias: None,
            name: format!("PC-{code}"),
            os: "macOS 15.3".into(),
            resume: None,
            last_used: 1_762_597_230_000,
            quality: None,
            mouse: None,
            swap_ctrl_command: false,
            av_sync: false,
            all_displays: false,
            audio_off: false,
            clipboard_off: false,
            follow_cursor: false,
            thumbnail_input: false,
            shortcut_mode: None,
            view_style: Some(crate::devices::ViewStyle::Native { percent: 75 }),
            virtual_display: Some(airhand_proto::session::VirtualDisplaySettings {
                scale: 125,
                ..Default::default()
            }),
            host_key: None,
        }
    }

    /// 被控端的身份、配对码、配对过的控制端、控制台的身份：保存之后读得回来，文件被删掉重新生成时接着用
    #[test]
    fn security_state_roundtrip_and_survives_regeneration() {
        let mut doc: DocumentMut = template().parse().unwrap();
        let key = [9u8; 32];
        host_table(&mut doc).unwrap()["key"] =
            toml_edit::value(secret::seal_bytes(&key, secret::Kind::HostKey).unwrap());
        let t = host_table(&mut doc).unwrap();
        t["pairing"] =
            toml_edit::value(secret::seal_bytes(b"482913", secret::Kind::Pairing).unwrap());
        t["pairing_locked"] = toml_edit::value(true);
        let paired = vec![Paired {
            key: "cd".repeat(32),
            name: "DESIGN-PC".into(),
            since: 1_762_597_230_000,
        }];
        put_paired(&mut doc, &paired);
        let text = doc.to_string();
        assert!(text.contains(&host_comment()));
        assert!(text.contains(&paired_comment()));
        let s = host_security_in(&text.parse().unwrap());
        assert_eq!(s.key, Some(key));
        let state = PairingState {
            code: "482913".into(),
            locked: true,
            paired: paired.clone(),
        };
        assert_eq!(s.pairing, state);
        // 设置不受影响
        assert_eq!(parse(&text).unwrap(), Settings::default());
        // 文件被删掉之后重新生成：身份和配对都还在
        let again = regenerate(Some(&text)).unwrap();
        let s = host_security_in(&again);
        assert_eq!(s.key, Some(key));
        assert_eq!(s.pairing, state);

        // 一次保存整个配对状态：更换控制码之后没有配对过的了，[[paired]] 也没了，身份不动
        let mut doc = again;
        let next = PairingState {
            code: "731205".into(),
            locked: false,
            paired: Vec::new(),
        };
        let sealed = secret::seal_bytes(next.code.as_bytes(), secret::Kind::Pairing).unwrap();
        let t = host_table(&mut doc).unwrap();
        t["pairing"] = toml_edit::value(sealed);
        t["pairing_locked"] = toml_edit::value(next.locked);
        put_paired(&mut doc, &next.paired);
        let text = doc.to_string();
        assert!(!text.contains("[[paired]]"));
        let s = host_security_in(&text.parse().unwrap());
        assert_eq!((s.key, s.pairing), (Some(key), next));
    }

    /// 选过的界面语言：写在设置后面、带一段说明，再选只改值；文件被删掉重新生成时接着用；没写、写错了就跟随系统语言
    #[test]
    fn language_is_saved() {
        assert_eq!(parse("").unwrap().language, None);
        assert_eq!(parse("language = \"en\"").unwrap().language, Some(Lang::En));
        assert_eq!(
            parse("language = \" zh \"").unwrap().language,
            Some(Lang::Zh)
        );
        assert_eq!(parse("language = \"fr\"").unwrap().language, None);

        let tpl = template();
        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_language(&mut doc, Lang::En);
        let text = doc.to_string();
        let note = language_note();
        let note = note.lines().next().unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(
            text.starts_with(tpl.lines().next().unwrap()),
            "开头的说明不在第一行了"
        );
        assert!(at(note) < at("language = \"en\""));
        assert!(at("language = \"en\"") < at("[code]"));
        // Windows 的模板里有 autostart：排在它后面
        #[cfg(windows)]
        assert!(at("autostart = true") < at(note));
        for line in tpl.lines().filter(|l| !l.is_empty()) {
            assert!(text.contains(line), "少了 {line:?}");
        }
        assert_eq!(parse(&text).unwrap().language, Some(Lang::En));

        put_language(&mut doc, Lang::Zh);
        let text = doc.to_string();
        assert_eq!(text.matches(note).count(), 1);
        assert_eq!(text.matches("language = ").count(), 1);
        let s = parse(&text).unwrap();
        assert_eq!(s.language, Some(Lang::Zh));
        assert_eq!(
            s,
            Settings {
                language: Some(Lang::Zh),
                ..Settings::default()
            }
        );

        let again = regenerate(Some(&text)).unwrap().to_string();
        assert_eq!(parse(&again).unwrap().language, Some(Lang::Zh));
        assert_eq!(again.matches("language = ").count(), 1);
    }

    #[test]
    fn software_cursor_is_opt_in_and_survives_regeneration() {
        let mut doc = regenerate(None).unwrap();
        assert!(!parse(&doc.to_string()).unwrap().software_cursor);
        assert!(!parse("software_cursor = 1").unwrap().software_cursor);
        put_software_cursor(&mut doc, true);
        let mut again = regenerate(Some(&doc.to_string())).unwrap();
        assert!(parse(&again.to_string()).unwrap().software_cursor);
        put_software_cursor(&mut again, false);
        assert!(!parse(&again.to_string()).unwrap().software_cursor);
    }

    /// 主题色和首页背景：没选过时不写；选过的重新生成时接着用；写错了就当没选过
    #[test]
    fn look_is_saved() {
        let mut doc = regenerate(None).unwrap();
        let s = parse(&doc.to_string()).unwrap();
        assert_eq!((s.accent, s.backdrop), (None, None));
        put_look(&mut doc, Some("#7c3aed"), Some("waves"));
        put_look(&mut doc, Some("none"), None);
        let text = doc.to_string();
        assert_eq!(text.matches("accent = ").count(), 1);
        let again = regenerate(Some(&text)).unwrap().to_string();
        let s = parse(&again).unwrap();
        assert_eq!(s.accent.as_deref(), Some("none"));
        assert_eq!(s.backdrop.as_deref(), Some("waves"));
        let bad = parse("accent = \"blue\"\nbackdrop = \"stars\"").unwrap();
        assert_eq!((bad.accent, bad.backdrop), (None, None));
    }

    /// 主窗口的外观：默认跟随系统；选过的写在设置里、再选只改值；文件被删掉重新生成时接着用；写错了就跟随系统
    #[test]
    fn theme_is_saved() {
        use crate::theme::Theme;
        assert_eq!(parse("").unwrap().theme, Theme::System);
        assert_eq!(parse("theme = \"dark\"").unwrap().theme, Theme::Dark);
        assert_eq!(parse("theme = \"purple\"").unwrap().theme, Theme::System);

        let mut doc: DocumentMut = template().parse().unwrap();
        put_theme(&mut doc, Theme::Light);
        put_theme(&mut doc, Theme::Dark);
        let text = doc.to_string();
        assert_eq!(text.matches("theme = ").count(), 1);
        assert_eq!(
            text.matches(theme_note().lines().next().unwrap()).count(),
            1
        );
        assert!(text.find("theme = \"dark\"").unwrap() < text.find("[code]").unwrap());
        assert_eq!(parse(&text).unwrap().theme, Theme::Dark);

        let again = regenerate(Some(&text)).unwrap().to_string();
        assert_eq!(parse(&again).unwrap().theme, Theme::Dark);
    }

    /// 我的设备写在 [code] 后面，带一段说明；再次保存时整个换掉，说明只有一份；删光了就没有 [[device]]
    #[test]
    fn devices_in_the_file() {
        let mut doc: DocumentMut = template().parse().unwrap();
        put_devices(&mut doc, &[device("482913"), device("731205")]);
        let text = doc.to_string();
        assert_eq!(text.matches("[[device]]").count(), 2);
        assert!(text.find("[code]").unwrap() < text.find("[[device]]").unwrap());
        let comment = devices_comment();
        let first_line = comment.lines().next().unwrap();
        assert!(text.contains(first_line));
        let reread: DocumentMut = text.parse().unwrap();
        assert_eq!(
            crate::devices::entries(&reread),
            vec![device("482913"), device("731205")]
        );
        // 设置不受影响
        assert_eq!(parse(&text).unwrap(), Settings::default());

        let mut doc = reread;
        put_devices(&mut doc, &[device("731205")]);
        let text = doc.to_string();
        assert_eq!(text.matches("[[device]]").count(), 1);
        assert_eq!(text.matches(first_line).count(), 1);

        let mut doc: DocumentMut = text.parse().unwrap();
        put_devices(&mut doc, &[]);
        assert!(!doc.to_string().contains("[[device]]"));
        assert!(doc.to_string().contains("[code]"));
    }

    /// 文件被删掉后重新生成：服务器设置、控制码、开机自动启动、我的设备接着用
    #[test]
    fn regenerate_keeps_state() {
        let mut doc: DocumentMut = template().parse().unwrap();
        doc["server"] = toml_edit::value("relay.example.com:4433");
        doc["autostart"] = toml_edit::value(false);
        let code = Reclaim {
            code: 654_321,
            secret: [9; 16],
        };
        let t = doc["code"].as_table_mut().unwrap();
        t["code"] = toml_edit::value(i64::from(code.code));
        t["secret"] = toml_edit::value(secret::seal(&code.secret).unwrap());
        put_devices(&mut doc, &[device("482913")]);
        let before = doc.to_string();

        let after = regenerate(Some(&before)).unwrap().to_string();
        let s = parse(&after).unwrap();
        assert_eq!(s.server, "relay.example.com:4433");
        assert_eq!(s.server_fp, DEFAULT_SERVER_FP);
        assert_eq!(s.code(), Some(code));
        // 开机自动启动（Windows）、登录时自动启动的记录（macOS）接着用；Linux 没有这一项，是默认值
        assert_eq!(s.autostart, cfg!(target_os = "linux"));
        assert_eq!(
            crate::devices::entries(&after.parse().unwrap()),
            vec![device("482913")]
        );
        // 模板的注释都还在，而且在原来的位置
        let tpl = template();
        let secret_note = tpl.lines().find(|l| l.starts_with("# secret")).unwrap();
        assert!(after.lines().next().unwrap().starts_with("# Airhand"));
        assert!(after.find(secret_note).unwrap() < after.find("[code]").unwrap());

        // 之前的文件是手写的、没有注释：生成的文件照样有说明
        let bare = format!(
            "[code]\ncode = 654321\nsecret = \"{}\"\n",
            secret::seal(&code.secret).unwrap()
        );
        let after = regenerate(Some(&bare)).unwrap().to_string();
        assert!(after.contains(secret_note));
        assert_eq!(parse(&after).unwrap().code(), Some(code));

        // 不知道之前的内容（或者之前的内容坏了）：就是默认配置
        assert_eq!(regenerate(None).unwrap().to_string(), template());
        assert_eq!(regenerate(Some("[code")).unwrap().to_string(), template());
    }

    /// macOS / Linux 的模板里没有 autostart（macOS 上有没有它表示是否已经按默认打开过登录时自动启动）。
    /// 加上时带一段说明，排在文件开头的说明后面、[code] 的说明前面；之后只改值
    #[test]
    #[cfg(not(windows))]
    fn autostart_goes_after_the_header() {
        let tpl = template();
        let mut doc: DocumentMut = tpl.parse().unwrap();
        assert!(!doc.contains_key("autostart"));
        put_autostart(&mut doc, true);
        let text = doc.to_string();
        println!("{text}");
        let note = autostart_note();
        let note = note.lines().next().unwrap();
        let first_line = tpl.lines().next().unwrap();
        let fp_line = tpl.lines().find(|l| l.starts_with("# server_fp")).unwrap();
        let code_note = tpl
            .lines()
            .rev()
            .skip_while(|l| !l.starts_with("[code]"))
            .skip(1)
            .take_while(|l| l.starts_with('#'))
            .last()
            .unwrap();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(text.starts_with(first_line), "开头的说明不在第一行了");
        assert!(at(fp_line) < at(note));
        assert!(at(note) < at("autostart = true"));
        assert!(at("autostart = true") < at(code_note));
        assert!(at(code_note) < at("[code]"));
        // 空行隔开，不和前后的说明挤在一起
        assert!(text.contains(&format!("\n\n{note}")));
        assert!(text.contains(&format!("autostart = true\n\n{code_note}")));
        // 模板里原有的说明一行都不少
        for line in tpl.lines().filter(|l| !l.is_empty()) {
            assert!(text.contains(line), "少了 {line:?}");
        }
        assert!(parse(&text).unwrap().autostart);

        // 再改只改值，说明只有一份
        put_autostart(&mut doc, false);
        let text = doc.to_string();
        assert_eq!(text.matches(note).count(), 1);
        assert!(!parse(&text).unwrap().autostart);

        // 用户自己写了 server：加在它后面，开头的说明不动
        let mine = tpl.replacen(
            "# server = \"relay.example.com:4433\"",
            "server = \"relay.example.com:4433\"",
            1,
        );
        let mut doc: DocumentMut = mine.parse().unwrap();
        put_autostart(&mut doc, true);
        let text = doc.to_string();
        assert!(text.starts_with(first_line));
        assert!(text.find("server = ").unwrap() < text.find("autostart = true").unwrap());
        let s = parse(&text).unwrap();
        assert!(s.autostart);
        assert_eq!(s.server, "relay.example.com:4433");
    }

    /// 真正的文件：
    /// * 没有时按默认配置生成（macOS / Linux：目录 700、文件 600），保存的控制码和设备读得回来；
    /// * 运行中文件、或者整个目录被删掉，很快就按默认配置重新生成，控制码和设备还在，删之前手动改过的也在
    #[test]
    fn file_lifecycle() {
        use std::time::Instant;
        let root = std::env::temp_dir().join(format!(
            "airhand-config-test-{:016x}",
            rand::random::<u64>()
        ));
        let dir = root.join("airhand");
        let file = dir.join(FILE_NAME);
        TEST_PATH.with(|p| *p.borrow_mut() = Some(file.clone()));
        let wait_for = |what: &str, ok: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ok() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        #[cfg(unix)]
        let mode = |p: &Path| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p).unwrap().permissions().mode() & 0o777
        };

        // 第一次运行：目录和文件都没有
        ensure_file().unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), template());
        #[cfg(unix)]
        {
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }

        let code = Reclaim {
            code: 654_321,
            secret: [3; 16],
        };
        save_code(Some(code)).unwrap();
        let mut d = device("482913");
        save_devices(&crate::devices::for_file(vec![d.clone()]).unwrap()).unwrap();
        // 旧版没有写 server 的设备归主服务器，不属于新增的任何服务器。
        d.server = DEFAULT_SERVER.to_string();
        assert_eq!(crate::devices::load(), vec![d.clone()]);
        assert_eq!(parse(&read_text().unwrap()).unwrap().code(), Some(code));
        // Windows：文件里没有明文的控制码
        #[cfg(windows)]
        assert!(!read_text().unwrap().contains("code = \"482913\""));
        #[cfg(not(windows))]
        assert!(read_text().unwrap().contains("code = \"482913\""));

        keep_file();
        std::fs::remove_file(&file).unwrap();
        wait_for("the file to be recreated", &|| file.exists());
        let text = read_text().unwrap();
        assert!(text.starts_with("# Airhand"));
        assert_eq!(parse(&text).unwrap().code(), Some(code));
        assert_eq!(crate::devices::load(), vec![d.clone()]);

        // 手动给设备起了个名字，然后整个目录被删掉
        let edited = text.replace(
            "name = \"PC-482913\"",
            "name = \"PC-482913\"\nalias = \"书房\"",
        );
        assert_ne!(edited, text);
        std::fs::write(&file, edited).unwrap();
        d.alias = Some("书房".into());
        wait_for("the edit to be noticed", &|| {
            last().as_deref().is_some_and(|t| t.contains("书房"))
        });
        std::fs::remove_dir_all(&dir).unwrap();
        wait_for("the directory to be recreated", &|| file.exists());
        assert_eq!(crate::devices::load(), vec![d]);
        assert_eq!(parse(&read_text().unwrap()).unwrap().code(), Some(code));
        #[cfg(unix)]
        {
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }

        STOP_KEEPING.store(true, std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(KEEP_CHECK * 4);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 服务器地址：host:port，端口 1~65535，IPv6 写在方括号里（和控制台的 validServer、Android 的设置一样）
    #[test]
    fn server_address_rules() {
        for ok in [
            "relay.example.com:4433",
            "127.0.0.1:1",
            "[2001:db8::1]:65535",
            "中转.example:4433",
        ] {
            assert!(check_server(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "relay.example.com",
            ":4433",
            "relay:",
            "relay:0",
            "relay:65536",
            "relay:+443",
            "relay:44a",
            "re lay:4433",
            "2001:db8::1:4433",
            "[2001:db8::1:4433",
        ] {
            assert!(check_server(bad).is_err(), "{bad}");
        }
        // 填的时候带了空白、指纹带冒号和大写：整理之后再用
        let c = ServerChoice::new(" relay:4433 \n", &["AB"; 32].join(":")).unwrap();
        assert_eq!(c.server, "relay:4433");
        assert_eq!(c.fingerprint, "ab".repeat(32));
        assert_eq!(
            ServerChoice::new("relay:4433", " ").unwrap().fingerprint,
            ""
        );
        assert!(ServerChoice::new("relay:4433", "abcd").is_err());
        assert!(ServerChoice::new("relay", "").is_err());
    }

    /// 控制台里改的服务器设置：写在开头的设置里、带说明，读得回来；再改只改值；改回编译进程序的就去掉这一项，
    /// 文件开头的说明和模板里原有的说明一行都不少
    #[test]
    fn server_settings_are_saved() {
        let tpl = template();
        let mut doc: DocumentMut = tpl.parse().unwrap();
        let fp = "cd".repeat(32);
        let mine = ServerChoice::new("relay.example.net:4433", &fp).unwrap();
        put_server(&mut doc, &mine);
        let text = doc.to_string();
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(
            text.starts_with(tpl.lines().next().unwrap()),
            "开头的说明不在第一行了"
        );
        assert!(
            at(server_note().lines().next().unwrap()) < at("server = \"relay.example.net:4433\"")
        );
        assert!(at(&format!("server_fp = \"{fp}\"")) < at("[code]"));
        for line in tpl.lines().filter(|l| !l.is_empty()) {
            assert!(text.contains(line), "少了 {line:?}");
        }
        let s = parse(&text).unwrap();
        assert_eq!(
            (s.server.as_str(), s.server_fp.as_str()),
            ("relay.example.net:4433", fp.as_str())
        );

        // 再改：只改值，说明只有一份。不固定指纹也要写上（编译进程序的可能有指纹）
        let mut doc: DocumentMut = text.parse().unwrap();
        put_server(
            &mut doc,
            &ServerChoice::new("relay.example.org:4433", "").unwrap(),
        );
        let text = doc.to_string();
        assert_eq!(text.matches("\nserver = ").count(), 1);
        assert_eq!(
            text.matches(server_note().lines().next().unwrap()).count(),
            1
        );
        let s = parse(&text).unwrap();
        assert_eq!(s.server, "relay.example.org:4433");
        if DEFAULT_SERVER_FP.is_empty() {
            assert!(!text.contains("\nserver_fp = "));
        } else {
            assert!(text.contains("\nserver_fp = \"\""));
            assert_eq!(s.server_fp, "");
        }
        // 文件被删掉重新生成：服务器设置还在
        let again = parse(&regenerate(Some(&text)).unwrap().to_string()).unwrap();
        assert_eq!((again.server, again.server_fp), (s.server, s.server_fp));

        // 改回编译进程序的：两项都去掉，文件回到原来的样子
        let mut doc: DocumentMut = text.parse().unwrap();
        put_server(
            &mut doc,
            &ServerChoice::new(DEFAULT_SERVER, DEFAULT_SERVER_FP).unwrap(),
        );
        let text = doc.to_string();
        assert_eq!(text, tpl);
        assert_eq!(parse(&text).unwrap(), Settings::default());

        // 前面已经有别的设置（界面语言）时也一样：去掉之后开头的说明还在第一行，别的设置不动
        let mut doc: DocumentMut = tpl.parse().unwrap();
        put_server(&mut doc, &mine);
        put_language(&mut doc, Lang::En);
        put_server(
            &mut doc,
            &ServerChoice::new(DEFAULT_SERVER, DEFAULT_SERVER_FP).unwrap(),
        );
        let text = doc.to_string();
        assert!(
            text.starts_with(tpl.lines().next().unwrap()),
            "开头的说明不在第一行了"
        );
        for line in tpl.lines().filter(|l| !l.is_empty()) {
            assert!(text.contains(line), "少了 {line:?}");
        }
        assert!(
            !text.contains("\nserver = ") && !text.contains(server_note().lines().next().unwrap())
        );
        let s = parse(&text).unwrap();
        assert_eq!(s.language, Some(Lang::En));
        assert_eq!(s.server, DEFAULT_SERVER);

        // 用户自己写的 server（没有我们的说明）：改的时候只改值，留着他的注释
        let hand = tpl.replacen(
            "# server = \"relay.example.com:4433\"",
            "# 我的服务器\nserver = \"relay.example.com:4433\"",
            1,
        );
        let mut doc: DocumentMut = hand.parse().unwrap();
        put_server(&mut doc, &mine);
        let text = doc.to_string();
        assert!(text.contains("# 我的服务器\nserver = \"relay.example.net:4433\""));
    }

    /// macOS 的配置目录以 bundle ID 命名，要和 tauri.conf.json 一致
    #[test]
    fn bundle_id_matches_tauri_conf() {
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains(&format!("\"identifier\": \"{BUNDLE_ID}\"")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_hw_encoder_config_roundtrip() {
        let s = parse("hw_encoder = \"nvenc\"\nvaapi_device = \"/dev/dri/renderD128\"\n").unwrap();
        assert_eq!(s.hw_encoder, HwEncoderPref::Nvenc);
        assert_eq!(s.vaapi_device.as_deref(), Some("/dev/dri/renderD128"));

        let s = parse("hw_encoder = \"VAAPI\"\n").unwrap();
        assert_eq!(s.hw_encoder, HwEncoderPref::Vaapi);

        let s = parse("hw_encoder = \"software\"\n").unwrap();
        assert_eq!(s.hw_encoder, HwEncoderPref::Software);

        let s = parse("hw_encoder = \"invalid\"\n").unwrap();
        assert_eq!(s.hw_encoder, HwEncoderPref::Auto);

        let regen = regenerate(Some(
            "hw_encoder = \"vaapi\"\nvaapi_device = \"/dev/dri/renderD128\"\n",
        ))
        .unwrap()
        .to_string();
        assert!(
            regen.starts_with("# Airhand"),
            "regenerated config must keep the file header banner first:\n{regen}"
        );
        let parsed = parse(&regen).unwrap();
        assert_eq!(parsed.hw_encoder, HwEncoderPref::Vaapi);
        assert_eq!(parsed.vaapi_device.as_deref(), Some("/dev/dri/renderD128"));
    }
}
