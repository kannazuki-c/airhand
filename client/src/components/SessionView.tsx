import {
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { closeTab, fmtCode, openSession, toggleFullscreen } from "../lib/actions";
import { watchLocalScreen } from "../lib/local-screen";
import { ORIENTATIONS } from "../lib/connection-form";
import { api, MOUSE_MODES, type MouseMode, type Platform } from "../lib/api";
import { type MsgKey, t, useT } from "../lib/i18n";
import { LocalFiles } from "../lib/files";
import { gamepads } from "../lib/gamepad";
import { OS } from "../lib/platform";
import { errorText, gamepadHint, noticeText, sessionStateText } from "../lib/messages";
import { CODEC_LABEL } from "../lib/presets";
import { SCROLL_STYLES } from "../lib/scroll-style";
import { SCALE_MODES, ZOOM_LEVELS, type RemoteSession, type ScaleMode } from "../lib/session";
import { store, useSession, useSessionTitle, useStore, type Session } from "../lib/store";
import {
  IconAppWindow,
  IconArrowLeft,
  IconCamera,
  IconChevron,
  IconClipboard,
  IconController,
  IconCpu,
  IconEye,
  IconFit,
  IconGamepad,
  IconKeyboard,
  IconMic,
  IconMicOff,
  IconMonitor,
  IconExtension,
  IconMouse,
  IconPointer,
  IconPopIn,
  IconPopOut,
  IconPower,
  IconShield,
  IconShieldOff,
  IconSliders,
  IconVolume,
  IconVolumeOff,
  IconWarn,
} from "./Icons";
import { Popover } from "./Popover";
import { RouteIndicator } from "./Route";
import { SessionOverlay } from "./SessionOverlay";
import { ShortcutPicker, SystemShortcuts } from "./SystemShortcuts";
import { FullscreenControls, SessionToolbar } from "./SessionToolbar";
import { QualityPanel, fmtKbps } from "./QualityPanel";
import { VirtualDisplayPanel } from "./VirtualDisplayPanel";
import { ApplicationPicker, ApplicationStatus, DetachedApplication } from "./ApplicationPanel";
import { AnnotationPanel, AnnotationToggle } from "./Annotation";
import { CallButton, CallPanel } from "./CallPanel";

/** 把会话的 canvas 挂到当前位置（同一时刻只会挂在一个地方） */
export function CanvasHost({ s, interactive }: { s: RemoteSession; interactive: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  const scrollStyle = useStore((st) => st.scrollStyle);
  useLayoutEffect(() => {
    const el = ref.current!;
    s.attach(el);
    s.setInteractive(interactive);
    s.screen.tabIndex = interactive ? 0 : -1;
    if (interactive) s.focus();
    return () => {
      s.setInteractive(false);
      s.detach();
    };
  }, [s, interactive]);
  const native = interactive && s.scaleMode === "native";
  // 底部有岛台时给它留出位置，画面不被挡住
  const island = interactive && s.islandDisplays.length > 1;
  // 自动滚动、边缘滚动时不显示滚动条（见 scroll-style.ts）
  return <div ref={ref} className={`canvas-host ${native ? "native" : ""} ${island ? "with-island" : ""} ${native && !s.annotating && s.zoom === 1 && scrollStyle !== "bar" ? "auto-scroll" : ""}`} />;
}

/** 同时看好几个显示器时画面下方的岛台：选强调哪一个（放大，其他的缩小），或者拼在一起。只改这边的布局 */
function DisplayIsland({ s }: { s: RemoteSession }) {
  const t = useT();
  const list = s.islandDisplays;
  if (list.length < 2) return null;
  const focused = s.displays.find((d) => d.name === s.focusName && list.includes(d.index))?.index ?? null;
  const item = (index: number | null, label: string) => (
    <button key={index ?? "all"} type="button" className={focused === index ? "active" : ""} aria-pressed={focused === index}
      onClick={() => { s.setFocusDisplay(index); s.focus(); }}>
      {label}
    </button>
  );
  return (
    <div className="display-island" role="group" aria-label={t("session.island")}>
      {item(null, t("session.sideBySide"))}
      {[...list].sort((a, b) => a - b).map((i) => item(i, t("session.display", { n: i + 1 })))}
    </div>
  );
}

type Combo = { label: MsgKey; keys: string[] };

const WINDOWS_COMBOS: Combo[] = [
  { label: "combo.winStart", keys: ["MetaLeft"] },
  { label: "combo.altTab", keys: ["AltLeft", "Tab"] },
  { label: "combo.winD", keys: ["MetaLeft", "KeyD"] },
  { label: "combo.winE", keys: ["MetaLeft", "KeyE"] },
  { label: "combo.winR", keys: ["MetaLeft", "KeyR"] },
  { label: "combo.taskManager", keys: ["ControlLeft", "ShiftLeft", "Escape"] },
  { label: "combo.altF4", keys: ["AltLeft", "F4"] },
  { label: "combo.printScreen", keys: ["PrintScreen"] },
];

// Linux 桌面（GNOME / KDE 等）的常用快捷键
const LINUX_COMBOS: Combo[] = [
  { label: "combo.super", keys: ["MetaLeft"] },
  { label: "combo.altTab", keys: ["AltLeft", "Tab"] },
  { label: "combo.superD", keys: ["MetaLeft", "KeyD"] },
  { label: "combo.terminal", keys: ["ControlLeft", "AltLeft", "KeyT"] },
  { label: "combo.altF2", keys: ["AltLeft", "F2"] },
  { label: "combo.superL", keys: ["MetaLeft", "KeyL"] },
  { label: "combo.altF4", keys: ["AltLeft", "F4"] },
  { label: "combo.printScreen", keys: ["PrintScreen"] },
];

// macOS 的常用快捷键（Command 键在对方那边就是 MetaLeft）
const MAC_COMBOS: Combo[] = [
  { label: "combo.cmdTab", keys: ["MetaLeft", "Tab"] },
  { label: "combo.spotlight", keys: ["MetaLeft", "Space"] },
  { label: "combo.missionControl", keys: ["ControlLeft", "ArrowUp"] },
  { label: "combo.forceQuit", keys: ["MetaLeft", "AltLeft", "Escape"] },
  { label: "combo.cmdQ", keys: ["MetaLeft", "KeyQ"] },
  { label: "combo.lockMac", keys: ["ControlLeft", "MetaLeft", "KeyQ"] },
  { label: "combo.screenshotMac", keys: ["MetaLeft", "ShiftLeft", "Digit5"] },
];

/** 被控端平台对应的快捷键。hello 之前不知道平台，按系统名称猜（Windows 报告 "Windows 11 ..."，macOS 报告 "macOS 15.3"） */
const combosFor = (platform: Platform | null, os: string) => {
  if (platform === "mac") return MAC_COMBOS;
  if (platform === "linux") return LINUX_COMBOS;
  if (platform === "windows") return WINDOWS_COMBOS;
  return os === "" || /windows/i.test(os) ? WINDOWS_COMBOS : /^macos/i.test(os) ? MAC_COMBOS : LINUX_COMBOS;
};

type Menu =
  | null
  | "quality"
  | "mouse"
  | "scale"
  | "keys"
  | "display"
  | "virtualDisplay"
  | "clipboard"
  | "audio"
  | "mic"
  | "camera"
  | "privacy"
  | "gamepad"
  | "sessions";

/** 鼠标模式的图标（工具栏的鼠标按钮显示现在的） */
const MOUSE_ICONS: Record<MouseMode, typeof IconMouse> = { auto: IconMouse, desktop: IconPointer, game: IconGamepad };

export function SessionView({ s }: { s: RemoteSession }) {
  const hostMuteId = useId();
  // 订阅语言切换（文案直接用导入的 t）
  useT();
  useSession(s);
  const immersive = useStore((st) => st.immersive);
  const multi = useStore((st) => st.sessions.length > 1);
  const title = useSessionTitle(s);
  const [menu, setMenu] = useState<Menu>(null);
  useEffect(() => {
    if (!s.virtualDisplay && menu === "virtualDisplay") setMenu(null);
  }, [s.virtualDisplay, menu]);
  useEffect(() => {
    if (s.viewOnly) {
      setMenu(null);
      setDropping(false);
    }
  }, [s.viewOnly]);
  const [toast, setToast] = useState<string | null>(null);
  const wasAnnotating = useRef(false);
  useEffect(() => {
    // 被控端锁屏或无法显示标注：提示接下来的点击会恢复为操作。
    if (wasAnnotating.current && !s.annotationGeneration && s.state === "live" && !s.viewOnly && !s.privacyWanted) {
      setToast(t("annotation.unavailable"));
    }
    wasAnnotating.current = s.annotating;
  }, [s, s.annotating, s.annotationGeneration]);
  // 这里接着的手柄（接上、拔掉时刷新）
  useSyncExternalStore(gamepads.subscribe, gamepads.getVersion);
  const pads = gamepads.pads;
  /** 正在往画面上拖文件 */
  const [dropping, setDropping] = useState(false);
  // 菜单关掉后键盘回到远程画面（例如按 Esc 关掉画质面板后接着打字）
  const closeMenu = useCallback(() => {
    setMenu(null);
    s.focus();
  }, [s]);
  const toggleMenu = (m: Menu) => setMenu((cur) => (cur === m ? null : m));

  const followScreen = s.extension?.follow && s.extensionRotatable && s.extensionState === "on" && s.state === "live" && s.sid !== null;
  useEffect(() => {
    if (followScreen) return watchLocalScreen(({ width, height }) => {
      if (s.extension?.follow && width !== height) s.orientExtension(width > height);
    });
  }, [s, followScreen, s.extension?.width]);

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 2400);
    return () => clearTimeout(t);
  }, [toast]);

  // 第一次锁定鼠标时（自动模式里被控端隐藏光标、进入游戏模式）提示怎么放开：
  // 全屏时 Esc 发给了对方，指针也碰不到屏幕边缘叫出工具栏
  const pointerLocked = s.pointerLocked;
  const lockHinted = useRef(false);
  useEffect(() => {
    if (!pointerLocked || lockHinted.current) return;
    lockHinted.current = true;
    setToast(t("session.mouseLocked"));
  }, [pointerLocked]);

  const fullscreen = async () => {
    setMenu(null);
    await toggleFullscreen();
    s.focus();
  };

  const typeClipboard = async () => {
    try {
      const text = await api.localClipboardText();
      if (!text) return setToast(t("session.noClipboard"));
      s.sendText(text);
      setToast(t("session.typed", { n: text.length }));
    } catch (e) {
      setToast(errorText(e));
    }
    s.focus();
  };

  const st = s.stats;
  const live = s.state === "live";
  const canSendCamera = !s.viewOnly && s.cameraState !== null && s.cameraState !== "unsupported";
  const canOutputScreen = api.kind === "desktop" && OS !== "mac" && !s.application;
  const videoOn = s.cameraEnabled || s.screenEnabled;
  const videoProblem = s.cameraError || [s.cameraState, s.screenState].some(
    (state) => state && !["available", "ready", "streaming"].includes(state));
  const videoLabel = t(s.cameraEnabled ? "camera.sharing" : s.screenEnabled ? "camera.outputOn" : "camera.title");
  const notice = s.privacyWarning ? privacyHint(s) : s.notice && noticeText(s.notice, s.hostPlatform);
  const privacyLabel = s.privacyState === "screenOnly" ? t("privacy.screenOnly")
    : s.privacyState === "on" ? t("session.privacyOn") : t("session.privacy");
  const detachedApp = s.application && s.isPopped(0);
  useEffect(() => {
    if (s.appPopupBlocked) setToast(t("apps.blocked"));
  }, [s.appPopupBlocked]);
  const MouseIcon = MOUSE_ICONS[s.mouseMode];
  // 同时看着好几个显示器（多屏）
  const showingAll = s.allDisplays && s.shown.length > 1;
  const rtt = st.rttMs != null ? Math.round(st.rttMs) : null;
  const rttClass = rtt == null ? "" : rtt < 60 ? "good" : rtt < 150 ? "ok" : "bad";

  return (
    <div className={`session-view ${immersive ? "immersive" : ""}`}>
      <SessionToolbar fullscreen={immersive}>
        {/* 像浏览器的地址栏：连的是哪台、现在怎么样 */}
        <div className="addr">
          {immersive && multi ? (
            // 全屏时看不到标签栏：在这里切换到其它连接
            <div className="menu-anchor addr-switch">
              <button
                className={`addr-title switcher ${menu === "sessions" ? "on" : ""}`}
                title={t("session.switchSession")}
                aria-expanded={menu === "sessions"}
                onClick={() => toggleMenu("sessions")}
              >
                <span className={`dot ${s.state}`} />
                <span className="host" title={title}>{title}</span>
                <IconChevron size={14} />
              </button>
              {menu === "sessions" && <SessionSwitcher current={s} onClose={closeMenu} />}
            </div>
          ) : (
            <div className="addr-title">
              <span className={`dot ${s.state}`} />
              <h1 className="host" title={title}>{s.application ? `${s.appWindow?.title ?? t("connect.application")} · ${title}` : title}</h1>
            </div>
          )}
          <span
            className="addr-code"
            title={s.safety ? `${t("session.safety", { code: s.safety })} · ${t("session.safetyHint")}` : undefined}
          >
            {fmtCode(s.code)}
          </span>

          <div className="addr-stats">
            {live && s.application && !s.appWindow ? null : live ? (
              <>
                <span>{Math.round(st.fps)} fps</span>
                <span>{fmtKbps(st.kbps)}</span>
                <span className={`rtt ${rttClass}`}>{rtt != null ? `${rtt} ms` : "— ms"}</span>
                {s.syncActive && s.syncStats.videoDelayMs >= 5 && (
                  <span className="muted" title={t("session.syncTitle")}>
                    {t("session.sync", { ms: Math.round(s.syncStats.videoDelayMs) })}
                  </span>
                )}
                {st.width > 0 && (
                  <span className="muted stat-res">
                    {st.width}×{st.height}
                  </span>
                )}
              </>
            ) : (
              <span className="muted">{sessionStateText(s)}</span>
            )}
          </div>
          {live && st.direct !== null && <RouteIndicator direct={st.direct} route={st.route} target={s} />}
          {s.encoder && live && (
            <span className={`tag ${s.encoder.hardware ? "hw" : ""}`} title={s.encoder.name}>
              <IconCpu size={13} />
              <span className="tag-text">
                {CODEC_LABEL[s.encoder.codec]} · {s.encoder.hardware ? t("session.hwEncoding") : t("session.swEncoding")}
              </span>
            </span>
          )}
        </div>

        <div className="tb-right">
          <SystemShortcuts s={s} screen={s.screen} fullscreen={immersive} />
          {live && s.viewOnlyLocked === false ? (
            <button type="button" className={`tb-btn ${s.viewOnly ? "" : "icon"}`}
              aria-pressed={s.viewOnly} aria-label={t("connect.viewOnly")} disabled={s.viewOnlyPending}
              title={t(s.viewOnly ? "session.resumeControl" : "session.watchOnly")}
              onClick={() => { s.setViewOnly(!s.viewOnly); closeMenu(); }}>
              <IconEye size={18} />
              {s.viewOnly && <span>{t("connect.viewOnly")}</span>}
            </button>
          ) : s.viewOnly && (
            <span className="badge" role="status"
              title={t(s.hostPlatform === "ios" ? "notice.iosViewOnly" : "connect.viewOnlyTip")}>
              <IconEye size={16} />{t(s.viewOnlyLocked ? "session.watchLocked" : "connect.viewOnly")}
            </span>
          )}
          {live && s.mode === "desktop" && s.hostPlatform === "windows" && (
            <button className="tb-btn icon" title={t("apps.alongside")} aria-label={t("apps.alongside")}
              onClick={() => void openSession(s.code, s.settings, { mode: "application", server: s.server })}>
              <IconAppWindow size={18} />
            </button>
          )}
          {live && s.appWindow && (
            <>
              <button className="tb-btn" title={t("apps.switch")} aria-label={t("apps.switch")} onClick={() => s.listApplications()}>
                <IconArrowLeft size={17} /><span>{t("apps.switch")}</span>
              </button>
              {!detachedApp && (
                <button className="tb-btn icon" title={t("session.popOut")} aria-label={t("session.popOut")}
                  onClick={() => { if (!s.popOut(0)) setToast(t("apps.blocked")); }}>
                  <IconPopOut size={17} />
                </button>
              )}
            </>
          )}
          {s.virtualDisplay && (
            <div className="menu-anchor">
              <button className="tb-btn" title={t("virtual.title")} aria-expanded={menu === "virtualDisplay"}
                disabled={!live} onClick={() => toggleMenu("virtualDisplay")}>
                <IconMonitor size={17} /><span>{t("virtual.title")}</span><IconChevron size={14} />
              </button>
              {menu === "virtualDisplay" && (
                <Dropdown onClose={closeMenu}>
                  <VirtualDisplayPanel s={s} status={s.virtualDisplay} key={JSON.stringify(s.virtualDisplay.settings)} />
                </Dropdown>
              )}
            </div>
          )}
          {s.extension && (
            <div className="menu-anchor">
              <button className="tb-btn" title={t("extension.orientation")} aria-expanded={menu === "display"}
                disabled={!live || s.extensionState !== "on" || s.extension.width === s.extension.height}
                onClick={() => toggleMenu("display")}>
                <IconExtension size={16} /><span>{t("connect.extension")} · {s.extension.width}×{s.extension.height}</span>
                <IconChevron size={14} />
              </button>
              {menu === "display" && (
                <Dropdown onClose={closeMenu} className="display-menu">
                  {s.extensionRotatable ? ORIENTATIONS.map((mode) => (
                    <button key={mode} className={`dd-item ${s.extensionOrientation === mode ? "active" : ""}`}
                      aria-pressed={s.extensionOrientation === mode}
                      onClick={() => { s.setExtensionOrientation(mode); closeMenu(); }}>
                      {t(`extension.${mode}`)}
                    </button>
                  )) : <div className="dd-foot muted small">{t(s.extensionShared ? "extension.shared" : "extension.update")}</div>}
                  <div className="dd-foot muted small">{t("extension.on")}</div>
                </Dropdown>
              )}
            </div>
          )}
          {!s.extension && s.displays.length > 1 && (
            <div className="menu-anchor">
              <button className="tb-btn" aria-expanded={menu === "display"} onClick={() => toggleMenu("display")} title={t("session.switchDisplay")}>
                <IconMonitor size={17} />
                <span>
                  {showingAll ? t("session.allDisplays") : t("session.display", { n: s.currentDisplay + 1 })}
                </span>
                <IconChevron size={14} />
              </button>
              {menu === "display" && (
                <Dropdown onClose={closeMenu} className="display-menu">
                  {s.displays.map((d) => {
                    const popped = s.isPopped(d.index);
                    const canPop = s.canPopOut(d.index);
                    return (
                      <div key={d.index} className="dd-row">
                        <button
                          className={`dd-item ${(showingAll ? s.shown.includes(d.index) : d.index === s.currentDisplay) ? "active" : ""}`}
                          onClick={() => {
                            // 点一个显示器：只看它；它在单独的窗口里时切到那个窗口
                            if (popped) {
                              setMenu(null);
                              s.focusPopout(d.index);
                              return;
                            }
                            s.selectDisplay(d.index);
                            closeMenu();
                          }}
                        >
                          <span>
                            {t("session.display", { n: d.index + 1 })}
                            {d.primary ? t("session.primary") : ""}
                            {popped && <span className="muted small block">{t("session.inWindow")}</span>}
                          </span>
                          <span className="muted small">
                            {d.width}×{d.height}
                          </span>
                        </button>
                        {(popped || canPop) && (
                          // 放到单独的窗口里 / 放回来（要在点击里开窗口：浏览器只在用户操作里让开）
                          <button
                            className="dd-icon"
                            title={popped ? t("session.popIn") : t("session.popOut")}
                            aria-label={popped ? t("session.popIn") : t("session.popOut")}
                            onClick={() => {
                              if (popped) {
                                s.dockDisplay(d.index);
                                closeMenu();
                              } else {
                                setMenu(null);
                                if (!s.popOut(d.index)) setToast(t("session.popOutFailed"));
                              }
                            }}
                          >
                            {popped ? <IconPopIn size={16} /> : <IconPopOut size={16} />}
                          </button>
                        )}
                      </div>
                    );
                  })}
                  {s.canShowAll && (
                    <>
                      <div className="dd-sep" />
                      <label className="dd-item toggle">
                        <span>
                          {t("session.showAll")}
                          <span className="muted small block">{t("session.showAllHint")}</span>
                          {s.displays.length > s.maxStreams && (
                            <span className="muted small block">{t("session.showAllLimit", { n: s.maxStreams })}</span>
                          )}
                        </span>
                        <input
                          type="checkbox"
                          className="switch"
                          checked={s.allDisplays}
                          onChange={(e) => {
                            s.setAllDisplays(e.target.checked);
                            s.focus();
                          }}
                        />
                      </label>
                      {s.allDisplays && (
                        <label className="dd-item toggle">
                          <span>
                            {t("session.focusOnlyInput")}
                            <span className="muted small block">{t("session.focusOnlyInputHint")}</span>
                          </span>
                          <input
                            type="checkbox"
                            className="switch"
                            checked={!s.thumbnailInput}
                            onChange={(e) => {
                              s.setThumbnailInput(!e.target.checked);
                              s.focus();
                            }}
                          />
                        </label>
                      )}
                      {/* 对方的被控端会说光标在哪个显示器上时才有（新版本） */}
                      {s.allDisplays && s.cursorTracked && (
                        <label className="dd-item toggle">
                          <span>
                            {t("session.followCursor")}
                            <span className="muted small block">{t("session.followCursorHint")}</span>
                          </span>
                          <input
                            type="checkbox"
                            className="switch"
                            checked={s.followCursor}
                            onChange={(e) => {
                              s.setFollowCursor(e.target.checked);
                              s.focus();
                            }}
                          />
                        </label>
                      )}
                      <div className="dd-foot muted small">{t("session.popOutHint")}</div>
                    </>
                  )}
                </Dropdown>
              )}
            </div>
          )}

          <div className="menu-anchor">
            <button className="tb-btn" aria-expanded={menu === "quality"} onClick={() => toggleMenu("quality")}>
              <IconSliders size={17} />
              <span>{t("session.quality")}</span>
            </button>
            {menu === "quality" && <QualityPanel s={s} onClose={closeMenu} />}
          </div>
          <AnnotationToggle s={s} screen={s.screen} />

          {s.mode === "desktop" && <div className="menu-anchor">
            <button className="tb-btn icon" aria-expanded={menu === "keys"} title={t("session.shortcuts")}
              aria-label={t("session.shortcuts")} onClick={() => toggleMenu("keys")}>
              <IconKeyboard size={17} />
            </button>
            {menu === "keys" && (
              <Dropdown onClose={closeMenu}>
                {s.hostActions.length > 0
                  ? // 手机：系统操作（返回、主页……），对方列出了哪些就显示哪些
                    s.hostActions.map((a) => (
                      <button
                        key={a}
                        className="dd-item"
                        onClick={() => {
                          s.sendSystem(a);
                          closeMenu();
                          s.focus();
                        }}
                      >
                        {t(`action.${a}` as const)}
                      </button>
                    ))
                  : combosFor(s.hostPlatform, s.hostOs).map((c) => (
                      <button
                        key={c.label}
                        className="dd-item"
                        onClick={() => {
                          s.sendCombo(c.keys);
                          closeMenu();
                          s.focus();
                        }}
                      >
                        {t(c.label)}
                      </button>
                    ))}
                <ShortcutPicker s={s} />
                {s.hostPlatform === "mac" && (
                  <>
                    <div className="dd-sep" />
                    <label className="dd-item toggle">
                      <span>{t("session.swapCtrlCommand")}</span>
                      <input
                        type="checkbox"
                        className="switch"
                        checked={s.swapCtrlCommand}
                        onChange={(e) => {
                          s.setSwapCtrlCommand(e.target.checked);
                          closeMenu();
                          s.focus();
                        }}
                      />
                    </label>
                  </>
                )}
              </Dropdown>
            )}
          </div>}

          {s.mode === "desktop" && <div className="menu-anchor">
            <button
              className="tb-btn icon" aria-expanded={menu === "clipboard"}
              title={t("session.clipboard")}
              aria-label={t("session.clipboard")}
              onClick={() => toggleMenu("clipboard")}
            >
              <IconClipboard size={17} />
              {s.clipboardSync && <span className="tb-dot" />}
            </button>
            {menu === "clipboard" && (
              <Dropdown onClose={closeMenu}>
                <label className="dd-item toggle">
                  <span>
                    {t("session.clipSync")}
                    <span className="muted small block">
                      {t(api.kind === "web" ? "session.clipSyncHintWeb" : "session.clipSyncHint")}
                    </span>
                    <span className="muted small block">
                      {t(api.kind === "web" ? "session.clipFilesHintWeb" : "session.clipFilesHint")}
                    </span>
                  </span>
                  <input
                    type="checkbox"
                    className="switch"
                    checked={s.clipboardSync}
                    onChange={(e) => s.setClipboardSync(e.target.checked)}
                  />
                </label>
                <button
                  className="dd-item"
                  onClick={() => {
                    closeMenu();
                    void typeClipboard();
                  }}
                >
                  <span>
                    {t("session.clipType")}
                    <span className="muted small block">{t("session.clipTypeHint")}</span>
                  </span>
                </button>
              </Dropdown>
            )}
          </div>}
          {!s.application && <div className="menu-anchor">
            <button
              className="tb-btn icon" aria-expanded={menu === "audio"}
              title={s.audioEnabled ? t("session.sound") : t("session.soundMuted")}
              aria-label={s.audioEnabled ? t("session.sound") : t("session.soundMuted")}
              onClick={() => toggleMenu("audio")}
            >
              {s.audioEnabled ? <IconVolume size={17} /> : <IconVolumeOff size={17} />}
              {(s.audioEnabled && s.audioError !== null) || s.hostMuteFailed ? (
                <span className="tb-dot warn" />
              ) : (
                s.audioEnabled && s.avSync && <span className="tb-dot" />
              )}
            </button>
            {menu === "audio" && (
              <Dropdown onClose={closeMenu} className="audio-menu">
                <label className="dd-item toggle">
                  <span>
                    {t("session.playSound")}
                    <span className="muted small block">{audioHint(s)}</span>
                  </span>
                  <input
                    type="checkbox"
                    className="switch"
                    checked={s.audioEnabled}
                    onChange={(e) => s.setAudioEnabled(e.target.checked)}
                  />
                </label>
                {s.hostMute !== null && (
                  <label className="dd-item toggle" htmlFor={hostMuteId}>
                    <span>
                      <span id={`${hostMuteId}-label`}>{t("session.hostMute")}</span>
                      <span id={`${hostMuteId}-hint`} className="muted small block" aria-live="polite">
                        {t(s.inCall ? "audio.hostMuteInCall" : s.hostMuteFailed ? "audio.hostMuteFailed" : "audio.hostMuteHint")}
                      </span>
                    </span>
                    <input
                      id={hostMuteId}
                      aria-labelledby={`${hostMuteId}-label`}
                      aria-describedby={`${hostMuteId}-hint`}
                      type="checkbox"
                      className="switch"
                      checked={s.hostMute}
                      disabled={s.inCall && !s.hostMute}
                      onChange={(e) => s.setHostMute(e.target.checked)}
                    />
                  </label>
                )}
                <label className={`dd-item toggle ${s.audioEnabled ? "" : "disabled"}`}>
                  <span>
                    {t("session.avSync")}
                    <span className="muted small block">{t("session.avSyncHint")}</span>
                    <span className="muted small block">{syncHint(s)}</span>
                  </span>
                  <input
                    type="checkbox"
                    className="switch"
                    checked={s.avSync}
                    disabled={!s.audioEnabled}
                    onChange={(e) => s.setAvSync(e.target.checked)}
                  />
                </label>
              </Dropdown>
            )}
          </div>}
          {live && (canSendCamera || canOutputScreen) && (
            <div className="menu-anchor">
              <button type="button" className={`tb-btn icon ${videoOn ? "on" : ""}`}
                aria-expanded={menu === "camera"} aria-label={videoLabel} title={videoLabel}
                onClick={() => toggleMenu("camera")}>
                <IconCamera size={17} />
                {videoProblem ? <span className="tb-dot warn" /> : videoOn && <span className="tb-dot" />}
              </button>
              {menu === "camera" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  {canSendCamera && <CameraSwitch s={s} output={false} />}
                  {canOutputScreen && <CameraSwitch s={s} output />}
                </Dropdown>
              )}
            </div>
          )}
          {s.micState !== null && s.micState !== "unsupported" && (
            // 支持麦克风转发时才显示，Windows 缺驱动时也能打开开关触发安装
            <div className="menu-anchor">
              <button
                className="tb-btn icon" aria-expanded={menu === "mic"}
                title={s.micLive ? t("session.micOn") : t("session.mic")}
                aria-label={s.micLive ? t("session.micOn") : t("session.mic")}
                onClick={() => toggleMenu("mic")}
              >
                {s.micEnabled ? <IconMic size={17} /> : <IconMicOff size={17} />}
                {micProblem(s) ? <span className="tb-dot warn" /> : s.micLive && <span className="tb-dot" />}
              </button>
              {menu === "mic" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  <label className="dd-item toggle">
                    <span>
                      {t("mic.send")}
                      <span className="muted small block">{micHint(s)}</span>
                    </span>
                    <input
                      type="checkbox"
                      className="switch"
                      checked={s.micEnabled}
                      onChange={(e) => s.setMicEnabled(e.target.checked)}
                    />
                  </label>
                </Dropdown>
              )}
            </div>
          )}
          {live && <CallButton s={s} onBlocked={setToast} />}
          {s.privacyState !== null && (
            // 防窥模式：对方说了它的状态才显示（Windows、macOS 被控端）；开不了的也显示，在菜单里说明为什么
            <div className="menu-anchor">
              <button
                className={`tb-btn icon ${s.privacyWanted ? "on" : ""}`} aria-expanded={menu === "privacy"}
                title={privacyLabel}
                aria-label={privacyLabel}
                onClick={() => toggleMenu("privacy")}
              >
                {s.privacyWanted ? <IconShield size={17} /> : <IconShieldOff size={17} />}
                {s.privacyState === "failed" || s.privacyState === "screenOnly" ? (
                  <span className="tb-dot warn" />
                ) : (
                  s.privacyState === "on" && <span className="tb-dot" />
                )}
              </button>
              {menu === "privacy" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  <label className={`dd-item toggle ${privacyUsable(s) ? "" : "disabled"}`}>
                    <span>
                      {t("privacy.toggle")}
                      <span className="muted small block">{privacyHint(s)}</span>
                    </span>
                    <input
                      type="checkbox"
                      className="switch"
                      checked={s.privacyWanted}
                      disabled={!privacyUsable(s)}
                      onChange={(e) => s.setPrivacy(e.target.checked)}
                    />
                  </label>
                  {privacyUsable(s) && (
                    <>
                      <div className="dd-sep" />
                      <div className="dd-foot muted small">{t("privacy.note")}</div>
                    </>
                  )}
                </Dropdown>
              )}
            </div>
          )}
          {s.gamepadState !== null && pads.length > 0 && (
            // 手柄：对方说了它能不能接、这里也接着手柄（浏览器在手柄上按过键之后才说）时才显示
            <div className="menu-anchor">
              <button
                className="tb-btn icon" aria-expanded={menu === "gamepad"}
                title={s.gamepadSendable ? t("session.gamepadOn") : t("session.gamepad")}
                aria-label={s.gamepadSendable ? t("session.gamepadOn") : t("session.gamepad")}
                onClick={() => toggleMenu("gamepad")}
              >
                <IconController size={17} />
                {s.gamepadEnabled && s.gamepadState !== "ready" ? (
                  <span className="tb-dot warn" />
                ) : (
                  s.gamepadSendable && <span className="tb-dot" />
                )}
              </button>
              {menu === "gamepad" && (
                <Dropdown onClose={closeMenu} className="audio-menu">
                  <label className="dd-item toggle">
                    <span>
                      {t("gamepad.send")}
                      <span className="muted small block">
                        {gamepadHint(s.gamepadState, s.hostPlatform, s.gamepadDetail)}
                      </span>
                    </span>
                    <input
                      type="checkbox"
                      className="switch"
                      checked={s.gamepadEnabled}
                      onChange={(e) => s.setGamepadEnabled(e.target.checked)}
                    />
                  </label>
                  <div className="dd-sep" />
                  <div className="dd-foot muted small">{t("gamepad.pads")}</div>
                  {pads.map((p) => (
                    <div key={p.pad} className="dd-foot small">
                      {t("gamepad.pad", { n: p.pad + 1, name: p.name })}
                      {!p.rumble && <span className="muted"> {t("gamepad.noRumble")}</span>}
                    </div>
                  ))}
                  <div className="dd-sep" />
                  <div className="dd-foot muted small">{t("gamepad.note")}</div>
                </Dropdown>
              )}
            </div>
          )}
          {s.mode === "desktop" && s.hostPlatform !== "android" && s.hostPlatform !== "ios" && (
            // 鼠标：自动 / 桌面 / 游戏（见 input.ts），还有画面里有光标时显不显示本机光标。手机是点触屏的，没有这些
            <div className="menu-anchor">
              <button
                className={`tb-btn icon ${s.mouseMode === "game" ? "on" : ""}`} aria-expanded={menu === "mouse"}
                title={t("session.mouse", { mode: t(`mouse.${s.mouseMode}`) })}
                aria-label={t("session.mouse", { mode: t(`mouse.${s.mouseMode}`) })}
                onClick={() => toggleMenu("mouse")}
              >
                <MouseIcon size={17} />
              </button>
              {menu === "mouse" && <MouseMenu s={s} onClose={closeMenu} />}
            </div>
          )}
          {(!s.application || (s.appWindow && !detachedApp)) && <div className="menu-anchor">
            <button
              className={`tb-btn icon ${s.scaleMode !== "fit" ? "on" : ""}`} aria-expanded={menu === "scale"}
              title={t("scale.title")}
              aria-label={t("scale.title")}
              onClick={() => toggleMenu("scale")}
            >
              <IconFit size={17} />
            </button>
            {menu === "scale" && <ScaleMenu s={s} onClose={closeMenu} />}
          </div>}
          <FullscreenControls fullscreen={immersive} target={s} onToggle={fullscreen} />
          <span className="tb-sep" />
          <button
            className="tb-btn icon danger"
            title={t("session.disconnect")}
            aria-label={t("session.disconnect")}
            onClick={() => closeTab(s.id)}
          >
            <IconPower size={17} />
          </button>
        </div>
      </SessionToolbar>

      <div
        className={`stage ${dropping ? "dropping" : ""}`}
        // 拖到画面上的文件（文件夹也行）：放进对方的剪贴板，在对方那里粘贴（见 files.ts）。桌面版的窗口里拖放由 Tauri 接管
        onDragOver={(e) => {
          if (api.kind !== "web" || !live || !e.dataTransfer.types.includes("Files")) return;
          e.preventDefault();
          if (!s.clipboardSync) {
            e.dataTransfer.dropEffect = "none";
            return;
          }
          e.dataTransfer.dropEffect = "copy";
          if (!dropping) setDropping(true);
        }}
        onDragLeave={(e) => {
          if (e.currentTarget === e.target) setDropping(false);
        }}
        onDrop={(e) => {
          if (api.kind !== "web" || !live) return;
          e.preventDefault();
          setDropping(false);
          if (!s.clipboardSync) return;
          const files = LocalFiles.fromDataTransfer(e.dataTransfer);
          if (files && s.offerFiles(files)) setToast(t("session.filesOffered"));
        }}
      >
        {live && s.extension && s.extensionState !== "on" ? <ExtensionStatus s={s} />
          : !s.application ? <CanvasHost s={s} interactive={live} /> : live && (
          !s.appWindow ? <ApplicationPicker s={s} /> : detachedApp ? <DetachedApplication s={s} /> : (
            <>
              <CanvasHost s={s} interactive={s.appInteractive} />
              <ApplicationStatus s={s} />
            </>
          )
        )}
        {live && <DisplayIsland s={s} />}
        {s.inCall && <CallPanel s={s} name={title} />}
        {live && s.annotating && <AnnotationPanel s={s} screen={s.screen} />}
        {dropping && <div className="drop-hint">{t("session.dropFiles")}</div>}

        {!live && <SessionOverlay key={s.state} s={s} />}

        {notice && (
          <button className="notice" onClick={() => { s.dismissNotice(); s.focus(); }}>
            <IconWarn size={16} />
            <span role={s.privacyWarning ? "alert" : undefined}>{notice}</span>
          </button>
        )}
        {live && s.gamePaused && <div className="lock-hint">{t("session.clickToLock")}</div>}
        {s.remoteFiles && (
          <div className="files-bar">
            <span className="files-bar-text">
              {s.download
                ? t("session.downloading", {
                    pct: s.download.total > 0 ? Math.floor((s.download.done * 100) / s.download.total) : 0,
                  })
                : t("session.remoteFiles", {
                    n: s.remoteFiles.items.length,
                    names: s.remoteFiles.items
                      .slice(0, 3)
                      .map((i) => i.path[0])
                      .join("、")
                      .concat(s.remoteFiles.items.length > 3 ? "…" : ""),
                  })}
            </span>
            <button className="primary-btn small" disabled={s.download !== null} onClick={() => void s.downloadRemoteFiles()}>
              {t("session.download")}
            </button>
            <button className="ghost-btn small" disabled={s.download !== null} onClick={() => s.dismissRemoteFiles()}>
              ✕
            </button>
          </div>
        )}
        {toast && <div className="toast" role="status">{toast}</div>}
      </div>
    </div>
  );
}

/** 鼠标菜单：三种模式、本机光标的绘制和显示方式、怎么放开鼠标 */
function MouseMenu({ s, onClose }: { s: RemoteSession; onClose: () => void }) {
  const localCursor = useStore((st) => st.localCursor);
  const softwareCursor = useStore((st) => st.softwareCursor);
  const softwareHint = useId();
  const game = s.mouseMode === "game";
  return (
    <Dropdown onClose={onClose} className="mouse-menu">
      <div className="dd-title pop-title">{t("mouse.title")}</div>
      {MOUSE_MODES.map((m) => {
        const Icon = MOUSE_ICONS[m];
        return (
          <button
            key={m}
            className={`dd-item mode ${s.mouseMode === m ? "active" : ""}`}
            onClick={() => {
              // 在点击里换：游戏模式要马上锁定指针，浏览器只在用户操作里让锁定
              s.setMouseMode(m);
              onClose();
            }}
          >
            <Icon size={18} />
            <span>
              {t(`mouse.${m}`)}
              <span className="muted small block">{t(`mouse.${m}.hint`)}</span>
            </span>
          </button>
        );
      })}
      <div className="dd-sep" />
      <label className={`dd-item toggle ${game ? "disabled" : ""}`}>
        <span>
          {t("mouse.softwareCursor")}
          <span id={softwareHint} className="muted small block">{t("mouse.softwareCursor.hint")}</span>
        </span>
        <input
          type="checkbox"
          className="switch"
          aria-label={t("mouse.softwareCursor")}
          aria-describedby={softwareHint}
          checked={softwareCursor}
          disabled={game}
          onChange={(e) => store.setSoftwareCursor(e.target.checked)}
        />
      </label>
      <label className={`dd-item toggle ${game ? "disabled" : ""}`}>
        <span>
          {t("mouse.localCursor")}
          <span className="muted small block">{t(game ? "mouse.localCursor.game" : "mouse.localCursor.hint")}</span>
        </span>
        <input
          type="checkbox"
          className="switch"
          checked={localCursor}
          disabled={game}
          onChange={(e) => store.setLocalCursor(e.target.checked)}
        />
      </label>
      <div className="dd-sep" />
      <div className="dd-foot muted small">{t("mouse.footer")}</div>
    </Dropdown>
  );
}

/** 显示方式：两种适应窗口、原始大小、本地缩放，以及原始大小时的滚屏方式（见 scroll-style.ts） */
function ScaleMenu({ s, onClose }: { s: RemoteSession; onClose: () => void }) {
  const scrollStyle = useStore((st) => st.scrollStyle);
  // 按百分比缩放后仍超出窗口时只用滚动条，自动滚动、边缘滚动只用在 1:1。
  const fixedZoom = s.scaleMode === "native" && s.zoom !== 1;
  const option = (mode: ScaleMode, zoom = 1) => {
    const active = s.scaleMode === mode && s.zoom === zoom;
    return (
      <button
        key={`${mode}-${zoom}`}
        type="button"
        className={`dd-item ${active ? "active" : ""}`}
        aria-pressed={active}
        onClick={() => {
          s.setScaleMode(mode, zoom);
          onClose();
        }}
      >
        {zoom === 1 ? t(`scale.${mode}`) : t("scale.zoomPercent", { percent: zoom * 100 })}
      </button>
    );
  };
  return (
    <Dropdown onClose={onClose} className="scale-menu">
      {/* 扩展屏本来就不按窗口限制分辨率，两种适应窗口一样。 */}
      {SCALE_MODES.map((m) => m === "localFit" && s.extension ? null : option(m))}
      <div className="dd-sep" />
      <div className="scale-levels">
        {ZOOM_LEVELS.map((zoom) => option("native", zoom))}
      </div>
      <div className="dd-sep" />
      <div className="dd-title pop-title">{t("scale.scrollStyle")}</div>
      {SCROLL_STYLES.map((m) => (
        <button
          key={m}
          className={`dd-item ${scrollStyle === m ? "active" : ""}`}
          disabled={fixedZoom}
          title={fixedZoom ? t("scale.zoomScrollbar") : undefined}
          onClick={() => {
            store.setScrollStyle(m);
            onClose();
          }}
        >
          {t(`scroll.${m}`)}
        </button>
      ))}
    </Dropdown>
  );
}

function audioHint(s: RemoteSession): string {
  if (!s.audioEnabled) return t("audio.muted");
  if (s.audioError !== null) return t("notice.audioFailed", { detail: s.audioError });
  const st = s.audio.stats;
  return st ? t("audio.jitter", { ms: Math.round(st.targetMs) }) : t("audio.remote");
}

/** 麦克风打开了、但声音没发过去（本机采集不了，或者对方现在接不了） */
function CameraSwitch({ s, output }: { s: RemoteSession; output: boolean }) {
  const id = useId();
  const state = output ? s.screenState : s.cameraState;
  const on = output ? s.screenEnabled : s.cameraEnabled;
  const hint = () => {
    if (!output && s.cameraError) return t(`camera.local.${s.cameraError}` as const);
    switch (state) {
      case "ready": return t(output ? "camera.screenReady" : "camera.ready");
      case "streaming": return t(output ? "camera.screenLive" : "camera.live");
      case "noDriver": return t(output ? "camera.driverHere" : "camera.driverThere");
      case "noPermission": return t(output ? "camera.permissionHere" : "camera.permissionThere");
      case "busy": return t("camera.busy");
      case "failed": return t("camera.failed");
      default: return t(on ? "camera.starting" : output ? "camera.screenHint" : "camera.hint");
    }
  };
  return (
    <label className="dd-item toggle" htmlFor={id}>
      <span>
        <span id={`${id}-label`}>{t(output ? "camera.screen" : "camera.send")}</span>
        <span id={`${id}-hint`} className="muted small block" aria-live="polite">{hint()}</span>
      </span>
      <input id={id} type="checkbox" className="switch" checked={on}
        aria-labelledby={`${id}-label`} aria-describedby={`${id}-hint`}
        onChange={(e) => output ? s.setScreenEnabled(e.target.checked) : s.setCameraEnabled(e.target.checked)} />
    </label>
  );
}

function micProblem(s: RemoteSession): boolean {
  if (s.inCall) return s.micError !== null;
  return s.micError !== null || (s.micEnabled && s.micState !== "ready");
}

function micHint(s: RemoteSession): string {
  if (s.micError !== null) return t(`mic.local.${s.micError}` as const);
  // 通话中这个开关就是通话的麦克风：声音不进虚拟麦克风
  if (s.inCall) return t("mic.inCall");
  const device = "Airhand Microphone";
  switch (s.micState) {
    case "noDriver":
      return t("mic.noDriver");
    case "preparing":
      return t("mic.preparing");
    // 旧版本的 Windows 被控端（用 Steam Streaming Microphone）才会说的
    case "noDevice":
      return t("mic.noDevice");
    case "steamMissing":
      return t("mic.steamMissing");
    case "setupFailed":
      return t("mic.setupFailed", { detail: s.micDetail ?? "—" });
    case "busy":
      return t("mic.busy");
    case "failed":
      return t("mic.failed", { device, detail: s.micDetail ?? "—" });
    default: {
      const hint = t(s.micLive ? "mic.live" : "mic.ready", { device });
      return s.hostPlatform === "mac" ? `${hint} ${t("mic.macPermission")}` : hint;
    }
  }
}

function ExtensionStatus({ s }: { s: RemoteSession }) {
  const state = s.extensionState;
  const waiting = state === null || state === "starting";
  const hint = waiting ? t("extension.starting") : state === "unavailable" ? t("problem.extensionUnavailable")
    : state === "privacy" ? t("extension.privacy") : t("extension.failed");
  return (
    <div className="stage-overlay">
      <div className="overlay-card" role="status">
        {waiting ? <span className="spinner" /> : <IconWarn size={22} />}
        <p>{hint}</p>
        <button className="ghost-btn" onClick={() => closeTab(s.id)}>{t("common.disconnect")}</button>
      </div>
    </div>
  );
}

/** 对方能用选定的防窥方式，设置也允许 */
function privacyUsable(s: RemoteSession): boolean {
  return s.privacyState !== "unavailable" && s.privacyState !== "notAllowed";
}

/** 防窥模式现在怎么样。对方是 Mac 时不换虚拟显示器，开不了的原因也不一样 */
function privacyHint(s: RemoteSession): string {
  const mac = s.hostPlatform === "mac";
  switch (s.privacyState) {
    case "unavailable":
      return t(mac ? "privacy.unavailableMac" : "privacy.unavailable");
    case "notAllowed":
      return t("privacy.notAllowed");
    case "starting":
      return t(mac ? "privacy.startingMac" : "privacy.starting");
    case "on":
      return t("privacy.on");
    case "screenOnly":
      return t("privacy.screenOnly");
    case "failed":
      return t("privacy.failed", { detail: s.privacyDetail ?? "—" });
    default:
      return t(mac ? "privacy.offMac" : "privacy.off");
  }
}

function syncHint(s: RemoteSession): string {
  if (!s.audioEnabled) return t("sync.needSound");
  const { skewMs, videoDelayMs, extraMs } = s.syncStats;
  if (skewMs === null) return t("sync.waiting");
  const skew = Math.round(skewMs);
  if (!s.avSync) return skew >= 0 ? t("sync.audioLate", { ms: skew }) : t("sync.videoLate", { ms: -skew });
  const before = skew >= 0 ? t("sync.wasAudioLate", { ms: skew }) : t("sync.wasVideoLate", { ms: -skew });
  if (extraMs > 0) return t("sync.audioDelayed", { ms: Math.round(extraMs), before });
  return t("sync.videoDelayed", { ms: Math.round(videoDelayMs), before });
}

/** 全屏时切换到其它连接（标签栏藏起来了），仍然保持全屏 */
function SessionSwitcher({ current, onClose }: { current: RemoteSession; onClose: () => void }) {
  const sessions = useStore((st) => st.sessions);
  return (
    <Dropdown onClose={onClose} className="left session-menu">
      {sessions.map((x) => (
        <SwitcherItem
          key={x.id}
          s={x}
          active={x === current}
          onPick={() => {
            onClose();
            store.setView(x.id);
          }}
        />
      ))}
    </Dropdown>
  );
}

function SwitcherItem({ s, active, onPick }: { s: Session; active: boolean; onPick: () => void }) {
  useSession(s);
  const title = useSessionTitle(s);
  return (
    <button className={`dd-item ${active ? "active" : ""}`} onClick={onPick}>
      <span className="dd-main">
        <span className={`dot ${s.state}`} />
        <span className="ellipsis">{title}</span>
        {s.kind === "desktop" && s.viewOnly && <span className="badge">{t("connect.viewOnly")}</span>}
        {s.kind === "desktop" && s.extension && <span className="badge">{t("connect.extension")}</span>}
      </span>
      <span className="muted small">{s.state === "live" ? fmtCode(s.code) : sessionStateText(s)}</span>
    </button>
  );
}

function Dropdown({ children, onClose, className = "" }: { children: ReactNode; onClose: () => void; className?: string }) {
  return (
    <Popover className={`dropdown ${className}`} onClose={onClose}>
      {children}
    </Popover>
  );
}
