// 标签栏：也是无边框窗口的标题栏。
//
// [主页] [多屏总览] [会话标签…] [+]  ……空白（拖动窗口 / 双击最大化）……  [正在被控制] [服务器状态] [设置] [— □ ×]
//
// 主页一直在最左边、不能关：本机的控制码和连接别的设备都在那里。连上一台就多一个标签，和浏览器一样：按下就切换、
// 拖动排序、中键关闭、关掉当前标签后显示右边的。设置不是标签，齿轮按钮打开 / 关上它。
// macOS 上最左边是系统的红绿灯按钮，右边没有窗口按钮。
// 空白处靠 Tauri 的 data-tauri-drag-region="deep" 拖动窗口：可交互的按钮不会触发拖动。
import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { api } from "../lib/api";
import { closeTab, fmtCode } from "../lib/actions";
import { useT } from "../lib/i18n";
import { sessionStateText } from "../lib/messages";
import { NATIVE_WINDOW_BUTTONS } from "../lib/platform";
import {
  controlledBy,
  isDesktop,
  serverStatus,
  showGrid,
  store,
  useSession,
  useSessionTitle,
  useStore,
  visibleRelay,
  type Session,
} from "../lib/store";
import {
  IconClose,
  IconEye,
  IconGrid,
  IconPlus,
  IconSettings,
  IconTerminal,
  IconAppWindow,
  IconExtension,
  IconPhone,
  IconWarn,
  IconWinClose,
  IconWinMaximize,
  IconWinMinimize,
  IconWinRestore,
} from "./Icons";
import { Logo } from "./Logo";

export function TitleBar() {
  // 没有远程会话时，左上角的"主页"标签就是品牌名（Airhand），首页和设置页都按同一种样子画，
  // 不能一进设置就退回成灰色的普通标签
  const landing = useStore((s) => !s.sessions.length);
  return (
    <header className={`titlebar ${landing ? "landing" : ""} ${NATIVE_WINDOW_BUTTONS ? "native-buttons" : ""}`} data-tauri-drag-region="deep">
      <TabStrip />
      <div className="title-actions">
        <ControlledIndicator />
        <ServerIndicator />
        <SettingsButton />
      </div>
      {api.frame && !NATIVE_WINDOW_BUTTONS && <WindowButtons />}
    </header>
  );
}

// ───────────────────────── 标签 ─────────────────────────

/** 拖动多远才算拖动（不然就只是点一下） */
const DRAG_THRESHOLD = 4;

function TabStrip() {
  const t = useT();
  const sessions = useStore((s) => s.sessions);
  const view = useStore((s) => s.view);
  const busy = useStore((s) => s.draft.busy);
  const grid = useStore(showGrid);
  const web = api.kind === "web";
  const newTip = t(web ? "connect.title" : "tabs.newTip");
  const strip = useRef<HTMLElement>(null);

  // 标签放不下时可以用滚轮横向滚动；切换后把当前标签滚到看得见的地方
  useEffect(() => {
    const el = strip.current!;
    const wheel = (e: WheelEvent) => {
      if (el.scrollWidth <= el.clientWidth || Math.abs(e.deltaX) > Math.abs(e.deltaY)) return;
      e.preventDefault();
      el.scrollLeft += e.deltaY;
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
  }, []);
  useEffect(() => {
    strip.current?.querySelector(".tab.active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [view, sessions.length]);

  /** 按下会话标签：切过去，按住拖动就排序 */
  const press = (e: ReactPointerEvent<HTMLElement>, id: string) => {
    if (e.button !== 0) return;
    store.setView(id);
    const el = e.currentTarget;
    let startX = e.clientX;
    let dragging = false;
    const move = (ev: PointerEvent) => {
      if (!el.isConnected) return up();
      let dx = ev.clientX - startX;
      if (!dragging) {
        if (Math.abs(dx) < DRAG_THRESHOLD) return;
        dragging = true;
        el.classList.add("dragging");
      }
      // 越过相邻标签的一半就交换位置。offsetLeft 不受 transform 影响，是标签本来的位置
      const tabs = [...el.parentElement!.querySelectorAll<HTMLElement>(".tab[data-session]")];
      const i = tabs.indexOf(el);
      const next = tabs[i + 1];
      const prev = tabs[i - 1];
      if (next) {
        const shift = next.offsetLeft + next.offsetWidth - (el.offsetLeft + el.offsetWidth);
        if (dx > shift / 2) {
          store.move(id, i + 1);
          startX += shift;
          dx -= shift;
        }
      }
      if (prev) {
        const shift = el.offsetLeft - prev.offsetLeft;
        if (dx < -shift / 2) {
          store.move(id, i - 1);
          startX -= shift;
          dx += shift;
        }
      }
      // 不拖出标签栏
      const first = tabs[0];
      const last = tabs[tabs.length - 1];
      const min = first.offsetLeft - el.offsetLeft;
      const max = last.offsetLeft + last.offsetWidth - (el.offsetLeft + el.offsetWidth);
      el.style.transform = `translateX(${Math.max(min, Math.min(max, dx))}px)`;
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      el.style.transform = "";
      el.classList.remove("dragging");
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  };

  return (
    <nav className="tabstrip" ref={strip} aria-label={t("tabs.label")}>
      {/* 主页：Logo 就是它的图标，正在连接时转圈 */}
      <button
        type="button"
        aria-current={view === "home" ? "page" : undefined}
        className={`tab home-tab ${view === "home" ? "active" : ""}`}
        title={t(web ? "tabs.home" : "tabs.homeTip")}
        onMouseDown={keepFocus}
        onClick={store.goHome}
      >
        <span className="tab-icon">{busy ? <span className="spinner tiny" /> : <Logo size={sessions.length ? 18 : 26} />}</span>
        <span className="tab-title">{sessions.length ? t("tabs.home") : "Airhand"}</span>
        {web && !sessions.length && <span className="web-label">{t("tabs.web")}</span>}
      </button>
      {grid && (
        <button
          type="button"
          aria-current={view === "grid" ? "page" : undefined}
          aria-label={`${t("tabs.grid")} ${sessions.filter(isDesktop).length}`}
          className={`tab pinned ${view === "grid" ? "active" : ""}`}
          title={t("tabs.grid")}
          onMouseDown={keepFocus}
          onClick={() => store.setView("grid")}
        >
          <IconGrid size={15} />
          <span className="tab-count">{sessions.filter(isDesktop).length}</span>
        </button>
      )}
      {sessions.length > 0 && <span className="tab-divider" aria-hidden />}
      {sessions.map((s) => (
        <SessionTab key={s.id} s={s} active={view === s.id} onPress={press} />
      ))}
      {sessions.length > 0 && (
        <button type="button" className="tab-add" title={newTip} aria-label={newTip} onMouseDown={keepFocus} onClick={store.goHome}>
          <IconPlus size={16} />
        </button>
      )}
    </nav>
  );
}

const BUSY = new Set(["connecting", "reconnecting"]);

function SessionTab({
  s,
  active,
  onPress,
}: {
  s: Session;
  active: boolean;
  onPress: (e: ReactPointerEvent<HTMLElement>, id: string) => void;
}) {
  const t = useT();
  useSession(s);
  const name = useSessionTitle(s);
  const terminal = s.kind === "terminal";
  const app = !terminal && s.application;
  const tabName = app ? s.appWindow?.title ?? t("connect.application") : name;
  const mode = t(terminal ? "terminal.label" : `connect.${s.mode}`);
  const multi = useStore((st) => st.servers.length > 1);
  const label = `${app && s.appWindow ? `${tabName} · ` : ""}${name} · ${mode} · ${fmtCode(s.code)}${multi ? ` · ${s.server}` : ""}`;
  const closeTitle = t(terminal ? "terminal.disconnect" : api.kind === "web" ? "session.disconnect" : "tabs.closeSession");
  return (
    <div
      data-session={s.id}
      className={`tab ${active ? "active" : ""} ${s.state} ${terminal ? "terminal" : ""}`}
      title={`${label}\n${sessionStateText(s)}`}
      data-tauri-drag-region="false"
      onPointerDown={(e) => onPress(e, s.id)}
      onMouseDown={keepFocus}
      onAuxClick={(e) => {
        // 中键点标签 = 关闭（并且不出现中键自动滚动）
        if (e.button === 1) closeTab(s.id);
      }}
    >
      <button
        type="button"
        className="tab-select"
        aria-label={label}
        aria-current={active ? "page" : undefined}
        onClick={(e) => { if (e.detail === 0) store.setView(s.id); }}
      >
        <span className="tab-icon">
          {BUSY.has(s.state) ? (
            <span className="spinner tiny" />
          ) : s.state === "closed" ? (
            <IconWarn size={14} className="tab-warn" />
          ) : terminal ? (
            // 终端标签：用终端的图标，和同一台电脑的桌面标签区分开
            <IconTerminal size={15} className={`tab-term ${s.state}`} />
          ) : app ? (
            <IconAppWindow size={16} className={`tab-term ${s.state}`} />
          ) : s.extension ? (
            <IconExtension size={16} className={`tab-term ${s.state}`} />
          ) : s.inCall ? (
            // 通话中（切到别的标签时通话也不断）：看得出是哪个标签在通话
            <IconPhone size={14} className="tab-call" />
          ) : s.viewOnly ? (
            <IconEye size={16} className={`tab-term ${s.state}`} />
          ) : (
            <span className={`avatar tiny ${s.state}`}>{name.slice(0, 1).toUpperCase()}</span>
          )}
        </span>
        <span className="tab-title">{tabName}</span>
      </button>
      <button
        type="button"
        className="tab-close"
        title={closeTitle}
        aria-label={`${closeTitle} ${label}`}
        // 不要触发标签的切换和拖动
        onPointerDown={(e) => e.stopPropagation()}
        onMouseDown={keepFocus}
        onClick={() => closeTab(s.id)}
      >
        <IconClose size={12} />
      </button>
    </div>
  );
}

/**
 * 按下标签栏里的东西时不要改变焦点。标签在 pointerdown 时就切换了，新页面会把焦点放到远程画面 / 控制码输入框，
 * 之后 mousedown 的默认行为又会把焦点移走（移到 body），按键就到不了远程电脑了
 */
const keepFocus = (e: React.MouseEvent) => e.preventDefault();

// ───────────────────────── 右侧 ─────────────────────────

/** 有人在控制本机（桌面版）：一直提醒着，点一下回主页看是谁、断开他们 */
function ControlledIndicator() {
  const t = useT();
  const n = useStore(controlledBy);
  const watching = useStore((s) => s.host?.controllers.every((c) => c.viewOnly));
  if (n === 0) return null;
  return (
    <button
      className="pill-btn warn"
      title={t("host.controlledBy", { n })}
      onMouseDown={keepFocus}
      onClick={() => {
        store.setView("home");
        requestAnimationFrame(() => document.querySelector(".controllers")?.scrollIntoView({ block: "nearest" }));
      }}
    >
      <span className="dot live-ring" />
      <span className="pill-text">{t(watching ? "tabs.watched" : "tabs.controlled")}</span>
      {n > 1 && <span className="pill-count">{n}</span>}
    </button>
  );
}

/** 始终同时显示指示灯和连接状态，点击直达服务器设置。 */
function ServerIndicator() {
  const t = useT();
  const relay = useStore(visibleRelay);
  const status = serverStatus(relay);
  const multi = useStore((s) => s.servers.length > 1);
  const label = `${t("server.title")} · ${t(`server.${relay.status.state}`)} · ${relay.server}`;
  return (
    <button
      className={`pill-btn server ${status} ${relay.status.state === "connecting" ? "trying" : ""}`}
      title={label}
      aria-label={label}
      onMouseDown={keepFocus}
      onClick={() => store.openSettings("server")}
    >
      <span className="dot" />
      {multi && <span className="relay-name ellipsis">{relay.name || relay.server}</span>}
      <span className="pill-text">{t(`server.short.${status}`)}</span>
    </button>
  );
}

/** 设置：再点一次回到原来的页面。找到了新版本时齿轮上有个小点 */
function SettingsButton() {
  const t = useT();
  const on = useStore((s) => s.view === "settings");
  const update = useStore((s) => (s.update?.enabled && s.update.state === "available" ? s.update.release.version : null));
  const hint = t(api.kind === "web" ? "settings.title" : "tabs.settingsTip");
  const title = update ? `${hint} · ${t("update.badge", { version: update })}` : hint;
  return (
    <button
      className={`title-btn ${on ? "on" : ""}`}
      title={title}
      aria-label={title}
      aria-pressed={on}
      onMouseDown={keepFocus}
      onClick={() => store.openSettings()}
    >
      <IconSettings size={18} />
      <span className="settings-label">{t("settings.title")}</span>
      {update && <span className="title-dot" />}
    </button>
  );
}

// ───────────────────────── 窗口按钮 ─────────────────────────

function WindowButtons() {
  const t = useT();
  const frame = api.frame!;
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    const update = () =>
      void frame.isMaximized().then((m) => {
        setMaximized(m);
        // 没有最大化时 Linux 上画一圈细边框（系统不给无边框窗口画阴影）
        document.documentElement.classList.toggle("maximized", m);
      });
    update();
    return frame.onResized(update);
  }, [frame]);
  return (
    <div className="win-buttons">
      <button type="button" className="win-btn" title={t("window.minimize")} aria-label={t("window.minimize")} onMouseDown={keepFocus} onClick={() => void frame.minimize()}>
        <IconWinMinimize />
      </button>
      <button
        type="button"
        className="win-btn"
        title={maximized ? t("window.restore") : t("window.maximize")}
        aria-label={maximized ? t("window.restore") : t("window.maximize")}
        onMouseDown={keepFocus}
        onClick={() => void frame.toggleMaximize()}
      >
        {maximized ? <IconWinRestore /> : <IconWinMaximize />}
      </button>
      {/* 和系统的关闭按钮一样：有会话时先确认（见 App 里的 onCloseRequested） */}
      <button type="button" className="win-btn close" title={t("window.close")} aria-label={t("window.close")} onClick={() => void frame.close()}>
        <IconWinClose />
      </button>
    </div>
  );
}
