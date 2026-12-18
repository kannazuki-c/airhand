//! 被控端独立迷你通话浮窗（`host-call`）。
//!
//! * 语音通话接通时自动浮出，挂断时自动关闭；
//! * 默认置顶（用户可一键取消置顶，也支持最小化到任务栏，随时可从主窗口「本机」卡片或托盘重新唤出）；
//! * Windows 上设置 `WDA_EXCLUDEFROMCAPTURE`，让控制端的远程画面里看不到这个浮窗，互不干扰。

use std::sync::atomic::Ordering;

use tauri::{
    AppHandle, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tracing::warn;

use crate::{AppState, ephemeral, i18n, theme};

pub const WINDOW: &str = "host-call";
const WIDTH: f64 = 304.0;
const BASE_HEIGHT: f64 = 252.0;
const MIN_HEIGHT: f64 = 210.0;
const MAX_HEIGHT: f64 = 480.0;
const MARGIN: i32 = 18;

/// 打开或唤出被控端通话浮窗
pub fn open(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let state = app.state::<AppState>();
    if state.host_call_opening.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    let cur_theme = *state.theme.lock().unwrap();
    let (accent, backdrop) = state.look.lock().unwrap().clone();
    let pinned = state.host_call_pinned.load(Ordering::Relaxed);
    // Windows 上不能在主线程同步创建 WebView2，放异步任务里建窗
    tauri::async_runtime::spawn(async move {
        let builder = WebviewWindowBuilder::new(
            &app,
            WINDOW,
            WebviewUrl::App("index.html#host-call".into()),
        );
        #[cfg(not(target_os = "macos"))]
        let builder = {
            let dir = ephemeral::new_dir();
            let old = app
                .state::<AppState>()
                .host_call_dir
                .lock()
                .unwrap()
                .replace(dir.clone());
            if let Some(old) = old {
                ephemeral::remove_in_background(old);
            }
            builder.data_directory(dir)
        };
        let builder = builder
            .title(title())
            .initialization_script(format!(
                "window.__AIRHAND_LANG__ = {:?}; window.__AIRHAND_THEME__ = {:?}; window.__AIRHAND_ACCENT__ = {}; window.__AIRHAND_BACKDROP__ = {}; window.__AIRHAND_HOST_CALL_PINNED__ = {pinned};",
                i18n::current().code(),
                cur_theme.code(),
                crate::js_string(accent.as_deref()),
                crate::js_string(backdrop.as_deref()),
            ))
            .inner_size(WIDTH, BASE_HEIGHT)
            .resizable(false)
            .maximizable(false)
            .always_on_top(pinned)
            .visible(false)
            .incognito(true)
            .disable_drag_drop_handler()
            .decorations(false)
            .theme(cur_theme.native());
        let builder = match cur_theme.dark() {
            Some(dark) => builder.background_color(theme::background(dark)),
            None => builder,
        };
        match builder.build() {
            Ok(w) => {
                if cur_theme.dark().is_none()
                    && let Ok(t) = w.theme()
                {
                    let _ = w.set_background_color(Some(theme::background(
                        t == tauri::Theme::Dark,
                    )));
                }
                #[cfg(windows)]
                exclude_from_capture(&w);
                place_bottom_right(&w);
                // 建窗期间通话可能已经挂断了：再确认一次，没在通话就直接关掉
                if app.state::<AppState>().hub.borrow().host.call.is_some() {
                    let _ = w.show();
                } else {
                    let _ = w.destroy();
                }
            }
            Err(e) => warn!("can't open the host voice call window: {e}"),
        }
        app.state::<AppState>()
            .host_call_opening
            .store(false, Ordering::Release);
    });
}

/// 关闭被控端通话浮窗
pub fn close(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.destroy();
    }
    cleanup_dir(app);
}

/// 窗口销毁回调：清理临时 WebView 目录
pub fn on_destroyed(app: &AppHandle) {
    cleanup_dir(app);
}

fn cleanup_dir(app: &AppHandle) {
    if let Some(dir) = app.state::<AppState>().host_call_dir.lock().unwrap().take() {
        ephemeral::remove_in_background(dir);
    }
}

/// 切换置顶状态（并记住本次运行的偏好）
pub fn set_pin(app: &AppHandle, pinned: bool) {
    app.state::<AppState>()
        .host_call_pinned
        .store(pinned, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.set_always_on_top(pinned);
    }
}

/// 最小化到任务栏
pub fn minimize(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.minimize();
    }
}

/// 展开或收起设备选择区时，自适应调整高度（并确保底部不出屏幕工作区）
pub fn resize(app: &AppHandle, height: f64) {
    let Some(w) = app.get_webview_window(WINDOW) else {
        return;
    };
    let h = height.clamp(MIN_HEIGHT, MAX_HEIGHT).round();
    let _ = w.set_size(LogicalSize::new(WIDTH, h));
    keep_in_work_area(&w);
}

/// 同步主题底色
pub fn apply_theme(app: &AppHandle, t: theme::Theme) {
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.set_theme(t.native());
        let dark = t
            .dark()
            .or_else(|| w.theme().ok().map(|v| v == tauri::Theme::Dark));
        if let Some(dark) = dark {
            let _ = w.set_background_color(Some(theme::background(dark)));
        }
    }
}

pub fn title() -> String {
    tr!("Airhand 语音通话", "Airhand Voice Call")
}

/// 摆到主显示器工作区右下角
fn place_bottom_right(w: &WebviewWindow) {
    let monitor = w
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| w.current_monitor().ok().flatten());
    let (Some(m), Ok(size)) = (monitor, w.outer_size()) else {
        return;
    };
    let area = m.work_area();
    let scale = m.scale_factor();
    let margin = (f64::from(MARGIN) * scale).round() as i32;
    let x = area.position.x + area.size.width as i32 - size.width as i32 - margin;
    let y = area.position.y + area.size.height as i32 - size.height as i32 - margin;
    let _ = w.set_position(PhysicalPosition::new(x.max(area.position.x), y.max(area.position.y)));
}

/// 调整高度后如果底部超出当前显示器工作区，往上挪一点
fn keep_in_work_area(w: &WebviewWindow) {
    let (Ok(Some(m)), Ok(pos), Ok(size)) = (w.current_monitor(), w.outer_position(), w.outer_size())
    else {
        return;
    };
    let area = m.work_area();
    let max_y = area.position.y + area.size.height as i32 - size.height as i32;
    if pos.y > max_y {
        let _ = w.set_position(PhysicalPosition::new(pos.x, max_y.max(area.position.y)));
    }
}

/// Windows 10 2004+：把浮窗排除在远程画面采集之外，控制端画面里不会叠着这个被控端窗口
#[cfg(windows)]
fn exclude_from_capture(w: &WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            let _ = SetWindowDisplayAffinity(HWND(hwnd.0), WDA_EXCLUDEFROMCAPTURE);
        }
    }
}
