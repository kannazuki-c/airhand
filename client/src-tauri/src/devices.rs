//! 控制台的"我的设备"：连接过的电脑，保存在 config.toml 的 `[[device]]` 里（和控制码等设置在同一个文件，见 [`crate::config`]）。
//!
//! ```toml
//! [[device]]
//! code = "482913"
//! name = "DESIGN-WS"
//! alias = "设计部"
//! os = "Windows 11 Pro"
//! last_used = 2026-11-08T10:20:30Z
//! quality = { fps = 30, bitrate_kbps = 4000, max_short = 1080, adaptive = true, codec = "h264" }
//! mouse = "game"
//! view_style = { mode = "native", percent = 150 }
//! virtual_display = { width = 2560, height = 1440, follow = false, scale = 125 }
//! resume = "q83vEjRWeJCrze8SNFZ4kA=="
//! host_key = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
//! ```
//!
//! `mouse` 是上次用的鼠标模式（控制台的"桌面" / "游戏"，没有就是"自动"）。
//! `swap_ctrl_command = true`：操作这台 Mac 时互换 Ctrl 和 Command；默认关闭。
//! `av_sync = true`：音画同步；`all_displays = true`：同时显示对方所有的显示器。都是默认关闭，关着时不写。
//! `audio_off = true`：不播放远程声音（默认播放）。`clipboard_off = true`：不同步剪贴板（默认同步）。
//! `follow_cursor = true`：多屏时跟随对方的鼠标强调显示器（默认关闭）。
//! `thumbnail_input = true`：强调一个显示器时缩小的那几个也能用鼠标操作（默认只操作放大的那个）。
//! `shortcut_mode = "local"` / `"focus"`：系统快捷键发往远端的方式（默认的仅全屏时不写）。
//!
//! `host_key` 是那台电脑的端到端加密公钥（第一次连上时记下，见 `airhand_link::controller` 的"端到端加密"）：
//! 之后只认它，对不上就警告。是公钥，不用加密。
//!
//! 控制码能直接控制那台电脑，相当于钥匙：
//! * Windows：config.toml 在安装目录里，本机的所有账户都能读，所以 `code` 用**当前用户**的 DPAPI 加密，
//!   别的账户、别的电脑都解不开。解不开的（别的账户保存的）原样保留，不显示；
//! * macOS / Linux：文件在用户自己的目录里，权限 600（见 [`crate::config`]），`code` 直接写 6 位数字。
//!
//! 手动添加时 `code` 写 6 位数字在所有平台上都可以。

use airhand_proto::session::{Codec, QualitySettings, VirtualDisplaySettings};
use airhand_proto::signal::ResumeToken;
use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use toml_edit::{Datetime, InlineTable, Item, Table, Value};
use tracing::warn;

/// 每个账户最多保存多少台（控制台也按这个数截断）
pub const MAX: usize = 50;
/// 文件里最多多少项（含 Windows 上别的账户保存的）
pub const MAX_IN_FILE: usize = 200;
/// 名称等文字的长度上限（字符）
const MAX_TEXT: usize = 200;
/// 加密后的 `code` 的长度上限
const MAX_CODE: usize = 1024;

/// 一台设备。和控制台之间是 JSON（camelCase）；`code` 在内存里是 6 位数字，写进文件之前才加密（[`seal`]）
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    /// 控制码、重连凭证和主机公钥只属于这个中转服务器。旧记录属于主服务器。
    #[serde(default)]
    pub server: String,
    pub code: String,
    /// 用户起的名字（为空时显示对方的设备名）
    #[serde(default)]
    pub alias: Option<String>,
    /// 对方的设备名
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub os: String,
    /// 重连凭证：对方不在线时等它上线，不算猜码
    #[serde(default)]
    pub resume: Option<ResumeToken>,
    /// 对方的端到端加密公钥（64 位十六进制）
    #[serde(default)]
    pub host_key: Option<String>,
    /// 最后一次连接的时间（Unix 毫秒）
    #[serde(default)]
    pub last_used: i64,
    /// 上次用的画质
    #[serde(default)]
    pub quality: Option<QualitySettings>,
    /// 上次用的鼠标模式："desktop" / "game"，`None` 是自动（不认识的也当自动，见 [`mouse_mode`]）
    #[serde(default)]
    pub mouse: Option<String>,
    #[serde(default)]
    pub swap_ctrl_command: bool,
    /// 音画同步（会话里的声音菜单）
    #[serde(default)]
    pub av_sync: bool,
    /// 同时显示对方所有的显示器（显示器菜单）
    #[serde(default)]
    pub all_displays: bool,
    /// 不播放远程声音（会话里的声音菜单，默认播放）
    #[serde(default)]
    pub audio_off: bool,
    /// 不同步剪贴板（会话里的剪贴板菜单，默认同步）
    #[serde(default)]
    pub clipboard_off: bool,
    /// 多屏时跟随对方的鼠标强调显示器（底部岛台上的开关）
    #[serde(default)]
    pub follow_cursor: bool,
    /// 强调一个显示器时缩小的那几个也能用鼠标操作（显示器菜单里的开关）
    #[serde(default)]
    pub thumbnail_input: bool,
    /// 系统快捷键发往远端：`"local"`（不接管）/ `"focus"`（画面有焦点时）。`None`：默认的仅全屏时
    #[serde(default)]
    pub shortcut_mode: Option<String>,
    #[serde(default)]
    pub view_style: Option<ViewStyle>,
    /// 普通桌面的虚拟屏请求。Windows 读回的实际值、扩展屏的握手尺寸都不保存在这里。
    #[serde(default)]
    pub virtual_display: Option<VirtualDisplaySettings>,
}

/// 本地显示方式，默认的适应窗口不写。固定倍率只接受显示方式菜单中的档位。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ViewStyle {
    LocalFit,
    Native { percent: u16 },
}

impl ViewStyle {
    fn valid(&self) -> bool {
        match self {
            Self::LocalFit => true,
            Self::Native { percent } => {
                matches!(percent, 50 | 75 | 100 | 150 | 200 | 250 | 300 | 350 | 400)
            }
        }
    }
}

fn custom_display(settings: &VirtualDisplaySettings) -> bool {
    settings.valid() && *settings != VirtualDisplaySettings::default()
}

/// 认识的鼠标模式（自动是默认，不记）
fn mouse_mode(s: &str) -> Option<&'static str> {
    match s.trim() {
        "desktop" => Some("desktop"),
        "game" => Some("game"),
        _ => None,
    }
}

/// 系统快捷键发往远端的方式：只认不是默认的两种（默认的"仅全屏时"和不认识的都是 `None`）
fn shortcut_mode(s: &str) -> Option<&'static str> {
    match s.trim() {
        "local" => Some("local"),
        "focus" => Some("focus"),
        _ => None,
    }
}

/// 6 位数字、不以 0 开头（与 airhand_proto::parse_code 相同）
pub fn valid_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) && !code.starts_with('0')
}

fn clip(s: &str) -> String {
    s.trim().chars().take(MAX_TEXT).collect()
}

/// 整理控制台发来的列表：去掉无效的、重复的，按最后连接时间排序，最多 [`MAX`] 台
pub fn normalize(mut list: Vec<Device>) -> Vec<Device> {
    list.retain(|d| valid_code(&d.code));
    list.sort_by_key(|d| std::cmp::Reverse(d.last_used));
    let mut seen = std::collections::HashSet::new();
    list.retain(|d| seen.insert((d.server.clone(), d.code.clone())));
    list.truncate(MAX);
    for d in &mut list {
        d.name = clip(&d.name);
        d.os = clip(&d.os);
        d.alias = d.alias.as_deref().map(clip).filter(|a| !a.is_empty());
        d.host_key = d.host_key.as_deref().and_then(host_key);
        d.mouse = d.mouse.as_deref().and_then(mouse_mode).map(Into::into);
        d.view_style = d.view_style.filter(ViewStyle::valid);
        d.shortcut_mode = d
            .shortcut_mode
            .as_deref()
            .and_then(shortcut_mode)
            .map(Into::into);
        d.virtual_display = d.virtual_display.filter(custom_display);
    }
    list
}

/// 64 位十六进制的公钥（小写）；不像样的不要
fn host_key(s: &str) -> Option<String> {
    let k = s.trim().to_ascii_lowercase();
    airhand_link::secure::unhex32(&k).map(|_| k)
}

// ───────────────────────────── 读 ─────────────────────────────

/// 配置文件里本账户的设备（文件不存在、没有设备时为空）
pub fn load() -> Vec<Device> {
    let Some(text) = crate::config::read_text() else {
        return Vec::new();
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        warn!("config.toml isn't valid TOML, can't read the saved devices");
        return Vec::new();
    };
    let mut list: Vec<_> = entries(&doc).into_iter().filter_map(open).collect();
    let primary = crate::config::configured_server(&doc);
    for d in &mut list {
        if d.server.is_empty() {
            d.server = primary.to_owned();
        }
    }
    normalize(list)
}

/// 文件里的所有项（`code` 还没解密）
pub fn entries(doc: &toml_edit::DocumentMut) -> Vec<Device> {
    let Some(arr) = doc.get("device").and_then(Item::as_array_of_tables) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(from_table)
        .take(MAX_IN_FILE)
        .collect()
}

fn from_table(t: &Table) -> Option<Device> {
    let str_of = |k: &str| {
        t.get(k)
            .and_then(Item::as_str)
            .map(clip)
            .unwrap_or_default()
    };
    let code = t.get("code")?.as_str()?.trim().to_string();
    if code.is_empty() || code.len() > MAX_CODE {
        return None;
    }
    let alias = str_of("alias");
    Some(Device {
        server: match t.get("server") {
            Some(item) => item.as_str()?.trim().to_owned(),
            None => String::new(),
        },
        code,
        alias: (!alias.is_empty()).then_some(alias),
        name: str_of("name"),
        os: str_of("os"),
        resume: t
            .get("resume")
            .and_then(Item::as_str)
            .and_then(|s| STANDARD.decode(s.trim()).ok())
            .and_then(|b| ResumeToken::try_from(b.as_slice()).ok()),
        last_used: match t.get("last_used") {
            Some(Item::Value(Value::Datetime(d))) => to_millis(d.value()).unwrap_or(0),
            Some(Item::Value(Value::Integer(i))) => *i.value(),
            _ => 0,
        },
        quality: t.get("quality").and_then(quality_from),
        mouse: t
            .get("mouse")
            .and_then(Item::as_str)
            .and_then(mouse_mode)
            .map(Into::into),
        swap_ctrl_command: t.get("swap_ctrl_command").and_then(Item::as_bool) == Some(true),
        av_sync: t.get("av_sync").and_then(Item::as_bool) == Some(true),
        all_displays: t.get("all_displays").and_then(Item::as_bool) == Some(true),
        audio_off: t.get("audio_off").and_then(Item::as_bool) == Some(true),
        clipboard_off: t.get("clipboard_off").and_then(Item::as_bool) == Some(true),
        follow_cursor: t.get("follow_cursor").and_then(Item::as_bool) == Some(true),
        thumbnail_input: t.get("thumbnail_input").and_then(Item::as_bool) == Some(true),
        shortcut_mode: t
            .get("shortcut_mode")
            .and_then(Item::as_str)
            .and_then(shortcut_mode)
            .map(Into::into),
        view_style: t.get("view_style").and_then(view_style_from),
        virtual_display: t.get("virtual_display").and_then(virtual_display_from),
        host_key: t.get("host_key").and_then(Item::as_str).and_then(host_key),
    })
}

fn view_style_from(item: &Item) -> Option<ViewStyle> {
    let t = item.as_table_like()?;
    match t.get("mode")?.as_str()? {
        "localFit" => Some(ViewStyle::LocalFit),
        "native" => Some(ViewStyle::Native {
            percent: u16::try_from(t.get("percent")?.as_integer()?).ok()?,
        })
        .filter(ViewStyle::valid),
        _ => None,
    }
}

fn virtual_display_from(item: &Item) -> Option<VirtualDisplaySettings> {
    let t = item.as_table_like()?;
    Some(VirtualDisplaySettings {
        width: u32::try_from(t.get("width")?.as_integer()?).ok()?,
        height: u32::try_from(t.get("height")?.as_integer()?).ok()?,
        follow: t.get("follow")?.as_bool()?,
        scale: u16::try_from(t.get("scale")?.as_integer()?).ok()?,
    })
    .filter(custom_display)
}

fn quality_from(item: &Item) -> Option<QualitySettings> {
    let t = item.as_table_like()?;
    let int = |k: &str| t.get(k).and_then(Item::as_integer);
    // 和界面的 JSON 一样的名字（"h264"）；之前的版本写的是 "H264"，也认
    let codec = Codec::from_name(&t.get("codec").and_then(Item::as_str)?.to_ascii_lowercase())?;
    Some(QualitySettings {
        fps: u8::try_from(int("fps")?)
            .ok()
            .filter(|f| (1..=120).contains(f))?,
        bitrate_kbps: u32::try_from(int("bitrate_kbps")?).ok()?,
        max_short: u16::try_from(int("max_short")?).ok()?,
        adaptive: t.get("adaptive").and_then(Item::as_bool)?,
        codec,
        // 画不画光标跟着鼠标模式走（上面的 `mouse`），不算画质
        draw_cursor: false,
        video_paused: false,
    })
}

/// 解开 `code`：6 位数字原样使用（macOS / Linux，或者手动添加的）；Windows 上其余的按 DPAPI 解密。
/// 解不开（别的账户保存的、坏了的）返回 `None`
fn open(mut d: Device) -> Option<Device> {
    if !valid_code(&d.code) {
        d.code = crate::config::secret::open_device_code(&d.code).ok()?;
        if !valid_code(&d.code) {
            return None;
        }
    }
    Some(d)
}

// ───────────────────────────── 写 ─────────────────────────────

/// 准备写进文件的完整列表：本账户的设备（`code` 加密后），Windows 上再加上文件里别的账户的设备（原样）
pub fn for_file(mine: Vec<Device>) -> Result<Vec<Device>> {
    let mine = normalize(mine);
    let mut out = Vec::with_capacity(mine.len());
    for d in &mine {
        out.push(seal(d.clone())?);
    }
    // 别的账户保存的（本账户解不开）原样保留；本账户的以控制台发来的为准（删掉的就不要了）
    #[cfg(windows)]
    if let Some(doc) =
        crate::config::read_text().and_then(|t| t.parse::<toml_edit::DocumentMut>().ok())
    {
        out.extend(
            entries(&doc)
                .into_iter()
                .filter(|e| open(e.clone()).is_none()),
        );
    }
    out.truncate(MAX_IN_FILE);
    Ok(out)
}

fn seal(mut d: Device) -> Result<Device> {
    d.code = crate::config::secret::seal_device_code(&d.code)?;
    Ok(d)
}

/// 写进 config.toml 的一项。文字太长、`code` 不像样的直接丢掉（Windows 上这份列表来自命名管道，要再检查一遍）
pub fn to_table(d: &Device) -> Option<Table> {
    let code = d.code.trim();
    if code.is_empty() || code.len() > MAX_CODE || code.contains(['\n', '\r']) {
        return None;
    }
    let mut t = Table::new();
    if !d.server.is_empty() {
        if d.server.len() > 512 || d.server.chars().any(char::is_control) {
            return None;
        }
        t["server"] = toml_edit::value(&d.server);
    }
    t["code"] = toml_edit::value(code);
    t["name"] = toml_edit::value(clip(&d.name));
    if let Some(a) = d.alias.as_deref().map(clip).filter(|a| !a.is_empty()) {
        t["alias"] = toml_edit::value(a);
    }
    if !d.os.trim().is_empty() {
        t["os"] = toml_edit::value(clip(&d.os));
    }
    if let Some(dt) = from_millis(d.last_used) {
        t["last_used"] = toml_edit::value(dt);
    }
    if let Some(q) = &d.quality {
        let mut it = InlineTable::new();
        it.insert("fps", i64::from(q.fps).into());
        it.insert("bitrate_kbps", i64::from(q.bitrate_kbps).into());
        it.insert("max_short", i64::from(q.max_short).into());
        it.insert("adaptive", q.adaptive.into());
        it.insert("codec", q.codec.or_h264().name().unwrap_or("h264").into());
        t["quality"] = toml_edit::value(it);
    }
    if let Some(m) = d.mouse.as_deref().and_then(mouse_mode) {
        t["mouse"] = toml_edit::value(m);
    }
    if d.swap_ctrl_command {
        t["swap_ctrl_command"] = toml_edit::value(true);
    }
    if d.av_sync {
        t["av_sync"] = toml_edit::value(true);
    }
    if d.all_displays {
        t["all_displays"] = toml_edit::value(true);
    }
    if d.audio_off {
        t["audio_off"] = toml_edit::value(true);
    }
    if d.clipboard_off {
        t["clipboard_off"] = toml_edit::value(true);
    }
    if d.follow_cursor {
        t["follow_cursor"] = toml_edit::value(true);
    }
    if d.thumbnail_input {
        t["thumbnail_input"] = toml_edit::value(true);
    }
    if let Some(m) = d.shortcut_mode.as_deref().and_then(shortcut_mode) {
        t["shortcut_mode"] = toml_edit::value(m);
    }
    if let Some(style) = d.view_style.filter(ViewStyle::valid) {
        let mut it = InlineTable::new();
        match style {
            ViewStyle::LocalFit => {
                it.insert("mode", "localFit".into());
            }
            ViewStyle::Native { percent } => {
                it.insert("mode", "native".into());
                it.insert("percent", i64::from(percent).into());
            }
        }
        t["view_style"] = toml_edit::value(it);
    }
    if let Some(s) = d.virtual_display.filter(custom_display) {
        let mut it = InlineTable::new();
        it.insert("width", i64::from(s.width).into());
        it.insert("height", i64::from(s.height).into());
        it.insert("follow", s.follow.into());
        it.insert("scale", i64::from(s.scale).into());
        t["virtual_display"] = toml_edit::value(it);
    }
    if let Some(r) = &d.resume {
        t["resume"] = toml_edit::value(STANDARD.encode(r));
    }
    if let Some(k) = d.host_key.as_deref().and_then(host_key) {
        t["host_key"] = toml_edit::value(k);
    }
    Some(t)
}

// ───────────────────────────── 时间 ─────────────────────────────
// last_used 写成 TOML 的日期时间（UTC），人也看得懂。不为这点功能引入日期库：公历换算用的是
// Howard Hinnant 的 days_from_civil / civil_from_days

pub(crate) fn to_millis(d: &Datetime) -> Option<i64> {
    let date = d.date?;
    let (y, m, day) = (
        i64::from(date.year),
        i64::from(date.month),
        i64::from(date.day),
    );
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let (h, min, s) = d.time.map_or((0, 0, 0), |t| {
        (
            i64::from(t.hour),
            i64::from(t.minute),
            i64::from(t.second.unwrap_or(0)),
        )
    });
    let offset_min = match d.offset {
        Some(toml_edit::Offset::Custom { minutes }) => i64::from(minutes),
        _ => 0,
    };
    Some(((days * 24 + h) * 60 + min - offset_min) * 60_000 + s * 1000)
}

pub(crate) fn from_millis(ms: i64) -> Option<Datetime> {
    if ms <= 0 {
        return None;
    }
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(Datetime {
        date: Some(toml_edit::Date {
            year: u16::try_from(year).ok()?,
            month: month as u8,
            day: day as u8,
        }),
        time: Some(toml_edit::Time {
            hour: (rem / 3600) as u8,
            minute: (rem / 60 % 60) as u8,
            second: Some((rem % 60) as u8),
            nanosecond: None,
        }),
        offset: Some(toml_edit::Offset::Z),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(code: &str, last_used: i64) -> Device {
        Device {
            server: "a:4433".into(),
            code: code.into(),
            alias: None,
            name: format!("PC-{code}"),
            os: "Windows 11".into(),
            resume: Some([7; 16]),
            last_used,
            quality: Some(QualitySettings {
                fps: 60,
                bitrate_kbps: 8000,
                max_short: 1080,
                adaptive: true,
                codec: Codec::H265,
                draw_cursor: false,
                video_paused: false,
            }),
            mouse: Some("game".into()),
            swap_ctrl_command: true,
            av_sync: true,
            all_displays: true,
            audio_off: true,
            clipboard_off: true,
            follow_cursor: true,
            thumbnail_input: true,
            shortcut_mode: Some("focus".into()),
            view_style: Some(ViewStyle::Native { percent: 150 }),
            virtual_display: Some(VirtualDisplaySettings {
                width: 2560,
                height: 1440,
                follow: false,
                scale: 125,
            }),
            host_key: Some("ab".repeat(32)),
        }
    }

    #[test]
    fn same_code_on_two_servers_keeps_both_devices() {
        let a = device("123456", 1);
        let b = Device {
            server: "b:4433".into(),
            last_used: 2,
            ..a.clone()
        };
        assert_eq!(normalize(vec![a.clone(), b.clone(), a.clone()]), vec![b, a]);
    }

    #[test]
    fn datetime_roundtrip() {
        for ms in [1_000, 951_782_400_000, 1_762_597_230_000, 4_102_444_799_000] {
            let dt = from_millis(ms).unwrap();
            assert_eq!(to_millis(&dt), Some(ms), "{dt}");
        }
        assert_eq!(
            from_millis(1_762_597_230_000).unwrap().to_string(),
            "2025-11-08T10:20:30Z"
        );
        // 别的时区写的也认
        let dt: Datetime = "2025-11-08T18:20:30+08:00".parse().unwrap();
        assert_eq!(to_millis(&dt), Some(1_762_597_230_000));
        assert_eq!(from_millis(0), None);
    }

    #[test]
    fn table_roundtrip() {
        let mut d = device("482913", 1_762_597_230_000);
        d.alias = Some("设计部".into());
        let t = to_table(&d).unwrap();
        assert_eq!(from_table(&t), Some(d.clone()));
        // 没有可选项的也行
        let bare = Device {
            alias: None,
            os: String::new(),
            resume: None,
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
            view_style: None,
            virtual_display: None,
            last_used: 0,
            host_key: None,
            ..d.clone()
        };
        let bare_table = to_table(&bare).unwrap();
        assert!(!bare_table.contains_key("swap_ctrl_command"));
        assert!(!bare_table.contains_key("av_sync"));
        assert!(!bare_table.contains_key("all_displays"));
        assert!(!bare_table.contains_key("audio_off"));
        assert!(!bare_table.contains_key("clipboard_off"));
        assert!(t.to_string().contains("clipboard_off = true"));
        assert!(!bare_table.contains_key("follow_cursor"));
        assert!(t.to_string().contains("follow_cursor = true"));
        assert!(!bare_table.contains_key("thumbnail_input"));
        assert!(t.to_string().contains("thumbnail_input = true"));
        assert!(!bare_table.contains_key("shortcut_mode"));
        assert!(t.to_string().contains("shortcut_mode = \"focus\""));
        // 默认的和不认识的不写，读回来是默认
        for m in ["fullscreen", "always"] {
            let other = Device {
                shortcut_mode: Some(m.into()),
                ..d.clone()
            };
            let t = to_table(&other).unwrap();
            assert!(!t.to_string().contains("shortcut_mode"), "{m}");
        }
        assert!(t.to_string().contains("audio_off = true"));
        assert!(t.to_string().contains("av_sync = true"));
        assert!(t.to_string().contains("all_displays = true"));
        assert_eq!(from_table(&bare_table), Some(bare));
        assert!(t.to_string().contains("mouse = \"game\""));
        // 自动（默认）和不认识的鼠标模式不写进文件，读回来是自动
        for m in ["auto", "warp"] {
            let other = Device {
                mouse: Some(m.into()),
                ..d.clone()
            };
            let t = to_table(&other).unwrap();
            assert!(!t.to_string().contains("mouse"), "{m}");
            assert_eq!(from_table(&t).unwrap().mouse, None);
            assert_eq!(normalize(vec![other])[0].mouse, None);
        }
    }

    #[test]
    fn display_preferences_roundtrip_and_ignore_bad_or_default_settings() {
        let mut d = device("123456", 0);
        d.view_style = Some(ViewStyle::LocalFit);
        let follow = VirtualDisplaySettings {
            width: 1440,
            height: 2560,
            follow: true,
            scale: 1,
        };
        d.virtual_display = Some(follow);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["viewStyle"]["mode"], "localFit");
        assert_eq!(json["virtualDisplay"]["scale"], 1);
        assert_eq!(serde_json::from_value::<Device>(json).unwrap(), d);
        assert_eq!(from_table(&to_table(&d).unwrap()), Some(d.clone()));

        // 只设置 Windows 缩放也要保留；两项都跟随主屏才是默认。
        d.virtual_display = Some(VirtualDisplaySettings {
            scale: 150,
            ..Default::default()
        });
        assert_eq!(from_table(&to_table(&d).unwrap()), Some(d.clone()));
        d.virtual_display = Some(VirtualDisplaySettings::default());
        assert!(!to_table(&d).unwrap().contains_key("virtual_display"));

        d.virtual_display = Some(VirtualDisplaySettings {
            scale: 120,
            ..follow
        });
        d.view_style = Some(ViewStyle::Native { percent: 999 });
        let table = to_table(&d).unwrap();
        assert!(!table.contains_key("view_style"));
        assert!(!table.contains_key("virtual_display"));
        let list = normalize(vec![d]);
        assert_eq!(list[0].virtual_display, None);
        assert_eq!(list[0].view_style, None);
    }

    #[test]
    fn hand_written_entries() {
        let doc: toml_edit::DocumentMut = r#"
[[device]]
code = "123456"

[[device]]
code = "654321"
name = "Mac"
last_used = 2026-01-02T03:04:05Z
quality = { fps = 999, bitrate_kbps = 1, max_short = 0, adaptive = true, codec = "H264" }
view_style = { mode = "native", percent = 125 }
virtual_display = { width = 8192, height = 8192, follow = false, scale = 150 }

[[device]]
code = "777777"
quality = { fps = 30, bitrate_kbps = 4000, max_short = 720, adaptive = false, codec = "H265" }
view_style = { mode = "unknown" }
virtual_display = { width = 0, height = 0, follow = true, scale = 0 }

[[device]]
name = "no code"
"#
        .parse()
        .unwrap();
        let list = entries(&doc);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].code, "123456");
        assert_eq!(list[1].name, "Mac");
        assert!(list[1].last_used > 0);
        // 帧率超出范围：画质整个不要，用控制台的默认
        assert_eq!(list[1].quality, None);
        assert_eq!(list[2].quality.map(|q| q.codec), Some(Codec::H265));
        assert!(
            list.iter()
                .all(|d| d.view_style.is_none() && d.virtual_display.is_none())
        );
        assert!(list.into_iter().all(|d| open(d).is_some()));
    }

    #[test]
    fn normalize_dedups_sorts_and_caps() {
        let mut list: Vec<Device> = (0..60)
            .map(|i| device(&format!("{}", 100_000 + i), i))
            .collect();
        list.push(device("100059", 1_000));
        list.push(device("012345", 5));
        list.push(device("12345", 5));
        let out = normalize(list);
        assert_eq!(out.len(), MAX);
        assert_eq!(out[0].code, "100059");
        assert_eq!(out[0].last_used, 1_000);
        assert!(out.iter().all(|d| valid_code(&d.code)));
    }

    /// 加密过的 code 写进文件、再读回来能解开（Windows：DPAPI；其它平台：原样）。时间只保存到秒
    #[test]
    fn sealed_code_roundtrip() {
        let d = device("482913", 1_762_597_230_000);
        let sealed = seal(d.clone()).unwrap();
        #[cfg(windows)]
        assert_ne!(sealed.code, "482913");
        let back = from_table(&to_table(&sealed).unwrap()).unwrap();
        assert_eq!(open(back), Some(d));
        // 坏了的解不开：不显示（Windows 上原样保留）
        let broken = Device {
            code: "AAAA".into(),
            ..device("482913", 1)
        };
        assert_eq!(open(broken), None);
    }
}
