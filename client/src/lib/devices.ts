// "我的设备"的列表操作（纯函数）。保存在 config.toml 的 [[device]] 里（见 Rust 端 devices.rs），
// 每次变化都把整个列表交给 api.saveDevices（见 actions.ts）。
import type { MouseMode, QualitySettings, ResumeToken, SavedDevice } from "./api";

/** 最多保存多少台（与 Rust 端 devices::MAX 相同） */
export const MAX_DEVICES = 50;

export type DeviceId = Pick<SavedDevice, "server" | "code">;
export const sameDevice = (a: DeviceId, b: DeviceId) => a.server === b.server && a.code === b.code;

/** 控制码显示成 "123 456" */
export const fmtCode = (code: string) => (code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code);

/** 显示的名字：自己起的名字 > 对方的设备名 > 控制码 */
export const deviceTitle = (d: SavedDevice) => d.alias?.trim() || d.name.trim() || fmtCode(d.code);

/** 最近连过的在前面 */
export const sortDevices = (list: SavedDevice[]) => [...list].sort((a, b) => b.lastUsed - a.lastUsed);

/** 连上了：记下（或更新）这台电脑。自己起的名字保留，对方的名字、系统、凭证、画质、鼠标模式用这次的 */
export function remember(
  list: SavedDevice[],
  seen: DeviceId & {
    name: string;
    os: string;
    resume: ResumeToken | null;
    quality: QualitySettings | null;
    hostKey?: string | null;
    mouse?: MouseMode | null;
    swapCtrlCommand?: boolean;
  },
  now: number,
): SavedDevice[] {
  const old = list.find((d) => sameDevice(d, seen));
  const d: SavedDevice = {
    server: seen.server,
    code: seen.code,
    alias: old?.alias ?? null,
    name: seen.name.trim() || old?.name || "",
    os: seen.os.trim() || old?.os || "",
    resume: seen.resume ?? old?.resume ?? null,
    lastUsed: now,
    quality: seen.quality ?? old?.quality ?? null,
    mouse: seen.mouse ?? old?.mouse ?? null,
    swapCtrlCommand: seen.swapCtrlCommand ?? old?.swapCtrlCommand ?? false,
    // 只在用户更改时更新，连接和重连（包括终端、扩展屏）不覆盖。
    viewStyle: old?.viewStyle ?? null,
    virtualDisplay: old?.virtualDisplay ?? null,
    avSync: old?.avSync ?? false,
    allDisplays: old?.allDisplays ?? false,
    audioOff: old?.audioOff ?? false,
    clipboardOff: old?.clipboardOff ?? false,
    followCursor: old?.followCursor ?? false,
    thumbnailInput: old?.thumbnailInput ?? false,
    shortcutMode: old?.shortcutMode ?? null,
    // 对方的公钥：连上时确认过的（第一次连上、或者用户信任了新的身份）代替旧的
    hostKey: seen.hostKey ?? old?.hostKey ?? null,
  };
  return restoreDevice(list, d);
}

/** 更新设备名或会话偏好（列表里没有就什么也不变） */
export function patchDevice(
  list: SavedDevice[],
  id: DeviceId,
  patch: Partial<Pick<SavedDevice, "alias" | "quality" | "mouse" | "swapCtrlCommand" | "viewStyle" | "virtualDisplay" | "avSync" | "allDisplays" | "audioOff" | "clipboardOff" | "followCursor" | "thumbnailInput" | "shortcutMode">>,
) {
  if (!list.some((d) => sameDevice(d, id))) return list;
  return list.map((d) => (sameDevice(d, id) ? { ...d, ...patch } : d));
}

/** 重命名：和对方的设备名一样、或者清空，就是不另起名字 */
export function renameDevice(list: SavedDevice[], id: DeviceId, name: string) {
  const d = list.find((x) => sameDevice(x, id));
  if (!d) return list;
  const n = name.trim();
  return patchDevice(list, id, { alias: n && n !== d.name ? n : null });
}

export const forgetDevice = (list: SavedDevice[], id: DeviceId) => list.filter((d) => !sameDevice(d, id));

/** 撤销移除：放回原来的位置（按最后连接时间） */
export const restoreDevice = (list: SavedDevice[], d: SavedDevice) =>
  sortDevices([d, ...forgetDevice(list, d)]).slice(0, MAX_DEVICES);

/** 搜索：名字（不分大小写）或控制码（可以带空格） */
export function matchDevice(d: SavedDevice, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const digits = q.replace(/\s/g, "");
  return (
    deviceTitle(d).toLowerCase().includes(q) ||
    d.name.toLowerCase().includes(q) ||
    (/^\d+$/.test(digits) && d.code.includes(digits))
  );
}

/** "刚刚" / "5 分钟前" / "3 天前" / 很久以前的写日期 */
export function relativeTime(ms: number, now: number, locale: string): string {
  if (!ms) return "";
  const s = Math.max(0, (now - ms) / 1000);
  const rtf = new Intl.RelativeTimeFormat(locale, { numeric: "auto" });
  if (s < 60) return rtf.format(0, "second");
  if (s < 3600) return rtf.format(-Math.floor(s / 60), "minute");
  if (s < 86400) return rtf.format(-Math.floor(s / 3600), "hour");
  if (s < 86400 * 30) return rtf.format(-Math.floor(s / 86400), "day");
  return new Date(ms).toLocaleDateString(locale);
}
