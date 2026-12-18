//! 托盘 ⇄ 系统服务里的被控端：命名管道，每行一条 JSON 消息。
//!
//! * 管道名带会话编号（`\\.\pipe\airhand-host-<会话>`），每个会话的托盘只连自己会话里的被控端；
//!   被控端还会核对连上来的进程是不是在同一个会话里；
//! * 只有交互登录的用户（和 SYSTEM、管理员）能连接，而且不能另开同名管道冒充被控端（见 [`PIPE_SDDL`]）；
//!   托盘还会核对管道的所有者是 SYSTEM（或管理员），普通用户的程序抢先开了同名管道也骗不了托盘；
//! * 被控端 → 托盘：[`AgentStatus`]，连上时发一次，之后有变化就发；终端输出只回答请求它的托盘；
//! * 托盘 → 被控端：[`ToAgent`]。

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer, ServerOptions};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY, HANDLE};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_NONE, FILE_WRITE_DATA,
    OPEN_EXISTING,
};
use windows::Win32::System::Pipes::GetNamedPipeClientSessionId;
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::core::HSTRING;

use crate::host::HostCmd;
use crate::host::gate::DesktopGate;
use crate::host::terminal::{self, TerminalChunk};
use crate::status::{HostStatus, ServiceStatus, StatusHub};

/// 管道的访问权限：SYSTEM、管理员和创建者（OW，所有者）完全控制；交互登录的用户（IU）可以读写，
/// 但没有 `FILE_CREATE_PIPE_INSTANCE`（0x12019b = 读 + 写数据，不含 FILE_APPEND_DATA），不能再开一个同名的
/// 管道实例冒充被控端
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x12019b;;;IU)";

/// 本进程所在的会话
pub(super) fn my_session() -> u32 {
    let mut s = 0;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut s);
    }
    s
}

fn pipe_name(session: u32) -> String {
    format!(r"\\.\pipe\airhand-host-{session}")
}

/// 被控端 → 托盘
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub host: HostStatus,
    pub autostart: bool,
    /// 被控端现在用的中转服务器设置。托盘的控制台跟着它：控制台里改了服务器设置，被控端写进配置文件、换好了，
    /// 托盘这边再换（见 [`ToAgent::SetServer`]）
    #[serde(default)]
    pub server: Option<crate::config::ServerChoice>,
    #[serde(default)]
    pub relays: Vec<crate::config::relays::Relay>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum FromAgent {
    Status(Box<AgentStatus>),
    Terminal { output: Option<TerminalChunk> },
}

/// 托盘 → 被控端
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToAgent {
    KickAll,
    NewCode,
    SetAutostart {
        on: bool,
    },
    /// 控制台的"我的设备"：整个列表写进 config.toml（托盘没有写安装目录的权限）。
    /// 已经由托盘整理好、`code` 用那个用户的 DPAPI 加密过（见 [`crate::devices::for_file`]）
    SaveDevices {
        devices: Vec<crate::devices::Device>,
    },
    /// 换一个配对码（暂停了的配对随之恢复）
    NewPairingCode,
    /// 忘掉所有配对过的控制端
    ForgetPaired,
    /// 控制台的身份（那个用户的 DPAPI 加密过，见 [`crate::config::controller_identity`]）写进 config.toml
    SaveControllerKey {
        key: String,
    },
    /// 托盘菜单、控制台里选的界面语言：写进 config.toml，被控端自己也换成它（它写进配置文件的说明按这个语言写）
    SetLanguage {
        lang: crate::i18n::Lang,
    },
    /// 主窗口的设置里选的外观（见 `crate::theme`）：写进 config.toml，窗口由托盘自己换
    SetTheme {
        theme: crate::theme::Theme,
    },
    /// 主窗口的设置里选的主题色和首页背景：写进 config.toml（值在控制台那边检查过，写之前再查一遍）
    SetLook {
        accent: String,
        backdrop: String,
    },
    /// 控制端的软件光标偏好，只写进 config.toml，不改变被控端的光标采集。
    SetSoftwareCursor {
        on: bool,
    },
    /// 主窗口的设置里的"结束远程后锁屏"（见 `crate::host::ending`）：写进 config.toml，马上生效
    SetLockOnEnd {
        on: bool,
    },
    /// 托盘菜单里的"允许远程终端"（见 `crate::host::terminal`）：写进 config.toml，马上生效
    SetRemoteTerminal {
        on: bool,
    },
    /// 设置 → 本机里选的"远程声音里不包括"（见 `crate::host::audio::exclude`）：写进 config.toml，马上生效
    SetAudioExclude {
        app: Option<String>,
    },
    /// 设置 → 本机里的"允许语音通话"（见 `crate::host::call`）：写进 config.toml，马上生效
    SetVoiceCall {
        on: bool,
    },
    /// 被控端主动挂断当前语音通话
    HangUpCall,
    /// 切换被控端语音通话闭麦状态
    SetCallMicMuted {
        muted: bool,
    },
    /// 被控端语音通话的音量与设备偏好：写进 config.toml，马上生效
    SetCallPrefs {
        prefs: crate::status::HostCallPrefs,
    },
    /// 控制端音频偏好：写进 config.toml
    SetControllerAudio {
        prefs: crate::config::ControllerAudioPrefs,
    },
    SetViewOnly {
        on: bool,
    },
    ReadTerminal {
        number: u32,
        offset: u64,
    },
    EndTerminal {
        number: u32,
    },
    SetUsbKeyboardMouse {
        on: bool,
    },
    /// 虚拟显示器渲染显卡。被控端核对名称并保存后，通过 HostStatus 通知托盘。
    SetVirtualDisplayGpu {
        gpu: String,
    },
    SetPrivacySettings {
        change: crate::host::virtual_display::settings::Change,
    },
    /// 托盘菜单、控制台里选的更新通道和要不要自动检查更新（见 `crate::update`）：写进 config.toml。
    /// 检查和安装由托盘做，服务里的被控端只管记下来
    SetUpdate {
        channel: crate::update::Channel,
        check: bool,
    },
    /// 控制台里改的中转服务器设置：写进 config.toml，被控端马上用新的设置重新连接，
    /// 然后在 [`AgentStatus::server`] 里告诉托盘（托盘的控制台随之换过去）。被控端自己再检查一遍
    SetServer {
        server: String,
        fingerprint: String,
    },
    SaveRelays {
        relays: Vec<crate::config::relays::Relay>,
    },
    RememberRelay {
        server: String,
        fingerprint: [u8; 32],
    },
}

async fn send_line<W: AsyncWrite + Unpin>(w: &mut W, msg: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    Ok(())
}

// ───────────────────────────── 被控端一侧 ─────────────────────────────

/// 管道的安全属性（整个进程期间都要用，不释放）
struct Attrs(SECURITY_ATTRIBUTES);
unsafe impl Send for Attrs {}
unsafe impl Sync for Attrs {}

fn attrs() -> Result<&'static Attrs> {
    static ATTRS: std::sync::OnceLock<Attrs> = std::sync::OnceLock::new();
    if let Some(a) = ATTRS.get() {
        return Ok(a);
    }
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(PIPE_SDDL),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .context("ConvertStringSecurityDescriptorToSecurityDescriptor")?;
    Ok(ATTRS.get_or_init(|| {
        Attrs(SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        })
    }))
}

pub(super) fn create(name: &str, first: bool) -> Result<NamedPipeServer> {
    let attrs = attrs()?;
    let server = unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, &attrs.0 as *const _ as *mut _)
    }
    .with_context(|| format!("can't create {name}"))?;
    Ok(server)
}

/// 被控端那一侧：发给被控端的命令、开机自动启动的设置、配对
#[derive(Clone)]
pub struct Agent {
    pub cmds: mpsc::UnboundedSender<HostCmd>,
    pub autostart: Arc<watch::Sender<bool>>,
    pub gate: Arc<DesktopGate>,
}

/// 在本会话的管道上接受托盘的连接
pub async fn serve(hub: StatusHub, agent: Agent) {
    serve_on(pipe_name(my_session()), hub, agent).await
}

async fn serve_on(name: String, hub: StatusHub, agent: Agent) {
    let session = my_session();
    let mut server = match create(&name, true) {
        Ok(s) => s,
        Err(e) => {
            warn!("the tray can't reach the host: {e:#}");
            return;
        }
    };
    info!("listening on {name}");
    loop {
        if let Err(e) = server.connect().await {
            warn!("pipe connect failed: {e}");
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        // 先开好下一个实例给后面的托盘，再处理这一个
        let next = loop {
            match create(&name, false) {
                Ok(s) => break s,
                Err(e) => {
                    warn!("{e:#}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        let client = std::mem::replace(&mut server, next);
        let mut client_session = u32::MAX;
        unsafe {
            use std::os::windows::io::AsRawHandle;
            let _ =
                GetNamedPipeClientSessionId(HANDLE(client.as_raw_handle()), &mut client_session);
        }
        if client_session != session {
            warn!(client_session, "rejected a tray from another session");
            continue;
        }
        let (hub, agent) = (hub.clone(), agent.clone());
        tokio::spawn(async move {
            if let Err(e) = serve_tray(client, hub, agent).await {
                debug!("tray disconnected: {e:#}");
            }
        });
    }
}

async fn serve_tray(pipe: NamedPipeServer, hub: StatusHub, agent: Agent) -> Result<()> {
    let (r, mut w) = tokio::io::split(pipe);
    let mut lines = BufReader::new(r).lines();
    let mut hub_rx = hub.subscribe();
    let mut auto_rx = agent.autostart.subscribe();
    let mut link_rx = crate::config::watch_link();
    let mut relay_rx = crate::config::relays::watch();
    let mut last: Option<AgentStatus> = None;
    loop {
        let status = AgentStatus {
            host: hub_rx.borrow_and_update().host.clone(),
            autostart: *auto_rx.borrow_and_update(),
            server: Some(crate::config::ServerChoice::of(
                &link_rx.borrow_and_update(),
            )),
            relays: relay_rx.borrow_and_update().clone(),
        };
        if last.as_ref() != Some(&status) {
            send_line(&mut w, &status).await?;
            last = Some(status);
        }
        tokio::select! {
            r = hub_rx.changed() => r?,
            r = auto_rx.changed() => r?,
            r = link_rx.changed() => r?,
            r = relay_rx.changed() => r?,
            line = lines.next_line() => {
                let Some(line) = line? else { return Ok(()) };
                match serde_json::from_str::<ToAgent>(&line) {
                    Ok(msg) => {
                        if let Some(reply) = handle(msg, &agent, &hub).await {
                            send_line(&mut w, &reply).await?;
                        }
                    }
                    Err(e) => warn!("invalid message from the tray: {e}"),
                }
            }
        }
    }
}

async fn handle(msg: ToAgent, agent: &Agent, hub: &StatusHub) -> Option<FromAgent> {
    let (cmds, autostart) = (&agent.cmds, &agent.autostart);
    match msg {
        ToAgent::KickAll => {
            let _ = cmds.send(HostCmd::KickAll);
        }
        ToAgent::NewCode => {
            let _ = cmds.send(HostCmd::NewCode);
        }
        ToAgent::NewPairingCode => {
            let gate = agent.gate.clone();
            let _ = tokio::task::spawn_blocking(move || gate.new_pairing_code()).await;
        }
        ToAgent::ForgetPaired => {
            let gate = agent.gate.clone();
            let _ = tokio::task::spawn_blocking(move || gate.forget_paired()).await;
        }
        ToAgent::SaveControllerKey { key } => {
            let r =
                tokio::task::spawn_blocking(move || crate::config::save_controller_key(&key)).await;
            match r {
                Ok(Ok(())) => debug!("saved a console identity"),
                Ok(Err(e)) => warn!("can't save the console identity: {e:#}"),
                Err(e) => warn!("can't save the console identity: {e}"),
            }
        }
        ToAgent::SetLanguage { lang } => {
            crate::i18n::set(lang);
            let r = tokio::task::spawn_blocking(move || crate::config::save_language(lang)).await;
            match r {
                Ok(Ok(())) => info!(?lang, "UI language saved"),
                Ok(Err(e)) => warn!("can't save the UI language: {e:#}"),
                Err(e) => warn!("can't save the UI language: {e}"),
            }
        }
        ToAgent::SetTheme { theme } => {
            let r = tokio::task::spawn_blocking(move || crate::config::save_theme(theme)).await;
            match r {
                Ok(Ok(())) => info!(theme = theme.code(), "theme saved"),
                Ok(Err(e)) => warn!("can't save the theme: {e:#}"),
                Err(e) => warn!("can't save the theme: {e}"),
            }
        }
        ToAgent::SetLook { accent, backdrop } => {
            let r = tokio::task::spawn_blocking(move || crate::config::save_look(&accent, &backdrop))
                .await;
            match r {
                Ok(Ok(())) => debug!("accent and backdrop saved"),
                Ok(Err(e)) => warn!("can't save the accent and backdrop: {e:#}"),
                Err(e) => warn!("can't save the accent and backdrop: {e}"),
            }
        }
        ToAgent::SetSoftwareCursor { on } => {
            let r =
                tokio::task::spawn_blocking(move || crate::config::save_software_cursor(on)).await;
            match r {
                Ok(Ok(())) => debug!(on, "software cursor setting saved"),
                Ok(Err(e)) => warn!("can't save the software cursor setting: {e:#}"),
                Err(e) => warn!("can't save the software cursor setting: {e}"),
            }
        }
        ToAgent::SetLockOnEnd { on } => {
            let hub = hub.clone();
            let _ =
                tokio::task::spawn_blocking(move || crate::host::set_lock_on_end(&hub, on)).await;
        }
        ToAgent::SetViewOnly { on } => {
            let gate = agent.gate.clone();
            let _ = tokio::task::spawn_blocking(move || gate.set_view_only(on)).await;
        }
        ToAgent::SetRemoteTerminal { on } => {
            let hub = hub.clone();
            let _ =
                tokio::task::spawn_blocking(move || crate::host::terminal::save_allowed(&hub, on))
                    .await;
        }
        ToAgent::SetAudioExclude { app } => {
            let hub = hub.clone();
            let _ =
                tokio::task::spawn_blocking(move || crate::host::set_audio_exclude(&hub, app)).await;
        }
        ToAgent::SetVoiceCall { on } => {
            let hub = hub.clone();
            let _ =
                tokio::task::spawn_blocking(move || crate::host::set_voice_call(&hub, on)).await;
        }
        ToAgent::HangUpCall => crate::host::call::hang_up(),
        ToAgent::SetCallMicMuted { muted } => crate::host::call::set_mic_muted(muted),
        ToAgent::SetCallPrefs { prefs } => {
            let hub = hub.clone();
            let _ =
                tokio::task::spawn_blocking(move || crate::host::set_call_prefs(&hub, prefs)).await;
        }
        ToAgent::SetControllerAudio { prefs } => {
            let r =
                tokio::task::spawn_blocking(move || crate::config::save_controller_audio(&prefs))
                    .await;
            match r {
                Ok(Ok(())) => debug!("controller audio prefs saved"),
                Ok(Err(e)) => warn!("can't save controller audio prefs: {e:#}"),
                Err(e) => warn!("can't save controller audio prefs: {e}"),
            }
        }
        ToAgent::ReadTerminal { number, offset } => {
            return Some(FromAgent::Terminal {
                output: terminal::read(number, offset),
            });
        }
        ToAgent::EndTerminal { number } => terminal::host().terminate(number),
        ToAgent::SetUsbKeyboardMouse { on } => {
            let hub = hub.clone();
            let _ =
                tokio::task::spawn_blocking(move || crate::host::set_usb_keyboard_mouse(&hub, on))
                    .await;
        }
        ToAgent::SetVirtualDisplayGpu { gpu } => {
            let hub = hub.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::host::virtual_display::gpu::set(&hub, gpu)
            })
            .await;
        }
        ToAgent::SetPrivacySettings { change } => {
            let hub = hub.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::host::virtual_display::settings::set(&hub, change)
            })
            .await;
        }
        ToAgent::SetUpdate { channel, check } => {
            let r = tokio::task::spawn_blocking(move || crate::config::save_update(channel, check))
                .await;
            match r {
                Ok(Ok(())) => info!(channel = channel.code(), check, "update settings saved"),
                Ok(Err(e)) => warn!("can't save the update settings: {e:#}"),
                Err(e) => warn!("can't save the update settings: {e}"),
            }
        }
        ToAgent::SetServer {
            server,
            fingerprint,
        } => {
            // 写进配置文件、换好了之后，状态里的服务器设置跟着变（serve_tray 看着它），托盘随之换过去
            let r = tokio::task::spawn_blocking(move || {
                let choice = crate::config::ServerChoice::new(&server, &fingerprint)?;
                crate::config::set_server(&choice)
            })
            .await;
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) => warn!("can't change the relay server: {e:#}"),
                Err(e) => warn!("can't change the relay server: {e}"),
            }
        }
        ToAgent::SaveRelays { relays } => {
            if let Err(e) = tokio::task::spawn_blocking(move || crate::config::relays::save(relays))
                .await
                .unwrap_or_else(|e| Err(e.into()))
            {
                warn!("can't save controller relays: {e:#}");
            }
        }
        ToAgent::RememberRelay {
            server,
            fingerprint,
        } => {
            if let Err(e) = tokio::task::spawn_blocking(move || {
                crate::config::relays::remember(&server, &fingerprint)
            })
            .await
            .unwrap_or_else(|e| Err(e.into()))
            {
                warn!("can't save controller relay certificate: {e:#}");
            }
        }
        ToAgent::SetAutostart { on } => {
            let r = tokio::task::spawn_blocking(move || {
                super::choose_autostart(on)?;
                crate::config::save_autostart(on)
            })
            .await;
            match r {
                Ok(Ok(())) => {
                    info!(on, "autostart changed");
                    autostart.send_replace(on);
                }
                Ok(Err(e)) => warn!("can't change autostart: {e:#}"),
                Err(e) => warn!("can't change autostart: {e}"),
            }
        }
        ToAgent::SaveDevices { devices } => {
            // 只改 [[device]]，每一项写之前再检查一遍（见 devices::to_table）
            let n = devices.len();
            let r =
                tokio::task::spawn_blocking(move || crate::config::save_devices(&devices)).await;
            match r {
                Ok(Ok(())) => debug!(n, "saved the devices"),
                Ok(Err(e)) => warn!("can't save the devices: {e:#}"),
                Err(e) => warn!("can't save the devices: {e}"),
            }
        }
    }
    None
}

// ───────────────────────────── 托盘一侧 ─────────────────────────────

/// 托盘到服务里被控端的连接：断了自动重连，状态写进 [`AppStatus`](crate::status::AppStatus)
pub struct AgentLink {
    tx: mpsc::UnboundedSender<ToAgent>,
    reads: mpsc::Sender<TerminalRead>,
    task: JoinHandle<()>,
}

struct TerminalRead {
    number: u32,
    offset: u64,
    reply: oneshot::Sender<Option<TerminalChunk>>,
}

impl AgentLink {
    /// `on_stopped`：服务运行过、后来停止了（托盘"退出"、卸载、升级）时调用，托盘随之退出
    pub fn start(hub: StatusHub, on_stopped: impl FnOnce() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (reads, requests) = mpsc::channel(2);
        let task = tauri::async_runtime::spawn(run(hub, rx, requests, on_stopped));
        Self { tx, reads, task }
    }

    /// 发给被控端（没连上时丢弃）
    pub fn send(&self, msg: ToAgent) {
        let _ = self.tx.send(msg);
    }

    pub fn read_terminal(
        &self,
        number: u32,
        offset: u64,
    ) -> oneshot::Receiver<Option<TerminalChunk>> {
        let (reply, rx) = oneshot::channel();
        let _ = self.reads.try_send(TerminalRead {
            number,
            offset,
            reply,
        });
        rx
    }
}

impl Drop for AgentLink {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run(
    hub: StatusHub,
    mut rx: mpsc::UnboundedReceiver<ToAgent>,
    mut reads: mpsc::Receiver<TerminalRead>,
    on_stopped: impl FnOnce() + Send + 'static,
) {
    let name = pipe_name(my_session());
    let mut seen_running = false;
    // 断开期间选的界面语言、外观、主题色、软件光标、更新、音频偏好：连上之后先发，不然就没记进配置文件
    let mut lang = None;
    let mut theme = None;
    let mut look = None;
    let mut software_cursor = None;
    let mut update = None;
    let mut controller_audio = None;
    loop {
        match open(&name) {
            Ok(pipe) => {
                let first = [
                    lang.take(),
                    theme.take(),
                    look.take(),
                    software_cursor.take(),
                    update.take(),
                    controller_audio.take(),
                ];
                if let Err(e) =
                    talk(pipe, &hub, &mut rx, &mut reads, &mut seen_running, first).await
                {
                    debug!("lost the connection to the host: {e:#}");
                }
                hub.send_modify(|s| {
                    s.host = HostStatus::default();
                    if let Some(svc) = &mut s.service {
                        svc.connected = false;
                    }
                });
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            Err(_) => {}
        }
        // 断开期间的命令作废，上面这些偏好除外（只留最后一次）
        while let Ok(msg) = rx.try_recv() {
            match msg {
                ToAgent::SetLanguage { .. } => lang = Some(msg),
                ToAgent::SetTheme { .. } => theme = Some(msg),
                ToAgent::SetLook { .. } => look = Some(msg),
                ToAgent::SetSoftwareCursor { .. } => software_cursor = Some(msg),
                ToAgent::SetUpdate { .. } => update = Some(msg),
                ToAgent::SetControllerAudio { .. } => controller_audio = Some(msg),
                _ => {}
            }
        }
        let (state, console) = tokio::task::spawn_blocking(|| {
            (super::state(), unsafe { WTSGetActiveConsoleSessionId() })
        })
        .await
        .unwrap_or((super::State::Running, my_session()));
        if seen_running && matches!(state, super::State::Missing | super::State::Stopped) {
            info!(?state, "the Airhand service stopped");
            on_stopped();
            return;
        }
        let running = matches!(state, super::State::Running | super::State::Starting);
        hub.send_if_modified(|s| {
            let Some(svc) = &mut s.service else {
                return false;
            };
            let before = *svc;
            svc.running = running;
            // 被控端只在控制台会话（物理屏幕前的那个）里运行
            svc.elsewhere = console != my_session();
            *svc != before
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// 管道的所有者是不是 SYSTEM 或管理员（被控端以 SYSTEM 运行；普通用户开的管道属于这个用户）
fn owned_by_system(handle: HANDLE) -> bool {
    unsafe {
        let mut owner = PSID::default();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let r = GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        );
        if r.is_err() {
            return false;
        }
        let ok = IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool();
        LocalFree(Some(HLOCAL(sd.0)));
        ok
    }
}

/// 连接被控端的管道。只要读和写数据的权限（`GENERIC_WRITE` 里还有管道没有给的 `FILE_CREATE_PIPE_INSTANCE`），
/// 并核对管道的所有者
fn open(name: &str) -> std::io::Result<NamedPipeClient> {
    open_pipe(name, true)
}

pub(super) fn open_pipe(name: &str, check_owner: bool) -> std::io::Result<NamedPipeClient> {
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from(name),
            FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))?;
    if check_owner && !owned_by_system(handle) {
        unsafe {
            let _ = CloseHandle(handle);
        }
        warn!("{name} isn't served by Airhand, ignoring it");
        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    }
    unsafe { NamedPipeClient::from_raw_handle(handle.0) }
}

async fn talk(
    pipe: NamedPipeClient,
    hub: &StatusHub,
    rx: &mut mpsc::UnboundedReceiver<ToAgent>,
    reads: &mut mpsc::Receiver<TerminalRead>,
    seen_running: &mut bool,
    first: [Option<ToAgent>; 6],
) -> Result<()> {
    let (r, mut w) = tokio::io::split(pipe);
    let mut lines = BufReader::new(r).lines();
    for msg in first.into_iter().flatten() {
        send_line(&mut w, &msg).await?;
    }
    // 同时只发一个读取请求，断管时丢掉等待中的回复，不把输出混进全局状态。
    let mut pending: Option<oneshot::Sender<Option<TerminalChunk>>> = None;
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else { return Ok(()) };
                let st = match serde_json::from_str::<FromAgent>(&line)? {
                    FromAgent::Status(st) => *st,
                    FromAgent::Terminal { output } => {
                        if let Some(reply) = pending.take() {
                            let _ = reply.send(output);
                        }
                        continue;
                    }
                };
                *seen_running = true;
                // 控制台跟着被控端用同一个服务器（控制台里改了服务器设置时，被控端换好了才到这里）
                if let Some(server) = &st.server {
                    crate::config::apply_server(server);
                }
                crate::config::relays::apply(st.relays);
                hub.send_modify(|s| {
                    s.host = st.host;
                    s.service = Some(ServiceStatus {
                        connected: true,
                        running: true,
                        elsewhere: false,
                        autostart: st.autostart,
                    });
                });
            }
            msg = rx.recv() => {
                let Some(msg) = msg else { return Ok(()) };
                send_line(&mut w, &msg).await?;
            }
            Some(read) = reads.recv(), if pending.is_none() => {
                if !read.reply.is_closed() {
                    send_line(&mut w, &ToAgent::ReadTerminal { number: read.number, offset: read.offset }).await?;
                    pending = Some(read.reply);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status;

    /// 被控端一侧和托盘一侧的消息往返。管道的所有者是运行测试的用户：托盘本来会拒绝它（不是 SYSTEM），这里不检查
    #[tokio::test]
    async fn status_and_commands() {
        let name = format!(r"\\.\pipe\airhand-test-{:016x}", rand::random::<u64>());
        let hub = status::new_hub();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let autostart = Arc::new(watch::Sender::new(true));
        let agent = Agent {
            cmds: cmd_tx,
            autostart,
            gate: DesktopGate::load(hub.clone()),
        };
        tokio::spawn(serve_on(name.clone(), hub.clone(), agent));

        // 只用托盘的权限（读 + 写数据）就能收发消息
        let pipe = loop {
            match open_pipe(&name, false) {
                Ok(p) => break p,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        let (r, mut w) = tokio::io::split(pipe);
        let mut lines = BufReader::new(r).lines();
        let mut next = async || -> AgentStatus {
            let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        };
        let first = next().await;
        assert_eq!((first.host.code, first.host.controllers.len()), (None, 0));
        assert!(first.autostart);

        hub.send_modify(|s| s.host.code = Some(123_456));
        assert_eq!(next().await.host.code, Some(123_456));

        // 设置里打开"结束远程后锁屏"：被控端记下，托盘里跟着变
        send_line(&mut w, &ToAgent::SetLockOnEnd { on: true })
            .await
            .unwrap();
        assert_eq!(next().await.host.lock_on_end, Some(true));
        assert!(crate::host::ending::lock_on_end());
        crate::host::ending::set_lock_on_end(false);

        for on in [false, true] {
            send_line(&mut w, &ToAgent::SetUsbKeyboardMouse { on })
                .await
                .unwrap();
            assert_eq!(next().await.host.usb_keyboard_mouse, Some(on));
        }

        // 托盘和服务只交换策略、方式、有没有图片和保存结果，状态中没有图片内容。
        use crate::config::PrivacyPolicy;
        use crate::host::virtual_display::settings::Change;
        let privacy = status::PrivacySettings {
            policy: Some(PrivacyPolicy::Manual),
            saver: Some(true),
            saver_usb: Some(false),
            ..Default::default()
        };
        hub.send_modify(|s| s.host.privacy_settings = Some(privacy));
        assert_eq!(next().await.host.privacy_settings, Some(privacy));
        send_line(
            &mut w,
            &ToAgent::SetPrivacySettings {
                change: Change::Image(Some("invalid".into())),
            },
        )
        .await
        .unwrap();
        let saved = next().await.host.privacy_settings.unwrap();
        assert!(saved.failed && !saved.image);
        assert_eq!(saved.revision, 1);
        for on in [true, false] {
            send_line(
                &mut w,
                &ToAgent::SetPrivacySettings {
                    change: Change::SaverUsb(on),
                },
            )
            .await
            .unwrap();
            let saved = next().await.host.privacy_settings.unwrap();
            assert!(!saved.failed);
            assert_eq!(saved.saver_usb, Some(on));
            assert_eq!(saved.saver, privacy.saver);
            assert_eq!(saved.policy, privacy.policy);
        }
        for policy in [PrivacyPolicy::Automatic, PrivacyPolicy::Manual] {
            send_line(
                &mut w,
                &ToAgent::SetPrivacySettings {
                    change: Change::Policy(policy),
                },
            )
            .await
            .unwrap();
            let saved = next().await.host.privacy_settings.unwrap();
            assert!(!saved.failed);
            assert_eq!(saved.policy, Some(policy));
            assert_eq!(saved.saver, privacy.saver);
        }

        // 模拟装好了虚拟显示器。管道里发来的任意字符串不能写进配置；切回自动也要通知托盘。
        hub.send_modify(|s| s.host.virtual_display_gpu = Some(String::new()));
        assert_eq!(next().await.host.virtual_display_gpu.as_deref(), Some(""));
        for gpu in ["not a GPU\n[host]", "default", ""] {
            send_line(&mut w, &ToAgent::SetVirtualDisplayGpu { gpu: gpu.into() })
                .await
                .unwrap();
            if gpu == "default" || gpu.is_empty() {
                assert_eq!(next().await.host.virtual_display_gpu.as_deref(), Some(gpu));
                assert_eq!(crate::host::virtual_display::gpu::preference(), gpu);
            }
        }

        send_line(&mut w, &ToAgent::NewCode).await.unwrap();
        let cmd = tokio::time::timeout(Duration::from_secs(5), cmd_rx.recv())
            .await
            .unwrap();
        assert!(matches!(cmd, Some(HostCmd::NewCode)));

        // 控制台里改了服务器设置：被控端再检查一遍、换好，状态里的服务器设置跟着变（托盘据此换过去）。
        // 不对的设置不换
        let current = || crate::config::ServerChoice::of(&crate::config::link());
        let before = current();
        assert_eq!(first.server.as_ref(), Some(&before));
        send_line(
            &mut w,
            &ToAgent::SetServer {
                server: "no port".into(),
                fingerprint: String::new(),
            },
        )
        .await
        .unwrap();
        send_line(
            &mut w,
            &ToAgent::SetServer {
                server: " relay.example.net:4433 ".into(),
                fingerprint: "AB".repeat(32),
            },
        )
        .await
        .unwrap();
        let changed = next().await.server.unwrap();
        assert_eq!(changed.server, "relay.example.net:4433");
        assert_eq!(changed.fingerprint, "ab".repeat(32));
        assert_eq!(current(), changed);
        crate::config::apply_server(&before);
        assert_eq!(next().await.server.as_ref(), Some(&before));

        // 附加服务器只影响控制端，不能改变被控端的注册链接，也不能覆盖已记住的证书。
        let primary = crate::config::watch_link();
        let mut relay = crate::config::relays::Relay {
            server: "secondary.example.org:4433".into(),
            name: "Secondary".into(),
            fingerprint: String::new(),
            remembered: None,
        };
        send_line(
            &mut w,
            &ToAgent::SaveRelays {
                relays: vec![relay.clone()],
            },
        )
        .await
        .unwrap();
        assert_eq!(next().await.relays, vec![relay.clone()]);
        send_line(
            &mut w,
            &ToAgent::RememberRelay {
                server: relay.server.clone(),
                fingerprint: [0xcd; 32],
            },
        )
        .await
        .unwrap();
        assert_eq!(next().await.relays[0].remembered, Some("cd".repeat(32)));
        relay.name = "Renamed".into();
        send_line(
            &mut w,
            &ToAgent::SaveRelays {
                relays: vec![relay],
            },
        )
        .await
        .unwrap();
        assert_eq!(next().await.relays[0].remembered, Some("cd".repeat(32)));
        send_line(
            &mut w,
            &ToAgent::SaveRelays {
                relays: first.relays.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(next().await.relays, first.relays);
        assert!(!primary.has_changed().unwrap());

        // 另一个托盘只拿到状态；读取终端的回复只给请求者，不会当作新状态。
        let pipe = open_pipe(&name, false).unwrap();
        let tray = status::new_hub();
        let (_tx, mut rx) = mpsc::unbounded_channel();
        let (reads, mut requests) = mpsc::channel(1);
        let mut seen = false;
        let link = talk(
            pipe,
            &tray,
            &mut rx,
            &mut requests,
            &mut seen,
            Default::default(),
        );
        let check = async {
            let (reply, answer) = oneshot::channel();
            reads
                .send(TerminalRead {
                    number: 0,
                    offset: 0,
                    reply,
                })
                .await
                .unwrap();
            assert!(answer.await.unwrap().is_none());
            assert_eq!(tray.borrow().host.code, Some(123_456));
            hub.send_modify(|s| s.host.code = Some(654_321));
            assert_eq!(next().await.host.code, Some(654_321));
        };
        tokio::select! {
            result = link => panic!("tray exited early: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), check) => result.unwrap(),
        }
    }
}
