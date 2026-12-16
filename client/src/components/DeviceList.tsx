import { useEffect, useRef, useState } from "react";
import { forgetDevice, openSession, openTerminal, renameDevice, restoreDevice } from "../lib/actions";
import { api, type SavedDevice } from "../lib/api";
import { bestCodec } from "../lib/codec";
import { deviceTitle, fmtCode, matchDevice, relativeTime } from "../lib/devices";
import { getLang, useT } from "../lib/i18n";
import { sessionStateText } from "../lib/messages";
import { matchPreset, presetName, presetSettings } from "../lib/presets";
import type { DesktopMode, RemoteSession } from "../lib/session";
import { isDesktop, selectedRelay, useSession, useStore } from "../lib/store";
import devicesIllustration from "./devices.svg";
import { IconAppWindow, IconExtension, IconEye, IconHistory, IconMonitor, IconPencil, IconSearch, IconTerminal, IconTrash } from "./Icons";
import { OsIcon } from "./OsIcons";

/** 超过这么多台设备才显示搜索框 */
const SEARCH_FROM = 6;

/** 网页版的列表只在本次访问中有效；不为显示历史额外存储设备数据。 */
export function DeviceList() {
  const t = useT();
  const relay = useStore(selectedRelay);
  const devices = useStore((s) => s.devices).filter((d) => d.server === relay.server);
  const saved = useStore((s) => s.devicesSaved);
  const sessions = useStore((s) => s.sessions);
  const disabled = useStore((s) => s.draft.busy || s.savingServers) || relay.status.state !== "connected";
  const preset = useStore((s) => s.draft.preset);
  const mode = useStore((s) => s.draft.mode === "terminal" ? "desktop" : s.draft.mode);
  const codec = bestCodec(useStore((s) => s.decoders));
  const [query, setQuery] = useState("");
  const [removed, setRemoved] = useState<SavedDevice | null>(null);
  const search = useRef<HTMLInputElement>(null);
  const web = api.kind === "web";
  const open = new Map(sessions.filter(isDesktop).filter((s) => s.server === relay.server && s.mode === mode).map((s) => [s.code, s]));
  const shown = devices.filter((d) => matchDevice(d, query));

  useEffect(() => {
    if (!removed) return;
    const timer = window.setTimeout(() => setRemoved(null), 6000);
    return () => clearTimeout(timer);
  }, [removed]);

  return (
    <section className="card devices" aria-labelledby="devices-title">
      <header className="card-head">
        {/* 和上面两张卡片一样不带图标；数量是灰色的小标签 */}
        <h2 id="devices-title" className="card-title">
          {t(web ? "devices.recent" : "devices.title")}
          {devices.length > 0 && <span className="count">{devices.length}</span>}
        </h2>
        {/* 设备不多时一眼就能看完，搜索框到超过 6 台（或者正在搜索）时才出现 */}
        {(devices.length > SEARCH_FROM || query) && (
          <search className="device-search">
            <IconSearch size={16} />
            <input type="search" name="devices" ref={search} value={query} autoComplete="off" spellCheck={false}
              placeholder={t("devices.search")} aria-label={t("devices.search")}
              onChange={(e) => setQuery(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape" && !e.nativeEvent.isComposing) setQuery("");
              }} />
          </search>
        )}
      </header>
      {removed?.server === relay.server && (
        <div className="undo-bar" role="status">
          <span className="ellipsis">{t("devices.removed", { name: deviceTitle(removed) })}</span>
          <button className="text-btn" onClick={() => {
            restoreDevice(removed);
            setRemoved(null);
          }}>{t("devices.undo")}</button>
        </div>
      )}
      {shown.length > 0 ? (
        <ul className="device-grid" role="list">
          {shown.map((d) => (
            <DeviceItem key={`${d.server}/${d.code}`} device={d} session={mode === "application" ? undefined : open.get(d.code)} disabled={disabled}
              mode={mode}
              onOpen={() => void openSession(d.code, d.quality ?? presetSettings(preset, codec), { mode })}
              onApp={() => void openSession(d.code, d.quality ?? presetSettings(preset, codec), { mode: "application" })}
              onForget={() => {
                forgetDevice(d);
                setRemoved(d);
              }} />
          ))}
        </ul>
      ) : query ? (
        <div className="devices-empty">
          <p>{t("devices.noMatch")}</p>
          <button className="text-btn" onClick={() => {
            setQuery("");
            search.current?.focus();
          }}>{t("devices.clearSearch")}</button>
        </div>
      ) : (
        <div className="devices-empty">
          <img src={devicesIllustration} width="252" height="158" alt="" />
          <div>
            <h3>{t("devices.none")}</h3>
            {saved && <p>{t("devices.empty")}</p>}
          </div>
        </div>
      )}
      {!saved && <p className="card-foot"><IconHistory size={16} />{t("devices.hintWeb")}</p>}
    </section>
  );
}

function DeviceItem({ device, session, disabled, mode, onOpen, onApp, onForget }: {
  device: SavedDevice;
  session?: RemoteSession;
  disabled: boolean;
  mode: DesktopMode;
  onOpen: () => void;
  onApp: () => void;
  onForget: () => void;
}) {
  const t = useT();
  useSession(session);
  const [editing, setEditing] = useState(false);
  const title = deviceTitle(device);
  const action = mode === "application" ? t("apps.choose") : mode === "desktop" ? "" : t(`connect.${mode}`);
  const Icon = mode === "application" ? IconAppWindow : mode === "viewOnly" ? IconEye : mode === "extension" ? IconExtension : IconMonitor;
  const preset = device.quality && matchPreset(device.quality);
  const status = session
    ? session.state === "live" ? t("devices.open") : sessionStateText(session)
    : relativeTime(device.lastUsed, Date.now(), getLang() === "zh" ? "zh-CN" : "en");
  const quality = device.quality && (preset ? presetName(preset) : t("connect.customQuality"));
  // 悬停提示：每项一行、带标签；行上只放名字和时间（或会话状态），其余的在这里看
  const detail = [
    action,
    device.name !== title && t("devices.tip.name") + device.name,
    device.os && t("devices.tip.os") + device.os,
    t("devices.tip.code") + fmtCode(device.code),
    status && t(session ? "devices.tip.status" : "devices.tip.lastUsed") + status,
    quality && t("devices.tip.quality") + quality,
  ].filter(Boolean).join("\n");
  const meta = (
    <span className="device-sub">
      {session && <span className={`dot ${session.state}`} />}
      {status && <span className="ellipsis">{status}</span>}
    </span>
  );
  return (
    <li className={`device-item ${session ? "open" : ""}`}>
      {editing ? (
        <div className="device-meta">
          <input className="device-rename" autoFocus defaultValue={title} maxLength={60} aria-label={t("devices.rename")}
            onFocus={(e) => e.currentTarget.select()}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
              if (e.key === "Escape") e.currentTarget.value = title;
              if (e.key === "Escape" || e.key === "Enter") {
                e.preventDefault();
                e.currentTarget.blur();
              }
            }}
            onBlur={(e) => {
              if (e.currentTarget.value !== title) renameDevice(device, e.currentTarget.value);
              setEditing(false);
            }} />
          {meta}
        </div>
      ) : (
        <>
          <button className="device-open" title={detail}
            disabled={disabled && !session} onClick={onOpen}>
            <span className="avatar">
              <OsIcon os={device.os} size={19} />
              {mode !== "desktop" && <span className="avatar-badge"><Icon size={11} /></span>}
            </span>
            <span className="device-meta">
              {action && <span className="visually-hidden">{action} </span>}
              <span className="device-name ellipsis">{title}</span>
              {meta}
            </span>
          </button>
          <div className="device-actions">
            {mode === "desktop" && /windows/i.test(device.os) && (
              <button className="icon-btn" title={t("apps.choose")} aria-label={`${t("apps.choose")} ${title}`}
                disabled={disabled} onClick={onApp}><IconAppWindow size={17} /></button>
            )}
            {mode !== "viewOnly" && <button className="icon-btn" title={t("devices.terminal")} aria-label={`${t("devices.terminal")} ${title}`}
              disabled={disabled} onClick={() => void openTerminal(device.code)}><IconTerminal size={16} /></button>}
            <button className="icon-btn" title={t("devices.rename")} aria-label={`${t("devices.rename")} ${title}`}
              onClick={() => setEditing(true)}><IconPencil size={15} /></button>
            <button className="icon-btn" title={t("devices.forget")} aria-label={`${t("devices.forget")} ${title}`}
              onClick={onForget}><IconTrash size={16} /></button>
          </div>
        </>
      )}
    </li>
  );
}
