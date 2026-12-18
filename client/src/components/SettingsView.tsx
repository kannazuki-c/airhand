// 设置：齿轮按钮打开，占满窗口（不是弹出层），左边是各部分，右边是内容。Esc 或"返回"回到原来的页面。
//
// * 通用：外观（跟随系统 / 浅色 / 深色）、全屏悬浮条位置、语言、本机名称；
// * 本机（桌面版）：被控端的选项（开机自动启动、结束远程后锁屏、允许远程终端……）、控制码和配对码的更换、忘掉配对过的设备。
//   以前这些都在托盘菜单里；
// * 服务器：连接状态、地址和证书指纹（桌面版可以改）；
// * 更新（桌面版，有更新源的构建才有）；
// * 关于：版本、配置文件、快捷键、卸载（macOS）、退出 Airhand。
import { useEffect, useId, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { api, toProblem, type HostAudioDevices, type HostCallPrefs, type HostState, type PrivacyChange, type Problem, type Relay, type ServerConfig, type UpdateChannel, type UpdateStatus } from "../lib/api";
import { hostAction } from "../lib/actions";
import { setAudioPrefs, useAudioPrefs, useControllerDevices } from "../lib/audio-prefs";
import { setLang, t, useLang, useT, type Lang, type MsgKey } from "../lib/i18n";
import { problemText, updateProblemText } from "../lib/messages";
import { OS } from "../lib/platform";
import { normalizeFingerprint, validServer } from "../lib/server-config";
import { serverStatus, store, useStore, type SettingsSection } from "../lib/store";
import { ACCENTS, BACKDROPS, THEMES, getAccentPref, getBackdropPref, setAccentPref, setBackdropPref, setThemePref, useAccentPref, useBackdropPref, useResolvedTheme, useThemePref, type AccentPref, type BackdropPref, type ThemePref } from "../lib/theme";
import {
  IconArrowLeft,
  IconCheck,
  IconContrast,
  IconCopy,
  IconDownload,
  IconInfo,
  IconLogOut,
  IconMonitor,
  IconMoon,
  IconRefresh,
  IconServer,
  IconSettings,
  IconSun,
  IconTrash,
  IconWarn,
} from "./Icons";
import { Logo } from "./Logo";
import { PairingCode } from "./PairingCode";
import { ToolbarPositionPicker } from "./SessionToolbar";
import { RoutePreference } from "./Route";

const SECTIONS: { id: SettingsSection; label: MsgKey; icon: typeof IconSettings }[] = [
  { id: "general", label: "settings.general", icon: IconSettings },
  { id: "host", label: "settings.host", icon: IconMonitor },
  { id: "server", label: "settings.server", icon: IconServer },
  { id: "updates", label: "settings.updates", icon: IconDownload },
  { id: "about", label: "settings.about", icon: IconInfo },
];

export function SettingsView() {
  const t = useT();
  const current = useStore((s) => s.settingsSection);
  const host = useStore((s) => s.host);
  const update = useStore((s) => s.update);
  const hasHost = !!api.host && !!host?.available;
  const hasUpdates = !!api.updates && !!update?.enabled;
  const shown = SECTIONS.filter((s) => (s.id === "host" ? hasHost : s.id === "updates" ? hasUpdates : true));
  // 这一部分没有了（例如网页版没有本机）：显示第一部分
  const section = shown.some((s) => s.id === current) ? current : "general";

  // Esc 回到原来的页面（正在输入、弹出层或对话框开着时不算）
  useEffect(() => {
    const esc = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const el = document.activeElement;
      if (e.isComposing || e.keyCode === 229 || el instanceof HTMLTextAreaElement) return;
      if (el instanceof HTMLInputElement && !["checkbox", "radio"].includes(el.type)) return;
      if (document.querySelector("dialog[open], .popover")) return;
      store.closeSettings();
    };
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, []);

  return (
    <div className="settings">
      <nav className="settings-nav" aria-label={t("settings.title")}>
        <button className="settings-back" onClick={store.closeSettings}>
          <IconArrowLeft size={16} />
          <span>{t("settings.back")}</span>
        </button>
        <div className="settings-nav-title">{t("settings.title")}</div>
        {shown.map((s) => (
          <button
            key={s.id}
            className={`nav-item ${section === s.id ? "active" : ""}`}
            aria-current={section === s.id ? "page" : undefined}
            onClick={() => store.setSettingsSection(s.id)}
          >
            <s.icon size={16} />
            <span>{t(s.label)}</span>
            {s.id === "updates" && update?.state === "available" && <span className="nav-dot" />}
          </button>
        ))}
      </nav>
      <div className="settings-body" key={section}>
        <div className="settings-page">
          {section === "general" && <GeneralPage />}
          {section === "host" && host && <HostPage host={host} />}
          {section === "server" && <ServerPage />}
          {section === "updates" && update && <UpdatesPage u={update} />}
          {section === "about" && <AboutPage />}
        </div>
      </div>
    </div>
  );
}

// ───────────────────────── 通用的小部件 ─────────────────────────

function Group({ title, children, foot }: { title?: string; children: ReactNode; foot?: ReactNode }) {
  return (
    <section className="group">
      {title && <h2 className="group-title">{title}</h2>}
      <div className="rows">{children}</div>
      {foot && <div className="group-foot">{foot}</div>}
    </section>
  );
}

function Row({ title, desc, children, stack }: { title: ReactNode; desc?: ReactNode; children?: ReactNode; stack?: boolean }) {
  return (
    <div className={`row ${stack ? "stack" : ""}`}>
      <div className="row-text">
        <div className="row-title">{title}</div>
        {desc && <div className="row-desc">{desc}</div>}
      </div>
      {children && <div className="row-control">{children}</div>}
    </div>
  );
}

/**
 * 一个开关。改了之后先显示新的值，等 Rust 那边改好了（状态跟着变）再以它为准；一直没变（没改成）就过一会儿退回去
 */
function ToggleRow({
  title,
  desc,
  checked,
  disabled,
  waitForHost = false,
  onChange,
  children,
}: {
  title: string;
  desc?: ReactNode;
  checked: boolean;
  disabled?: boolean;
  /** 权限设置不能在被控服务确认前显示为已生效。 */
  waitForHost?: boolean;
  onChange: (on: boolean) => void;
  children?: ReactNode;
}) {
  const id = useId();
  const [pending, setPending] = useState<boolean | null>(null);
  useEffect(() => {
    if (pending !== null && checked === pending) setPending(null);
  }, [checked, pending]);
  useEffect(() => {
    if (pending === null) return;
    const timer = window.setTimeout(() => setPending(null), 5000);
    return () => clearTimeout(timer);
  }, [pending]);
  return (
    <div className={`row ${disabled ? "disabled" : ""}`}>
      <div className="row-text">
        <label className="row-title" htmlFor={id}>
          {title}
        </label>
        {desc && <div className="row-desc" id={`${id}-hint`}>{desc}</div>}
        {children}
      </div>
      <div className="row-control">
        <input
          id={id}
          type="checkbox"
          {...{ switch: "" }}
          role="switch"
          aria-describedby={desc ? `${id}-hint` : undefined}
          className="switch"
          checked={waitForHost ? checked : pending ?? checked}
          disabled={disabled || (waitForHost && pending !== null)}
          onChange={(e) => {
            setPending(e.target.checked);
            onChange(e.target.checked);
          }}
        />
      </div>
    </div>
  );
}

/** 复制一段文字，复制好了显示一会儿"已复制" */
function CopyButton({ text }: { text: string }) {
  const t = useT();
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const timer = window.setTimeout(() => setDone(false), 1500);
    return () => clearTimeout(timer);
  }, [done]);
  return (
    <button
      className={`ghost-btn small ${done ? "done" : ""}`}
      onClick={() =>
        void navigator.clipboard?.writeText(text).then(
          () => setDone(true),
          () => {},
        )
      }
    >
      {done ? <IconCheck size={14} /> : <IconCopy size={14} />}
      <span>{t(done ? "common.copied" : "common.copy")}</span>
    </button>
  );
}

// ───────────────────────── 通用 ─────────────────────────

function GeneralPage() {
  const t = useT();
  const app = useStore((s) => s.app);
  const web = api.kind === "web";
  return (
    <>
      <h1 className="page-title">{t("settings.general")}</h1>
      <Group title={t("settings.appearance")}>
        <div className="row stack">
          <ThemePicker />
        </div>
        <Row title={t("accent.title")} desc={t("accent.desc")}>
          <AccentPicker />
        </Row>
        <Row title={t("backdrop.title")} desc={t("backdrop.desc")}>
          <BackdropPicker />
        </Row>
        <Row title={t("toolbar.position")} desc={t("toolbar.hint")}>
          <ToolbarPositionPicker />
        </Row>
      </Group>
      <Group title={t("settings.language")}>
        <Row title="Language / 语言">
          <LangSwitch />
        </Row>
      </Group>
      <ControllerAudioGroup />
      <Group>
        <Row title={t("settings.name")} desc={t(web ? "settings.nameHintWeb" : "settings.nameHint")}>
          <span className="row-value" title={app?.hostname}>
            {app?.hostname || t("common.thisComputer")}
          </span>
        </Row>
      </Group>
    </>
  );
}

const THEME_ICONS: Record<ThemePref, typeof IconSun> = { system: IconContrast, light: IconSun, dark: IconMoon };

/** 外观：三个选项，每个带一小块预览。跟随系统时写出系统现在是什么 */
function ThemePicker() {
  const t = useT();
  const pref = useThemePref();
  const resolved = useResolvedTheme();
  const choose = (p: ThemePref) => {
    setThemePref(p);
    void api.setTheme(p);
  };
  return (
    <div className="theme-picker">
      <div className="theme-options" role="radiogroup" aria-label={t("settings.appearance")}>
        {THEMES.map((p) => {
          const Icon = THEME_ICONS[p];
          return (
            <label key={p} className={`theme-option ${pref === p ? "active" : ""}`}>
              <input type="radio" className="visually-hidden" name="theme" value={p} checked={pref === p} onChange={() => choose(p)} />
              <span className={`theme-preview ${p}`} aria-hidden>
                <span className="tp-bar" />
                <span className="tp-card" />
                <span className="tp-card" />
              </span>
              <span className="theme-label">
                <Icon size={15} />
                {t(`theme.${p}`)}
              </span>
            </label>
          );
        })}
      </div>
      {pref === "system" && <div className="row-desc">{t(`theme.systemNow.${resolved}`)}</div>}
    </div>
  );
}

/** 主题色：一排色块，第一个是不用主题色（黑白），最后一个打开取色器 */
function AccentPicker() {
  const t = useT();
  const accent = useAccentPref();
  const custom = accent !== "none" && !ACCENTS.some((a) => a.color === accent);
  const swatch = (color: string) => ({ "--swatch": color }) as CSSProperties;
  return (
    <div className="accent-picker" role="radiogroup" aria-label={t("accent.title")}>
      {ACCENTS.map((a) => (
        <label
          key={a.id}
          className={`accent-swatch ${a.id === "none" ? "none" : ""} ${accent === a.color ? "active" : ""}`}
          title={t(`accent.${a.id}`)}
          style={a.color === "none" ? undefined : swatch(a.color)}
        >
          <input
            type="radio"
            className="visually-hidden"
            name="accent"
            value={a.color}
            checked={accent === a.color}
            onChange={() => pickAccent(a.color)}
            aria-label={t(`accent.${a.id}`)}
          />
        </label>
      ))}
      <label className={`accent-swatch custom ${custom ? "active" : ""}`} title={t("accent.custom")} style={custom ? swatch(accent) : undefined}>
        <input
          type="color"
          className="visually-hidden"
          value={custom ? accent : "#2563eb"}
          onChange={(e) => pickAccent(e.target.value as AccentPref)}
          aria-label={t("accent.custom")}
        />
      </label>
    </div>
  );
}

/** 切换并记下（桌面版的控制台每次打开都是新的数据目录，localStorage 留不住） */
function saveLook() {
  api.saveLook?.(getAccentPref(), getBackdropPref()).catch((e) => console.warn("can't save the accent and backdrop", e));
}

function pickAccent(color: AccentPref) {
  setAccentPref(color);
  saveLook();
}

function pickBackdrop(b: BackdropPref) {
  setBackdropPref(b);
  saveLook();
}

/** 首页背景：纯色 / 波浪 / 光晕 */
function BackdropPicker() {
  const t = useT();
  const current = useBackdropPref();
  return (
    <div className="segmented" role="group" aria-label={t("backdrop.title")}>
      {BACKDROPS.map((b) => (
        <button type="button" key={b} className={current === b ? "active" : ""} aria-pressed={current === b} onClick={() => pickBackdrop(b)}>
          {t(`backdrop.${b}`)}
        </button>
      ))}
    </div>
  );
}

/** 每个选项都用它自己的语言书写，看不懂当前语言的人也能找到 */
const LANGS: { id: Lang; label: string }[] = [
  { id: "zh", label: "简体中文" },
  { id: "en", label: "English" },
];

export function LangSwitch() {
  const lang = useLang();
  const choose = (l: Lang) => {
    setLang(l);
    // 同步给 Rust 端：托盘菜单、之后产生的提示与错误
    void api.setLanguage(l);
  };
  return (
    <div className="segmented" role="group" aria-label="Language / 语言">
      {LANGS.map((l) => (
        <button key={l.id} className={lang === l.id ? "active" : ""} aria-pressed={lang === l.id} onClick={() => choose(l.id)}>
          {l.label}
        </button>
      ))}
    </div>
  );
}

// ───────────────────────── 本机 ─────────────────────────

function HostPage({ host }: { host: HostState }) {
  const t = useT();
  const awdl = host.pauseAwdl;
  const autostart = host.autostart;
  const waylandHint = useId();
  const running = host.runtime === "running";
  // macOS 的登录项也能在系统设置里改。只在进入本页、切回本页时查，不在后台轮询。
  useEffect(() => {
    if (OS !== "mac") return;
    const refresh = () => hostAction({ cmd: "refreshAutostart" });
    refresh();
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, []);

  const autostartTitle = OS === "win" && !host.userInstall ? t("autostart.service") : t("autostart.user");
  const autostartHint =
    autostart?.note === "notInstalled"
      ? t("autostart.notInstalled")
      : autostart?.note === "needsApproval"
        ? t("autostart.needsApproval")
        : OS === "mac"
          ? t("autostart.macHint")
          : t(host.userInstall ? "autostart.userHint" : "autostart.serviceHint");
  return (
    <>
      <h1 className="page-title">{t("settings.host")}</h1>
      {host.userInstall && (
        <div className="alert">
          <IconInfo size={16} />
          <span className="alert-text">{t("settings.userInstall")}</span>
        </div>
      )}

      {autostart && (
        <Group title={t("settings.startup")}>
          <ToggleRow
            title={autostartTitle}
            desc={autostartHint}
            checked={autostart.on}
            disabled={!autostart.enabled}
            onChange={(on) => hostAction({ cmd: "setAutostart", on })}
          />
        </Group>
      )}

      {(host.viewOnly != null || host.lockOnEnd !== null || host.remoteTerminal !== null || host.waylandMode || host.usbKeyboardMouse != null || host.virtualDisplayGpu != null || host.privacySettings || host.preventSleep !== null || host.audioExclude != null || host.voiceCall != null || awdl) && (
        <Group title={t("settings.remote")}>
          {host.viewOnly != null && (
            <ToggleRow
              title={t("host.viewOnly")}
              desc={t("host.viewOnlyHint")}
              checked={host.viewOnly}
              waitForHost
              onChange={(on) => hostAction({ cmd: "setViewOnly", on })}
            />
          )}
          {host.lockOnEnd !== null && (
            <ToggleRow
              title={t("lockOnEnd.title")}
              desc={t("lockOnEnd.hint")}
              checked={host.lockOnEnd}
              onChange={(on) => hostAction({ cmd: "setLockOnEnd", on })}
            />
          )}
          {host.remoteTerminal !== null && (
            <ToggleRow
              title={t("remoteTerminal.title")}
              desc={t(host.viewOnly ? "remoteTerminal.viewOnly" : "remoteTerminal.hint")}
              checked={!host.viewOnly && host.remoteTerminal}
              disabled={!!host.viewOnly}
              onChange={(on) => hostAction({ cmd: "setRemoteTerminal", on })}
            />
          )}
          {host.audioExclude != null && <AudioExcludeRow value={host.audioExclude.app} />}
          {host.voiceCall != null && (
            <ToggleRow
              title={t("voiceCall.title")}
              desc={t("voiceCall.hint")}
              checked={host.voiceCall}
              waitForHost
              onChange={(on) => hostAction({ cmd: "setVoiceCall", on })}
            />
          )}
          {host.voiceCall != null && host.callPrefs != null && (
            <HostCallPrefsRows prefs={host.callPrefs} />
          )}
          {host.waylandMode && (
            <Row title={t("wayland.title")} desc={<span id={waylandHint}>{t("wayland.hint")}</span>} stack>
              <div className="segmented wrap" role="group" aria-label={t("wayland.title")} aria-describedby={waylandHint}>
                {(["portal", "remember", "wlr"] as const).map((mode) => (
                  <button
                    key={mode}
                    type="button"
                    className={host.waylandMode === mode ? "active" : ""}
                    aria-pressed={host.waylandMode === mode}
                    onClick={() => hostAction({ cmd: "setWaylandMode", mode })}
                  >
                    {t(`wayland.${mode}`)}
                  </button>
                ))}
              </div>
            </Row>
          )}
          {host.usbKeyboardMouse != null && (
            <ToggleRow
              title={t("usbKeyboardMouse.title")}
              desc={t("usbKeyboardMouse.hint")}
              checked={host.usbKeyboardMouse}
              waitForHost
              onChange={(on) => hostAction({ cmd: "setUsbKeyboardMouse", on })}
            />
          )}
          {host.privacySettings && (
            <PrivacyRows
              value={host.privacySettings}
              vdd={host.virtualDisplayGpu != null}
              usbEnabled={host.usbKeyboardMouse !== false}
            />
          )}
          {host.virtualDisplayGpu != null && <VirtualDisplayGpuRow value={host.virtualDisplayGpu} />}
          {host.preventSleep !== null && (
            <ToggleRow
              title={t("preventSleep.title")}
              desc={t("preventSleep.hint")}
              checked={host.preventSleep}
              onChange={(on) => hostAction({ cmd: "setPreventSleep", on })}
            />
          )}
          {awdl && (
            <ToggleRow
              title={t("pauseAwdl.title")}
              desc={t("pauseAwdl.hint")}
              checked={awdl.on}
              disabled={awdl.busy}
              onChange={(on) => hostAction({ cmd: "setPauseAwdl", on })}
            >
              {awdl.busy ? (
                <div className="row-status">
                  <span className="spinner tiny" />
                  {t("pauseAwdl.busy")}
                </div>
              ) : awdl.problem ? (
                <div className="row-status warn">
                  <IconWarn size={14} />
                  {t(`pauseAwdl.${awdl.problem}`)}
                  <button className="text-btn" onClick={() => hostAction({ cmd: "repairAwdl" })}>
                    {t("pauseAwdl.repair")}
                  </button>
                </div>
              ) : (
                awdl.paused && <div className="row-status good">{t("pauseAwdl.paused")}</div>
              )}
            </ToggleRow>
          )}
        </Group>
      )}

      {running && (
        <Group title={t("settings.security")}>
          <Row title={t("host.code")} desc={t("security.codeHint")}>
            {host.code && <span className="row-value mono">{`${host.code.slice(0, 3)} ${host.code.slice(3)}`}</span>}
            <button className="ghost-btn small" disabled={!host.code} onClick={() => store.setConfirm({ kind: "newCode" })}>
              <IconRefresh size={14} />
              {t("common.change")}
            </button>
          </Row>
          <Row title={t("host.pairing")} desc={t("security.pairingHint")}>
            {host.pairing && !host.pairingLocked && <PairingCode value={host.pairing} />}
            <button className="ghost-btn small" onClick={() => hostAction({ cmd: "newPairing" })}>
              <IconRefresh size={14} />
              {t("common.change")}
            </button>
          </Row>
          <Row
            title={t("security.paired")}
            desc={host.paired > 0 ? t("security.pairedCount", { n: host.paired }) : t("security.pairedNone")}
          >
            <button
              className="danger-ghost small"
              disabled={host.paired === 0}
              onClick={() => store.setConfirm({ kind: "forgetPaired", n: host.paired })}
            >
              {t("security.forget")}
            </button>
          </Row>
        </Group>
      )}
    </>
  );
}

/** WebView 在当前用户下解码、缩小并去掉元数据。只把 RGBA8 PNG 交给被控端，不传路径。 */
async function privacyImage(file: File): Promise<string> {
  const limit = 32 * 1024 * 1024;
  if (file.size > limit || !["image/png", "image/jpeg", "image/webp"].includes(file.type)) throw new Error();
  const bitmap = await createImageBitmap(file);
  const canvas = document.createElement("canvas");
  try {
    const { width, height } = bitmap;
    const scale = Math.min(1, 3840 / Math.max(width, height), Math.sqrt((3840 * 2160) / (width * height)));
    canvas.width = Math.max(1, Math.floor(width * scale));
    canvas.height = Math.max(1, Math.floor(height * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error();
    ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
  } finally {
    bitmap.close();
  }
  const png = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (!png || png.size > limit) throw new Error();
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve((reader.result as string).split(",")[1]);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(png);
  });
}

function PrivacyRows({ value, vdd, usbEnabled }: {
  value: NonNullable<HostState["privacySettings"]>;
  vdd: boolean;
  usbEnabled: boolean;
}) {
  const t = useT();
  const id = useId();
  const picker = useRef<HTMLInputElement>(null);
  const [pending, setPending] = useState<number | null>(null);
  const [reading, setReading] = useState(false);
  const [message, setMessage] = useState<MsgKey | null>(null);
  const busy = reading || pending !== null;
  const showMethod = value.saver != null && value.policy !== "disabled";
  useEffect(() => {
    if (pending === null) return;
    if (value.revision !== pending) {
      setPending(null);
      setMessage(value.failed ? "privacySettings.saveFailed" : "privacySettings.saved");
      return;
    }
    const timer = window.setTimeout(() => {
      setPending(null);
      setMessage("privacySettings.saveFailed");
    }, 15000);
    return () => clearTimeout(timer);
  }, [pending, value.revision, value.failed]);
  const save = (change: PrivacyChange) => {
    setMessage(null);
    setPending(value.revision);
    void api.host!.run({ cmd: "setPrivacySettings", change }).catch(() => {
      setPending(null);
      setMessage("privacySettings.saveFailed");
    });
  };
  const choose = async (file: File) => {
    setReading(true);
    setMessage(null);
    try {
      save({ image: await privacyImage(file) });
    } catch {
      setMessage("privacySettings.invalid");
    } finally {
      setReading(false);
    }
  };
  const status = busy ? t("privacySettings.saving") : message ? t(message) : null;
  // 和设置页其他地方一样：每项一行，左边标题和说明，右边控件。单选用分段按钮，开关用 ToggleRow。
  return (
    <>
      {value.policy != null && (
        // 三个选项比较长，放在说明下面，免得把说明挤成窄条
        <div className="row stack" aria-busy={busy}>
          <div className="row-text">
            <div className="row-title" id={`${id}-policy`}>{t("privacy.toggle")}</div>
            <div className="row-desc">{t("privacySettings.policyHint")}</div>
            {value.policy === "automatic" && <div className="row-desc">{t("privacySettings.automaticHint")}</div>}
            <div className="row-desc privacy-status" role="status">{status}</div>
          </div>
          <div className="row-control">
            <div className="segmented" role="group" aria-labelledby={`${id}-policy`}>
              {(["disabled", "manual", "automatic"] as const).map((policy) => (
                <button type="button" key={policy} className={value.policy === policy ? "active" : ""}
                  aria-pressed={value.policy === policy} disabled={busy}
                  onClick={() => { if (value.policy !== policy) save({ policy }); }}>
                  {t(`privacySettings.${policy}`)}
                </button>
              ))}
            </div>
          </div>
        </div>
      )}
      {showMethod && (
        <div className="row">
          <div className="row-text">
            <div className="row-title" id={`${id}-method`}>{t("privacySettings.title")}</div>
            <div className="row-desc">
              {t(value.saver ? "privacySettings.saverHint" : vdd ? "privacySettings.isolateHint" : "privacySettings.noDriver")}
            </div>
            <div className="row-desc">{t("privacySettings.next")}</div>
            {value.policy == null && <div className="row-desc privacy-status" role="status">{status}</div>}
          </div>
          <div className="row-control">
            <div className="segmented" role="group" aria-labelledby={`${id}-method`}>
              {[true, false].map((saver) => (
                <button type="button" key={String(saver)} className={value.saver === saver ? "active" : ""}
                  aria-pressed={value.saver === saver} disabled={busy}
                  onClick={() => { if (value.saver !== saver) save({ saver }); }}>
                  {t(saver ? "privacySettings.saver" : "privacySettings.isolate")}
                </button>
              ))}
            </div>
          </div>
        </div>
      )}
      {showMethod && value.saver && value.saverUsb != null && (
        <ToggleRow
          title={t("privacySettings.saverUsb")}
          desc={t(usbEnabled ? "privacySettings.saverUsbHint" : "privacySettings.saverUsbDisabled")}
          checked={value.saverUsb}
          disabled={busy || !usbEnabled}
          waitForHost
          onChange={(on) => save({ saverUsb: on })}
        />
      )}
      {showMethod && value.saver && (
        <div className="row">
          <div className="row-text">
            <div className="row-title">{t("privacySettings.cover")}</div>
            <div className="row-desc">{t(value.image ? "privacySettings.custom" : "privacySettings.black")}</div>
          </div>
          <div className="row-control">
            <input
              ref={picker} hidden type="file" accept="image/png,image/jpeg,image/webp"
              onChange={(e) => {
                const file = e.target.files?.[0];
                e.target.value = "";
                if (file) void choose(file);
              }}
            />
            {value.image && (
              <button type="button" className="ghost-btn small" disabled={busy} onClick={() => save({ image: null })}>
                {t("privacySettings.clear")}
              </button>
            )}
            <button type="button" className="ghost-btn small" disabled={busy} onClick={() => picker.current?.click()}>
              {t("privacySettings.choose")}
            </button>
          </div>
        </div>
      )}
    </>
  );
}

/** 控制端音频设置：远程总音量、通话对方人声音量、控制端录制与播放设备（桌面端存 config.toml） */
function ControllerAudioGroup() {
  const t = useT();
  const prefs = useAudioPrefs();
  const { devices, refresh, unlockLabels } = useControllerDevices(true);
  const micId = useId();
  const spkId = useId();
  const micMissing = prefs.micDevice !== null && !devices.inputs.some((d) => d.id === prefs.micDevice);
  const spkMissing = prefs.speakerDevice !== null && !devices.outputs.some((d) => d.id === prefs.speakerDevice);

  return (
    <Group title={t("audioPrefs.group")}>
      <Row title={t("audioPrefs.volume")} desc={t("audioPrefs.volumeHint")}>
        <div className="setting-slider">
          <input
            type="range"
            min={0}
            max={200}
            step={5}
            value={prefs.volume}
            aria-label={t("audioPrefs.volume")}
            onChange={(e) => setAudioPrefs({ volume: Number(e.target.value) })}
          />
          <span className="setting-slider-val">{prefs.volume}%</span>
        </div>
      </Row>
      <Row title={t("audioPrefs.callVoice")} desc={t("audioPrefs.callVoiceHint")}>
        <div className="setting-slider">
          <input
            type="range"
            min={0}
            max={200}
            step={5}
            value={prefs.callVoiceVolume}
            aria-label={t("audioPrefs.callVoice")}
            onChange={(e) => setAudioPrefs({ callVoiceVolume: Number(e.target.value) })}
          />
          <span className="setting-slider-val">{prefs.callVoiceVolume}%</span>
        </div>
      </Row>
      <div className="row stack">
        <div className="row-text">
          <label className="row-title" htmlFor={micId}>{t("audioPrefs.mic")}</label>
          <div className="row-desc">{t("audioPrefs.micHint")}</div>
        </div>
        <div className="row-control">
          <select
            className="display-gpu"
            id={micId}
            value={prefs.micDevice ?? ""}
            onChange={(e) => setAudioPrefs({ micDevice: e.target.value || null })}
          >
            <option value="">{t("call.defaultDevice")}</option>
            {micMissing && <option value={prefs.micDevice!}>{t("call.deviceMissing")}</option>}
            {devices.inputs.map((d) => (
              <option key={d.id} value={d.id}>{d.label}</option>
            ))}
          </select>
          {devices.labelsHidden && (
            <button type="button" className="ghost-btn small" onClick={() => void unlockLabels()}>
              {t("call.unlockLabels")}
            </button>
          )}
          <button
            type="button"
            className="ghost-btn small"
            aria-label={t("call.deviceRefresh")}
            title={t("call.deviceRefresh")}
            onClick={refresh}
          >
            <IconRefresh size={15} />
          </button>
        </div>
      </div>
      <div className="row stack">
        <div className="row-text">
          <label className="row-title" htmlFor={spkId}>{t("audioPrefs.speaker")}</label>
          <div className="row-desc">{t(devices.canSelectOutput ? "audioPrefs.speakerHint" : "call.outputSystemOnly")}</div>
        </div>
        {devices.canSelectOutput && (
          <div className="row-control">
            <select
              className="display-gpu"
              id={spkId}
              value={prefs.speakerDevice ?? ""}
              onChange={(e) => setAudioPrefs({ speakerDevice: e.target.value || null })}
            >
              <option value="">{t("call.defaultDevice")}</option>
              {spkMissing && <option value={prefs.speakerDevice!}>{t("call.deviceMissing")}</option>}
              {devices.outputs.map((d) => (
                <option key={d.id} value={d.id}>{d.label}</option>
              ))}
            </select>
            <button
              type="button"
              className="ghost-btn small"
              aria-label={t("call.deviceRefresh")}
              title={t("call.deviceRefresh")}
              onClick={refresh}
            >
              <IconRefresh size={15} />
            </button>
          </div>
        )}
      </div>
    </Group>
  );
}

/** 被控端语音通话设置：通话对方音量、被控端录制与播放设备（Windows WASAPI，持久化进 config.toml） */
function HostCallPrefsRows({ prefs }: { prefs: HostCallPrefs }) {
  const t = useT();
  const micId = useId();
  const spkId = useId();
  const [devices, setDevices] = useState<HostAudioDevices>({ inputs: [], outputs: [] });
  const [localVol, setLocalVol] = useState<number | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const refresh = () => {
    void api.host?.audioDevices().then(setDevices, () => setDevices({ inputs: [], outputs: [] }));
  };
  useEffect(refresh, []);
  useEffect(() => {
    setLocalVol(null);
  }, [prefs.speakerVolume]);
  useEffect(() => () => clearTimeout(timer.current), []);

  const volume = localVol ?? prefs.speakerVolume;
  const commit = (patch: Partial<HostCallPrefs>) => {
    hostAction({ cmd: "setCallPrefs", prefs: { ...prefs, ...patch } });
  };
  const onVolume = (v: number) => {
    setLocalVol(v);
    clearTimeout(timer.current);
    timer.current = setTimeout(() => commit({ speakerVolume: v }), 80);
  };
  const micMissing = prefs.micDevice !== null && !devices.inputs.some((d) => d.id === prefs.micDevice);
  const spkMissing = prefs.speakerDevice !== null && !devices.outputs.some((d) => d.id === prefs.speakerDevice);

  return (
    <>
      <Row title={t("voiceCall.volume")} desc={t("voiceCall.volumeHint")}>
        <div className="setting-slider">
          <input
            type="range"
            min={0}
            max={200}
            step={5}
            value={volume}
            aria-label={t("voiceCall.volume")}
            onChange={(e) => onVolume(Number(e.target.value))}
          />
          <span className="setting-slider-val">{volume}%</span>
        </div>
      </Row>
      <div className="row stack">
        <div className="row-text">
          <label className="row-title" htmlFor={micId}>{t("voiceCall.mic")}</label>
          <div className="row-desc">{t("voiceCall.micHint")}</div>
        </div>
        <div className="row-control">
          <select
            className="display-gpu"
            id={micId}
            value={prefs.micDevice ?? ""}
            onFocus={refresh}
            onMouseDown={refresh}
            onChange={(e) => commit({ micDevice: e.target.value || null })}
          >
            <option value="">{t("call.defaultDevice")}</option>
            {micMissing && <option value={prefs.micDevice!}>{t("call.deviceMissing")}</option>}
            {devices.inputs.map((d) => (
              <option key={d.id} value={d.id}>{d.name}</option>
            ))}
          </select>
          <button
            type="button"
            className="ghost-btn small"
            aria-label={t("call.deviceRefresh")}
            title={t("call.deviceRefresh")}
            onClick={refresh}
          >
            <IconRefresh size={15} />
          </button>
        </div>
      </div>
      <div className="row stack">
        <div className="row-text">
          <label className="row-title" htmlFor={spkId}>{t("voiceCall.speaker")}</label>
          <div className="row-desc">{t("voiceCall.speakerHint")}</div>
        </div>
        <div className="row-control">
          <select
            className="display-gpu"
            id={spkId}
            value={prefs.speakerDevice ?? ""}
            onFocus={refresh}
            onMouseDown={refresh}
            onChange={(e) => commit({ speakerDevice: e.target.value || null })}
          >
            <option value="">{t("call.defaultDevice")}</option>
            {spkMissing && <option value={prefs.speakerDevice!}>{t("call.deviceMissing")}</option>}
            {devices.outputs.map((d) => (
              <option key={d.id} value={d.id}>{d.name}</option>
            ))}
          </select>
          <button
            type="button"
            className="ghost-btn small"
            aria-label={t("call.deviceRefresh")}
            title={t("call.deviceRefresh")}
            onClick={refresh}
          >
            <IconRefresh size={15} />
          </button>
        </div>
      </div>
    </>
  );
}

/** 远程声音里不包括哪个程序：从正在出声的程序里选（打开下拉框时重新列一遍），已保存的以被控端回报的为准 */
function AudioExcludeRow({ value }: { value: string | null }) {
  const t = useT();
  const id = useId();
  const [apps, setApps] = useState<string[]>([]);
  const refresh = () => {
    void api.host!.audioApps().then(setApps, () => setApps([]));
  };
  useEffect(refresh, []);
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  const listed = value === null || apps.some((a) => same(a, value));
  return (
    <div className="row stack">
      <div className="row-text">
        <label className="row-title" htmlFor={id}>{t("audioExclude.title")}</label>
        <div className="row-desc" id={`${id}-hint`}>{t("audioExclude.hint")}</div>
      </div>
      <div className="row-control">
        <select
          className="display-gpu"
          id={id}
          name="audio_exclude"
          aria-describedby={`${id}-hint`}
          value={value === null ? "" : apps.find((a) => same(a, value)) ?? value}
          onFocus={refresh}
          onMouseDown={refresh}
          onChange={(e) => hostAction({ cmd: "setAudioExclude", app: e.target.value || null })}
        >
          <option value="">{t("audioExclude.none")}</option>
          {!listed && value !== null && <option value={value}>{t("audioExclude.notPlaying", { app: value })}</option>}
          {apps.map((app) => <option key={app} value={app}>{app}</option>)}
        </select>
      </div>
    </div>
  );
}

/** 选项来自本机 DXGI，已保存的值以被控端回报的为准（为所有用户安装时由服务写配置）。 */
function VirtualDisplayGpuRow({ value }: { value: string }) {
  const t = useT();
  const id = useId();
  const [list, setList] = useState<string[] | "failed" | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const saving = useRef<string | null>(null);
  const [saveFailed, setSaveFailed] = useState(false);
  useEffect(() => {
    if (list !== null) return;
    let current = true;
    void api.host!.virtualDisplayGpus().then(
      (names) => {
        if (current) setList(names);
      },
      () => {
        if (current) setList("failed");
      },
    );
    return () => {
      current = false;
    };
  }, [list]);

  // 方向键连续选择时不禁用下拉框（会丢焦点）。上次保存确认后只发最后一次选择。
  useEffect(() => {
    if (pending === null) return;
    if (saving.current === value) saving.current = null;
    if (saving.current === null) {
      if (pending === value) {
        setPending(null);
        return;
      }
      saving.current = pending;
      hostAction({ cmd: "setVirtualDisplayGpu", gpu: pending });
    }
    const timer = window.setTimeout(() => {
      saving.current = null;
      setPending(null);
      setSaveFailed(true);
    }, 5000);
    return () => clearTimeout(timer);
  }, [pending, value]);

  // 手写配置可能大小写不同；显卡拔掉时也保留原选择，不能误显示为“自动”。
  const names = Array.isArray(list) ? list : [];
  const selected = pending ?? value;
  const key = selected.trim().toLowerCase();
  const match = ["", "default", ...names].find((name) => name.trim().toLowerCase() === key);
  let warning: MsgKey | null = null;
  if (saveFailed) warning = "displayGpu.saveFailed";
  else if (list === "failed") warning = "displayGpu.loadFailed";
  else if (list && match === undefined) warning = "displayGpu.missing";
  return (
    <div className="row stack">
      <div className="row-text">
        <label className="row-title" htmlFor={id}>
          {t("displayGpu.title")}
        </label>
        <div className="row-desc" id={`${id}-hint`}>
          {t("displayGpu.hint")}
        </div>
        <div id={`${id}-status`} role="status">
          {warning && (
            <div className="row-status warn">
              <IconWarn size={14} />
              {t(warning)}
            </div>
          )}
        </div>
      </div>
      <div className="row-control">
        <select
          className="display-gpu"
          id={id}
          name="virtual_display_gpu"
          aria-describedby={`${id}-hint ${id}-status`}
          value={match ?? selected}
          disabled={list === null}
          aria-busy={pending !== null}
          onChange={(e) => {
            setSaveFailed(false);
            setPending(e.target.value);
          }}
        >
          <option value="">{t("displayGpu.auto")}</option>
          <option value="default">{t("displayGpu.default")}</option>
          {match === undefined && <option value={selected} disabled>{selected}</option>}
          {names.map((name) => (
            <option key={name} value={name}>{name}</option>
          ))}
        </select>
        <button
          type="button"
          className="ghost-btn small"
          aria-label={t("displayGpu.refresh")}
          title={t("displayGpu.refresh")}
          disabled={list === null || pending !== null}
          onClick={() => {
            setList(null);
            setSaveFailed(false);
          }}
        >
          {list === null || pending !== null ? <span className="spinner tiny" /> : <IconRefresh size={15} />}
        </button>
      </div>
    </div>
  );
}

// ───────────────────────── 服务器 ─────────────────────────

function ServerPage() {
  const t = useT();
  const servers = useStore((s) => s.servers);
  const selected = useStore((s) => s.selectedServer);
  const sessions = useStore((s) => s.sessions);
  const busy = useStore((s) => s.draft.busy || s.savingServers);
  const app = useStore((s) => s.app);
  // null：列表；""：添加；其他：编辑该地址。
  const [editing, setEditing] = useState<string | null>(null);
  return (
    <>
      <h1 className="page-title">{t("settings.server")}</h1>
      <Group
        title={t("server.title")}
        foot={
          <>
            {t("server.hint")}
            <span className="block">{t(api.kind === "web" ? "server.webHint" : "server.multiHint")}</span>
          </>
        }
      >
        {app && servers.map((r, index) => {
          const status = serverStatus(r);
          const tone = status === "connected" ? "good" : status === "connecting" ? "warn" : "bad";
          const inUse = sessions.some((s) => s.server === r.server);
          const pinned = index === 0 ? app.pinned : !!r.fingerprint;
          return (
            <Row key={r.server}
              title={index === 0 && api.serverSettings ? t("server.primary") : r.name || t("server.address")}
              desc={<>
                <span className="mono">{r.server}</span>
                {!pinned && <span className="badge warn" title={t("server.unpinnedHint")}>{t("server.unpinned")}</span>}
                {r.problem && <span className="block field-error">{problemText(r.problem)} · {t(r.status.state === "connecting" ? "server.retrying" : "server.retryLater")}</span>}
                {api.serverSettings && inUse && <span className="block">{t("server.inUse")}</span>}
              </>}>
              {r.link && <span className={`status-pill ${tone} ${r.status.state === "connecting" ? "trying" : ""}`}>
                <span className="dot" />{t(`server.short.${status}`)}
              </span>}
              {servers.length > 1 && (r.server === selected
                ? <span className="badge">{t("server.selected")}</span>
                : <button className="ghost-btn small" disabled={busy || editing !== null}
                    onClick={() => store.selectServer(r.server)}>{t("server.select")}</button>)}
              {api.serverSettings && <button className="ghost-btn small" disabled={inUse || busy || editing !== null}
                onClick={() => setEditing(r.server)}>{t("server.edit")}</button>}
            </Row>
          );
        })}
        {app && api.serverSettings && (editing !== null ? (
          <div className="row stack">
            <ServerForm original={editing} onCancel={() => setEditing(null)} onSaved={(cfg, select) => {
              store.configureServers(app, cfg, select);
              setEditing(null);
            }} />
          </div>
        ) : (
          <div className="row">
            <button className="ghost-btn small" disabled={busy || servers.length > 16}
              onClick={() => setEditing("")}>{t("server.add")}</button>
          </div>
        ))}
      </Group>
      <Group foot={t("route.apply")}>
        <RoutePreference />
      </Group>
    </>
  );
}

/** 主服务器和附加服务器共用校验与证书编辑。打开时重新读取首次信任的指纹。 */
function ServerForm({ original, onCancel, onSaved }: {
  original: string; onCancel: () => void; onSaved: (cfg: ServerConfig, select?: string) => void;
}) {
  const t = useT();
  const settings = api.serverSettings!;
  const [cfg, setCfg] = useState<ServerConfig | null>(null);
  const [name, setName] = useState("");
  const [removing, setRemoving] = useState(false);
  const [address, setAddress] = useState("");
  const [fingerprint, setFingerprint] = useState("");
  const busy = useStore((s) => s.savingServers);
  const [error, setError] = useState<Problem | null>(null);
  const addressId = useId();
  const fpId = useId();
  const nameId = useId();

  useEffect(() => {
    let live = true;
    settings.get().then(
      (c) => {
        if (!live) return;
        const existing = c.relays.find((r) => r.server === original);
        if (original && original !== c.server && !existing) {
          setError({ kind: "failed", detail: t("server.notFound") });
          return;
        }
        setCfg(c);
        setName(existing?.name ?? "");
        setAddress(original);
        setFingerprint(existing?.fingerprint ?? (original === c.server ? c.fingerprint : ""));
      },
      (e) => live && setError(toProblem(e)),
    );
    return () => {
      live = false;
    };
  }, [settings, original, t]);

  if (!cfg) {
    return error ? (
      <div className="alert bad" role="alert">
        <IconWarn size={16} />
        <span className="alert-text">{problemText(error)}</span>
        <button type="button" className="ghost-btn small" onClick={onCancel}>{t("confirm.cancel")}</button>
      </div>
    ) : (
      <div className="loading">
        <span className="spinner tiny" />
      </div>
    );
  }

  const primary = original === cfg.server;
  const previous = primary ? { ...cfg, name: "" } : cfg.relays.find((r) => r.server === original);
  const server = address.trim();
  const duplicate = [cfg, ...cfg.relays].some((r) => r.server !== original && r.server.toLowerCase() === server.toLowerCase());
  const addressOk = validServer(address) && !duplicate;
  const fp = normalizeFingerprint(fingerprint);
  const changed = server !== original || fp !== previous?.fingerprint || name.trim() !== previous?.name;
  const isDefault = server === cfg.defaultServer && fp === cfg.defaultFingerprint;
  // 没有固定指纹、还是这个服务器时，给看第一次连接时记住的证书（可以和服务器日志对一下，一键固定）
  const remembered = !fp && server === original ? previous?.remembered : null;
  const canSave = addressOk && fp !== null && changed && !busy;

  const save = async (remove = false) => {
    if (store.get().savingServers || (!remove && !canSave)) return;
    store.setSavingServers(true);
    setError(null);
    try {
      if (remove) {
        onSaved(await settings.setRelays(cfg.relays.filter((r) => r.server !== original)));
      } else if (fp !== null && primary) {
        onSaved(await settings.set(server, fp));
      } else if (fp !== null) {
        const entry: Relay = { server, name: name.trim(), fingerprint: fp };
        const list = original ? cfg.relays.map((r) => r.server === original ? entry : r) : [...cfg.relays, entry];
        const select = !original || store.get().selectedServer === original;
        onSaved(await settings.setRelays(list), select ? server : undefined);
      }
    } catch (e) {
      setError(toProblem(e));
    } finally {
      store.setSavingServers(false);
    }
  };

  return (
    <form
      className="form"
      method="post"
      aria-label={t(original ? "server.edit" : "server.add")}
      onSubmit={(e) => {
        e.preventDefault();
        if (!removing) void save();
      }}
    >
      <h3 className="row-title">{t(primary ? "server.primary" : original ? "server.editExtra" : "server.add")}</h3>
      {!primary && <div className="field">
        <label className="field-label" htmlFor={nameId}>{t("server.name")}</label>
        <input id={nameId} name="name" className="text-input" value={name} maxLength={60}
          autoComplete="off" autoFocus disabled={busy} onChange={(e) => setName(e.target.value)} />
      </div>}
      <div className="field">
        <label className="field-label" htmlFor={addressId}>
          {t("server.address")}
        </label>
        <input
          id={addressId}
          name="server"
          required
          maxLength={512}
          aria-invalid={!!address.trim() && !addressOk}
          aria-describedby={address.trim() && !addressOk ? `${addressId}-error` : undefined}
          className={`text-input mono ${address.trim() && !addressOk ? "invalid" : ""}`}
          value={address}
          placeholder={cfg.defaultServer}
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="off"
          autoFocus={primary}
          disabled={busy}
          onChange={(e) => setAddress(e.target.value)}
        />
        {address.trim() && !addressOk && <div id={`${addressId}-error`} className="field-error">{t(duplicate ? "server.duplicate" : "server.invalidAddress")}</div>}
      </div>

      <div className="field">
        <label className="field-label" htmlFor={fpId}>
          <span>
            {t("server.fingerprint")} <span className="field-optional">{t("server.optional")}</span>
          </span>
        </label>
        <textarea
          id={fpId}
          name="fingerprint"
          aria-invalid={fp === null}
          aria-describedby={`${fpId}-hint`}
          className={`text-input mono ${fp === null ? "invalid" : ""}`}
          rows={2}
          value={fingerprint}
          placeholder={t("server.fingerprintPlaceholder")}
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="off"
          disabled={busy}
          onChange={(e) => setFingerprint(e.target.value)}
          // 指纹里没有换行：回车和地址栏一样是保存
          onKeyDown={(e) => {
            if (!removing && e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && e.nativeEvent.keyCode !== 229) {
              e.preventDefault();
              void save();
            }
          }}
        />
        {fp === null ? (
          <div id={`${fpId}-hint`} className="field-error">{t("server.invalidFingerprint")}</div>
        ) : (
          <div id={`${fpId}-hint`} className="field-hint">{t(fp ? "server.pinnedHint" : "server.unpinnedEditHint")}</div>
        )}
        {remembered && (
          <div className="remembered">
            <div className="remembered-head">
              <span>{t("server.remembered")}</span>
              <button type="button" className="text-btn" disabled={busy} onClick={() => setFingerprint(remembered)}>
                {t("server.pinRemembered")}
              </button>
            </div>
            <div className="mono">{remembered}</div>
          </div>
        )}
      </div>

      {primary && <div className="field-hint">{t("server.applyHint")}</div>}
      {removing && <div className="alert warn" role="alert">{t("server.removeHint", { server: original })}</div>}

      {error && (
        <div className="alert bad" role="alert">
          <IconWarn size={16} />
          <span className="alert-text">{problemText(error)}</span>
        </div>
      )}

      <div className="form-actions">
        {primary && !isDefault && (
          <button
            type="button"
            className="text-btn"
            title={t("server.useDefaultHint")}
            disabled={busy}
            onClick={() => {
              setAddress(cfg.defaultServer);
              setFingerprint(cfg.defaultFingerprint);
            }}
          >
            {t("server.useDefault")}
          </button>
        )}
        {!primary && original && !removing && <button type="button" className="danger-ghost" disabled={busy}
          onClick={() => setRemoving(true)}>{t("server.remove")}</button>}
        <span className="spacer" />
        <button type="button" className="ghost-btn" disabled={busy} onClick={() => removing ? setRemoving(false) : onCancel()}>
          {t("confirm.cancel")}
        </button>
        {removing ? <button type="button" className="danger-btn" disabled={busy}
          onClick={() => void save(true)}>{t("server.remove")}</button> : <button type="submit" className="primary-btn" disabled={!canSave}>
          {busy && <span className="spinner tiny" />}
          {t("server.save")}
        </button>}
      </div>
    </form>
  );
}

// ───────────────────────── 更新 ─────────────────────────

const CHANNELS: UpdateChannel[] = ["stable", "prerelease"];

/**
 * 自动更新（桌面版，有更新源的构建才有）：现在怎么样、一个按钮（检查 / 更新 / 重试）、更新通道、自动检查。
 * 检查、下载、安装都在 Rust 里，这里只显示和转达
 */
function UpdatesPage({ u }: { u: UpdateStatus }) {
  const t = useT();
  const updates = api.updates!;
  const release = "release" in u ? u.release : null;
  const pct = u.state === "downloading" && u.total > 0 ? Math.min(100, Math.floor((u.received * 100) / u.total)) : 0;
  const showRestartHint = u.canInstall && (u.state === "available" || (u.state === "failed" && release));
  return (
    <>
      <h1 className="page-title">{t("settings.updates")}</h1>
      <Group>
        <div className="row stack">
          <div className="update-head">
            <div className="row-text">
              <div className={`update-state ${u.state}`} role={u.state === "failed" ? "alert" : undefined}>
                {updateStateText(u)}
                {release?.prerelease && <span className="badge warn">{t("update.prereleaseBadge")}</span>}
              </div>
              <div className="row-desc">{t("about.desktop", { version: u.current })}</div>
            </div>
            <UpdateButton u={u} />
          </div>
          {u.state === "downloading" && (
            <div className="progress" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100}>
              <div style={{ width: `${pct}%` }} />
            </div>
          )}
          {release && (
            <button className="text-btn left" onClick={() => void updates.openPage()}>
              {t("update.notes")}
            </button>
          )}
          {showRestartHint && <div className="row-desc">{t("update.restartHint")}</div>}
          {!u.canInstall && release && <div className="row-desc">{t("update.manualHint")}</div>}
        </div>
      </Group>
      <Group title={t("update.channel")} foot={t(`update.channelHint.${u.channel}` as const)}>
        <Row title={t("update.channel")}>
          <div className="segmented" role="group" aria-label={t("update.channel")}>
            {CHANNELS.map((c) => (
              <button
                key={c}
                className={u.channel === c ? "active" : ""}
                aria-pressed={u.channel === c}
                onClick={() => void updates.setChannel(c)}
              >
                {t(`update.channel.${c}` as const)}
              </button>
            ))}
          </div>
        </Row>
        <ToggleRow
          title={t("update.auto")}
          desc={t("update.autoHint")}
          checked={u.autoCheck}
          onChange={(on) => void updates.setAutoCheck(on)}
        />
      </Group>
    </>
  );
}

/** 更新现在怎么样了 */
function updateStateText(u: UpdateStatus): string {
  switch (u.state) {
    case "idle":
      return t("update.idle");
    case "checking":
      return t("update.checking");
    case "upToDate":
      return t("update.upToDate");
    case "available":
      return t("update.available", { version: u.release.version });
    case "downloading": {
      const pct = u.total > 0 ? Math.min(100, Math.floor((u.received * 100) / u.total)) : 0;
      return t("update.downloading", { version: u.release.version, pct });
    }
    case "installing":
      return t("update.installing", { version: u.release.version });
    case "failed": {
      const reason = updateProblemText(u.problem);
      return u.release
        ? t("update.failedInstall", { version: u.release.version, reason })
        : t("update.failedCheck", { reason });
    }
  }
}

/** 找到了新版本是"更新"（不能自己装时是"去下载"），没能更新是"重试"，其它时候是"检查更新" */
function UpdateButton({ u }: { u: UpdateStatus }) {
  const t = useT();
  const updates = api.updates;
  if (!updates || u.state === "downloading" || u.state === "installing") return null;
  const release = "release" in u ? u.release : null;
  const manual = !u.canInstall || (u.state === "failed" && u.problem.kind === "noPermission");
  if (release) {
    const label = manual ? t("update.download") : t(u.state === "failed" ? "update.retry" : "update.install");
    return (
      <button className="primary-btn" onClick={() => void updates.install()}>
        <IconDownload size={15} />
        {label}
      </button>
    );
  }
  return (
    <button className="ghost-btn" disabled={u.state === "checking"} onClick={() => void updates.check()}>
      <IconRefresh size={14} className={u.state === "checking" ? "spin" : undefined} />
      <span>{t("update.check")}</span>
    </button>
  );
}

// ───────────────────────── 关于 ─────────────────────────

function AboutPage() {
  const t = useT();
  const app = useStore((s) => s.app);
  const host = useStore((s) => s.host);
  const web = api.kind === "web";
  return (
    <>
      <h1 className="page-title">{t("settings.about")}</h1>
      <div className="about-head">
        <Logo size={52} />
        <div>
          <div className="about-name">Airhand</div>
          <div className="row-desc">{t("about.tagline")}</div>
          <div className="row-desc">{t(web ? "about.web" : "about.desktop", { version: app?.version ?? "—" })}</div>
        </div>
      </div>

      {/* 设置、本机的控制码、我的设备都在这个文件里 */}
      {app?.configPath && (
        <Group title={t("menu.config")} foot={t("menu.configHint")}>
          <div className="row">
            <div className="row-text">
              <div className="path">{breakablePath(app.configPath)}</div>
            </div>
            <div className="row-control">
              <CopyButton text={app.configPath} />
            </div>
          </div>
        </Group>
      )}

      {/* 网页版：浏览器会拦下这些快捷键 */}
      {!web && (
        <Group title={t("menu.shortcuts")} foot={t("menu.shortcutsHint")}>
          <div className="row">
            <div className="keys-grid">
              <Keys keys={["Ctrl", "T"]}>{t("shortcut.newTab")}</Keys>
              <Keys keys={["Ctrl", "W"]}>{t("shortcut.closeTab")}</Keys>
              <Keys keys={["Ctrl", "Tab"]}>{t("shortcut.nextTab")}</Keys>
              <Keys keys={["Ctrl", "1~9"]}>{t("shortcut.nthTab")}</Keys>
              <Keys keys={["Ctrl", "Shift", "T"]}>{t("shortcut.reopen")}</Keys>
              <Keys keys={["Ctrl", ","]}>{t("shortcut.settings")}</Keys>
            </div>
          </div>
        </Group>
      )}

      {!web && api.host && (
        <Group>
          {host?.canUninstall && (
            <Row
              title={
                <span className="row-title-icon">
                  <IconTrash size={15} />
                  {t("about.uninstall")}
                </span>
              }
              desc={t("about.uninstallHint")}
            >
              <button className="ghost-btn small" onClick={() => hostAction({ cmd: "uninstall" })}>
                {t("about.uninstall")}
              </button>
            </Row>
          )}
          <Row
            title={
              <span className="row-title-icon">
                <IconLogOut size={15} />
                {t("about.quit")}
              </span>
            }
            desc={t("about.quitHint")}
          >
            <button className="danger-ghost small" onClick={() => store.setConfirm({ kind: "quit" })}>
              {t("about.quit")}
            </button>
          </Row>
        </Group>
      )}
    </>
  );
}

/** 长路径只在分隔符后面换行，不把文件名从中间断开 */
function breakablePath(path: string): ReactNode[] {
  return path.split(/(?<=[\\/])/).map((part, i) => (
    <span key={i}>
      {part}
      <wbr />
    </span>
  ));
}

function Keys({ keys, children }: { keys: string[]; children: ReactNode }) {
  return (
    <>
      <span className="keys">
        {keys.map((k) => (
          <kbd key={k}>{k}</kbd>
        ))}
      </span>
      <span>{children}</span>
    </>
  );
}
