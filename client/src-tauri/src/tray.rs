//! 系统托盘：图标和常用操作。完整设置、配对码、谁在控制本机都在主窗口里（见 `client/src/components/HomeView.tsx`、
//! `SettingsView.tsx`）。
//!
//! * 第一行是本机的控制码（没连上服务器时是现在的状态），一眼看得到；
//! * 打开 Airhand（Windows / Linux 上单击图标也是）、复制控制码；
//! * 有人在控制本机时：谁在控制、一键全部断开；
//! * 有要处理的事（macOS 没给权限、被控端服务没运行、配对暂停了）：一项"打开 Airhand 处理"；
//! * 找到了新版本：一项"更新"；
//! * 结束远程后锁屏；macOS 还有不自动睡眠、远程控制时暂停隔空投送；
//! * 卸载 Airhand（macOS 的 App）、退出 Airhand。
//!
//! 被控端一直运行，打开主窗口也不停：菜单和图标显示的总是被控端的状态（主窗口的控制端自己显示它和服务器的连接）。

use std::sync::OnceLock;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Wry};

use crate::Action;
use crate::status::{AppStatus, AwdlView};
use crate::update::{UpdateProblem, UpdateState, UpdateStatus};
use airhand_link::ServerState;

const TRAY_ID: &str = "airhand";
static ICON_PNG: &[u8] = include_bytes!("../icons/tray.png");

fn icon_online() -> Image<'static> {
    static IMG: OnceLock<Image<'static>> = OnceLock::new();
    IMG.get_or_init(|| Image::from_bytes(ICON_PNG).expect("tray icon").to_owned())
        .clone()
}

/// 未连接时使用灰色图标（运行时由彩色图标去色生成，不需要额外资源文件）。
fn icon_offline() -> Image<'static> {
    static IMG: OnceLock<Image<'static>> = OnceLock::new();
    IMG.get_or_init(|| {
        let src = icon_online();
        let mut rgba = src.rgba().to_vec();
        for px in rgba.as_chunks_mut::<4>().0 {
            let l = (px[0] as u32 * 30 + px[1] as u32 * 59 + px[2] as u32 * 11) / 100;
            let l = (l * 3 / 4 + 40).min(255) as u8;
            px[0] = l;
            px[1] = l;
            px[2] = l;
            px[3] = (px[3] as u32 * 85 / 100) as u8;
        }
        Image::new_owned(rgba, src.width(), src.height())
    })
    .clone()
}

/// 能否显示托盘图标。
///
/// Linux 的托盘图标依赖 AppIndicator 库（运行时动态加载），没有安装时 tray-icon 会直接 panic
/// （发布版 panic 即退出），所以先检查一下：没有的话不显示托盘，被控端照常工作，控制码写在日志里。
pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        let names = [
            c"libayatana-appindicator3.so.1",
            c"libappindicator3.so.1",
            c"libayatana-appindicator3.so",
            c"libappindicator3.so",
        ];
        let found = names.iter().any(|n| unsafe {
            let h = libc::dlopen(n.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if !h.is_null() {
                libc::dlclose(h);
            }
            !h.is_null()
        });
        if !found {
            tracing::warn!(
                "AppIndicator library not found, can't show the tray icon (install libayatana-appindicator3-1); the control code is logged below"
            );
        }
        found
    }
    #[cfg(not(target_os = "linux"))]
    true
}

pub fn create(app: &AppHandle) -> tauri::Result<TrayIcon> {
    let st = AppStatus::default();
    let builder = TrayIconBuilder::with_id(TRAY_ID);
    // Linux 的 AppIndicator 只接受图标文件：放到单独的临时目录里，退出时整个删掉
    #[cfg(target_os = "linux")]
    let builder = builder.temp_dir_path(crate::ephemeral::process_dir().join("tray"));
    builder
        .icon(icon_offline())
        .tooltip("Airhand")
        .menu(&build_menu(app, &st)?)
        // macOS 的菜单栏图标点一下就是菜单（菜单里有"打开 Airhand"）；Windows / Linux 左键单击打开主窗口，右键是菜单
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| crate::on_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if cfg!(target_os = "macos") {
                return;
            }
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                crate::open_console(tray.app_handle());
            }
        })
        .build(app)
}

/// 拿掉托盘图标（在主线程上调用）：
/// * macOS 卸载时：AppKit 移除图标时会改写 App 自己的偏好设置（清掉图标的位置等），要在删偏好设置之前做，
///   删完之后再移除会留下一个空的偏好设置文件（见 `uninstall::remove_preferences`）；
/// * Windows 仅为当前用户安装的那一份让开时：被控端已经停了，菜单里的控制码、连接状态都不对了
#[cfg(any(target_os = "macos", windows))]
pub fn remove(app: &AppHandle) {
    drop(app.remove_tray_by_id(TRAY_ID));
}

/// 菜单栏程序没有前台窗口，把选目录面板、提示和卸载确认带到用户面前。
#[cfg(target_os = "macos")]
pub fn front_panel(mtm: objc2::MainThreadMarker, window: &objc2_app_kit::NSWindow) {
    #[allow(deprecated)]
    objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    window.setLevel(objc2_app_kit::NSModalPanelWindowLevel);
}

fn label(app: &AppHandle, text: impl AsRef<str>) -> tauri::Result<MenuItem<Wry>> {
    MenuItem::new(app, text, false, None::<&str>)
}

fn item(app: &AppHandle, id: &str, text: String) -> tauri::Result<MenuItem<Wry>> {
    MenuItem::with_id(app, id, text, true, None::<&str>)
}

/// Windows 安装版：没连上服务里的被控端时，被控端的状态没有意义
fn host_known(st: &AppStatus) -> bool {
    st.service.is_none_or(|s| s.connected)
}

/// 菜单第一行：控制码，或者现在为什么没有
fn headline(st: &AppStatus) -> String {
    if !host_known(st) {
        return match st.service {
            Some(s) if !s.running => tr!("被控端服务未运行", "Host service isn't running"),
            Some(s) if s.elsewhere => tr!(
                "被控端在屏幕前的另一个用户那里运行",
                "The host runs for the other user at the screen"
            ),
            _ => tr!("被控端服务正在启动…", "Host service is starting…"),
        };
    }
    match (&st.host.server, st.host.code) {
        (ServerState::Connected, Some(code)) => {
            let code = airhand_proto::format_code(code);
            tr!("控制码  {code}", "Control code  {code}")
        }
        (ServerState::Connected, None) | (ServerState::Connecting, _) => {
            tr!("正在连接服务器…", "Connecting to the server…")
        }
        (ServerState::Disconnected { .. }, _) => {
            tr!("未连接服务器", "Not connected to the server")
        }
    }
}

/// 有要用户处理的事：菜单里提示，点一下打开主窗口（主窗口的主页上说明了怎么办）
fn needs_attention(st: &AppStatus) -> bool {
    if st.service.is_some_and(|s| !s.connected && !s.running) {
        return true;
    }
    if host_known(st) && st.host.pairing_locked {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        let p = crate::host::macos::permissions();
        if !p.screen || !p.input {
            return true;
        }
    }
    false
}

fn build_menu(app: &AppHandle, st: &AppStatus) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
    menu.append(&label(app, headline(st))?)?;
    let controllers = if host_known(st) {
        st.host.controllers.len()
    } else {
        0
    };
    if controllers > 0 {
        menu.append(&label(app, format!("● {}", controlled_by(st)))?)?;
    }
    let active_call = if host_known(st) {
        st.host.call.as_ref()
    } else {
        None
    };
    if let Some(call) = active_call {
        let peer = if call.peer_name.is_empty() {
            tr!("远程设备", "remote device")
        } else {
            call.peer_name.clone()
        };
        menu.append(&label(
            app,
            tr!("📞 正在与 {peer} 通话", "📞 In voice call with {peer}"),
        )?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;

    if let Some(call) = active_call {
        menu.append(&item(
            app,
            "show_call_window",
            tr!("显示通话浮窗", "Show call window"),
        )?)?;
        menu.append(&item(
            app,
            "toggle_call_mic",
            if call.mic_muted {
                tr!("取消静音（本机麦克风）", "Unmute microphone")
            } else {
                tr!("静音（本机麦克风）", "Mute microphone")
            },
        )?)?;
        menu.append(&item(
            app,
            "hang_up_call",
            tr!("挂断语音通话", "Hang up voice call"),
        )?)?;
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }

    if needs_attention(st) {
        menu.append(&item(
            app,
            "attention",
            tr!(
                "⚠ 有需要处理的问题，打开 Airhand 查看",
                "⚠ Something needs your attention, open Airhand"
            ),
        )?)?;
    }
    menu.append(&item(app, "open", tr!("打开 Airhand", "Open Airhand"))?)?;
    if host_known(st) && st.host.server == ServerState::Connected && st.host.code.is_some() {
        menu.append(&item(app, "copy_code", tr!("复制控制码", "Copy control code"))?)?;
    }
    if controllers > 0 {
        menu.append(&item(
            app,
            "kick_all",
            tr!("断开所有控制端", "Disconnect all controllers"),
        )?)?;
    }
    // macOS：对方复制了文件、本机要粘贴时选个地方存（见 clipfiles::macos）。只在有文件可接收、正在接收时出现
    #[cfg(target_os = "macos")]
    {
        let (id, title, enabled) = crate::clipfiles::macos::menu_item();
        if enabled {
            menu.append(&MenuItem::with_id(app, id, title, true, None::<&str>)?)?;
        }
    }
    update_item(app, &menu, &st.update)?;
    settings_items(app, &menu, st)?;

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    #[cfg(target_os = "macos")]
    if crate::status::can_uninstall() {
        menu.append(&item(
            app,
            "uninstall",
            tr!("卸载 Airhand…", "Uninstall Airhand…"),
        )?)?;
    }
    menu.append(&item(app, "quit", tr!("退出 Airhand", "Quit Airhand"))?)?;
    Ok(menu)
}

/// 菜单显示和点击都以已生效的设置为准。没有 action 的项暂时不能切换。
struct Toggle {
    id: &'static str,
    text: String,
    checked: bool,
    action: Option<Action>,
}

fn toggles(st: &AppStatus, awdl: Option<&AwdlView>) -> Vec<Toggle> {
    let mut items = Vec::new();
    if host_known(st)
        && let Some(on) = st.host.lock_on_end
    {
        items.push(Toggle {
            id: "lock_on_end",
            text: tr!("结束远程后锁屏", "Lock the screen when remote control ends"),
            checked: on,
            action: Some(Action::SetLockOnEnd { on: !on }),
        });
    }
    #[cfg(target_os = "macos")]
    if let Some(on) = st.host.prevent_sleep {
        items.push(Toggle {
            id: "prevent_sleep",
            text: tr!("不自动睡眠", "Prevent automatic sleeping"),
            checked: on,
            action: Some(Action::SetPreventSleep { on: !on }),
        });
    }
    // 暂停隔空投送也适用于本机控制别人，不依赖被控端的状态。
    if let Some(v) = awdl {
        items.push(Toggle {
            id: "pause_awdl",
            text: tr!(
                "远程控制时暂停隔空投送",
                "Pause AirDrop during remote control"
            ),
            checked: v.on,
            action: (!v.busy).then_some(Action::SetPauseAwdl { on: !v.on }),
        });
    }
    items
}

pub(super) fn toggle_action(st: &AppStatus, id: &str) -> Option<Action> {
    toggles(st, crate::status::awdl().as_ref())
        .into_iter()
        .find(|t| t.id == id)?
        .action
}

fn settings_items(app: &AppHandle, menu: &Menu<Wry>, st: &AppStatus) -> tauri::Result<()> {
    let awdl = crate::status::awdl();
    let items = toggles(st, awdl.as_ref());
    if items.is_empty() {
        return Ok(());
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    for t in items {
        menu.append(&CheckMenuItem::with_id(
            app,
            t.id,
            t.text,
            t.action.is_some(),
            t.checked,
            None::<&str>,
        )?)?;
    }
    if let Some(v) = awdl {
        if v.busy {
            menu.append(&label(app, tr!("正在安装组件…", "Installing the helper…"))?)?;
        } else if v.problem.is_some() {
            menu.append(&item(
                app,
                "repair_awdl",
                tr!(
                    "⚠ 重新安装暂停隔空投送的组件…",
                    "⚠ Reinstall the helper that pauses AirDrop…"
                ),
            )?)?;
        } else if v.paused {
            menu.append(&label(app, tr!("隔空投送已暂停", "AirDrop is paused"))?)?;
        }
    }
    Ok(())
}

/// 自动更新（见 [`crate::update`]）：找到了新版本、正在下载 / 安装、没能更新时有一项，点一下更新（重试）。
/// 更新的设置在主窗口里
fn update_item(app: &AppHandle, menu: &Menu<Wry>, u: &UpdateStatus) -> tauri::Result<()> {
    if !u.enabled {
        return Ok(());
    }
    match &u.state {
        UpdateState::Available { release } => {
            let v = &release.version;
            let text = if u.can_install {
                tr!("⬆ 更新到 v{v}", "⬆ Update to v{v}")
            } else {
                tr!(
                    "⬆ 有新版本 v{v}（打开下载页面）",
                    "⬆ v{v} is available (open the download page)"
                )
            };
            menu.append(&item(app, "update_install", text)?)?;
        }
        UpdateState::Downloading {
            release,
            received,
            total,
        } => {
            let v = &release.version;
            let pct = (received * 100).checked_div(*total).unwrap_or(0).min(100);
            menu.append(&label(
                app,
                tr!("正在下载 v{v}… {pct}%", "Downloading v{v}… {pct}%"),
            )?)?;
        }
        UpdateState::Installing { release } => {
            let v = &release.version;
            menu.append(&label(
                app,
                tr!("正在安装 v{v}…", "Installing v{v}…"),
            )?)?;
        }
        UpdateState::Failed {
            problem,
            release: Some(release),
        } => {
            let v = &release.version;
            // 自己换不了（没有权限、不是用安装包装的）：点了是打开下载页面（见 Updater::install）
            let text = if !u.can_install || *problem == UpdateProblem::NoPermission {
                tr!(
                    "⚠ 没能更新到 v{v}（打开下载页面）",
                    "⚠ Couldn't update to v{v} (open the download page)"
                )
            } else {
                tr!(
                    "⚠ 没能更新到 v{v}（重试）",
                    "⚠ Couldn't update to v{v} (retry)"
                )
            };
            menu.append(&item(app, "update_install", text)?)?;
        }
        _ => {}
    }
    Ok(())
}

fn controlled_by(st: &AppStatus) -> String {
    let n = st.host.controllers.len();
    if st.host.controllers.iter().all(|c| c.view_only) {
        return match n {
            1 => tr!("1 个设备正在观看", "1 device is viewing this screen"),
            _ => tr!("{n} 个设备正在观看", "{n} devices are viewing this screen"),
        };
    }
    match n {
        1 => tr!("正在被 1 个控制端控制", "Being controlled by 1 controller"),
        _ => tr!(
            "正在被 {n} 个控制端控制",
            "Being controlled by {n} controllers"
        ),
    }
}

pub fn refresh(app: &AppHandle, st: &AppStatus) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(menu) = build_menu(app, st) {
        let _ = tray.set_menu(Some(menu));
    }
    let online = host_known(st) && st.host.server == ServerState::Connected;
    let _ = tray.set_icon(Some(if online {
        icon_online()
    } else {
        icon_offline()
    }));
    let controllers = st.host.controllers.len();
    let mut tip = format!("Airhand · {}", headline(st));
    if host_known(st) && controllers > 0 {
        tip = format!("{tip}\n{}", controlled_by(st));
    }
    // 找到了新版本：鼠标停在图标上就看得到
    if let UpdateState::Available { release } = &st.update.state
        && st.update.enabled
    {
        let v = &release.version;
        tip = format!("{tip}\n{}", tr!("有新版本 v{v}", "Update available: v{v}"));
    }
    let _ = tray.set_tooltip(Some(tip));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_toggle_tracks_the_host_not_the_relay() {
        let mut st = AppStatus::default();
        assert!(toggles(&st, None).is_empty());
        for checked in [false, true] {
            st.host.lock_on_end = Some(checked);
            let items = toggles(&st, None);
            assert_eq!(items[0].checked, checked);
            assert!(matches!(
                toggle_action(&st, items[0].id),
                Some(Action::SetLockOnEnd { on }) if on != checked
            ));
        }
        // 没连上 Windows 服务时，即使还保留着上次的状态也不能切换。
        st.service = Some(crate::status::ServiceStatus {
            connected: false,
            running: true,
            elsewhere: false,
            autostart: true,
        });
        assert!(toggles(&st, None).is_empty());
        assert!(toggle_action(&st, "lock_on_end").is_none());
    }

    #[test]
    fn prevent_sleep_is_mac_only() {
        let mut st = AppStatus::default();
        st.host.prevent_sleep = Some(true);
        let items = toggles(&st, None);
        if cfg!(target_os = "macos") {
            assert!(items[0].checked);
            assert!(matches!(
                items[0].action,
                Some(Action::SetPreventSleep { on: false })
            ));
        } else {
            assert!(items.is_empty());
        }
    }

    #[test]
    fn airdrop_toggle_reflects_preference_even_when_idle() {
        let st = AppStatus::default();
        let mut v = AwdlView {
            on: true,
            busy: false,
            paused: false,
            problem: None,
        };
        let items = toggles(&st, Some(&v));
        assert!(items[0].checked);
        assert!(matches!(
            items[0].action,
            Some(Action::SetPauseAwdl { on: false })
        ));
        v.busy = true;
        assert!(toggles(&st, Some(&v))[0].action.is_none());
    }
}
