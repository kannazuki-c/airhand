// 语音通话：工具栏上的通话按钮，和通话时画面左下角的小卡片（计时、开关麦克风、挂断）。
// 卡片和画面是兄弟元素：在它上面点击、按键不会发给对方（远程输入只监听画面本身，见 input.ts）
import { useEffect, useState } from "react";
import { t } from "../lib/i18n";
import type { RemoteSession } from "../lib/session";
import { IconMic, IconMicOff, IconPhone, IconPhoneHangUp, IconShieldCheck } from "./Icons";

/** 通话时长：一小时以内 mm:ss，超过了 h:mm:ss */
export function fmtCallTime(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const sec = total % 60;
  const two = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${two(m)}:${two(sec)}` : `${two(m)}:${two(sec)}`;
}

/** 现在不能发起通话的原因（能发起、正在通话时为 null） */
function callBlocked(s: RemoteSession): string | null {
  if (s.inCall) return null;
  switch (s.callState) {
    case "ready":
      return null;
    case "notAllowed":
      return t("call.notAllowed");
    case "busy":
      return t("call.busy");
    case "failed":
      return t("call.failed", { detail: s.callDetail ?? "—" });
    default:
      // 刚挂断、对方还没回到 ready 的那一下
      return t("call.connecting");
  }
}

/**
 * 工具栏的通话按钮：对方说了能不能通话（新版本、远程桌面）才显示。打不通时不禁用，点了弹出原因
 * （禁用的按钮有的系统上不显示提示，用户不知道为什么点不了）；通话中再点就是挂断
 */
export function CallButton({ s, onBlocked }: { s: RemoteSession; onBlocked: (why: string) => void }) {
  if (s.callState === null || s.callState === "unsupported" || s.mode !== "desktop") return null;
  const blocked = callBlocked(s);
  const label = s.inCall ? t("call.inCall") : blocked ?? t("call.start");
  return (
    <button
      type="button"
      className={`tb-btn icon ${s.inCall ? "on" : ""} ${blocked ? "dim" : ""}`}
      aria-pressed={s.inCall}
      aria-disabled={blocked ? true : undefined}
      title={label}
      aria-label={label}
      onClick={() => {
        if (s.inCall) s.hangUp();
        else if (blocked) onBlocked(blocked);
        else s.startCall();
        s.focus();
      }}
    >
      <IconPhone size={17} />
      {s.inCall && <span className={`tb-dot ${s.callState === "active" ? "" : "warn"}`} />}
    </button>
  );
}

/** 每秒刷新一次（只在计时时） */
function useNow(running: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!running) return;
    setNow(Date.now());
    // 半秒一次：和整秒错开时也不会跳过一秒
    const timer = window.setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, [running]);
  return now;
}

/** 通话中（包括正在接通、对方的设备在重试）：画面左下角的卡片 */
export function CallPanel({ s, name }: { s: RemoteSession; name: string }) {
  const since = s.callSince;
  const now = useNow(since !== null);
  const active = s.callState === "active" && since !== null;
  const muted = s.callMuted;
  const status = active ? t("call.active") : s.callState === "failed" ? t("call.retrying") : t("call.connecting");
  // 本机的麦克风打不开（不允许、没有设备）时说明原因；只是自己关掉的，按钮上看得出来
  const note = s.micError !== null ? t(`mic.local.${s.micError}` as const) : muted && active ? t("call.micOff") : null;
  return (
    <section className="call-panel" aria-label={t("call.title")}>
      <div className="call-head" role="status">
        <span className={`call-dot ${active ? "live" : ""}`} />
        <span className="call-status" title={s.callState === "failed" ? s.callDetail ?? undefined : undefined}>{status}</span>
        {active && <span className="call-timer">{fmtCallTime(now - (since ?? now))}</span>}
      </div>
      <div className="call-peer">
        <span className="call-avatar" aria-hidden>{name.slice(0, 1).toUpperCase()}</span>
        <span className="call-peer-text">
          <span className="call-name" title={name}>{name}</span>
          <span className="call-sub"><IconShieldCheck size={12} />{t("call.encrypted")}</span>
        </span>
      </div>
      {note && <div className="call-note">{note}</div>}
      <div className="call-actions">
        <button
          type="button"
          className={`call-btn ${muted ? "muted" : ""}`}
          aria-pressed={muted}
          onClick={() => {
            s.setCallMuted(!muted);
            s.focus();
          }}
        >
          <span className="call-btn-circle">{muted ? <IconMicOff size={18} /> : <IconMic size={18} />}</span>
          <span className="call-btn-label">{t(muted ? "call.unmuteMic" : "call.muteMic")}</span>
        </button>
        <button
          type="button"
          className="call-btn hangup"
          onClick={() => {
            s.hangUp();
            s.focus();
          }}
        >
          <span className="call-btn-circle"><IconPhoneHangUp size={19} /></span>
          <span className="call-btn-label">{t("call.hangUp")}</span>
        </button>
      </div>
    </section>
  );
}
