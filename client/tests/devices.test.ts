// "我的设备"的列表操作
import assert from "node:assert/strict";
import { test } from "node:test";
import type { SavedDevice } from "../src/lib/api.ts";
import {
  MAX_DEVICES,
  deviceTitle,
  forgetDevice,
  matchDevice,
  patchDevice,
  relativeTime,
  remember,
  renameDevice,
  restoreDevice,
} from "../src/lib/devices.ts";

const q = { fps: 30, bitrateKbps: 4000, maxShort: 1080, adaptive: true, codec: "h264" as const };
const seen = (code: string, name = `PC-${code}`) => ({ server: "a:4433", code, name, os: "Windows 11", resume: [1, 2, 3], quality: q });

test("连上就记下，最近的在前面，再连一次只是更新", () => {
  let list: SavedDevice[] = [];
  list = remember(list, seen("482913"), 1000);
  list = remember(list, seen("731205"), 2000);
  assert.deepEqual(
    list.map((d) => d.code),
    ["731205", "482913"],
  );
  list = remember(list, { ...seen("482913", "DESIGN-WS"), resume: null, quality: null }, 3000);
  assert.equal(list.length, 2);
  assert.equal(list[0].code, "482913");
  assert.equal(list[0].name, "DESIGN-WS");
  assert.equal(list[0].lastUsed, 3000);
  // 这次没有的（凭证、画质）沿用上次的
  assert.deepEqual(list[0].resume, [1, 2, 3]);
  assert.deepEqual(list[0].quality, q);
});

test("鼠标模式按设备记住：连上时记下、换了就更新，这次没说就沿用上次的", () => {
  let list: SavedDevice[] = remember([], seen("482913"), 1);
  assert.equal(list[0].mouse, null, "auto by default");
  list = remember(list, { ...seen("482913"), mouse: "game" }, 2);
  assert.equal(list[0].mouse, "game");
  list = remember(list, seen("482913"), 3);
  assert.equal(list[0].mouse, "game");
  list = patchDevice(list, seen("482913"), { mouse: "desktop" });
  assert.equal(list[0].mouse, "desktop");
  // 没记下的设备不变
  assert.equal(patchDevice(list, seen("111111"), { mouse: "game" }), list);
});

test("Ctrl / Command 互换只记在选中的设备，重连保留，也能关掉", () => {
  let list = remember([], seen("482913"), 1);
  list = remember(list, seen("731205"), 2);
  list = patchDevice(list, seen("482913"), { swapCtrlCommand: true });
  list = remember(list, seen("482913"), 3);
  assert.deepEqual(list.map(d => [d.code, d.swapCtrlCommand]), [["482913", true], ["731205", false]]);
  assert.equal(remember(list, { ...seen("482913"), swapCtrlCommand: false }, 4)[0].swapCtrlCommand, false);
});

test("本地显示方式和虚拟屏分别按服务器与控制码保存，终端连接不覆盖，恢复默认或移除后清空", () => {
  const a = seen("482913");
  const b = { ...a, server: "b:4433" };
  const c = seen("731205");
  let list = remember(remember(remember([], a, 1), b, 2), c, 3);
  const virtualDisplay = { width: 2560, height: 1440, scale: 150, follow: false };
  list = patchDevice(list, a, { virtualDisplay });
  list = patchDevice(list, a, { viewStyle: { mode: "native", percent: 75 } });
  list = patchDevice(list, b, { virtualDisplay: { ...virtualDisplay, scale: 125 } });
  list = remember(list, { ...a, quality: null }, 4);
  assert.deepEqual(list.map(d => [d.virtualDisplay?.scale, d.viewStyle]), [
    [150, { mode: "native", percent: 75 }], [undefined, null], [125, null],
  ]);
  list = remember(patchDevice(list, a, { virtualDisplay: null }), a, 5);
  assert.equal(list[0].virtualDisplay, null);
  assert.equal(list[0].viewStyle?.mode, "native");
  list = remember(forgetDevice(list, a), a, 6);
  assert.equal(list[0].viewStyle, null);
  assert.equal(list[2].virtualDisplay?.scale, 125);
});

test("音画同步、同时显示所有显示器、播放远程声音按设备记住，重连保留，也能关掉", () => {
  const a = seen("111111");
  const b = seen("222222");
  let list = remember(remember([], a, 1), b, 2);
  list = patchDevice(list, a, { avSync: true, allDisplays: true, audioOff: true, clipboardOff: true });
  list = remember(list, a, 3);
  const get = (code: string) => list.find((d) => d.code === code)!;
  assert.deepEqual([get("111111").avSync, get("111111").allDisplays, get("111111").audioOff], [true, true, true]);
  assert.deepEqual([get("222222").avSync, get("222222").allDisplays, get("222222").audioOff], [false, false, false]);
  assert.deepEqual([get("111111").clipboardOff, get("222222").clipboardOff], [true, false]);
  list = patchDevice(list, a, { avSync: false, allDisplays: false });
  assert.deepEqual([get("111111").avSync, get("111111").allDisplays], [false, false]);
});

test("自己起的名字：重连后保留；改回对方的名字或清空就是不另起名字", () => {
  let list = remember([], seen("482913"), 1);
  list = renameDevice(list, list[0], "  书房  ");
  assert.equal(list[0].alias, "书房");
  assert.equal(deviceTitle(list[0]), "书房");
  list = remember(list, seen("482913", "NEW-NAME"), 2);
  assert.equal(list[0].alias, "书房");
  assert.equal(list[0].name, "NEW-NAME");
  assert.equal(renameDevice(list, list[0], "NEW-NAME")[0].alias, null);
  assert.equal(renameDevice(list, list[0], " ")[0].alias, null);
  // 没有名字时显示控制码
  assert.equal(deviceTitle({ ...list[0], alias: null, name: "" }), "482 913");
});

test("移除后撤销：回到原来的位置", () => {
  let list: SavedDevice[] = [];
  for (const [i, c] of ["111111", "222222", "333333"].entries()) list = remember(list, seen(c), i);
  const removed = list[1];
  list = forgetDevice(list, removed);
  assert.deepEqual(
    list.map((d) => d.code),
    ["333333", "111111"],
  );
  list = restoreDevice(list, removed);
  assert.deepEqual(
    list.map((d) => d.code),
    ["333333", "222222", "111111"],
  );
});

test(`最多 ${MAX_DEVICES} 台，最久没用的先去掉`, () => {
  let list: SavedDevice[] = [];
  for (let i = 0; i < MAX_DEVICES + 5; i++) list = remember(list, seen(String(100000 + i)), i);
  assert.equal(list.length, MAX_DEVICES);
  assert.equal(list[0].code, String(100000 + MAX_DEVICES + 4));
  assert.ok(!list.some((d) => d.code === "100000"));
});

test("搜索名字或控制码", () => {
  const d = renameDevice(remember([], seen("482913", "DESIGN-WS"), 1), seen("482913"), "书房")[0];
  assert.ok(matchDevice(d, "书"));
  assert.ok(matchDevice(d, "design"));
  assert.ok(matchDevice(d, "482 9"));
  assert.ok(matchDevice(d, "  "));
  assert.ok(!matchDevice(d, "999"));
  assert.ok(!matchDevice(d, "mac"));
});

test("不同中转服务器上的相同控制码不共享凭证、别名、画质或删除操作", () => {
  const a = { ...seen("482913"), hostKey: "aa".repeat(32) };
  const b = { ...seen("482913"), server: "b:4433", resume: null, quality: null };
  let list = renameDevice(remember([], a, 1), a, "A");
  list = remember(list, b, 2);
  assert.equal(list.length, 2);
  assert.deepEqual([list[0].alias, list[0].hostKey, list[0].resume, list[0].quality], [null, null, null, null]);
  list = patchDevice(renameDevice(list, b, "B"), b, { mouse: "game" });
  assert.equal(list[1].mouse, null);
  const remaining = forgetDevice(list, b);
  assert.equal(remaining[0].alias, "A");
  assert.equal(remaining[0].hostKey, a.hostKey);
  assert.deepEqual(restoreDevice(remaining, list[0]), list);
});

test("多久以前", () => {
  const now = Date.UTC(2026, 10, 8, 12);
  assert.equal(relativeTime(now - 5_000, now, "en"), "now");
  assert.equal(relativeTime(now - 5 * 60_000, now, "en"), "5 minutes ago");
  assert.equal(relativeTime(now - 26 * 3600_000, now, "en"), "yesterday");
  assert.equal(relativeTime(now - 3 * 86400_000, now, "zh-CN"), "3天前");
  assert.equal(relativeTime(0, now, "en"), "");
});
