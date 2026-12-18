// 控制端的音频偏好：远程总音量（0–200%）、通话对方人声（0–200%）、麦克风与播放设备。
// 桌面端由 Rust 建窗时通过 window.__AIRHAND_AUDIO_PREFS__ 注入，修改后经 api.saveAudioPrefs 写入 config.toml；
// 网页端存 localStorage。同时也提供控制端设备枚举（WebView / 浏览器 mediaDevices）。
import { useEffect, useState, useSyncExternalStore } from "react";
import { api, type ControllerAudioPrefs } from "./api";

const STORAGE_KEY = "airhand.audioPrefs";

const DEFAULT_PREFS: ControllerAudioPrefs = {
  volume: 100,
  callVoiceVolume: 100,
  micDevice: null,
  speakerDevice: null,
};

function clampPct(v: unknown, fallback = 100): number {
  const n = typeof v === "number" ? Math.round(v) : Number(v);
  if (!Number.isFinite(n)) return fallback;
  return Math.max(0, Math.min(200, n));
}

function cleanId(v: unknown): string | null {
  if (typeof v !== "string") return null;
  const s = v.trim();
  return s.length > 0 && s.length <= 512 ? s : null;
}

function sanitize(raw: Partial<ControllerAudioPrefs> | null | undefined): ControllerAudioPrefs {
  return {
    volume: clampPct(raw?.volume, 100),
    callVoiceVolume: clampPct(raw?.callVoiceVolume, 100),
    micDevice: cleanId(raw?.micDevice),
    speakerDevice: cleanId(raw?.speakerDevice),
  };
}

function loadInitial(): ControllerAudioPrefs {
  if (typeof window === "undefined") return { ...DEFAULT_PREFS };
  const injected = (window as { __AIRHAND_AUDIO_PREFS__?: Partial<ControllerAudioPrefs> | null })
    .__AIRHAND_AUDIO_PREFS__;
  if (injected && typeof injected === "object") return sanitize(injected);
  try {
    const raw = window.localStorage?.getItem(STORAGE_KEY);
    if (raw) return sanitize(JSON.parse(raw) as Partial<ControllerAudioPrefs>);
  } catch {
    // 忽略无痕/禁用存储异常
  }
  return { ...DEFAULT_PREFS };
}

let current: ControllerAudioPrefs = loadInitial();
const listeners = new Set<() => void>();

export function getAudioPrefs(): ControllerAudioPrefs {
  return current;
}

export function subscribeAudioPrefs(cb: () => void): () => void {
  listeners.add(cb);
  return () => listeners.delete(cb);
}

export function useAudioPrefs(): ControllerAudioPrefs {
  return useSyncExternalStore(subscribeAudioPrefs, getAudioPrefs, getAudioPrefs);
}

/** 更新控制端音频偏好并持久化（桌面端写 config.toml，网页端写 localStorage） */
export function setAudioPrefs(patch: Partial<ControllerAudioPrefs>) {
  const next = sanitize({ ...current, ...patch });
  if (
    next.volume === current.volume &&
    next.callVoiceVolume === current.callVoiceVolume &&
    next.micDevice === current.micDevice &&
    next.speakerDevice === current.speakerDevice
  ) {
    return;
  }
  current = next;
  for (const cb of listeners) cb();
  if (typeof window !== "undefined") {
    if (api.saveAudioPrefs) {
      void api.saveAudioPrefs(next).catch((e) => console.warn("can't save audio prefs", e));
    } else {
      try {
        window.localStorage?.setItem(STORAGE_KEY, JSON.stringify(next));
      } catch {
        // 忽略
      }
    }
  }
}

export interface ControllerDevice {
  id: string;
  label: string;
}

export interface ControllerDeviceList {
  inputs: ControllerDevice[];
  outputs: ControllerDevice[];
  /** 是否支持切换 AudioContext 输出设备（Windows WebView2 / Chromium 支持，macOS WKWebView 可能不支持） */
  canSelectOutput: boolean;
  /** 是否有设备名称尚未授权可见（浏览器在 getUserMedia 授权前 label 为空） */
  labelsHidden: boolean;
}

export function supportsSpeakerSelection(): boolean {
  return (
    typeof AudioContext !== "undefined" &&
    typeof (AudioContext.prototype as { setSinkId?: unknown }).setSinkId === "function"
  );
}

/** 列出控制端可用的麦克风和播放设备 */
export async function listControllerDevices(): Promise<ControllerDeviceList> {
  const canSelectOutput = supportsSpeakerSelection();
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.enumerateDevices) {
    return { inputs: [], outputs: [], canSelectOutput, labelsHidden: false };
  }
  try {
    const raw = await navigator.mediaDevices.enumerateDevices();
    const inputs: ControllerDevice[] = [];
    const outputs: ControllerDevice[] = [];
    const seenIn = new Set<string>();
    const seenOut = new Set<string>();
    let labelsHidden = false;
    for (const d of raw) {
      // "default" / "communications" 是 Chromium 的虚拟占位项，我们自己提供明确的"跟随系统默认"选项
      if (!d.deviceId || d.deviceId === "default" || d.deviceId === "communications") continue;
      if (d.kind === "audioinput") {
        if (seenIn.has(d.deviceId)) continue;
        seenIn.add(d.deviceId);
        if (!d.label) labelsHidden = true;
        inputs.push({ id: d.deviceId, label: d.label || `Microphone ${inputs.length + 1}` });
      } else if (d.kind === "audiooutput") {
        if (seenOut.has(d.deviceId)) continue;
        seenOut.add(d.deviceId);
        if (!d.label) labelsHidden = true;
        outputs.push({ id: d.deviceId, label: d.label || `Speaker ${outputs.length + 1}` });
      }
    }
    return { inputs, outputs, canSelectOutput, labelsHidden };
  } catch {
    return { inputs: [], outputs: [], canSelectOutput, labelsHidden: false };
  }
}

/** 请求一次短暂麦克风权限以便浏览器暴露真实设备名称，随后立刻停止轨道 */
export async function unlockControllerDeviceLabels(): Promise<boolean> {
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.getUserMedia) return false;
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    for (const track of stream.getTracks()) track.stop();
    return true;
  } catch {
    return false;
  }
}

/** React Hook：列举并监听控制端音频设备热插拔 */
export function useControllerDevices(active = true): {
  devices: ControllerDeviceList;
  refresh: () => void;
  unlockLabels: () => Promise<void>;
} {
  const [devices, setDevices] = useState<ControllerDeviceList>(() => ({
    inputs: [],
    outputs: [],
    canSelectOutput: supportsSpeakerSelection(),
    labelsHidden: false,
  }));
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (!active) return;
    let alive = true;
    const load = () => {
      void listControllerDevices().then((list) => {
        if (alive) setDevices(list);
      });
    };
    load();
    const md = typeof navigator !== "undefined" ? navigator.mediaDevices : undefined;
    md?.addEventListener?.("devicechange", load);
    return () => {
      alive = false;
      md?.removeEventListener?.("devicechange", load);
    };
  }, [active, tick]);
  return {
    devices,
    refresh: () => setTick((n) => n + 1),
    unlockLabels: async () => {
      if (await unlockControllerDeviceLabels()) setTick((n) => n + 1);
    },
  };
}
