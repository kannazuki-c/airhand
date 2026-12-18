import { lazy, Suspense, useEffect, useRef } from "react";
import { ConfirmDialog } from "./components/ConfirmDialog";
import { GridView } from "./components/GridView";
import { HomeView } from "./components/HomeView";
import { HostCallView } from "./components/HostCallView";
import { Popouts } from "./components/PopoutView";
import { SessionView } from "./components/SessionView";
import { SettingsView } from "./components/SettingsView";
import { TitleBar } from "./components/TitleBar";
import { WebUnsupported, webUnsupported } from "./components/WebUnsupported";
import { allowClose, applyFullscreen, closeTab, loadDevices, reopenLast } from "./lib/actions";
import { api } from "./lib/api";
import { supportedDecoders } from "./lib/codec";
import { setLang, useLang } from "./lib/i18n";
import { markPlatform } from "./lib/platform";
import { isDesktop, observeServer, store, useStore } from "./lib/store";
import { watchVisibility } from "./lib/visibility";

markPlatform();

/** 远程终端的标签页（和 xterm.js 一起用到时才加载，见 lib/actions.ts 的 openTerminal） */
const TerminalView = lazy(() => import("./components/TerminalView").then((m) => ({ default: m.TerminalView })));

export function App() {
  // 语言切换时整个界面重新渲染
  useLang();
  // 被控端独立迷你通话浮窗（index.html#host-call）
  if (typeof window !== "undefined" && window.location.hash === "#host-call") {
    return <HostCallView />;
  }
  // 网页版：不是安全页面（HTTPS / localhost）或浏览器太旧，没有视频解码可用
  const unsupported = webUnsupported();
  return unsupported ? <WebUnsupported reason={unsupported} /> : <Main />;
}

/**
 * 标签页的快捷键（桌面版；网页版里浏览器自己要用这些键）。
 * 正在控制对方时键盘归对方；仅观看时保留本机的标签页快捷键。
 */
function shortcut(e: KeyboardEvent): boolean {
  if (api.kind !== "desktop" || !e.ctrlKey || e.altKey || e.metaKey) return false;
  const st = store.get();
  const active = st.sessions.find((s) => s.id === st.view);
  if (st.confirm || (active?.state === "live" && !(isDesktop(active) && active.viewOnly))) return false;
  const key = e.key.toLowerCase();
  if (e.key === "Tab" || e.key === "PageDown" || e.key === "PageUp") {
    store.cycle(e.shiftKey || e.key === "PageUp" ? -1 : 1);
  } else if (key === "t") {
    if (e.shiftKey) reopenLast();
    else store.goHome();
  } else if (key === "w" && !e.shiftKey) {
    closeTab(st.view);
  } else if (e.key === "," && !e.shiftKey) {
    store.openSettings();
  } else if (/^Digit[1-9]$/.test(e.code) && !e.shiftKey) {
    store.selectTab(Number(e.code.slice(5)));
  } else {
    return false;
  }
  return true;
}

function Main() {
  const view = useStore((s) => s.view);
  const sessions = useStore((s) => s.sessions);
  const immersive = useStore((s) => s.immersive);

  useEffect(() => {
    const unVisibility = watchVisibility(document, store.setConsoleHidden, api.frame?.visibilityWindow());
    const unLang = api.onLangChanged(setLang);
    let live = true;
    void Promise.all([api.appInfo(), api.serverSettings?.get().catch((e) => {
      console.warn("can't load relay servers", e);
      return undefined;
    })]).then(([info, cfg]) => {
      if (!live) return;
      store.configureServers(info, cfg);
      setLang(info.lang);
    });
    const unServer = observeServer(api);
    // 本机的被控端（桌面版）：主页上的控制码、谁在控制本机，设置里本机的选项
    const unHost = api.host?.onChanged(store.setHost);
    void api.host?.state().then(store.setHost);
    // 自动更新（桌面版）：设置里显示，找到新版本时齿轮上有个小点
    const unUpdate = api.updates?.onChanged(store.setUpdate);
    void api.updates?.status().then(store.setUpdate);
    void loadDevices();
    void supportedDecoders().then(store.setDecoders);
    // 关闭窗口（标题栏的关闭按钮、任务栏、Alt+F4、macOS 的红灯）：有会话时先确认
    const unClose = api.frame?.onCloseRequested(allowClose);
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
      const { view, confirm } = store.get();
      if (api.kind === "web" && (view === "home" || view === "settings" || view === "grid")) return;
      if (view === "home" && !confirm && (e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "f") {
        const search = document.querySelector<HTMLInputElement>(".device-search input");
        search?.focus();
        search?.select();
      }
      // 屏蔽 WebView 自带的刷新/查找/打印等快捷键，避免误触
      if (e.key === "F5" || ((e.ctrlKey || e.metaKey) && ["r", "p", "f", "g", "j", "u"].includes(e.key.toLowerCase()))) {
        e.preventDefault();
      } else if (shortcut(e)) {
        e.preventDefault();
      }
    };
    window.addEventListener("keydown", onKey);
    const noMenu = (e: MouseEvent) => {
      if (api.kind === "web" && ["home", "settings"].includes(store.get().view)) return;
      if (!(e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement)) e.preventDefault();
    };
    window.addEventListener("contextmenu", noMenu);
    // 网页版：关闭或刷新标签页会断开所有会话，先让浏览器确认一下
    const confirmLeave = (e: BeforeUnloadEvent) => {
      if (api.kind === "web" && store.get().sessions.length > 0) e.preventDefault();
    };
    window.addEventListener("beforeunload", confirmLeave);
    // 全屏被系统退出（长按 Esc、系统快捷键……）时同步状态
    const exitImmersive = () => {
      if (store.get().immersive) store.setImmersive(false);
    };
    const onFullscreenChange = () => {
      if (!document.fullscreenElement) exitImmersive();
    };
    document.addEventListener("fullscreenchange", onFullscreenChange);
    const unWinFs = api.onWindowFullscreenExit(exitImmersive);
    return () => {
      unVisibility();
      live = false;
      unServer();
      unLang();
      unHost?.();
      unUpdate?.();
      unClose?.();
      unWinFs();
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("contextmenu", noMenu);
      window.removeEventListener("beforeunload", confirmLeave);
      document.removeEventListener("fullscreenchange", onFullscreenChange);
    };
  }, []);

  // 退出沉浸模式（包括关掉了全屏中的会话、切到了别的页面）时，窗口也退出全屏
  const wasImmersive = useRef(immersive);
  useEffect(() => {
    if (wasImmersive.current && !immersive) void applyFullscreen(false);
    wasImmersive.current = immersive;
  }, [immersive]);

  const active = sessions.find((s) => s.id === view);

  return (
    <div className={`app ${immersive ? "immersive" : ""}`}>
      {!immersive && <TitleBar />}
      <main className="main">
        {view === "settings" ? (
          <SettingsView />
        ) : view === "grid" && sessions.some(isDesktop) ? (
          <GridView />
        ) : active?.kind === "terminal" ? (
          <Suspense fallback={null}>
            <TerminalView key={active.id} s={active} />
          </Suspense>
        ) : active ? (
          <SessionView key={active.id} s={active} />
        ) : (
          <HomeView />
        )}
      </main>
      <ConfirmDialog />
      {/* 放在单独窗口里的显示器：界面渲染到那些窗口里（portal） */}
      <Popouts />
    </div>
  );
}
