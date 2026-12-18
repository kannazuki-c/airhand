// 桌面版：控制台是 Tauri 窗口，控制端服务在同一个进程里（client/src-tauri）。
//
// 会话和网页版一样走 WebSocket（console.ts）：连的是本程序只监听 127.0.0.1 的服务，地址由 `console_url` 命令给出，
// 带着随机令牌（见 src-tauri/src/console.rs）。窗口、语言、我的设备这些还是 Tauri 的命令和事件。
// 剪贴板由 Rust 同步这台电脑的。
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { currentMonitor, getCurrentWindow, Window as TauriWindow } from "@tauri-apps/api/window";
import type {
  Backend,
  ControllerAudioPrefs,
  HostAudioDevices,
  HostState,
  LocalHost,
  PopoutFrames,
  SavedDevice,
  ServerConfig,
  ServerSettings,
  TerminalChunk,
  UpdateStatus,
  Updates,
  WindowFrame,
} from "../api";
import { ConsoleLink } from "../console";
import type { Lang } from "../i18n";
import type { AccentPref, BackdropPref, ThemePref } from "../theme";

/** 把异步注册的监听变成同步返回的取消函数 */
function unlistenLater(p: Promise<UnlistenFn>): () => void {
  return () => void p.then((f) => f());
}

function windowFrame(): WindowFrame {
  const w = getCurrentWindow();
  return {
    visibilityWindow: async (label) => label ? TauriWindow.getByLabel(label) : w,
    monitorSize: async () => {
      const monitor = await currentMonitor();
      return monitor && { width: monitor.size.width, height: monitor.size.height };
    },
    onMoved: (cb) => unlistenLater(w.onMoved(() => cb())),
    minimize: () => w.minimize(),
    toggleMaximize: () => w.toggleMaximize(),
    isMaximized: () => w.isMaximized(),
    onResized: (cb) => unlistenLater(w.onResized(() => cb())),
    close: () => w.close(),
    destroy: () => w.destroy(),
    onCloseRequested: (cb) =>
      unlistenLater(
        w.onCloseRequested((e) => {
          if (cb()) return;
          e.preventDefault();
          // 例如在任务栏上关闭最小化的窗口：先把窗口拿出来，用户才看得到询问
          void w.unminimize().then(() => w.setFocus());
        }),
      ),
  };
}

/** 弹出窗口（见 lib/popout.ts、src-tauri/src/popout.rs） */
const popoutFrames: PopoutFrames = {
  setFullscreen: (label, on) => invoke<void>("popout_set_fullscreen", { label, on }),
  isFullscreen: (label) => invoke<boolean>("popout_fullscreen", { label }),
  focus: (label) => invoke<void>("popout_focus", { label }),
  close: (label) => invoke<void>("popout_close", { label }),
};

/** 自动更新（见 src-tauri/src/update/）：状态由 Rust 维护，托盘菜单里的操作也会发 update-changed */
const updates: Updates = {
  status: () => invoke<UpdateStatus>("update_status"),
  onChanged: (cb) => unlistenLater(listen<UpdateStatus>("update-changed", (e) => cb(e.payload))),
  check: () => invoke<void>("update_check"),
  install: () => invoke<void>("update_install"),
  openPage: () => invoke<void>("update_open_page"),
  setChannel: (channel) => invoke<void>("update_set_channel", { channel }),
  setAutoCheck: (on) => invoke<void>("update_set_auto_check", { on }),
};

/** 中转服务器的设置（见 src-tauri/src/config.rs 的 set_server）：保存后本机的被控端和控制台用新的设置重新连接 */
const serverSettings: ServerSettings = {
  get: () => invoke<ServerConfig>("server_config"),
  set: (server, fingerprint) => invoke<ServerConfig>("set_server_config", { server, fingerprint }),
  setRelays: (relays) => invoke<ServerConfig>("set_relays", { relays }),
  open: (server) => new ConsoleLink(async () => {
    const url = new URL(await invoke<string>("console_url"));
    url.searchParams.set("relay", server);
    return url.href;
  }),
};

/** 本机的被控端（见 src-tauri/src/status.rs 的 HostView、lib.rs 的 Action）：状态由 Rust 维护，托盘菜单里的操作也会发 host-changed */
const host: LocalHost = {
  state: () => invoke<HostState>("host_state"),
  readTerminal: (number, offset) => invoke<TerminalChunk | null>("read_terminal", { number, offset }),
  virtualDisplayGpus: () => invoke<string[]>("virtual_display_gpus"),
  audioApps: () => invoke<string[]>("audio_apps"),
  audioDevices: () => invoke<HostAudioDevices>("host_audio_devices"),
  callWindow: {
    setPin: (pinned) => invoke<void>("host_call_set_pin", { pinned }),
    minimize: () => invoke<void>("host_call_minimize"),
    resize: (height) => invoke<void>("host_call_resize", { height }),
    show: () => invoke<void>("host_call_show"),
  },
  onChanged: (cb) => unlistenLater(listen<HostState>("host-changed", (e) => cb(e.payload))),
  run: (action) => invoke<void>("app_action", { action }),
};

class DesktopConsole extends ConsoleLink implements Backend {
  readonly kind = "desktop" as const;
  readonly frame = windowFrame();
  readonly popouts = popoutFrames;
  readonly updates = updates;
  readonly serverSettings = serverSettings;
  readonly host = host;

  constructor() {
    super(() => invoke<string>("console_url"));
  }

  localClipboardText() {
    return invoke<string>("clipboard_text");
  }

  loadDevices() {
    return invoke<SavedDevice[]>("devices_load");
  }

  saveDevices(devices: SavedDevice[]) {
    return invoke<void>("devices_save", { devices });
  }

  setLanguage(lang: Lang) {
    return invoke<void>("set_language", { lang });
  }

  setTheme(theme: ThemePref) {
    return invoke<void>("set_theme", { theme });
  }

  // 快速连续切换时，不能让前一次的异步写入覆盖最后的选择。
  private cursorSave = Promise.resolve();
  saveSoftwareCursor(on: boolean) {
    const save = this.cursorSave.then(() => invoke<void>("set_software_cursor", { on }));
    this.cursorSave = save.catch(() => {});
    return save;
  }

  // 拖动取色器时会连续触发：只写停下来之后的那个，写入按顺序排队
  private lookSave = Promise.resolve();
  private lookTimer: ReturnType<typeof setTimeout> | undefined;
  saveLook(accent: AccentPref, backdrop: BackdropPref) {
    clearTimeout(this.lookTimer);
    return new Promise<void>((resolve, reject) => {
      this.lookTimer = setTimeout(() => {
        const save = this.lookSave.then(() => invoke<void>("set_look", { accent, backdrop }));
        this.lookSave = save.catch(() => {});
        save.then(resolve, reject);
      }, 300);
    });
  }

  // 拖动音量滑条或切换设备时会连续触发：300ms 防抖并按顺序串行写入 config.toml
  private audioPrefsSave = Promise.resolve();
  private audioPrefsTimer: ReturnType<typeof setTimeout> | undefined;
  saveAudioPrefs(prefs: ControllerAudioPrefs) {
    clearTimeout(this.audioPrefsTimer);
    return new Promise<void>((resolve, reject) => {
      this.audioPrefsTimer = setTimeout(() => {
        const save = this.audioPrefsSave.then(() => invoke<void>("save_audio_prefs", { prefs }));
        this.audioPrefsSave = save.catch(() => {});
        save.then(resolve, reject);
      }, 300);
    });
  }

  onLangChanged(cb: (lang: Lang) => void) {
    return unlistenLater(listen<Lang>("lang-changed", (e) => cb(e.payload)));
  }

  // 换成物理像素交给 Rust：各系统怎么移、移不了时报错，见 src-tauri/src/pointer.rs
  readonly warpPointer = (x: number, y: number) => {
    const dpr = devicePixelRatio || 1;
    return invoke<void>("warp_pointer", { x: Math.round(x * dpr), y: Math.round(y * dpr) });
  };

  // 不直接用 setFullscreen：无边框窗口全屏时还要停用拖动边缘改大小（见 src-tauri/src/fullscreen.rs）
  setWindowFullscreen(on: boolean) {
    return invoke<void>("set_fullscreen", { on });
  }

  // 不用 isFullscreen：macOS 上的全屏是自己把窗口铺满屏幕（见 src-tauri/src/fullscreen.rs），它不知道，进全屏时窗口一变大就会被当成退出了
  onWindowFullscreenExit(cb: () => void) {
    return unlistenLater(
      getCurrentWindow().onResized(async () => {
        if (!(await invoke<boolean>("window_fullscreen"))) cb();
      }),
    );
  }
}

export function tauriBackend(): Backend {
  return new DesktopConsole();
}
