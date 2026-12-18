// 被控端独立迷你通话浮窗（index.html#host-call）：
// * 顶部可拖动，支持一键取消置顶和最小化到任务栏；
// * 显示通话状态、计时、对方设备名、对方声音音量条（0–200%）、折叠式录制/播放设备切换、被控端闭麦与挂断。
import { useEffect, useRef, useState } from "react";
import { hostAction } from "../lib/actions";
import { api, type HostAudioDevices, type HostCallPrefs, type HostState } from "../lib/api";
import { setLang, useLang, useT } from "../lib/i18n";
import { fmtCallTime, useNow } from "./CallPanel";
import {
  IconMic,
  IconMicOff,
  IconPhoneHangUp,
  IconPin,
  IconRefresh,
  IconShieldCheck,
  IconSliders,
  IconVolume,
  IconVolumeOff,
  IconWinMinimize,
} from "./Icons";

const EMPTY_DEVICES: HostAudioDevices = { inputs: [], outputs: [] };

export function HostCallView() {
  useLang();
  const t = useT();
  const [host, setHost] = useState<HostState | null>(null);
  const [pinned, setPinned] = useState<boolean>(() => {
    const init = (window as { __AIRHAND_HOST_CALL_PINNED__?: boolean }).__AIRHAND_HOST_CALL_PINNED__;
    return typeof init === "boolean" ? init : true;
  });
  const [showDevices, setShowDevices] = useState(false);
  const [devices, setDevices] = useState<HostAudioDevices>(EMPTY_DEVICES);
  const [localVol, setLocalVol] = useState<number | null>(null);
  const volTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const rootRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const unLang = api.onLangChanged(setLang);
    const unHost = api.host?.onChanged((next) => {
      setHost(next);
    });
    void api.host?.state().then(setHost);
    const noMenu = (e: MouseEvent) => e.preventDefault();
    window.addEventListener("contextmenu", noMenu);
    return () => {
      unLang();
      unHost?.();
      clearTimeout(volTimer.current);
      window.removeEventListener("contextmenu", noMenu);
    };
  }, []);

  const refreshDevices = () => {
    void api.host?.audioDevices().then(setDevices, () => setDevices(EMPTY_DEVICES));
  };

  useEffect(() => {
    if (showDevices) refreshDevices();
  }, [showDevices]);

  // 内容高度变化（展开/收起设备面板、出现错误提示）时平滑同步窗口高度
  useEffect(() => {
    const el = rootRef.current;
    if (!el || !api.host) return;
    const sync = () => {
      const h = el.scrollHeight;
      if (h > 0) void api.host?.callWindow.resize(h);
    };
    sync();
    const ro = new ResizeObserver(sync);
    ro.observe(el);
    return () => ro.disconnect();
  }, [showDevices, host?.call?.micError, host?.call?.speakerError]);

  const call = host?.call ?? null;
  const prefs: HostCallPrefs = host?.callPrefs ?? {
    speakerVolume: 100,
    micDevice: null,
    speakerDevice: null,
  };
  const now = useNow(call !== null);

  // 外部（设置页或主窗口）改了音量时，清空本地拖动缓冲
  useEffect(() => {
    setLocalVol(null);
  }, [prefs.speakerVolume]);

  const volume = localVol ?? prefs.speakerVolume;
  const commitPrefs = (patch: Partial<HostCallPrefs>) => {
    const next: HostCallPrefs = { ...prefs, ...patch };
    hostAction({ cmd: "setCallPrefs", prefs: next });
  };

  const onVolumeInput = (val: number) => {
    setLocalVol(val);
    clearTimeout(volTimer.current);
    volTimer.current = setTimeout(() => {
      commitPrefs({ speakerVolume: val });
    }, 80);
  };

  const togglePin = () => {
    const next = !pinned;
    setPinned(next);
    void api.host?.callWindow.setPin(next);
  };

  const peerName = call?.peerName || t("host.unknownDevice");
  const micMuted = call?.micMuted ?? false;
  const micMissing = prefs.micDevice !== null && !devices.inputs.some((d) => d.id === prefs.micDevice);
  const spkMissing = prefs.speakerDevice !== null && !devices.outputs.some((d) => d.id === prefs.speakerDevice);

  return (
    <div ref={rootRef} className="host-call-window">
      <header className="host-call-bar" data-tauri-drag-region>
        <span className="call-dot live" data-tauri-drag-region />
        <span className="host-call-status" data-tauri-drag-region>{t("call.active")}</span>
        {call && (
          <span className="host-call-timer" data-tauri-drag-region>
            {fmtCallTime(now - call.startedAtMs)}
          </span>
        )}
        <div className="host-call-win-btns">
          <button
            type="button"
            className={`host-call-win-btn ${showDevices ? "on" : ""}`}
            title={t("call.devices")}
            aria-label={t("call.devices")}
            aria-expanded={showDevices}
            onClick={() => setShowDevices((v) => !v)}
          >
            <IconSliders size={13} />
          </button>
          <button
            type="button"
            className={`host-call-win-btn ${pinned ? "on" : ""}`}
            title={t(pinned ? "call.unpin" : "call.pin")}
            aria-label={t(pinned ? "call.unpin" : "call.pin")}
            aria-pressed={pinned}
            onClick={togglePin}
          >
            <IconPin size={13} />
          </button>
          <button
            type="button"
            className="host-call-win-btn"
            title={t("call.minimize")}
            aria-label={t("call.minimize")}
            onClick={() => void api.host?.callWindow.minimize()}
          >
            <IconWinMinimize />
          </button>
        </div>
      </header>

      <div className="host-call-body">
        <div className="call-peer">
          <span className="call-avatar" aria-hidden>{peerName.slice(0, 1).toUpperCase()}</span>
          <span className="call-peer-text">
            <span className="call-name" title={peerName}>{peerName}</span>
            <span className="call-sub"><IconShieldCheck size={12} />{t("call.encrypted")}</span>
          </span>
        </div>

        <div className="call-sliders">
          <label className="call-slider-row">
            <span className="call-slider-head">
              <span className="call-slider-label">
                {volume === 0 ? <IconVolumeOff size={12} /> : <IconVolume size={12} />}
                {t("call.speakerVolume")}
              </span>
              <span className="call-slider-val">{volume}%</span>
            </span>
            <input
              type="range"
              className="call-range"
              min={0}
              max={200}
              step={5}
              value={volume}
              aria-label={t("call.speakerVolume")}
              onChange={(e) => onVolumeInput(Number(e.target.value))}
            />
          </label>
        </div>

        {showDevices && (
          <div className="call-devices">
            <div className="call-devices-head">
              <span>{t("call.devices")}</span>
              <button
                type="button"
                className="call-mini-icon"
                title={t("call.deviceRefresh")}
                aria-label={t("call.deviceRefresh")}
                onClick={refreshDevices}
              >
                <IconRefresh size={12} />
              </button>
            </div>
            <label className="call-device-field">
              <span>{t("call.micDevice")}</span>
              <select
                className="call-select"
                value={prefs.micDevice ?? ""}
                onChange={(e) => commitPrefs({ micDevice: e.target.value || null })}
              >
                <option value="">{t("call.defaultDevice")}</option>
                {micMissing && <option value={prefs.micDevice!}>{t("call.deviceMissing")}</option>}
                {devices.inputs.map((d) => (
                  <option key={d.id} value={d.id}>{d.name}</option>
                ))}
              </select>
            </label>
            <label className="call-device-field">
              <span>{t("call.speakerDevice")}</span>
              <select
                className="call-select"
                value={prefs.speakerDevice ?? ""}
                onChange={(e) => commitPrefs({ speakerDevice: e.target.value || null })}
              >
                <option value="">{t("call.defaultDevice")}</option>
                {spkMissing && <option value={prefs.speakerDevice!}>{t("call.deviceMissing")}</option>}
                {devices.outputs.map((d) => (
                  <option key={d.id} value={d.id}>{d.name}</option>
                ))}
              </select>
            </label>
          </div>
        )}

        {call?.speakerError && (
          <div className="call-note">{t("call.hostSpeakerError", { detail: call.speakerError })}</div>
        )}
        {call?.micError && (
          <div className="call-note">{t("call.hostMicError", { detail: call.micError })}</div>
        )}
        {!call?.micError && micMuted && <div className="call-note">{t("call.micOff")}</div>}

        <div className="call-actions">
          <button
            type="button"
            className={`call-btn ${micMuted ? "muted" : ""}`}
            aria-pressed={micMuted}
            onClick={() => hostAction({ cmd: "setCallMicMuted", muted: !micMuted })}
          >
            <span className="call-btn-circle">{micMuted ? <IconMicOff size={18} /> : <IconMic size={18} />}</span>
            <span className="call-btn-label">{t(micMuted ? "call.unmuteMic" : "call.muteMic")}</span>
          </button>
          <button
            type="button"
            className="call-btn hangup"
            onClick={() => hostAction({ cmd: "hangUpCall" })}
          >
            <span className="call-btn-circle"><IconPhoneHangUp size={19} /></span>
            <span className="call-btn-label">{t("call.hangUp")}</span>
          </button>
        </div>
      </div>
    </div>
  );
}
