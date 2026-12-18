// 桌面端把本机和连接表单并列；控制端没有被控服务，用相同位置展示最近连接。
import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { api, type HostCall, type HostCallPrefs, type HostState } from "../lib/api";
import { fmtCode, hostAction } from "../lib/actions";
import { useT, type MsgKey } from "../lib/i18n";
import { problemText } from "../lib/messages";
import { store, useStore } from "../lib/store";
import { fmtCallTime, useNow } from "./CallPanel";
import { ConnectCard } from "./ConnectCard";
import { DeviceList } from "./DeviceList";
import {
  IconCheck,
  IconCopy,
  IconInfo,
  IconMic,
  IconMicOff,
  IconPhone,
  IconPhoneHangUp,
  IconPopOut,
  IconRefresh,
  IconShieldCheck,
  IconTerminal,
  IconVolume,
  IconVolumeOff,
  IconWarn,
} from "./Icons";
import { OsIcon, osKind } from "./OsIcons";
import { PairingCode } from "./PairingCode";

const LocalTerminals = lazy(() => import("./LocalTerminals"));

export function HomeView() {
  const host = useStore((s) => s.host);
  const showHost = !!api.host && (host === null || host.available);
  return (
    <div className="home">
      <div className={`home-inner ${showHost ? "with-host" : "controller-only"}`}>
        <ConnectCard />
        {showHost && <ThisDevice host={host} />}
        <DeviceList />
      </div>
    </div>
  );
}

type Tone = "good" | "warn" | "bad" | "muted";

function hostStatus(h: HostState | null): { tone: Tone; label: MsgKey } {
  if (!h) return { tone: "muted", label: "host.status.starting" };
  if (h.runtime === "stopped") return { tone: "bad", label: "host.status.stopped" };
  if (h.runtime === "starting") return { tone: "warn", label: "host.status.starting" };
  if (h.runtime === "elsewhere") return { tone: "muted", label: "host.status.elsewhere" };
  if (h.server.state === "connected" && h.code) return { tone: "good", label: "host.status.online" };
  if (h.server.state === "disconnected") return { tone: "bad", label: "host.status.offline" };
  return { tone: "warn", label: "host.status.connecting" };
}

function ThisDevice({ host }: { host: HostState | null }) {
  const t = useT();
  const name = useStore((s) => s.app?.hostname);
  const status = hostStatus(host);
  const running = host?.runtime === "running";
  const [viewing, setViewing] = useState(false);
  const count = host?.terminals.length ?? 0;
  useEffect(() => {
    if (!count) setViewing(false);
  }, [count]);
  return (
    <section className="card host-card" aria-labelledby="host-title">
      {/* 和 0.4.3 一样：上面一行小字"本机"，下面是大字的机器名 */}
      <header className="card-head">
        <div className="card-heading">
          <span className="card-eyebrow">{t("host.title")}</span>
          <h2 id="host-title" className="card-title host-name ellipsis" title={name}>{name || t("common.thisComputer")}</h2>
        </div>
        <div className="host-head-side">
          {/* 正常时标题栏已经显示"在线"，这里只在有问题（停止、连接中、离线……）时才显示 */}
          {status.tone !== "good" && <span className={`status-pill ${status.tone}`}><span className="dot" />{t(status.label)}</span>}
          {running && host.viewOnly != null && (
            <button className="text-btn" onClick={() => store.openSettings("host")}>
              {t(host.viewOnly ? "host.accessView" : "host.accessControl")}
            </button>
          )}
        </div>
      </header>
      {host && <HostAlerts host={host} />}
      {/* 控制码、配对码固定在上面，被控制时正在控制的设备列在下面 */}
      {running && <Codes host={host} />}
      {running && host.controllers.length > 0 && <Controllers host={host} />}
      {running && count > 0 && (
        <>
          <button className="ghost-btn small" onClick={() => setViewing(true)}>
            <IconTerminal size={17} />{t("terminal.viewLocal", { n: count })}
          </button>
          {viewing && (
            <Suspense fallback={<span className="spinner tiny" />}>
              <LocalTerminals terminals={host.terminals} onClose={() => setViewing(false)} />
            </Suspense>
          )}
        </>
      )}
      {running && host.controllers.length === 0 && (
        <p className="card-foot"><IconShieldCheck size={17} />{t("host.share")}</p>
      )}
    </section>
  );
}

/** 要本机的用户处理的问题：服务没运行、在别的用户那里、macOS 没给权限、Windows To Go */
function HostAlerts({ host }: { host: HostState }) {
  const t = useT();
  return (
    <>
      {host.runtime === "stopped" && (
        <div className="alert bad" role="alert">
          <IconWarn size={16} />
          <span className="alert-text">{t("host.stopped")}</span>
          <button className="primary-btn small" onClick={() => hostAction({ cmd: "startService" })}>
            {t("host.startService")}
          </button>
        </div>
      )}
      {host.runtime === "starting" && (
        <div className="alert" role="status">
          <span className="spinner tiny" />
          <span className="alert-text">{t("host.starting")}</span>
        </div>
      )}
      {host.runtime === "elsewhere" && (
        <div className="alert" role="status">
          <IconInfo size={16} />
          <span className="alert-text">{t("host.elsewhere")}</span>
        </div>
      )}
      {host.permissions && (!host.viewOnly || host.permissions.screen) && (
        <div className="alert warn stack" role="alert">
          <div className="alert-title">
            <IconWarn size={16} />
            {t(host.viewOnly ? "host.perm.view" : "host.perm.title")}
          </div>
          {host.permissions.screen && (
            <div className="alert-row">
              <span>{t("host.perm.screen")}</span>
              <button className="ghost-btn small" onClick={() => hostAction({ cmd: "openPermission", pane: "screen" })}>
                {t("host.perm.open")}
              </button>
            </div>
          )}
          {host.permissions.input && !host.viewOnly && (
            <div className="alert-row">
              <span>{t("host.perm.input")}</span>
              <button className="ghost-btn small" onClick={() => hostAction({ cmd: "openPermission", pane: "input" })}>
                {t("host.perm.open")}
              </button>
            </div>
          )}
        </div>
      )}
      {host.windowsToGo && (
        <div className="alert warn">
          <IconWarn size={16} />
          <span className="alert-text">{t("host.windowsToGo")}</span>
        </div>
      )}
    </>
  );
}

function Codes({ host }: { host: HostState }) {
  const t = useT();
  const primary = useStore((st) => st.servers.length > 1 ? st.servers[0].server : null);
  const { code, pairing } = host;
  const [copied, setCopied] = useState<"code" | "pairing" | "failed" | null>(null);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(null), 1800);
    return () => clearTimeout(timer);
  }, [copied]);
  const copy = async (what: "code" | "pairing") => {
    const value = host[what];
    if (!value) return;
    try {
      await navigator.clipboard.writeText(value);
      setCopied(what);
    } catch {
      setCopied("failed");
    }
  };
  return (
    <div className="codes">
      <div className="code-main">
        <div className="code-label">
          <span>{t("host.code")}</span>
          {primary && <span className="field-hint ellipsis" title={primary}>{primary}</span>}
          <button className="icon-btn" title={t("host.newCode")} aria-label={t("host.newCode")} disabled={!code}
            onClick={() => store.setConfirm({ kind: "newCode" })}><IconRefresh size={16} /></button>
        </div>
        <button className="big-code" title={t("host.clickToCopy")} disabled={!code} onClick={() => copy("code")}>
          <span>{code ? fmtCode(code) : "––– –––"}</span>
          <span className="copy-action" aria-label={t("host.copyCode")}>
            {copied === "code" ? <IconCheck size={17} /> : <IconCopy size={17} />}
            {t(copied === "code" ? "common.copied" : "common.copy")}
          </span>
        </button>
        {!code && host.server.state === "disconnected" && <p className="field-error">{problemText(host.server.reason)}</p>}
      </div>
      {host.pairingLocked ? (
        <div className="alert warn" role="alert">
          <IconWarn size={16} />
          <span className="alert-text">{t("host.pairingLocked")}</span>
          <button className="ghost-btn small" onClick={() => hostAction({ cmd: "newPairing" })}>
            {t("host.pairingLockedAction")}
          </button>
        </div>
      ) : pairing && (
        <div className="pairing-row">
          <div className="pairing-text">
            <span className="pairing-title">{t("host.pairing")}</span>
            <span className="field-hint">{t("host.pairingHint")}</span>
          </div>
          <div className="pairing-actions">
            <PairingCode value={pairing} />
            <button className="icon-btn" title={t("host.copyPairing")} aria-label={t("host.copyPairing")} onClick={() => copy("pairing")}>
              {copied === "pairing" ? <IconCheck size={17} /> : <IconCopy size={17} />}
            </button>
            <button className="icon-btn" title={t("host.newPairing")} aria-label={t("host.newPairing")}
              onClick={() => hostAction({ cmd: "newPairing" })}><IconRefresh size={16} /></button>
          </div>
        </div>
      )}
      <span role="status" className={copied === "failed" ? "field-error" : "visually-hidden"}>
        {copied && t(copied === "failed" ? "common.copyFailed" : "common.copied")}
      </span>
    </div>
  );
}

/** 正在控制本机的设备和断开操作，在控制码、配对码下面 */
function Controllers({ host }: { host: HostState }) {
  const t = useT();
  const list = host.controllers;
  const call = host.call ?? null;
  const callPrefs = host.callPrefs ?? { speakerVolume: 100, micDevice: null, speakerDevice: null };
  return (
    <div className="controllers" role="status">
      <div className="controllers-head">
        <span className="dot live-ring" />
        <span className="controllers-title">{t("host.controlledBy", { n: list.length })}</span>
        <button className="danger-ghost small" onClick={() => hostAction({ cmd: "kickAll" })}>
          {t("host.kickAll")}
        </button>
      </div>
      <ul className="controller-list">
        {list.map((c) => {
          const activeCall = call && call.sessionId === c.id ? call : null;
          return (
            <li key={c.id} className={`controller ${activeCall ? "in-call" : ""}`}>
              <div className="controller-row">
                {/* 知道对方系统时显示系统标志（和"我的设备"一样），否则是名字的首字母 */}
                <span className="avatar small" title={c.os || undefined}>
                  {c.os && osKind(c.os) !== "other" ? <OsIcon os={c.os} size={17} /> : (c.name || "?").slice(0, 1).toUpperCase()}
                </span>
                <span className="controller-meta">
                  <span className="controller-name">
                    <span className="ellipsis">{c.name || t("host.unknownDevice")}</span>
                    {activeCall && (
                      <span className="badge call-live">
                        <IconPhone size={11} />
                        {t("call.badge")}
                      </span>
                    )}
                    {c.terminal && <span className="badge">{t("host.viaTerminal")}</span>}
                    {c.application && <span className="badge">{t("connect.application")}</span>}
                    {c.extension && <span className="badge">{t("connect.extension")}</span>}
                    {c.viewOnly && <span className="badge">{t("connect.viewOnly")}</span>}
                  </span>
                  <span className="controller-sub">
                    {c.ip}
                    {c.safety && (
                      <span title={t("host.safetyHint")}>
                        {" · "}
                        {t("host.safety", { code: c.safety })}
                      </span>
                    )}
                  </span>
                </span>
              </div>
              {activeCall && <ControllerCallBar call={activeCall} prefs={callPrefs} />}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** 本机卡片里内嵌的通话控制条（与独立浮窗双向同步） */
function ControllerCallBar({ call, prefs }: { call: HostCall; prefs: HostCallPrefs }) {
  const t = useT();
  const now = useNow(true);
  const [localVol, setLocalVol] = useState<number | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => {
    setLocalVol(null);
  }, [prefs.speakerVolume]);
  useEffect(() => () => clearTimeout(timer.current), []);
  const volume = localVol ?? prefs.speakerVolume;
  const onVolume = (v: number) => {
    setLocalVol(v);
    clearTimeout(timer.current);
    timer.current = setTimeout(() => {
      hostAction({ cmd: "setCallPrefs", prefs: { ...prefs, speakerVolume: v } });
    }, 80);
  };
  return (
    <div className="controller-call">
      <div className="controller-call-top">
        <span className="controller-call-timer">{fmtCallTime(now - call.startedAtMs)}</span>
        <div className="controller-call-vol">
          {volume === 0 ? <IconVolumeOff size={13} /> : <IconVolume size={13} />}
          <input
            type="range"
            className="controller-call-range"
            min={0}
            max={200}
            step={5}
            value={volume}
            aria-label={t("call.speakerVolume")}
            onChange={(e) => onVolume(Number(e.target.value))}
          />
          <span className="controller-call-pct">{volume}%</span>
        </div>
      </div>
      <div className="controller-call-actions">
        <button
          type="button"
          className={`ghost-btn small ${call.micMuted ? "active" : ""}`}
          aria-pressed={call.micMuted}
          onClick={() => hostAction({ cmd: "setCallMicMuted", muted: !call.micMuted })}
        >
          {call.micMuted ? <IconMicOff size={14} /> : <IconMic size={14} />}
          <span>{t(call.micMuted ? "call.unmuteMic" : "call.muteMic")}</span>
        </button>
        <button
          type="button"
          className="ghost-btn small"
          title={t("call.showWindow")}
          onClick={() => hostAction({ cmd: "showCallWindow" })}
        >
          <IconPopOut size={14} />
          <span>{t("call.showWindow")}</span>
        </button>
        <button
          type="button"
          className="danger-ghost small"
          onClick={() => hostAction({ cmd: "hangUpCall" })}
        >
          <IconPhoneHangUp size={14} />
          <span>{t("call.hangUp")}</span>
        </button>
      </div>
      {call.micError && <div className="controller-call-note">{t("call.hostMicError", { detail: call.micError })}</div>}
      {call.speakerError && <div className="controller-call-note">{t("call.hostSpeakerError", { detail: call.speakerError })}</div>}
    </div>
  );
}
