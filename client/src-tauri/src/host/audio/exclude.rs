//! Windows：远程声音里不包括某个程序（设置 → 本机，例如语音通话软件：控制端打电话过来时，被控端放出来的
//! 通话声又被采集回去，控制端就听到自己的回声）。
//!
//! 用 WASAPI 进程环回的"排除一个进程树"（和被控端静音时排除 Airhand 自己是同一个接口，一次只能排除一个）：
//! 选了程序、它又正在运行时，采集它以外的所有声音；没选或者它没在运行时和原来一样。
//!
//! 记的是程序的文件名（例如 `QQ.exe`、`Weixin.exe`），按它找进程树的根：同名进程里父进程不是同名的那个。
//! 列出来给用户选的是正在出声的程序：出声的常常是子进程（浏览器内核、语音组件），往上找到它所属的程序
//! （父进程是资源管理器、系统服务之类时停下），列的是那个程序的文件名。

use std::collections::HashMap;
use std::sync::Mutex;

/// 远程声音里不包括哪个程序（文件名）。启动时按 config.toml 的 `audio_exclude`，设置里改的马上生效
static EXCLUDE: std::sync::LazyLock<Mutex<Option<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(crate::config::settings().audio_exclude.clone()));

/// 这个系统能不能排除程序（WASAPI 进程环回：Windows 10 21H2 / build 20348 起）
pub fn supported() -> bool {
    super::mute::supported()
}

pub fn current() -> Option<String> {
    EXCLUDE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 改成不包括 `app`（保存进 config.toml 的是调用的一方，见 `host::set_audio_exclude`）。采集线程过一会儿自己换
pub fn set(app: Option<String>) {
    *EXCLUDE.lock().unwrap_or_else(|e| e.into_inner()) = app;
}

/// 文件名合不合理：不是空的、不带路径、不太长
pub fn valid(app: &str) -> bool {
    let app = app.trim();
    !app.is_empty() && app.len() <= 260 && !app.contains(['\\', '/', ':'])
}

/// 一个进程（进程快照里的一项）
#[derive(Debug, Clone)]
pub(super) struct Proc {
    pub pid: u32,
    pub parent: u32,
    /// 文件名，例如 `QQ.exe`
    pub name: String,
}

/// 往上找时到这些进程就停下：它们启动的是别的程序，不属于同一个程序
const SHELLS: &[&str] = &[
    "explorer.exe",
    "svchost.exe",
    "services.exe",
    "wininit.exe",
    "winlogon.exe",
    "userinit.exe",
    "sihost.exe",
    "runtimebroker.exe",
    "applicationframehost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "conhost.exe",
    "airhand.exe",
];

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// `pid` 所属的程序：往上找父进程，父进程是系统外壳、已经退出了、或者绕回来了时停下
pub(super) fn app_root(procs: &[Proc], pid: u32) -> Option<&Proc> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut cur = *by_pid.get(&pid)?;
    for _ in 0..32 {
        match by_pid.get(&cur.parent) {
            Some(parent)
                if parent.pid != cur.pid
                    && parent.pid != 0
                    && !SHELLS.iter().any(|s| same(s, &parent.name)) =>
            {
                cur = parent
            }
            _ => break,
        }
    }
    Some(cur)
}

/// 叫 `app` 的程序的进程树的根：同名进程里父进程不是同名的那个（有好几个时取第一个）
pub(super) fn tree_root(procs: &[Proc], app: &str) -> Option<u32> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    procs
        .iter()
        .filter(|p| same(&p.name, app))
        .find(|p| {
            by_pid
                .get(&p.parent)
                .is_none_or(|parent| !same(&parent.name, app))
        })
        .map(|p| p.pid)
}

/// 现在进程快照里的所有进程
pub(super) fn processes() -> Vec<Proc> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            out.push(Proc {
                pid: e.th32ProcessID,
                parent: e.th32ParentProcessID,
                name: String::from_utf16_lossy(&e.szExeFile[..len]),
            });
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// 现在要排除的进程树的根（选了程序、它又在运行时）
pub(super) fn target() -> Option<u32> {
    let app = current()?;
    tree_root(&processes(), &app)
}

/// 正在出声（在默认输出设备上有声音会话）的程序的文件名，去掉重复和 Airhand 自己，按名字排好
pub fn audio_apps() -> Vec<String> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::core::Interface;

    let mut pids = Vec::new();
    unsafe {
        let inited = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let r = (|| -> windows::core::Result<()> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                let Ok(control) = sessions.GetSession(i) else {
                    continue;
                };
                let Ok(control) = control.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                // 系统声音（提示音）没有自己的程序
                if control.IsSystemSoundsSession().0 == 0 {
                    continue;
                }
                if let Ok(pid) = control.GetProcessId()
                    && pid != 0
                {
                    pids.push(pid);
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            tracing::debug!("can't list the programs playing sound: {e}");
        }
        if inited {
            CoUninitialize();
        }
    }
    let procs = processes();
    let mut names: Vec<String> = pids
        .into_iter()
        .filter_map(|pid| app_root(&procs, pid).map(|p| p.name.clone()))
        .filter(|n| !same(n, "airhand.exe"))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by(|a, b| same(a, b));
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, name: &str) -> Proc {
        Proc {
            pid,
            parent,
            name: name.into(),
        }
    }

    fn table() -> Vec<Proc> {
        vec![
            p(4, 0, "System"),
            p(100, 4, "explorer.exe"),
            // QQ：主进程开了好几个同名子进程，出声的是其中一个
            p(200, 100, "QQ.exe"),
            p(201, 200, "QQ.exe"),
            p(202, 200, "QQ.exe"),
            // 微信：出声的是另一个名字的子进程
            p(300, 100, "Weixin.exe"),
            p(301, 300, "WeChatAppEx.exe"),
            // 游戏：由启动器开起来，启动器已经退出了
            p(400, 999, "javaw.exe"),
        ]
    }

    #[test]
    fn finds_the_program_a_sound_belongs_to() {
        let t = table();
        assert_eq!(app_root(&t, 202).unwrap().name, "QQ.exe");
        assert_eq!(app_root(&t, 202).unwrap().pid, 200);
        assert_eq!(app_root(&t, 301).unwrap().name, "Weixin.exe");
        assert_eq!(app_root(&t, 400).unwrap().name, "javaw.exe");
        assert!(app_root(&t, 12345).is_none());
    }

    #[test]
    fn excludes_the_root_of_the_program_tree() {
        let t = table();
        assert_eq!(tree_root(&t, "qq.exe"), Some(200));
        assert_eq!(tree_root(&t, "Weixin.exe"), Some(300));
        assert_eq!(tree_root(&t, "javaw.exe"), Some(400));
        assert_eq!(tree_root(&t, "Steam.exe"), None);
    }

    /// 列出本机正在出声的程序和各自的进程树的根：
    /// `cargo test --lib lists_programs_playing_sound -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn lists_programs_playing_sound() {
        let procs = processes();
        for app in audio_apps() {
            println!("{app}: root {:?}", tree_root(&procs, &app));
        }
    }

    #[test]
    fn names_must_be_plain_file_names() {
        assert!(valid("QQ.exe"));
        assert!(!valid(""));
        assert!(!valid("C:\\QQ.exe"));
        assert!(!valid("a/b.exe"));
    }
}
