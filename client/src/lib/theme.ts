// 界面的外观：跟随系统（默认）/ 浅色 / 深色。
//
// 颜色都是 styles.css 里的变量，<html data-theme="light|dark"> 决定用哪一套：跟随系统时是系统现在的（系统换了马上跟着换）。
// <meta name="color-scheme"> 让滚动条、输入框这些浏览器自己画的部分也跟着变（styles.css 把它映射到 color-scheme）。
// 整个界面都是脚本画的，没有脚本时什么也不显示，所以由脚本决定用哪一套颜色不会有"脚本没加载时颜色不对"的问题。
//
// 选的外观：桌面版记在 config.toml（Rust 端，打开窗口时注入 window.__AIRHAND_THEME__，见 api.setTheme），
// 网页版记在浏览器的 localStorage。
import { useSyncExternalStore } from "react";

export type ThemePref = "system" | "light" | "dark";
export type Theme = "light" | "dark";
export const THEMES: ThemePref[] = ["system", "light", "dark"];

/** 网页版记在 localStorage 里的键 */
export const THEME_KEY = "airhand.theme";

const media = globalThis.matchMedia?.("(prefers-color-scheme: dark)");

const isPref = (v: unknown): v is ThemePref => v === "system" || v === "light" || v === "dark";

function initial(): ThemePref {
  const injected = (globalThis as { __AIRHAND_THEME__?: unknown }).__AIRHAND_THEME__;
  if (isPref(injected)) return injected;
  try {
    const saved = globalThis.localStorage?.getItem(THEME_KEY);
    if (isPref(saved)) return saved;
  } catch {
    // 浏览器不让用存储：跟随系统
  }
  return "system";
}

let pref: ThemePref = initial();
const listeners = new Set<() => void>();

/** 系统现在是不是深色 */
export const systemTheme = (): Theme => (media?.matches ? "dark" : "light");

/** 现在实际用的 */
export const resolvedTheme = (): Theme => (pref === "system" ? systemTheme() : pref);

export const getThemePref = () => pref;

function apply() {
  if (typeof document === "undefined") return;
  document.documentElement.dataset.theme = resolvedTheme();
  document.querySelector('meta[name="color-scheme"]')?.setAttribute("content", pref === "system" ? "light dark" : pref);
}

function notify() {
  for (const l of listeners) l();
}

apply();
media?.addEventListener("change", () => {
  apply();
  notify();
});

/** 只切换界面（记下来请用 api.setTheme） */
export function setThemePref(next: ThemePref) {
  if (next === pref) return;
  pref = next;
  apply();
  notify();
}

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => void listeners.delete(fn);
}

/** 选的外观（跟随系统 / 浅色 / 深色） */
export function useThemePref(): ThemePref {
  return useSyncExternalStore(subscribe, getThemePref);
}

/** 现在实际用的（跟随系统时是系统现在的） */
export function useResolvedTheme(): Theme {
  return useSyncExternalStore(subscribe, resolvedTheme);
}

// ───────────────────────── 主题色 ─────────────────────────
//
// 底色始终是中性的灰阶；主题色只给主按钮、选中项、开关和键盘焦点用，状态色（绿、橙、红）不跟着变。
// "none" = 不用主题色：主按钮是黑白反色。其他值是 #rrggbb，深色主题下自动提亮一些，按钮上的字按亮度选黑或白。
// 默认用蓝色，和图标、0.4.7 的主色一致；想要纯黑白可以在设置里选"黑白"，也可以把 DEFAULT_ACCENT 改成 "none"。
//
// 样稿：选择记在 localStorage（桌面版之后应和外观一样记进 config.toml，打开窗口时注入 __AIRHAND_ACCENT__）。

export type AccentPref = "none" | `#${string}`;

export type AccentId = "none" | "blue" | "indigo" | "violet" | "pink" | "red" | "orange" | "green" | "teal";

/** 预设的主题色（Tailwind 600 一档，浅色背景上对比度够） */
export const ACCENTS: { id: AccentId; color: AccentPref }[] = [
  { id: "none", color: "none" },
  { id: "blue", color: "#2563eb" },
  { id: "indigo", color: "#4f46e5" },
  { id: "violet", color: "#7c3aed" },
  { id: "pink", color: "#db2777" },
  { id: "red", color: "#dc2626" },
  { id: "orange", color: "#ea580c" },
  { id: "green", color: "#16a34a" },
  { id: "teal", color: "#0d9488" },
];

export const ACCENT_KEY = "airhand.accent";

/** 没选过主题色时用的（品牌色） */
export const DEFAULT_ACCENT: AccentPref = "#2563eb";

const isAccent = (v: unknown): v is AccentPref => v === "none" || (typeof v === "string" && /^#[0-9a-f]{6}$/i.test(v));

function initialAccent(): AccentPref {
  const injected = (globalThis as { __AIRHAND_ACCENT__?: unknown }).__AIRHAND_ACCENT__;
  if (isAccent(injected)) return injected;
  try {
    const saved = globalThis.localStorage?.getItem(ACCENT_KEY);
    if (isAccent(saved)) return saved;
  } catch {
    // 不让用存储：用默认主题色
  }
  return DEFAULT_ACCENT;
}

let accent: AccentPref = initialAccent();

const rgb = (hex: string) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
const toHex = (c: number[]) => `#${c.map((v) => Math.round(v).toString(16).padStart(2, "0")).join("")}`;
/** 和白色按比例混合（深色主题下提亮） */
const lighten = (hex: string, k: number) => toHex(rgb(hex).map((v) => v + (255 - v) * k));
/** WCAG 相对亮度 */
function luminance(hex: string) {
  const [r, g, b] = rgb(hex).map((v) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
/** 按钮上的字：和白字、黑字比，选对比度高的那个 */
const onColor = (hex: string) => {
  const l = luminance(hex);
  return (1.05 / (l + 0.05) >= (l + 0.05) / 0.05) ? "#ffffff" : "#18181b";
};

function applyAccent() {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (accent === "none") {
    delete root.dataset.accent;
    for (const v of ["--accent-l", "--accent-l-on", "--accent-d", "--accent-d-on"]) root.style.removeProperty(v);
    return;
  }
  const dark = lighten(accent, 0.18);
  root.style.setProperty("--accent-l", accent);
  root.style.setProperty("--accent-l-on", onColor(accent));
  root.style.setProperty("--accent-d", dark);
  root.style.setProperty("--accent-d-on", onColor(dark));
  root.dataset.accent = "";
}

applyAccent();

export const getAccentPref = () => accent;

/** 切换并记下主题色 */
export function setAccentPref(next: AccentPref) {
  if (next === accent || !isAccent(next)) return;
  accent = next;
  applyAccent();
  try {
    globalThis.localStorage?.setItem(ACCENT_KEY, next);
  } catch {
    // 记不下来也照样切换
  }
  notify();
}

export function useAccentPref(): AccentPref {
  return useSyncExternalStore(subscribe, getAccentPref);
}

// ───────────────────────── 首页背景 ─────────────────────────
//
// plain：纯色底（默认）。waves：波浪（components/waves.svg 当遮罩）、glow：两团光晕，都用主题色染色，
// 没选主题色时是单色的灰。<html data-backdrop> 决定用哪种（home.css）。同样先记在 localStorage。

export type BackdropPref = "plain" | "waves" | "glow";
export const BACKDROPS: BackdropPref[] = ["plain", "waves", "glow"];
export const BACKDROP_KEY = "airhand.backdrop";

const isBackdrop = (v: unknown): v is BackdropPref => v === "plain" || v === "waves" || v === "glow";

function initialBackdrop(): BackdropPref {
  const injected = (globalThis as { __AIRHAND_BACKDROP__?: unknown }).__AIRHAND_BACKDROP__;
  if (isBackdrop(injected)) return injected;
  try {
    const saved = globalThis.localStorage?.getItem(BACKDROP_KEY);
    if (isBackdrop(saved)) return saved;
  } catch {
    // 不让用存储：纯色
  }
  return "plain";
}

let backdrop: BackdropPref = initialBackdrop();

function applyBackdrop() {
  if (typeof document === "undefined") return;
  document.documentElement.dataset.backdrop = backdrop;
}

applyBackdrop();

export const getBackdropPref = () => backdrop;

export function setBackdropPref(next: BackdropPref) {
  if (next === backdrop || !isBackdrop(next)) return;
  backdrop = next;
  applyBackdrop();
  try {
    globalThis.localStorage?.setItem(BACKDROP_KEY, next);
  } catch {
    // 记不下来也照样切换
  }
  notify();
}

export function useBackdropPref(): BackdropPref {
  return useSyncExternalStore(subscribe, getBackdropPref);
}
