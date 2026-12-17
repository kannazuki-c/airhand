// 一个表单、一个提交入口。切换标签时保留草稿，切换目标时绝不复用上一台设备的配对码。
import { useEffect, useRef, useState } from "react";
import { cancelConnect, openSession, openTerminal, resetDraft } from "../lib/actions";
import { watchLocalScreen } from "../lib/local-screen";
import { api } from "../lib/api";
import { bestCodec } from "../lib/codec";
import {
  codeDigits, extensionResolution, followsScreen, ORIENTATIONS, oriented, pasteCodes, requestsPairing,
  resolutionPresets, screenResolution, validControlCode, validPairing, type Orientation, type ResolutionDraft,
} from "../lib/connection-form";
import { deviceTitle } from "../lib/devices";
import { useT, type MsgKey } from "../lib/i18n";
import { problemText } from "../lib/messages";
import { CODEC_LABEL, PRESETS, presetDesc, presetName, presetSettings } from "../lib/presets";
import { selectedRelay, store, useStore } from "../lib/store";
import { IconAppWindow, IconArrowRight, IconClipboard, IconClose, IconExtension, IconEye, IconInfo, IconMonitor, IconTerminal, IconWarn } from "./Icons";

const MODES = [
  ["desktop", IconMonitor], ["viewOnly", IconEye], ["extension", IconExtension], ["application", IconAppWindow], ["terminal", IconTerminal],
] as const;

function ResolutionFields() {
  const t = useT();
  const { resolution, resolutionError, busy } = useStore((s) => s.draft);
  const [screen, setScreen] = useState(screenResolution);
  const fields = useRef<HTMLDivElement>(null);
  useEffect(() => watchLocalScreen(setScreen), []);
  useEffect(() => {
    const root = fields.current;
    if (!root || !resolutionError) return;
    const target = root.querySelector<HTMLInputElement>("input:invalid")
      ?? root.querySelector<HTMLInputElement>("input[type=number]")
      ?? root.querySelector<HTMLInputElement>("input[value=custom]");
    target?.focus();
  }, [resolutionError]);
  const change = (patch: Partial<ResolutionDraft>) =>
    store.patchDraft({ resolution: { ...resolution, ...patch }, resolutionError: false });
  const presets = resolutionPresets(screen);
  const size = extensionResolution(resolution, screen);
  const follow = followsScreen(resolution);
  const orientation = follow ? "follow" : size && (size.width > size.height ? "landscape" : "portrait");
  const custom = (s: typeof screen) => ({ width: String(s.width), height: String(s.height) });
  const values = follow && size ? custom(size) : resolution;
  const chooseOrientation = (mode: Orientation) => {
    if (resolution.local) change({ landscape: mode === "follow" ? undefined : mode === "landscape" });
    else if (mode === "follow") change({ followCustom: true });
    else if (size) change({ followCustom: false, ...custom(oriented(size, mode === "landscape")) });
  };
  return (
    <div className="field" ref={fields}>
      <div className="field-label">
        <span id="resolution-title">{t("extension.resolution")}</span>
        {size && <span className="codec-hint">{size.width} × {size.height} px</span>}
      </div>
      <fieldset className="choices" disabled={busy} aria-describedby={resolutionError ? "resolution-error" : undefined}>
        <legend className="visually-hidden">{t("extension.resolution")}</legend>
        {(["local", "custom"] as const).map((value) => (
          <label key={value}>
            <input type="radio" name="resolution" value={value} checked={resolution.local === (value === "local")}
              onChange={() => change({
                local: value === "local",
                ...(value === "custom" && !resolution.width && !resolution.height && custom(size ?? presets[0] ?? screen)),
              })} />
            <span>{t(`extension.${value}`)}</span>
          </label>
        ))}
      </fieldset>
      {!resolution.local && presets.length > 0 && <>
        <label htmlFor="extension-preset" className="visually-hidden">{t("extension.presets")}</label>
        <select id="extension-preset" className="resolution-presets" name="extension-preset" disabled={busy}
          value={presets.findIndex((p) => p.width === size?.width && p.height === size.height)}
          onChange={(e) => change({ ...custom(presets[Number(e.currentTarget.value)]), followCustom: false })}>
          <option value={-1} disabled>{t("extension.presets")}</option>
          {presets.map((p, i) => (
            <option key={`${p.width}x${p.height}`} value={i}>
              {p.width} × {p.height}
              {p.width !== p.height && ` · ${t(p.width > p.height ? "extension.landscape" : "extension.portrait")}`}
              {Math.max(p.width, p.height) === Math.max(screen.width, screen.height) && ` · ${t("extension.native")}`}
            </option>
          ))}
        </select>
      </>}
      {!resolution.local && (
        <div className="resolution-size">
          {(["width", "height"] as const).map((key) => (
            <label key={key} htmlFor={`extension-${key}`}>
              {t(`extension.${key}`)}
              <input id={`extension-${key}`} name={key} type="number" inputMode="numeric" min={320} max={8192} step={1}
                disabled={busy} required value={values[key]} aria-invalid={resolutionError}
                aria-describedby={resolutionError ? "resolution-error" : undefined}
                onChange={(e) => change({ width: values.width, height: values.height, [key]: e.currentTarget.value, followCustom: false })} />
            </label>
          ))}
        </div>
      )}
      {size && size.width !== size.height && (
        <fieldset className="choices" disabled={busy}>
          <legend className="visually-hidden">{t("extension.orientation")}</legend>
          {ORIENTATIONS.map((mode) => (
            <label key={mode}>
              <input type="radio" name="orientation" value={mode} checked={orientation === mode}
                onChange={() => chooseOrientation(mode)} />
              <span>{t(`extension.${mode}`)}</span>
            </label>
          ))}
        </fieldset>
      )}
      {resolutionError
        ? <p className="field-error" id="resolution-error" role="alert">{t("extension.invalid")}</p>
        : <p className="field-hint">{t("extension.off")}</p>}
    </div>
  );
}

/** 六格输入：光标总在最后，删除、继续输入都接着最后一格 */
function toEnd(input: HTMLInputElement) {
  requestAnimationFrame(() => {
    const n = input.value.length;
    if (input.selectionStart === input.selectionEnd) input.setSelectionRange(n, n);
  });
}

export function ConnectCard() {
  const t = useT();
  const { code, preset, mode, pairing, busy, error } = useStore((s) => s.draft);
  const terminal = mode === "terminal";
  const application = mode === "application";
  const homeFocus = useStore((s) => s.homeFocus);
  const servers = useStore((s) => s.servers);
  const saving = useStore((s) => s.savingServers);
  const relay = useStore(selectedRelay);
  const online = !!relay.server && relay.status.state === "connected";
  const serverProblem = relay.problem;
  const codec = bestCodec(useStore((s) => s.decoders));
  const known = useStore((s) => s.devices.find((d) => d.server === relay.server && d.code === code));
  const codeInput = useRef<HTMLInputElement>(null);
  const pairingInput = useRef<HTMLInputElement>(null);
  const [feedback, setFeedback] = useState<MsgKey | null>(null);
  const [pairingError, setPairingError] = useState(false);
  const [editingPairing, setEditingPairing] = useState(false);
  const pairingProblem = requestsPairing(error?.kind);
  const showPairing = pairingProblem || !!pairing || editingPairing;
  const invalidCode = feedback === "connect.invalid" || error?.kind === "invalidCode";
  const showError = error && error.kind !== "pairingRequired" && !(error.kind === "pairingFailed" && pairing);

  // 只在进入主页、取消或连接失败时聚焦。编辑控制码导致配对栏收起时，不能再选中刚输入的数字。
  useEffect(() => {
    if (busy) {
      setFeedback(null);
      setPairingError(false);
      setEditingPairing(false);
      return;
    }
    const input = pairingInput.current ?? codeInput.current;
    input?.focus();
    input?.select();
  }, [homeFocus, busy]);

  const changeCode = (next: string, nextPairing = "") => {
    setFeedback(null);
    setPairingError(false);
    setEditingPairing(false);
    store.patchDraft({ code: next, pairing: nextPairing, error: null });
  };

  const paste = (text: string, start: number, end: number) => {
    const next = pasteCodes(text, code, start, end);
    if (next) changeCode(next.code, next.pairing);
    else setFeedback("connect.pasteInvalid");
    codeInput.current?.focus();
  };

  const readClipboard = async () => {
    const draft = store.get().draft;
    try {
      const text = await api.localClipboardText();
      // 授权剪贴板期间用户可能已经换了目标或离开主页。
      if (codeInput.current && draft === store.get().draft) paste(text, 0, code.length);
    } catch {
      if (!codeInput.current || draft !== store.get().draft) return;
      setFeedback("connect.pasteDenied");
      codeInput.current?.focus();
    }
  };

  const connect = () => {
    if (busy || saving || !online) return;
    if (feedback === "connect.pasteInvalid") {
      codeInput.current?.select();
      return;
    }
    if (!validControlCode(code)) {
      setFeedback("connect.invalid");
      codeInput.current?.focus();
      return;
    }
    if ((pairingProblem || pairing) && !validPairing(pairing)) {
      setPairingError(true);
      pairingInput.current?.focus();
      return;
    }
    setFeedback(null);
    const options = { pairing: pairing || null };
    if (terminal) void openTerminal(code, options);
    else void openSession(code, presetSettings(preset, codec), { ...options, mode });
  };

  return (
    <section className="card connect-card" aria-labelledby="connect-title">
      <div className="card-heading">
        <span className="card-eyebrow">{t("connect.eyebrow")}</span>
        <h1 className="card-title" id="connect-title">{t("connect.title")}</h1>
      </div>
      <form className="connect-form" method="post" noValidate onSubmit={(e) => {
        e.preventDefault();
        connect();
      }}>
        {servers.length > 1 && (
          <div className="field">
            <div className="field-label">
              <label htmlFor="connect-relay">{t("server.title")}</label>
              <button type="button" className="text-btn" onClick={() => store.openSettings("server")}>{t("server.manage")}</button>
            </div>
            <select className="relay-select" id="connect-relay" name="relay" disabled={busy || saving}
              value={relay.server} onChange={(e) => {
                store.selectServer(e.currentTarget.value);
                setFeedback(null);
                setPairingError(false);
                setEditingPairing(false);
              }}>
              {servers.map((r, i) => (
                <option key={r.server} value={r.server}>
                  {[i === 0 ? t("server.primary") : r.name, r.server].filter(Boolean).join(" · ")}
                </option>
              ))}
            </select>
          </div>
        )}
        <fieldset className="choices modes" disabled={busy}>
          <legend className="visually-hidden">{t("connect.mode")}</legend>
          {MODES.map(([value, Icon]) => (
            <label key={value}>
              <input type="radio" name="mode" value={value} checked={mode === value}
                onChange={() => store.patchDraft({ mode: value, resolutionError: false, ...(!pairingProblem && { error: null }) })} />
              <span><Icon size={18} />{t(`connect.${value}`)}</span>
            </label>
          ))}
        </fieldset>

        <div className="field">
          <div className="field-label">
            <label htmlFor="connect-code">{t("connect.code")}</label>
            {known && <span className="field-known ellipsis">{t("devices.known", { name: deviceTitle(known) })}</span>}
          </div>
          <div className={`code-entry otp ${invalidCode ? "invalid" : ""}`}>
            {/* 六个格子只是显示；真正的输入框透明地盖在上面，粘贴、清空、校验和以前一样 */}
            <div className="otp-field">
              <div className="otp-boxes" aria-hidden>
                {Array.from({ length: 6 }, (_, i) => (
                  <span key={i} className={`otp-box ${i < code.length ? "filled" : ""} ${i === Math.min(code.length, 5) ? "next" : ""}`}>
                    {code[i] ?? ""}
                  </span>
                ))}
              </div>
            <input id="connect-code" ref={codeInput} name="code" type="text" inputMode="numeric" autoComplete="off"
              required maxLength={6} spellCheck={false} enterKeyHint="go" value={code} disabled={busy}
              placeholder={t("connect.placeholder")} aria-invalid={invalidCode}
              onFocus={(e) => toEnd(e.currentTarget)}
              onClick={(e) => toEnd(e.currentTarget)}
              aria-describedby={feedback ? "code-feedback" : showError && !pairingProblem ? "connect-error" : undefined}
              onPaste={(e) => {
                e.preventDefault();
                const { selectionStart, selectionEnd } = e.currentTarget;
                paste(e.clipboardData.getData("text"), selectionStart ?? 0, selectionEnd ?? code.length);
              }}
              onChange={(e) => {
                const next = codeDigits(e.currentTarget.value);
                if (next !== code || feedback) changeCode(next);
              }} />
            </div>
            {code ? (
              <button type="button" className="icon-btn" disabled={busy} title={t("connect.clear")} aria-label={t("connect.clear")}
                onClick={() => {
                  setFeedback(null);
                  setPairingError(false);
                  setEditingPairing(false);
                  resetDraft();
                  codeInput.current?.focus();
                }}><IconClose size={18} /></button>
            ) : (
              <button type="button" className="paste-btn" disabled={busy} onClick={readClipboard}>
                <IconClipboard size={15} />{t("connect.paste")}
              </button>
            )}
          </div>
          {feedback && <p className="field-error" role="alert" id="code-feedback">{t(feedback)}</p>}
        </div>

        {showPairing && (
          <div className="field">
            <label className="field-label" htmlFor="connect-pairing">{t("connect.pairing")}</label>
            <input id="connect-pairing" name="pairing" className="pairing-input" ref={pairingInput} value={pairing}
              required={pairingProblem} inputMode="numeric" autoComplete="off" placeholder="000 000" disabled={busy} enterKeyHint="go"
              aria-invalid={pairingError || (error?.kind === "pairingFailed" && !pairing)}
              aria-describedby={!pairingError && showError && pairingProblem ? "connect-error" : "connect-pairing-hint"}
              onChange={(e) => {
                setEditingPairing(true);
                setPairingError(false);
                store.patchDraft({ pairing: codeDigits(e.currentTarget.value).slice(0, 6) });
              }} />
            {pairingError ? (
              <p className="field-error" id="connect-pairing-hint" role="alert">{t("connect.pairingLength")}</p>
            ) : !showError || !pairingProblem ? (
              <p className="field-hint" id="connect-pairing-hint">{t("connect.pairingHint")}</p>
            ) : null}
          </div>
        )}
        {showError && (
          <div className="alert bad" id="connect-error" role="alert">
            <IconWarn size={16} /><span className="alert-text">{problemText(error)}</span>
          </div>
        )}

        {mode === "extension" && <ResolutionFields />}
        {terminal ? (
          <div className="terminal-explainer"><IconInfo size={17} /><p>{t("connect.terminalTip")}</p></div>
        ) : (
          <div className="field">
            <div className="field-label">
              <span id="quality-title">{t("connect.quality")}</span>
              <span className="codec-hint">{t("connect.prefer", { codec: CODEC_LABEL[codec] })}</span>
            </div>
            <select className="compact-presets" value={preset} disabled={busy} aria-labelledby="quality-title"
              onChange={(e) => {
                const choice = PRESETS.find((p) => p.id === e.currentTarget.value);
                if (choice) store.patchDraft({ preset: choice.id });
              }}>
              {PRESETS.map(({ id }) => <option key={id} value={id}>{presetName(id)}</option>)}
            </select>
            <fieldset className="choices presets" disabled={busy} aria-labelledby="quality-title">
              {PRESETS.map(({ id }) => (
                <label key={id} title={presetDesc(id)}>
                  <input type="radio" name="quality" value={id} checked={preset === id}
                    onChange={() => store.patchDraft({ preset: id })} />
                  <span>{presetName(id)}</span>
                </label>
              ))}
            </fieldset>
            <p className="field-hint">{application ? t("connect.applicationTip") : mode === "viewOnly" ? t("connect.viewOnlyTip") : presetDesc(preset)}</p>
          </div>
        )}

        <div className="card-actions">
          <button type="submit" className={`primary-btn large ${validControlCode(code) ? "ready" : ""}`} disabled={busy || saving || !online}>
            {busy && <span className="spinner" />}
            <span>{t(busy ? "connect.busy" : terminal ? "connect.openTerminal" : application ? "apps.choose" : "connect.go")}</span>
            {!busy && <IconArrowRight size={18} />}
          </button>
          {busy && <button type="button" className="ghost-btn large" onClick={cancelConnect}>{t("connect.cancel")}</button>}
        </div>
        {!online && (
          <div className="server-note" role="status">
            <span>{serverProblem ? `${problemText(serverProblem)} · ${t("server.retrying")}` : t("connect.waitServer")}</span>
            <button type="button" className="text-btn" onClick={() => store.openSettings("server")}>{t("settings.server")}</button>
          </div>
        )}
      </form>
    </section>
  );
}
