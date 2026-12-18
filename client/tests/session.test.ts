import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import vm from "node:vm";
import { stripTypeScriptTypes } from "node:module";
import { ConnectionAttempt } from "../src/lib/connection-attempt.ts";
import { extensionResolution, oriented } from "../src/lib/connection-form.ts";
import { renderPlan } from "../src/lib/enhance.ts";
import { fitSize, stricter, viewMaxShort } from "../src/lib/fit.ts";
import * as media from "../src/lib/media.ts";
import { hitTest, layoutTiles, placeDisplays } from "../src/lib/screens.ts";
import { RemoteInput } from "../src/lib/input.ts";
import { LocalCursor } from "../src/lib/cursor.ts";
import { sameDevice } from "../src/lib/devices.ts";

/** 沙箱里建的对象原型不同，按 JSON 比较 */
const plain = (v: unknown) => JSON.parse(JSON.stringify(v));

/** 假的 canvas：记下样式，位置从样式里读（设备像素比例是 1） */
function fakeCanvas() {
  const style: any = {};
  const px = (v: string | undefined) => parseFloat(v ?? "0") || 0;
  return {
    style,
    removed: false,
    remove() { this.removed = true; },
    getBoundingClientRect: () => ({ left: px(style.left), top: px(style.top), width: px(style.width), height: px(style.height) }),
  };
}

/** 假的弹出窗口（见 popout.ts）：显示区域固定，关掉时和真的一样调用 onClosed */
function fakePopout(w: number, h: number) {
  const p: any = {
    root: { classList: { add() {} } },
    screen: { style: {}, addEventListener() {}, focus() {}, getBoundingClientRect: () => ({ left: 0, top: 0 }) },
    viewport: { w, h }, dpr: 1, closed: false, hidden: false, onClosed: null, onResize: null, onChange: null,
    hide(hidden: boolean) { this.hidden = hidden; this.onVisibilityChange?.(); },
    focus() {},
    close() {
      if (p.closed) return;
      p.closed = true;
      p.onClosed?.();
    },
  };
  return p;
}

// Load the actual session class with browser/backend dependencies replaced by
// small fakes. This tests delivery ordering without a WebView or network.
function sessionHarness(connect?: (code: string, resume: any, opts: any, clipboard: boolean) => Promise<any>) {
  const source = fs.readFileSync(new URL("../src/lib/session.ts", import.meta.url), "utf8")
    .replace(/^import[\s\S]*?from "[^"]+";\r?\n/gm, "");
  const js = stripTypeScriptTypes(source).replace(/\bexport\s+/g, "") + "\nglobalThis.RemoteSession = RemoteSession;";
  let sink: any;
  let screenChanged: ((size: { width: number; height: number }) => void) | undefined;
  let resolve: (value: any) => void = () => {};
  const calls: any[] = [];
  const timers: (() => void)[] = [];
  const storeState: any = { enhance: "off", decoders: ["h264"], softwareCursor: false };
  const audioPrefs: any = { volume: 100, callVoiceVolume: 100, micDevice: null, speakerDevice: null };
  const audioPrefsListeners = new Set<() => void>();
  const chimes: string[] = [];
  const sandbox: any = { console, performance, clearTimeout, setTimeout, queueMicrotask, ConnectionAttempt, oriented, extensionResolution,
    getAudioPrefs: () => audioPrefs,
    subscribeAudioPrefs: (cb: () => void) => {
      audioPrefsListeners.add(cb);
      return () => audioPrefsListeners.delete(cb);
    },
    playCallChime: (kind: string) => chimes.push(kind),
    watchLocalScreen(cb: typeof screenChanged) {
      screenChanged = cb;
      return () => { screenChanged = undefined; };
    },
    fitSize, stricter, viewMaxShort, renderPlan, media, hitTest, layoutTiles, placeDisplays, RemoteInput, devicePixelRatio: 1,
    codecUsable: () => true, bestCodec: () => "h264",
    RECOVERS: { captureRecovered: "captureFailed", audioRecovered: "audioFailed" },
    store: { get: () => storeState },
    // 手柄：记下交给了哪个会话、震动、要重发
    MAX_PADS: 4,
    gamepads: {
      claim: () => calls.push(["claim"]),
      release: () => calls.push(["release"]),
      resync: () => calls.push(["resync"]),
      rumble: (_s: any, pad: number, large: number, small: number) => calls.push(["rumble", pad, large, small]),
    },
    toProblem: (e: any) => e,
    api: {
      kind: "desktop",
      connect: (c: any, o: any, _view: any, onEvent: any, clipboard: boolean) => {
        sink = onEvent;
        return connect ? connect(c, o.resume, o, clipboard) : new Promise(res => { resolve = res; });
      },
      command: async (c: any) => {
        calls.push(
          c.cmd === "settings" || c.cmd === "virtualDisplay" ? [c.cmd, c.sid, c.settings]
          : c.cmd === "mic" || c.cmd === "audio" ? [c.cmd, c.sid, c.enabled]
          : c.cmd === "camera" ? [c.cmd, c.sid, c.generation]
          : c.cmd === "annotate" ? [c.cmd, c.sid, c.generation, plain(c.action)]
          : c.cmd === "orientExtension" ? [c.cmd, c.sid, c.landscape]
          : c.cmd === "privacy" || c.cmd === "extend" || c.cmd === "hostMute" || c.cmd === "viewOnly" ? [c.cmd, c.sid, c.on]
          : c.cmd === "call" ? (c.mic !== undefined ? ["callMic", c.sid, c.mic] : [c.cmd, c.sid, c.on])
          : c.cmd === "view" ? [c.cmd, c.sid, plain(c.streams)]
          : c.cmd === "application" ? [c.cmd, c.sid, c.window]
          : [c.cmd, c.sid],
        );
      },
    },
    // 延时发送用的定时器：由测试手动触发
    window: { setTimeout: (fn: () => void) => { timers.push(fn); return timers.length; } },
  };
  vm.runInNewContext(js, sandbox);
  const session = Object.create(sandbox.RemoteSession.prototype);
  Object.assign(session, {
    link: sandbox.api, server: "a:4433",
    attempt: new ConnectionAttempt(), disposed: false, sid: null, state: "connecting", mode: "desktop", settings: {},
    annotating: false, annotationGeneration: 0,
    mainVideo: "active", videoMode: "active",
    sentView: null, viewAt: -Infinity, viewport: null, displays: [], currentDisplay: 0,
    shown: [0], maxStreams: 1, allDisplays: false, wantName: null, sentLayouts: [],
    // 第 0 路的 canvas（构造函数里建的）；之后要的假的 canvas 由 newCanvas 建（记着它在哪个窗口里）
    canvases: [fakeCanvas()], canvasHome: [null], screen: { style: {}, getBoundingClientRect: () => ({ left: 0, top: 0 }) },
    newCanvas(home: any) { const c: any = fakeCanvas(); c.home = home; return c; },
    popouts: new Map(), opening: new Map(),
    view: { setSync() {}, setAudio() {}, setLayout() {}, dispose() {}, addCanvas() {}, requestKeyframe() { calls.push(["keyframe"]); } },
    frames: [{ w: 16, h: 9 }],
    input: { reset() {} },
    cursorSlots: new Map(), resume: null, hostKey: null, safety: null, pairing: null,
    onlineAt: -1, attemptAt: 0, retries: 0, dismissedTips: new Set(),
    emit() {}, syncAudio() {}, syncMic() {}, applySyncState() {}, onConnected() { calls.push("connected"); },
  });
  session.input.cursor = new LocalCursor(session.screen);
  // 也可以走真正的构造函数和输入队列。
  const create = (mode: string, target = { server: "a:4433", link: sandbox.api }, saved: any = { mouse: "game" }, extension?: any) => {
    sandbox.document = { createElement: () => Object.assign(new EventTarget(), fakeCanvas(), { appendChild() {}, focus() {} }) };
    sandbox.ViewScroll = class { detach() {} };
    sandbox.AudioOutput = class { enable() {} disable() {} setVolume() {} setSinkId() {} };
    sandbox.MicCapture = class { start() { return Promise.resolve(); } stop() {} switchDevice() { return Promise.resolve(); } };
    sandbox.CameraCapture = class {
      start(generation: number) { calls.push(["cameraStart", generation]); }
      stop() { calls.push(["cameraStop"]); }
    };
    sandbox.api.view = () => session.view;
    return new sandbox.RemoteSession(target, "123456", {}, saved, null, mode, extension);
  };
  return { session, create, calls, timers, chimes, store: storeState, get screenChanged() { return screenChanged; },
    event: (ev: any) => sink(ev), resolve: () => resolve({ sid: 7, resume: [], hostName: "host", hostOs: "Android" }) };
}

test("文字分块保留 emoji 的代理对，每块都能独立编码成 UTF-8", () => {
  const { session } = sessionHarness();
  const pieces: string[] = [];
  session.input = { enqueue(events: any[]) { pieces.push(...events.map(e => e.text)); } };
  const text = "x".repeat(511) + "😀" + "𠮷".repeat(600) + "\r\n末尾";
  session.sendText(text);
  assert.equal(pieces.join(""), text.replace(/\r\n/g, "\r"));
  for (const piece of pieces) {
    assert.ok(Array.from(piece).length <= 512);
    assert.equal(Buffer.from(piece, "utf8").toString("utf8"), piece);
  }
});

test("Closed before connect reply cannot resurrect SID, erase reason or remember a device", async () => {
  const h = sessionHarness();
  const connecting = h.session.start();
  h.event({ type: "closed", reason: { kind: "codeChanged" }, retry: false });
  h.resolve();
  await connecting;
  assert.equal(h.session.state, "closed");
  assert.equal(h.session.sid, null);
  assert.equal(h.session.closedReason.kind, "codeChanged");
  assert.deepEqual(h.calls, [["disconnect", 7]]);
});

test("按显示区域请求分辨率：空闲时马上发，连续变化时停下来再发，原始大小时不限", () => {
  const h = sessionHarness();
  const s = h.session;
  Object.assign(s, {
    sid: 7, scaleMode: "fit", interactive: true,
    settings: { fps: 30, bitrateKbps: 4000, maxShort: 1080, adaptive: true, codec: "h264" },
    displays: [{ index: 0, name: "A", width: 2880, height: 1800 }], viewport: { w: 1600, h: 1000 },
  });
  const views = () => h.calls.filter((c) => c[0] === "view").map((c) => c[2]);

  s.updateView();
  assert.deepEqual(views(), [[{ display: 0, maxShort: 1000 }]], "空闲时马上发");
  s.updateView();
  assert.equal(views().length, 1, "没变不重发");

  // 拖动窗口：连续变化只在停下来之后发最后一次
  s.viewport = { w: 1500, h: 900 };
  s.updateView();
  s.viewport = { w: 1400, h: 850 };
  s.updateView();
  assert.equal(views().length, 1);
  h.timers.at(-1)!();
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 850 }]);

  // 用户选的上限不和它混在一起：画质设置照原样发，被控端取较严的
  s.settings = { ...s.settings, maxShort: 720 };
  s.pushSettings();
  assert.equal(h.calls.filter((c) => c[0] === "settings").at(-1)[2].maxShort, 720);

  // 原始大小：不按窗口限制
  s.scaleMode = "native";
  s.viewAt = -Infinity;
  s.updateView();
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 0 }]);
});

test("本地适应窗口：解除窗口对串流的限制，缩放和指针定位都按实际显示的画面算", () => {
  const h = sessionHarness();
  const s = h.create("desktop");
  const area = { width: 1920, height: 946 };
  const host = { getBoundingClientRect: () => area, classList: { toggle() {} }, scrollLeft: 0, scrollTop: 0 };
  Object.assign(s, {
    sid: 7, hostEl: host, settings: { maxShort: 0 },
    displays: [{ index: 0, name: "A", width: 2560, height: 1440 }],
    frames: [{ w: 1682, h: 946 }],
  });
  const limits = () => h.calls.filter((c) => c[0] === "view").map((c) => c[2][0].maxShort);
  s.setInteractive(true);
  assert.equal(s.scaleMode, "fit");
  assert.deepEqual(limits(), [946], "默认仍按窗口请求");

  s.setScaleMode("localFit");
  assert.deepEqual(limits(), [946, 0]);
  s.frames = [{ w: 2560, h: 1440 }]; // 收到原画
  s.layout();
  assert.equal(s.screen.style.width, "1681px");
  assert.equal(s.screen.style.height, "946px");
  area.width = 1280;
  s.layout();
  assert.equal(s.screen.style.width, "1280px");
  assert.equal(s.screen.style.height, "720px");
  assert.deepEqual(plain(s.locate(320, 540)), { stream: 0, x: 0.25, y: 0.75 });
  assert.deepEqual(limits(), [946, 0], "拖动窗口不再改变串流分辨率");
  assert.equal(h.timers.length, 0, "也没有延迟请求");

  s.setScaleMode("native");
  host.scrollLeft = 400;
  host.scrollTop = 200;
  s.setScaleMode("localFit");
  assert.deepEqual([host.scrollLeft, host.scrollTop], [0, 0]);
  assert.deepEqual(limits(), [946, 0], "与 1:1 互切只改变本地显示");
  s.setScaleMode("fit");
  assert.deepEqual(limits(), [946, 0, 720]);
  assert.equal(h.calls.some((c) => c[0] === "settings"), false);
});

test("本地缩小：50% 和 75% 以收到的画面为准，保留画质上限；总览缩略图仍按窗口请求", () => {
  const h = sessionHarness();
  const s = h.create("desktop");
  Object.assign(s, {
    sid: 7, settings: { maxShort: 1440 },
    hostEl: { getBoundingClientRect: () => ({ width: 1600, height: 900 }), classList: { toggle() {} } },
    displays: [{ index: 0, name: "A", width: 3840, height: 2160 }],
    frames: [{ w: 2560, h: 1440 }],
  });
  s.setInteractive(true);
  s.setScaleMode("native", 0.5);
  assert.equal(s.screen.style.width, "1280px");
  assert.equal(s.screen.style.height, "720px");
  assert.deepEqual(plain(s.locate(640, 360)), { stream: 0, x: 0.5, y: 0.5 });
  s.setScaleMode("native", 0.75);
  assert.equal(s.screen.style.width, "1920px");
  assert.equal(s.screen.style.height, "1080px");
  s.setScaleMode("localFit");
  assert.equal(s.screen.style.width, "1600px");
  assert.equal(s.effectiveSettings().maxShort, 1440);
  assert.equal(h.calls.some((c) => c[0] === "settings"), false);
  assert.deepEqual(plain(s.wantedView()), [{ display: 0, maxShort: 0 }]);
  s.setInteractive(false);
  assert.deepEqual(plain(s.wantedView()), [{ display: 0, maxShort: 900 }]);
  s.setInteractive(true);
  assert.deepEqual(plain(s.wantedView()), [{ display: 0, maxShort: 0 }]);
});

test("多屏：同时看所有显示器时每一路按它在拼好的画面里的大小要分辨率，选了的那个在第 0 路；切换马上发", () => {
  const h = sessionHarness();
  const s = h.session;
  // 左边 4K、右边 1080p，底边对齐；窗口 2880×1080
  const displays = [
    { index: 0, name: "A", x: 0, y: 0, width: 3840, height: 2160, primary: true },
    { index: 1, name: "B", x: 3840, y: 1080, width: 1920, height: 1080, primary: false },
  ];
  Object.assign(s, { sid: 7, scaleMode: "fit", interactive: true, viewport: { w: 2880, h: 1080 }, emit() {}, releaseAll() {} });
  s.onEvent({ type: "hello", hostname: "pc", os: "Windows", version: "1", displays, current: 1, shown: [1], maxStreams: 4,
    codecs: ["h264"], platform: "windows", touch: false, actions: [] });
  const views = () => h.calls.filter((c) => c[0] === "view").map((c) => c[2]);
  assert.equal(s.canShowAll, true);
  // 只看一个：对方开始时给的那个
  assert.deepEqual(views(), [[{ display: 1, maxShort: 0 }]]);
  s.setAllDisplays(true);
  // 拼起来 5760×2160，缩到 2880×1080（一半）：选了的 B 在第 0 路，短边各自减半（不低于 360）
  assert.deepEqual(views().at(-1), [{ display: 1, maxShort: 540 }, { display: 0, maxShort: 1080 }]);
  // 对方按这个开始发两路：画面按位置摆好，鼠标在哪一块上就是哪一路
  s.onEvent({ type: "displays", displays, current: 1, shown: [1, 0] });
  assert.equal(s.canvases.length, 2);
  s.hostEl = { getBoundingClientRect: () => ({ width: 2880, height: 1080 }) };
  s.frames = [{ w: 960, h: 540 }, { w: 1920, h: 1080 }];
  s.applyCursor = () => {};
  s.layout();
  assert.equal(s.screen.style.width, "2880px");
  const [b, a] = s.canvases.map((c: any) => c.getBoundingClientRect());
  assert.deepEqual(plain(a), { left: 0, top: 0, width: 1920, height: 1080 });
  assert.deepEqual(plain(b), { left: 1920, top: 540, width: 960, height: 540 });
  assert.deepEqual(plain(s.locate(2000, 600)), { x: 80 / 960, y: 60 / 540, stream: 0 });
  assert.deepEqual(plain(s.locate(100, 100)), { x: 100 / 1920, y: 100 / 1080, stream: 1 });
  // 落在 B 上面的空白里：最近的是 B 的上边
  assert.deepEqual(plain(s.locate(2400, 100)), { x: 0.5, y: 0, stream: 0 });
  // 只看 A：马上发，一路
  s.selectDisplay(0);
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 1080 }]);
  assert.equal(s.allDisplays, false);
  // 对方换了显示器的顺序（插拔）：按名字还是看 A（它现在是第 1 个）
  s.onEvent({ type: "displays", displays: [displays[1], displays[0]], current: 1, shown: [1] });
  assert.deepEqual(views().at(-1), [{ display: 1, maxShort: 1080 }]);
  const sent = views().length;
  s.onEvent({ type: "displays", displays: [displays[1], displays[0]], current: 1, shown: [1] });
  assert.equal(views().length, sent, "没变不重发");
});

test("弹出窗口：一个显示器放到单独的窗口里，主窗口拼剩下的；每一路按各自的窗口要分辨率；关掉窗口就放回来", () => {
  const h = sessionHarness();
  const s = h.session;
  const displays = [
    { index: 0, name: "A", x: 0, y: 0, width: 3840, height: 2160, primary: true },
    { index: 1, name: "B", x: 3840, y: 1080, width: 1920, height: 1080, primary: false },
  ];
  const added: any[] = [];
  Object.assign(s, {
    sid: 7, scaleMode: "fit", interactive: true, viewport: { w: 2880, h: 1080 }, emit() {},
    hostEl: { getBoundingClientRect: () => ({ width: 2880, height: 1080 }), classList: { toggle() {} } },
    input: { mode: "auto", releaseAll() {}, reset() {}, setRemoteCursorHidden() {} },
    applyCursor() {}, cursorVisible: true,
  });
  s.view = { ...s.view, addCanvas: (i: number, c: any) => added.push([i, c.home ?? null]) };
  s.onEvent({ type: "hello", hostname: "pc", os: "Windows", version: "1", displays, current: 0, shown: [0], maxStreams: 4,
    codecs: ["h264"], platform: "windows", touch: false, actions: [] });
  s.state = "live";
  const views = () => h.calls.filter((c) => c[0] === "view").map((c) => c[2]);

  // 只看 A 的时候：A 是主窗口里仅有的一个，不能弹出去；B 可以（多要一路）
  assert.equal(s.canPopOut(0), false);
  assert.equal(s.canPopOut(1), true);
  // 同时看两个：哪个都能弹出去，但主窗口里要留一个
  s.setAllDisplays(true);
  s.onEvent({ type: "displays", displays, current: 0, shown: [0, 1] });
  s.frames = [{ w: 1920, h: 1080 }, { w: 960, h: 540 }];
  assert.equal(s.canPopOut(0), true);
  assert.equal(s.canPopOut(1), true);

  const p = fakePopout(1920, 1080);
  s.attachPopout("B", p);
  assert.equal(s.isPopped(1), true);
  assert.equal(s.canPopOut(0), false, "主窗口里只剩 A 了");
  // B 的那一路换了一个在弹出窗口里的 canvas 交给 Worker
  assert.deepEqual(added.at(-1), [1, p]);
  assert.equal(s.canvases[1].home, p);
  // A 在主窗口里独占整个显示区域，B 按弹出窗口的大小（1:1，不限）
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 1080 }, { display: 1, maxShort: 0 }]);
  assert.equal(s.screen.style.width, "1920px");
  assert.equal(p.screen.style.width, "1920px", "画面还是旧的大小：小于窗口，等比放大到放得下");
  // 主窗口里的鼠标只会落在 A 上；弹出窗口里的是 B 那一路
  assert.deepEqual(plain(s.locate(1900, 1000)), { x: 1900 / 1920, y: 1000 / 1080, stream: 0 });
  assert.equal(s.locatePopout(p, 10, 10).stream, 1);

  // 用户关掉了弹出窗口：B 放回主窗口（又换一个 canvas），和之前一样拼在一起
  p.close();
  assert.equal(s.isPopped(1), false);
  assert.deepEqual(added.at(-1), [1, null]);
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 1080 }, { display: 1, maxShort: 540 }]);
  assert.equal(s.screen.style.width, "2880px");

  // 只看 A 的时候弹出 B：多要一路给它，弹出窗口里的 canvas 在对方发之前就建好
  s.setAllDisplays(false);
  s.onEvent({ type: "displays", displays, current: 0, shown: [0] });
  const q = fakePopout(1280, 720);
  s.attachPopout("B", q);
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 1080 }, { display: 1, maxShort: 720 }]);
  assert.equal(s.canvases[1].home, q);
  s.setScaleMode("localFit");
  assert.deepEqual(views().at(-1), [{ display: 0, maxShort: 0 }, { display: 1, maxShort: 720 }], "不影响弹出窗口");
  // 对方把 B 拔掉了：关掉它的窗口
  s.onEvent({ type: "displays", displays: [displays[0]], current: 0, shown: [0] });
  assert.equal(q.closed, true);
  assert.equal(s.popoutWindows.length, 0);
});

test("应用会话：不选屏，弹窗被拦截时在标签内接收，关闭目标和重连不会恢复旧窗口", async () => {
  const attempts: any[] = [];
  const h = sessionHarness(async (_code, _resume, opts) => {
    attempts.push(opts);
    return { sid: 7, resume: [], hostName: "PC", hostOs: "Windows" };
  });
  const s = h.session;
  const canvases: any[] = [];
  Object.assign(s, {
    mode: "application", audioEnabled: false, clipboardSync: false, foreground: true,
    scaleMode: "fit", input: { mode: "desktop", reset() {}, releaseAll() {} },
    applyCursor() {}, popOut: () => false, viewport: { w: 800, h: 600 },
    hostEl: { getBoundingClientRect: () => ({ width: 800, height: 600 }) },
  });
  s.view.addCanvas = (_i: number, c: any, seq: number) => canvases.push([c.home, seq]);
  await s.start();
  s.state = "live";
  const w = { id: 12, title: "Editor", width: 1600, height: 1200 };
  const report = (state: string, windows = [w], firstSeq = 4) =>
    h.event({ type: "applications", windows, firstSeq, state });
  report("choose");
  s.selectApplication(99, true);
  assert.equal(s.appWindow, null);
  assert.equal(h.calls.some((c) => c[0] === "view" || c[0] === "application"), false);
  s.selectApplication(12, true);
  assert.equal(s.appPopupBlocked, true);
  assert.deepEqual(h.calls.at(-1), ["application", 7, 12]);
  assert.equal(s.appInteractive, false);
  report("active");
  assert.deepEqual(canvases, [[null, 4]]);
  assert.deepEqual(h.calls.at(-1), ["view", 7, [{ display: 0, maxShort: 600 }]]);
  s.appReady = true;
  assert.equal(s.appInteractive, true);
  report("minimized");
  assert.equal(s.appInteractive, false);
  report("active", [{ ...w, title: "Saved" }]);
  assert.equal(s.appWindow.title, "Saved");
  assert.equal(canvases.length, 1, "更改标题不重建解码器");
  const p = fakePopout(1600, 1200);
  s.attachPopout(s.displays[0].name, p);
  assert.deepEqual(canvases.at(-1), [p, 4], "唯一的一路可以放在独立窗口");
  p.hide(true);
  assert.equal(s.effectiveSettings().videoPaused, true, "应用弹出后主窗口不再显示画面");
  p.close();
  assert.equal(s.effectiveSettings().videoPaused, undefined);
  assert.deepEqual(canvases.at(-1), [null, 4]);
  report("closed", [], 0);
  assert.equal(s.appWindow, null);
  assert.equal(s.appInteractive, false);
  report("active");
  assert.equal(s.appWindow, null, "过期状态不能恢复已经关闭的窗口");
  report("choose");
  s.selectApplication(12, false);
  report("active", [w], 30);
  s.listApplications();
  assert.deepEqual(h.calls.at(-1), ["application", 7, null]);
  assert.equal(s.appInteractive, false);
  await s.start();
  assert.equal(attempts.length, 2);
  for (const opts of attempts) {
    assert.equal(opts.application, true);
    assert.equal(opts.audio, false);
    assert.deepEqual(plain(opts.view), []);
  }
  assert.equal(s.appWindow, null);
});

test("画面增强：只给正在操作的会话，关着时不发显示区域；增强时和 1:1 一样对齐到设备像素", () => {
  const h = sessionHarness();
  const s = h.session;
  const layouts: any[] = [];
  const style: any = {};
  const area = (width: number, height: number) => ({ getBoundingClientRect: () => ({ width, height }) });
  Object.assign(s, {
    view: { setLayout: (_stream: number, a: any, l: string) => layouts.push([a, l]) },
    hostEl: area(1920, 1080),
    screen: { style, getBoundingClientRect: () => ({ left: 10.3, top: 5.6 }) },
    frames: [{ w: 1280, h: 720 }], scaleMode: "fit", interactive: true,
    applyCursor() {}, updateView() {},
  });
  s.layout();
  assert.deepEqual(plain(layouts), [[null, "off"]]);
  assert.equal(style.width, "1920px");
  assert.equal(s.canvases[0].style.width, "1920px");
  assert.equal(style.left, "", "浏览器要放大，对齐也没用");
  // 关着时窗口变了不用告诉 Worker
  s.hostEl = area(1600, 900);
  s.layout();
  assert.equal(layouts.length, 1);

  h.store.enhance = "medium";
  s.refreshLayout();
  assert.deepEqual(plain(layouts.at(-1)), [{ w: 1600, h: 900 }, "medium"]);
  assert.equal(style.width, "1600px");
  assert.notEqual(style.left, "", "canvas 就是显示的大小：对齐到设备像素");
  s.layout();
  assert.equal(layouts.length, 2, "没变不重发");

  // 多屏总览的缩略图：不增强
  s.interactive = false;
  s.layout();
  assert.deepEqual(plain(layouts.at(-1)), [null, "off"]);
  // 原始大小（1:1）显示：没有显示区域
  Object.assign(s, { interactive: true, scaleMode: "native" });
  s.layout();
  assert.deepEqual(plain(layouts.at(-1)), [null, "medium"]);
});

test("720p 本地放大保留可见区域中心，不要求被控端改传 4K", () => {
  const h = sessionHarness();
  const s = h.session;
  const style: any = {};
  const host: any = {
    scrollLeft: 0, scrollTop: 0, classList: { toggle() {} },
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 1200, height: 800 }),
  };
  const size = (v: string | undefined) => parseFloat(v ?? "0") || 0;
  const screen: any = {
    style,
    getBoundingClientRect: () => {
      const width = size(style.width), height = size(style.height);
      return {
        left: width > 1200 ? -host.scrollLeft : (1200 - width) / 2,
        top: height > 800 ? -host.scrollTop : (800 - height) / 2,
        width, height,
      };
    },
  };
  Object.assign(s, {
    sid: 7, scaleMode: "native", zoom: 1, interactive: true, hostEl: host, screen,
    frames: [{ w: 1152, h: 720 }],
    displays: [{ index: 0, name: "A", width: 3456, height: 2160 }],
    settings: { fps: 30, bitrateKbps: 1200, maxShort: 720, adaptive: true, codec: "h264" },
    applyCursor() {},
  });
  s.layout();
  assert.equal(style.width, "1152px");
  s.setScaleMode("native", 3);
  assert.equal(style.width, "3456px");
  assert.equal(style.height, "2160px");
  assert.equal(host.scrollLeft, 1128);
  assert.equal(host.scrollTop, 680);
  assert.deepEqual(plain(s.wantedView()), [{ display: 0, maxShort: 0 }]);
  assert.equal(s.settings.maxShort, 720);
  assert.equal(h.calls.some((c) => c[0] === "settings"), false);
  s.setScaleMode("fit");
  assert.equal(host.scrollLeft, 0);
  assert.equal(host.scrollTop, 0);
});

test("多屏本地缩放：按缩放后的位置摆放和定位指针，不按窗口限制每一路的分辨率", () => {
  const h = sessionHarness();
  const s = h.session;
  // 左边 1080p、右边 1280×1024，底边对齐
  const displays = [
    { index: 0, name: "A", x: 0, y: 0, width: 1920, height: 1080, primary: true },
    { index: 1, name: "B", x: 1920, y: 56, width: 1280, height: 1024, primary: false },
  ];
  Object.assign(s, { sid: 7, scaleMode: "fit", zoom: 1, interactive: true, viewport: { w: 2880, h: 1080 }, emit() {}, releaseAll() {} });
  s.onEvent({ type: "hello", hostname: "pc", os: "Windows", version: "1", displays, current: 0, shown: [0], maxStreams: 4,
    codecs: ["h264"], platform: "windows", touch: false, actions: [] });
  s.setAllDisplays(true);
  s.onEvent({ type: "displays", displays, current: 0, shown: [0, 1] });
  s.hostEl = { getBoundingClientRect: () => ({ width: 2880, height: 1080 }), classList: { toggle() {} } };
  s.frames = [{ w: 1920, h: 1080 }, { w: 1280, h: 1024 }];
  s.applyCursor = () => {};

  s.setScaleMode("native", 1.5);
  assert.equal(s.screen.style.width, "4800px");
  assert.equal(s.screen.style.height, "1620px");
  const [a, b] = s.canvases.map((c: any) => plain(c.getBoundingClientRect()));
  assert.deepEqual(a, { left: 0, top: 0, width: 2880, height: 1620 });
  assert.deepEqual(b, { left: 2880, top: 84, width: 1920, height: 1536 });
  assert.deepEqual(plain(s.wantedView()), [{ display: 0, maxShort: 0 }, { display: 1, maxShort: 0 }]);

  s.setScaleMode("native", 0.5);
  assert.equal(s.screen.style.width, "1600px");
  assert.deepEqual(plain(s.locate(1120, 284)), { stream: 1, x: 0.25, y: 0.5 });
  s.setScaleMode("localFit");
  assert.equal(s.screen.style.width, "2880px");
  assert.deepEqual(plain(s.wantedView()), [{ display: 0, maxShort: 0 }, { display: 1, maxShort: 0 }]);

  // 回到默认适应窗口：显示大小不变，又按显示区域限制分辨率
  s.setScaleMode("fit");
  assert.equal(s.screen.style.width, "2880px");
  assert.ok(s.wantedView().every((v: any) => v.maxShort > 0));
});

test("本地缩放的倍率限制在最小和最大一档之间，不是数的当 1，两种适应窗口都重置倍率", () => {
  const s = sessionHarness().session;
  Object.assign(s, { scaleMode: "fit", zoom: 1, interactive: true, hostEl: null });
  const state = () => [s.scaleMode, s.zoom];
  s.setScaleMode("native", 99);
  assert.deepEqual(state(), ["native", 4]);
  s.setScaleMode("native", NaN);
  assert.deepEqual(state(), ["native", 1]);
  s.setScaleMode("native", 2);
  s.setScaleMode("native", 0.2);
  assert.deepEqual(state(), ["native", 0.5]);
  s.setScaleMode("localFit", 0.75);
  assert.deepEqual(state(), ["localFit", 1]);
  s.setScaleMode("native", 3);
  s.setScaleMode("fit", 3);
  assert.deepEqual(state(), ["fit", 1]);
});

const granted = { sid: 7, resume: [9], hostName: "host", hostOs: "Windows", hostKey: "ab".repeat(32), safety: "123-456" };

test("选路偏好随握手发送，下一次重连才生效并清空上次的诊断", async () => {
  const attempts: string[] = [];
  const h = sessionHarness(async (_code, _resume, opts) => {
    attempts.push(opts.route);
    return granted;
  });
  const s = h.create("desktop");
  h.store.route = "preferDirect";
  await s.start();
  const route = { policy: "preferDirect", state: "handshakeFailed", round: 2 };
  h.event({ type: "stats", direct: false, route });
  assert.equal(s.stats.direct, false);
  assert.equal(s.stats.route, route);
  h.store.route = "relayOnly";
  assert.deepEqual(attempts, ["preferDirect"]);
  h.event({ type: "closed", reason: { kind: "serverLost" }, retry: true });
  await s.start();
  assert.deepEqual(attempts, ["preferDirect", "relayOnly"]);
  assert.equal(s.stats.direct, null);
  assert.equal(s.stats.route, undefined);
  s.dispose();
});

function loadStore(prefs: Map<string, string>, extra: object = {}) {
  const source = fs.readFileSync(new URL("../src/lib/store.ts", import.meta.url), "utf8")
    .replace(/^import[\s\S]*?from "[^"]+";\r?\n/gm, "");
  return vm.runInNewContext(stripTypeScriptTypes(source).replace(/\bexport\s+/g, "") + "\nstore", {
    DEFAULT_PRESET: "balanced", TOOLBAR_EDGES: [], ENHANCE_LEVELS: [], SCROLL_STYLES: [],
    localStorage: { getItem: (k: string) => prefs.get(k), setItem: (k: string, v: string) => prefs.set(k, v) },
    api: {}, ...extra,
  });
}

test("选路偏好保存在控制端，未知值回退到自动", () => {
  const prefs = new Map<string, string>();
  const load = () => loadStore(prefs);
  assert.equal(load().get().route, "auto");
  for (const policy of ["preferDirect", "relayOnly", "auto"]) {
    load().setRoute(policy);
    assert.equal(load().get().route, policy);
  }
  prefs.set("airhand.route", "invalid");
  assert.equal(load().get().route, "auto");
});

test("软件光标默认关闭，浏览器和桌面版分别保存，切换立即刷新所有桌面会话", () => {
  const prefs = new Map<string, string>();
  const web = loadStore(prefs);
  assert.equal(web.get().softwareCursor, false);
  const refreshed: number[] = [];
  for (const id of [1, 2]) {
    web.add({ id, kind: "desktop", setVisible() {}, setForeground() {}, refreshCursor() { refreshed.push(id); } });
  }
  web.setSoftwareCursor(true);
  web.setSoftwareCursor(true);
  assert.deepEqual(refreshed, [1, 2]);
  assert.equal(loadStore(prefs).get().softwareCursor, true);
  const saved: boolean[] = [];
  const desktop = loadStore(prefs, {
    __AIRHAND_SOFTWARE_CURSOR__: false,
    api: { async saveSoftwareCursor(on: boolean) { saved.push(on); } },
  });
  assert.equal(desktop.get().softwareCursor, false, "桌面版优先读取配置而不是 localStorage");
  desktop.setSoftwareCursor(true);
  desktop.setSoftwareCursor(false);
  assert.deepEqual(saved, [true, false]);
  assert.equal(loadStore(prefs).get().softwareCursor, true);
  web.setSoftwareCursor(false);
  assert.equal(loadStore(prefs).get().softwareCursor, false);
});

test("系统快捷键默认仅全屏，窗口接管只属于当前连接，不能操作时也不占用本机快捷键", () => {
  const h = sessionHarness();
  const s = h.create("desktop");
  assert.equal(s.shortcutMode, "fullscreen");
  s.setShortcutMode("focus");
  assert.equal(s.shortcutMode, "focus");
  assert.equal(h.create("desktop").shortcutMode, "fullscreen");
  s.state = "live";
  assert.equal(s.canCaptureKeyboard, false); // hello 比连接结果先到
  s.sid = 7;
  assert.equal(s.canCaptureKeyboard, true);
  s.hostPlatform = "ios";
  assert.equal(s.canCaptureKeyboard, false);
  s.hostPlatform = "windows";
  s.state = "reconnecting";
  assert.equal(s.canCaptureKeyboard, false);
});

test("标注必须等被控端允许，暂停输入，不跨显示器布局或仅观看权限", async () => {
  const h = sessionHarness(async () => granted);
  const s = h.create("desktop");
  await s.start();
  h.event(windowsHello);
  s.setInteractive(true);
  s.setAnnotating(true);
  assert.equal(s.annotating, false);
  h.event({ type: "annotation", generation: 3 });
  s.setAnnotating(true);
  assert.equal(s.input.interactive, false);
  assert.equal(s.gamePaused, false);
  assert.equal(s.canCaptureKeyboard, false);
  await Promise.resolve();
  const count = h.calls.length;
  s.screen.dispatchEvent(new Event("pointerdown"));
  s.screen.dispatchEvent(new Event("pointermove"));
  s.screen.dispatchEvent(new Event("pointerup"));
  s.sendCombo(["MetaLeft"]);
  await Promise.resolve();
  assert.equal(h.calls.length, count);
  s.annotate(3, { type: "undo" });
  h.event({ type: "annotation", generation: 4 });
  s.annotate(3, { type: "undo" });
  s.setAnnotating(false);
  assert.equal(s.input.interactive, true);
  assert.equal(s.mouseMode, "game");
  s.setAnnotating(true);
  h.event({ type: "viewOnly", on: true, locked: true });
  h.event({ type: "annotation", generation: 5 });
  s.setAnnotating(true);
  s.annotate(5, { type: "undo" });
  assert.equal(s.annotating, false);
  assert.equal(s.input.interactive, false);
  assert.deepEqual(h.calls.filter(([cmd]) => cmd === "annotate"), [
    ["annotate", 7, 3, { type: "undo" }],
    ["annotate", 7, 4, { type: "clear" }],
  ]);
  s.dispose();
});

test("标注按画面所在窗口和实际显示器命中，不把多屏间隙算在相邻屏幕上", () => {
  const { session: s } = sessionHarness();
  const popup = {};
  const a = fakeCanvas(), b = fakeCanvas();
  Object.assign(a.style, { left: "15px", width: "100px", height: "80px" });
  Object.assign(b.style, { left: "180px", width: "150px", height: "60px" });
  for (const c of [a, b]) Object.assign(c, { parentElement: s.screen });
  Object.assign(s, { canvases: [a, b], displays: [{ index: 0 }, { index: 1 }], shown: [1, 0] });
  assert.equal(s.annotationTarget(s.screen, 50, 55).display.index, 1);
  assert.equal(s.annotationTarget(s.screen, 150, 55), undefined);
  assert.equal(s.annotationTarget(s.screen, 190, 55).display.index, 0);
  Object.assign(b, { parentElement: popup });
  assert.equal(s.annotationTarget(s.screen, 190, 55), undefined);
  assert.equal(s.annotationTarget(popup, 190, 55).display.index, 0);
});

test("仅观看：主画面、弹出窗口、快捷键、手柄、剪贴板都不能操作，重连仍只接收画面和声音", async () => {
  const attempts: any[] = [];
  const h = sessionHarness(async (_code, _resume, opts, clipboard) => {
    attempts.push({ opts, clipboard });
    return granted;
  });
  const s = h.create("viewOnly");
  s.setForeground(true);
  await s.start();
  const displays = ["A", "B"].map((name, index) => ({ name, index, width: 1280, height: 720 }));
  h.event({ type: "hello", hostname: "PC", os: "Windows", platform: "windows", displays, current: 0,
    shown: [0], maxStreams: 2, actions: ["home"], codecs: ["h264"] });
  s.setInteractive(true);
  assert.equal(s.input.interactive, false);
  s.setShortcutMode("focus");
  assert.equal(s.shortcutMode, "fullscreen");
  assert.equal(s.canCaptureKeyboard, false);
  assert.equal(s.gamePaused, false);
  s.setScaleMode("native", 2);
  assert.equal(s.nativeScale, true);
  s.selectDisplay(1);
  const p = fakePopout(640, 360);
  p.screen.appendChild = () => {};
  s.attachPopout("A", p);
  const other = s.popouts.get("A").input;
  assert.equal(other.interactive, false);
  other.enqueue([{ type: "mouseMove", x: 0.5, y: 0.5 }], true);
  s.screen.dispatchEvent(new Event("blur"));
  s.screen.dispatchEvent(new Event("pointerdown"));
  s.sendCombo(["MetaLeft"]);
  s.sendSystem("home");
  s.sendText("test");
  h.event({ type: "gamepad", state: "ready" });
  s.setGamepadEnabled(true);
  s.gamepadInput([{ type: "gamepad", pad: 0, buttons: 1 }], true);
  h.event({ type: "privacy", state: "on" });
  h.event({ type: "hostMute", on: false, failed: false });
  s.setHostMute(true);
  assert.equal(s.hostMute, null);
  h.event({ type: "extension", state: "off" });
  h.event({ type: "mic", state: "ready" });
  h.event({ type: "camera", state: "available", generation: 0 });
  s.setCameraEnabled(true);
  assert.equal(s.cameraEnabled, false);
  h.event({ type: "clipboardFiles", clip: 1, items: [] });
  s.setMicEnabled(true);
  s.setPrivacy(true);
  s.setClipboardSync(true);
  assert.equal(s.offerFiles({}), false);
  assert.equal(s.remoteFiles, null);
  assert.equal(s.clipboardSync, false);
  s.setAudioEnabled(false);
  s.setAudioEnabled(true);
  s.updateSettings({ fps: 30 });
  await new Promise((r) => setTimeout(r, 15));
  h.event({ type: "closed", reason: { kind: "serverLost" }, retry: true });
  await s.start();
  assert.equal(attempts.length, 2);
  for (const { opts, clipboard } of attempts) {
    assert.equal(opts.viewOnly, true);
    assert.equal(opts.settings.drawCursor, true);
    assert.equal(opts.privacy, false);
    assert.equal(opts.audio, true);
    assert.equal(clipboard, false);
  }
  s.dispose();
  assert.deepEqual(new Set(h.calls.map(([cmd]) => cmd)), new Set(["view", "audio", "settings", "disconnect"]));
});

test("USB 视频：仅本机能启动摄像头；无读者不采集，旧代和切换连接后的请求无效", () => {
  const h = sessionHarness();
  const s = h.create("desktop");
  s.view.setScreenOutput = (gen: number) => h.calls.push(["screen", gen]);
  Object.assign(s, { state: "live", sid: 7, foreground: true });
  const status = (generation: number, state: string) => s.onEvent({ type: "camera", generation, state });
  status(1, "streaming");
  s.setCameraEnabled(true);
  assert.equal(s.cameraEnabled, false);
  status(0, "available");
  s.setCameraEnabled(true);
  status(1, "ready");
  assert.ok(!h.calls.some(c => c[0] === "cameraStart"));
  status(1, "streaming");
  status(1, "streaming");
  status(1, "ready");
  s.setCameraEnabled(false);
  s.setCameraEnabled(true);
  status(1, "streaming");
  status(2, "streaming");
  s.setScreenEnabled(true);
  s.onScreenStatus(1, "streaming");
  s.setVisible(false, true);
  assert.equal(s.videoMode, "active", "最小化不暂停 OBS");
  s.setForeground(false);
  status(2, "streaming");
  s.onScreenStatus(1, "streaming");
  assert.equal(s.screenEnabled, false);
  assert.equal(s.cameraEnabled, false);
  assert.equal(s.videoMode, "paused");
  assert.deepEqual(h.calls.filter(c => c[0] === "cameraStart"), [["cameraStart", 1], ["cameraStart", 2]]);
  assert.deepEqual(h.calls.filter(c => c[0] === "camera").map(c => c[2]), [1, 0, 2, 0]);
  assert.deepEqual(h.calls.filter(c => c[0] === "screen"), [["screen", 1], ["screen", 0]]);
});

test("会话内切换仅观看：立即收回输入，等对方确认才恢复，不能绕过本机限制", async () => {
  const h = sessionHarness(async () => granted);
  const s = h.create("desktop");
  await s.start();
  h.event({ type: "hello", hostname: "PC", os: "Windows", platform: "windows", displays: [], current: 0,
    shown: [0], maxStreams: 1, actions: [], codecs: ["h264"] });
  s.setInteractive(true);
  s.setViewOnly(true);
  assert.equal(s.viewOnly, false); // 对方还没声明支持
  h.event({ type: "viewOnly", on: false, locked: false });
  h.event({ type: "clipboardFiles", clip: 3, items: [] });
  h.event({ type: "hostMute", on: true, failed: false });
  s.setViewOnly(true);
  assert.equal(s.viewOnly, true);
  assert.equal(s.input.interactive, false);
  assert.equal(s.canCaptureKeyboard, false);
  assert.equal(s.clipboardSync, false);
  assert.equal(s.remoteFiles, null);
  assert.equal(s.hostMute, null);
  s.sendText("blocked");
  h.event({ type: "viewOnly", on: true, locked: false });
  s.setViewOnly(false);
  assert.equal(s.input.interactive, false);
  h.event({ type: "viewOnly", on: false, locked: false });
  assert.equal(s.input.interactive, true);
  assert.equal(s.clipboardSync, true);
  h.event({ type: "viewOnly", on: true, locked: true });
  s.setViewOnly(false);
  assert.equal(s.input.interactive, false);
  assert.equal(s.sid, granted.sid);
  assert.deepEqual(h.calls.filter(([cmd]) => cmd === "viewOnly" || cmd === "input" || cmd === "disconnect"),
    [["viewOnly", 7, true], ["viewOnly", 7, false]]);
  s.dispose();
});

test("以仅观看连接后可切回控制，解除本机限制本身不会恢复控制，重连沿用最后的选择", async () => {
  const modes: boolean[] = [];
  const h = sessionHarness(async (_code, _resume, opts) => {
    modes.push(!!opts.viewOnly);
    return granted;
  });
  const s = h.create("viewOnly");
  await s.start();
  h.event({ type: "hello", hostname: "PC", os: "Windows", platform: "windows", displays: [], current: 0,
    shown: [0], maxStreams: 1, actions: [], codecs: ["h264"] });
  h.event({ type: "viewOnly", on: true, locked: true });
  h.event({ type: "viewOnly", on: true, locked: false });
  assert.equal(s.canCaptureKeyboard, false);
  s.setViewOnly(false);
  assert.equal(s.canCaptureKeyboard, false);
  h.event({ type: "viewOnly", on: false, locked: false });
  assert.equal(s.canCaptureKeyboard, true);
  h.event({ type: "closed", reason: { kind: "serverLost" }, retry: true });
  await s.start();
  assert.deepEqual(modes, [true, false]);
  assert.equal(s.viewOnlyLocked, null);
  s.dispose();
});

test("开始时的画质和要不要声音在连接选项里（对方在握手里就知道），连上之后不再另外发", async () => {
  let opts: any;
  const h = sessionHarness(async (_code, _resume, o) => {
    opts = o;
    return granted;
  });
  const s = h.session;
  let enabled = 0;
  const settings = { fps: 60, bitrateKbps: 8000, maxShort: 1080, adaptive: true, codec: "h265" };
  Object.assign(s, {
    settings, audioEnabled: true, foreground: true, audioOn: false,
    audio: { enable() { enabled++; }, disable() {} },
  });
  // 用真正的 syncAudio：连上之后声音已经开着，不用再发 audio 命令
  delete s.syncAudio;
  await s.start();
  // 沙箱里建的对象原型不同，按 JSON 比较
  assert.deepEqual(JSON.parse(JSON.stringify(opts.settings)), settings);
  assert.equal(opts.audio, true);
  assert.equal(s.audioOn, true);
  assert.equal(enabled, 1);
  assert.deepEqual(h.calls.filter((c) => Array.isArray(c) && (c[0] === "audio" || c[0] === "settings")), []);

  // 不在前台（例如切到了别的标签）：开始时不要声音
  let opts2: any;
  const h2 = sessionHarness(async (_code, _resume, o) => {
    opts2 = o;
    return granted;
  });
  Object.assign(h2.session, { settings, audioEnabled: true, foreground: false });
  await h2.session.start();
  assert.equal(opts2.audio, false);
});

test("后台会话：握手和切换标签都按帧率同比降码率，弹出窗口和切回前台恢复原画质", async () => {
  let initial: any;
  const h = sessionHarness(async (_code, _resume, opts) => {
    initial = opts.settings;
    return granted;
  });
  const s = h.session;
  const settings = Object.freeze({ fps: 60, bitrateKbps: 12000, maxShort: 1080, adaptive: true, codec: "h264" });
  const background = { ...settings, fps: 5, bitrateKbps: 1000 };
  s.settings = settings;
  s.input.releaseAll = () => {};
  s.view.requestKeyframe = () => {};
  s.setVisible(false);
  await s.start();
  assert.deepEqual(plain(initial), background);

  s.setVisible(true);
  s.setVisible(false);
  const popout = fakePopout(1280, 720);
  s.attachPopout("B", popout);
  popout.close();
  const sent = h.calls.filter((c) => c[0] === "settings").map((c) => plain(c[2]));
  assert.deepEqual(sent, [settings, background, settings, background]);
  assert.equal(s.settings, settings);
});

test("后台限速：按当前画质计算整数 kbps，不低于协议下限，不提高低帧率", () => {
  const s = sessionHarness().session;
  s.setVisible(false);
  for (const [fps, bitrateKbps, wantFps, wantKbps] of [
    [30, 4000, 5, 667],
    [120, 500, 5, 100],
    [5, 1200, 5, 1200],
    [2, 500, 2, 500],
  ]) {
    const settings = { fps, bitrateKbps, maxShort: 720, adaptive: false, codec: "h265" };
    s.updateSettings(settings);
    assert.deepEqual(plain(s.effectiveSettings()), { ...settings, fps: wantFps, bitrateKbps: wantKbps });
  }
});

function storeHarness(api: object = {}) {
  const source = fs.readFileSync(new URL("../src/lib/store.ts", import.meta.url), "utf8")
    .replace(/^import[\s\S]*?from "[^"]+";\r?\n/gm, "");
  return vm.runInNewContext(stripTypeScriptTypes(source).replace(/\bexport\s+/g, "") + "\n({store, observeServer, selectedRelay, visibleRelay})", {
    api, sameDevice,
    DEFAULT_PRESET: "balanced", TOOLBAR_EDGES: [], ENHANCE_LEVELS: [], SCROLL_STYLES: [],
  });
}

test("两个服务器分配相同控制码、sid：切换主页不迁移标签，状态、上线通知、命令和重连按原服务器路由", async () => {
  const h = sessionHarness();
  const fakeLink = () => {
    const sent: any[] = [];
    const link = {
      sent, connects: 0, disposed: false,
      status: (_s: any) => {}, online: (_code: number) => {},
      serverStatus: async () => ({ state: "connecting" }),
      onServerStatus(cb: (s: any) => void) { link.status = cb; return () => {}; },
      onHostOnline(cb: (code: number) => void) { link.online = cb; return () => {}; },
      view: () => h.session.view,
      async connect() { link.connects++; return granted; },
      async command(c: any) { sent.push(c); },
      dispose() { link.disposed = true; },
    };
    return link;
  };
  const a = fakeLink(), b = fakeLink();
  let opens = 0;
  const { store, observeServer, selectedRelay, visibleRelay } = storeHarness(Object.assign(a, {
    serverSettings: { open(server: string) { opens++; assert.equal(server, "b:4433"); return b; } },
  }));
  observeServer(a);
  const app = { server: "a:4433" };
  const cfg = { ...app, fingerprint: "", relays: [{ name: "B", server: "b:4433", fingerprint: "" }] };
  store.configureServers(app, cfg);
  assert.equal(opens, 0, "还没选择就不连接");
  a.status({ state: "connected" });
  const first = h.create("desktop", selectedRelay(store.get()));
  await first.start();
  store.add(first);
  store.patchDraft({ code: "123456", pairing: "987654" });
  store.selectServer("b:4433");
  assert.equal(store.get().draft.pairing, "");
  assert.equal(store.get().draft.code, "");
  assert.equal(visibleRelay(store.get()).link, a);
  b.status({ state: "connected" });
  const second = h.create("desktop", selectedRelay(store.get()));
  await second.start();
  store.add(second);
  assert.equal(first.sid, second.sid);
  assert.equal(first.code, second.code);
  store.selectServer("a:4433");
  assert.equal(visibleRelay(store.get()).link, b);
  second.setClipboardSync(false);
  assert.equal(b.sent.at(-1).cmd, "clipboardSync");
  assert.equal(a.sent.some((m) => m.cmd === "clipboardSync"), false);
  b.status({ state: "disconnected", reason: { kind: "serverLost" } });
  assert.equal(selectedRelay(store.get()).status.state, "connected");
  assert.equal(visibleRelay(store.get()).problem.kind, "serverLost");
  first.state = second.state = "waiting";
  b.online(123456);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual([a.connects, b.connects], [1, 2]);
  second.state = "reconnecting";
  second.closedReason = { kind: "serverLost" };
  b.status({ state: "connected" });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual([a.connects, b.connects], [1, 3]);
  store.selectServer("b:4433");
  assert.equal(opens, 1);
  store.selectServer("a:4433");
  assert.equal(b.disposed, false);
  store.remove(second.id);
  assert.equal(b.disposed, true);
  assert.equal(a.disposed, false);
  assert.equal(a.sent.some((m) => m.cmd === "disconnect"), false);
  store.remove(first.id);
  assert.deepEqual(plain(store.get().recent.map((r: any) => r.server)), ["a:4433", "b:4433"]);
  store.configureServers(app, { ...cfg, relays: [] });
  assert.equal(store.get().recent.length, 1, "移除服务器后不能把它的最近连接转给主服务器");
});

test("控制台最小化时暂停视频，不切换前台会话；恢复到总览时恢复各自画质并要关键帧", () => {
  const { store } = storeHarness();
  const a = sessionHarness(), b = sessionHarness();
  const settings = Object.freeze({ fps: 120, bitrateKbps: 10000, maxShort: 0, adaptive: true, codec: "h265" });
  const background = { ...settings, fps: 5, bitrateKbps: 417 };
  const paused = { ...background, videoPaused: true };
  for (const [id, h] of [a, b].entries()) {
    Object.assign(h.session, { id: `s${id}`, sid: 7, kind: "desktop", settings, interactive: false, gamepadClaimed: false });
  }
  store.add(a.session);
  store.setConsoleHidden(true);
  store.setConsoleHidden(true);
  assert.equal(a.session.foreground, true);
  assert.deepEqual(plain(a.calls), [["settings", 7, paused]]);
  store.setConsoleHidden(false);
  assert.deepEqual(plain(a.calls.slice(1)), [["settings", 7, settings], ["keyframe"]]);
  store.add(b.session);
  assert.deepEqual(plain(a.session.effectiveSettings()), background);
  store.setConsoleHidden(true);
  store.setView("grid");
  for (const h of [a, b]) assert.deepEqual(plain(h.session.effectiveSettings()), paused);
  b.session.updateSettings({ ...settings, fps: 60 });
  assert.equal(b.session.effectiveSettings().videoPaused, true);
  store.setConsoleHidden(false);
  for (const h of [a, b]) {
    assert.deepEqual(plain(h.calls.slice(-2)), [["settings", 7, h.session.settings], ["keyframe"]]);
    assert.equal(h.session.foreground, false);
  }
  assert.equal(a.session.settings, settings);
});

test("控制台隐藏后只保留可见弹窗；最后一个弹窗最小化、还原、关闭时重新判断", () => {
  const { session: s, calls } = sessionHarness();
  const settings = { fps: 60, bitrateKbps: 8000, maxShort: 720, adaptive: false, codec: "h264" };
  Object.assign(s, { sid: 7, settings });
  s.input.releaseAll = () => {};
  const a = fakePopout(1280, 720), b = fakePopout(1280, 720);
  s.attachPopout("A", a);
  s.attachPopout("B", b);
  s.setVisible(true, true);
  a.hide(true);
  assert.deepEqual(plain(s.effectiveSettings()), settings);
  b.hide(true);
  a.hide(false);
  a.close();
  b.close();
  const paused = { ...settings, fps: 5, bitrateKbps: 667, videoPaused: true };
  assert.deepEqual(plain(calls.filter((c) => c[0] === "settings" || c[0] === "keyframe")), [
    ["settings", 7, paused], ["settings", 7, settings], ["keyframe"], ["settings", 7, paused],
  ]);
});

test("暂停状态随重连握手发送，连接期间还原到后台，即使限速参数相同也要撤回暂停", async () => {
  let initial: any;
  const h = sessionHarness(async (_code, _resume, opts) => {
    initial = opts.settings;
    return granted;
  });
  const s = h.session;
  s.settings = { fps: 60, bitrateKbps: 12000, maxShort: 1080, adaptive: true, codec: "h264" };
  s.setVisible(false, true);
  const connecting = s.start();
  s.setVisible(false, false);
  await connecting;
  const background = { ...s.settings, fps: 5, bitrateKbps: 1000 };
  assert.deepEqual(plain(initial), { ...background, videoPaused: true });
  assert.deepEqual(plain(h.calls.filter((c) => c[0] === "settings" || c[0] === "keyframe")), [
    ["settings", granted.sid, background], ["keyframe"],
  ]);
});

test("游戏模式：连接选项里就让对方把光标画进画面；换了模式马上发新的画质；保存的画质里不带它", async () => {
  let opts: any;
  const h = sessionHarness(async (_code, _resume, o) => {
    opts = o;
    return granted;
  });
  const s = h.session;
  // 保存的画质里就算带着（之前存的、Rust 那边读回来的）也不算数：只看鼠标模式
  const settings = { fps: 60, bitrateKbps: 8000, maxShort: 1080, adaptive: true, codec: "h265", drawCursor: false };
  const input: any = { ...s.input, mode: "game", relative: true };
  Object.assign(s, { settings, input });
  await s.start();
  assert.equal(opts.settings.drawCursor, true);
  assert.equal(s.settings.drawCursor, false, "the saved quality isn't touched");
  assert.deepEqual(h.calls.filter((c) => Array.isArray(c) && c[0] === "settings"), []);

  // 换成自动模式：发不带 drawCursor 的画质
  input.mode = "auto";
  s.pushSettings();
  const sent = h.calls.filter((c) => Array.isArray(c) && c[0] === "settings");
  assert.equal(sent.length, 1);
  assert.equal("drawCursor" in sent[0][2], false);

  // 本机指针：游戏模式锁定着不显示，放开了（没锁定）显示普通的指针，好去点画面
  const style = s.screen.style;
  input.mode = "game";
  s.refreshCursor();
  assert.equal(style.cursor, "none");
  input.relative = false;
  s.refreshCursor();
  assert.equal(style.cursor, "default");
});

test("对方是手机：没有鼠标模式，记着的游戏模式也改回自动（不让对方画光标）", () => {
  const h = sessionHarness();
  const s = h.session;
  const modes: any[] = [];
  const input: any = { mode: "game", reset() {}, setMode(m: string, notify: boolean) { modes.push([m, notify]); this.mode = m; } };
  Object.assign(s, { sid: 7, settings: { fps: 30, bitrateKbps: 4000, maxShort: 1080, adaptive: true, codec: "h264" }, input });
  h.session.onEvent({
    type: "hello", hostname: "phone", os: "Android 15", platform: "android", actions: [], version: "0.3.0",
    displays: [], current: 0, shown: [], codecs: ["h264"],
  });
  assert.deepEqual(modes, [["auto", false]]);
  const sent = h.calls.filter((c) => Array.isArray(c) && c[0] === "settings");
  assert.equal(sent.length, 1);
  assert.equal("drawCursor" in sent[0][2], false);
});

test("端到端：记下对方的公钥、之后只认它；要配对码时不自动重连，输入之后带着它连一次", async () => {
  const tried: any[] = [];
  let answer: () => Promise<any> = async () => { throw { kind: "pairingRequired" }; };
  const h = sessionHarness(async (_code, _resume, opts) => {
    tried.push({ hostKey: opts.hostKey, pairing: opts.pairing });
    return answer();
  });
  await h.session.connect().catch((e: any) => h.session.scheduleRetry(e));
  assert.equal(h.session.state, "closed", "要用户输入配对码，不自动重连");
  assert.equal(h.timers.length, 0);

  answer = async () => granted;
  h.session.pairWith("482 913");
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(tried.at(-1), { hostKey: null, pairing: "482913" });
  assert.equal(h.session.hostKey, granted.hostKey);
  assert.equal(h.session.safety, "123-456");

  // 之后重连：带着记下的公钥，不再带配对码
  h.session.sid = null;
  await h.session.connect();
  assert.deepEqual(tried.at(-1), { hostKey: granted.hostKey, pairing: null });

  // 对方的身份变了：不自动重连，也不能不验证就换成新的；用户输入配对码重新配对，配对码认的是对方，记下新的
  answer = async () => { throw { kind: "hostKeyChanged" }; };
  h.session.sid = null;
  await h.session.connect().catch((e: any) => h.session.scheduleRetry(e));
  assert.equal(h.session.state, "closed");
  assert.equal("trustNewIdentity" in h.session, false);
  const changed = { ...granted, hostKey: "cd".repeat(32) };
  answer = async () => changed;
  h.session.pairWith("135 790");
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(tried.at(-1), { hostKey: granted.hostKey, pairing: "135790" });
  assert.equal(h.session.hostKey, changed.hostKey);
});

test("从我的设备打开不在线的设备：带着凭证等它上线，不再拿控制码试一次（那样会算一次猜错）", async () => {
  const tried: any[] = [];
  const h = sessionHarness(async (_code, resume) => {
    tried.push(resume);
    throw { kind: "hostOffline" };
  });
  h.session.resume = [1, 2, 3];
  await h.session.open();
  assert.deepEqual(tried, [[1, 2, 3]]);
  assert.equal(h.session.state, "waiting");
});

test("凭证作废了（kicked）：还没连上过就用控制码直接连，连上过就不再自动重连", async () => {
  const tried: any[] = [];
  const h = sessionHarness(async (_code, resume) => {
    tried.push(resume);
    if (resume !== null) throw { kind: "kicked" };
    return granted;
  });
  h.session.resume = [1];
  await h.session.open();
  assert.deepEqual(tried, [[1], null]);
  assert.equal(h.session.sid, 7);
  assert.deepEqual(h.session.resume, [9]);

  // 连上过之后断了，重连时凭证已经作废（断线期间对方断开了所有控制端）：不自动用控制码连回去
  tried.length = 0;
  h.session.sid = null;
  await h.session.connect().catch((e: any) => h.session.scheduleRetry(e));
  assert.deepEqual(tried, [[9]]);
  assert.equal(h.session.state, "closed");
  assert.equal(h.session.closedReason.kind, "kicked");
  assert.equal(h.session.resume, null, "之后手动重连是普通的连接请求");
});

test("光标形状按槽位缓存：只带槽位的包换成缓存里的形状，新的会话清空", () => {
  const h = sessionHarness();
  const s = h.session;
  Object.assign(s, { input: { reset() {}, setRemoteCursorHidden() {} }, applyCursor() {} });
  const header = (flags: number, slot: number, w = 0) => {
    const b = new Uint8Array(media.HEADER_LEN + w * w * 4);
    b[0] = media.CURSOR;
    b[1] = flags;
    b[2] = slot;
    b[3] = media.HEADER_LEN;
    const dv = new DataView(b.buffer);
    dv.setUint16(8, w, true);
    dv.setUint16(10, w, true);
    b.fill(slot, media.HEADER_LEN);
    return b;
  };
  const push = (b: Uint8Array) => s.onCursor(b);
  push(header(1 | 2, 3, 2));
  const three = s.cursorRaw;
  assert.equal(three.w, 2);
  push(header(1 | 2, 5, 1));
  assert.equal(s.cursorRaw.w, 1);
  push(header(1 | 4, 3));
  assert.equal(s.cursorRaw, three, "槽位 3 里的形状");
  assert.equal(three.rgba[0], 3);
  // 缓存里没有的槽位（不应该发生）：保持原样
  push(header(1 | 4, 9));
  assert.equal(s.cursorRaw, three);
  // 只改可见性
  push(header(0, 0));
  assert.equal(s.cursorRaw, three);
  assert.equal(s.cursorVisible, false);
  // 新的会话：槽位从头开始
  void s.start();
  assert.equal(s.cursorSlots.size, 0);
});

test("光标画在画面里（对方拖动、缩放窗口）：默认照样显示本地光标，设置里关了就不显示；鼠标照常用绝对坐标", () => {
  const h = sessionHarness();
  const s = h.session;
  h.store.localCursor = true;
  const style = s.screen.style;
  const hidden: boolean[] = [];
  Object.assign(s.input, { relative: false, setRemoteCursorHidden(h: boolean) { hidden.push(h); } });
  const push = (flags: number) => {
    const b = new Uint8Array(media.HEADER_LEN);
    b[0] = media.CURSOR;
    b[1] = flags;
    b[3] = media.HEADER_LEN;
    s.onCursor(b);
  };
  push(1);
  assert.equal(style.cursor, "default", "还没有形状：普通的指针");
  push(1 | 8);
  assert.equal(style.cursor, "default", "默认照样显示本机的光标");
  h.store.localCursor = false;
  s.refreshCursor();
  assert.equal(style.cursor, "none", "关掉之后马上不显示");
  push(1);
  assert.equal(style.cursor, "default", "画面里没有光标了：照常显示");
  push(1 | 8);
  assert.equal(style.cursor, "none");
  assert.deepEqual(hidden, [false, false, false, false], "一直没有改发相对移动");
});

test("软件光标只替换自动和桌面模式的本机指针，主窗口和独立窗口一起生效，不要求对方画光标", () => {
  const { session: s, store, calls } = sessionHarness();
  const rendered: any[] = [];
  const input = (name: string) => ({
    mode: "auto", relative: false,
    cursor: { set(shape: string, software: boolean) { rendered.push([name, shape, software]); } },
  });
  Object.assign(s, { input: input("main"), hostPlatform: "mac", cursorVisible: true });
  s.popouts.set("B", { input: input("B") });
  const check = (shape: string, software: boolean) => {
    s.refreshCursor();
    assert.deepEqual(rendered.splice(0), [["main", shape, software], ["B", shape, software]]);
  };
  check("default", false);
  store.softwareCursor = true;
  check("default", true);
  assert.equal(s.effectiveSettings().drawCursor, undefined);
  s.cursorInFrame = true;
  store.localCursor = false;
  check("none", true);
  store.localCursor = true;
  check("default", true);
  s.cursorVisible = false;
  for (const i of s.inputs) i.relative = true;
  check("none", true);
  for (const i of s.inputs) { i.mode = "desktop"; i.relative = false; }
  check("default", true);
  for (const i of s.inputs) i.mode = "game";
  check("default", false);
  for (const i of s.inputs) i.relative = true;
  check("none", false);
  assert.equal(s.effectiveSettings().drawCursor, true);
  s.mode = "viewOnly";
  check("default", false);
  assert.deepEqual(calls, []);
});

test("手柄：对方说了能不能接、正在查看并可以操作时才交给这个会话；能接时发，接不了时按下按钮说一声为什么；震动交给手柄", () => {
  const h = sessionHarness();
  const s = h.session;
  const sent: any[] = [];
  Object.assign(s, {
    sid: 7, foreground: false, interactive: false, gamepadState: null, gamepadDetail: null, gamepadEnabled: true,
    gamepadClaimed: false, gamepadTold: false, notice: null, hostPlatform: "windows",
    input: { enqueue: (events: any[], urgent: boolean) => sent.push([plain(events), urgent]), releaseAll() {}, interactive: false },
    layout() {},
  });
  const hub = () => h.calls.filter((c) => Array.isArray(c) && ["claim", "release", "resync"].includes(c[0])).map((c) => c[0]);
  const press = [{ type: "gamepad", pad: 0, buttons: 0x1000 }];

  // 对方还没说（手机、版本旧的不会说）：就算在前台也不要手柄
  s.setForeground(true);
  s.setInteractive(true);
  assert.deepEqual(hub(), []);
  // 对方缺驱动：交给这个会话（按下按钮时要说一声），但不发
  s.onEvent({ type: "gamepad", state: "noDriver", detail: null });
  assert.deepEqual(hub(), ["claim"]);
  s.gamepadInput([{ type: "gamepad", pad: 0, leftX: 900 }], false);
  assert.equal(s.notice, null, "只动了摇杆：不说");
  s.gamepadInput(press, true);
  assert.deepEqual(plain(s.notice), { kind: "gamepadUnavailable", state: "noDriver", platform: "windows", detail: null });
  s.notice = null;
  s.gamepadInput(press, true);
  assert.equal(s.notice, null, "一次连接只说一次");
  assert.deepEqual(sent, []);
  // 对方装好了驱动：重发手柄现在的样子，之后照常发（按钮马上发）
  s.onEvent({ type: "gamepad", state: "ready", detail: null });
  assert.deepEqual(hub(), ["claim", "resync"]);
  s.gamepadInput(press, true);
  assert.deepEqual(sent, [[press, true]]);
  // 插不上：照样发（对方在用到时重试）
  s.onEvent({ type: "gamepad", state: "failed", detail: "timeout" });
  s.gamepadInput(press, true);
  assert.equal(sent.length, 2);
  // 震动交给手柄
  s.onEvent({ type: "rumble", pad: 1, large: 200, small: 10 });
  assert.deepEqual(h.calls.at(-1), ["rumble", 1, 200, 10]);
  // 关掉开关：对方拔掉所有手柄，之后不发；打开时重发现在的样子
  s.setGamepadEnabled(false);
  assert.deepEqual(sent.at(-1), [[0, 1, 2, 3].map((pad) => ({ type: "gamepadRemoved", pad })), true]);
  s.gamepadInput(press, true);
  assert.equal(sent.length, 3);
  s.setGamepadEnabled(true);
  assert.deepEqual(hub(), ["claim", "resync", "resync"]);
  // 切走、断开：不再交给它
  s.setInteractive(false);
  assert.deepEqual(hub(), ["claim", "resync", "resync", "release"]);
  s.setInteractive(true);
  s.sid = null;
  s.syncGamepads();
  assert.deepEqual(hub(), ["claim", "resync", "resync", "release", "claim", "release"]);
});

test("麦克风：对方说了能接、开关打开、正在查看时才告诉对方打开；对方 ready 才采集；切走、断开、本机不允许时关掉", async () => {
  const h = sessionHarness();
  const s = h.session;
  const capture: string[] = [];
  let refuse: string | null = null;
  Object.assign(s, {
    sid: 7, foreground: true, micEnabled: false, micState: null, micDetail: null, micError: null,
    micOn: false, micCapturing: false,
    mic: {
      start: async () => {
        capture.push("start");
        if (refuse) throw refuse;
      },
      stop: () => capture.push("stop"),
    },
  });
  delete s.syncMic;
  const mics = () => h.calls.filter((c) => Array.isArray(c) && c[0] === "mic").map((c) => c[2]);
  const settle = () => new Promise((r) => setTimeout(r, 0));

  // 对方还没说（版本旧的对方不会说）：开关打开也不发
  s.setMicEnabled(true);
  assert.deepEqual(mics(), []);
  // 对方最初没有驱动，后来装上了：准备设备期间不采集，也不重复发送打开请求
  s.onEvent({ type: "mic", state: "noDriver", detail: "usbip-win2 is not installed" });
  assert.equal(s.micDetail, "usbip-win2 is not installed");
  s.onEvent({ type: "mic", state: "preparing", detail: null });
  // 旧版本的 Windows 被控端（Steam Streaming Microphone）也一样
  s.onEvent({ type: "mic", state: "steamMissing", detail: null });
  s.onEvent({ type: "mic", state: "noDevice", detail: null });
  s.onEvent({ type: "mic", state: "setupFailed", detail: "restart required" });
  assert.equal(s.micDetail, "restart required");
  assert.deepEqual(mics(), [true]);
  assert.deepEqual(capture, []);
  // 设备有了：开始采集，不用再告诉对方
  s.onEvent({ type: "mic", state: "ready", detail: null });
  assert.deepEqual(capture, ["start"]);
  assert.equal(s.micLive, true);
  assert.deepEqual(mics(), [true]);
  // 对方打不开了：停止采集，对方还开着（它在重试）
  s.onEvent({ type: "mic", state: "failed", detail: "0x8889000A" });
  assert.deepEqual(capture, ["start", "stop"]);
  assert.equal(s.micDetail, "0x8889000A");
  s.onEvent({ type: "mic", state: "ready", detail: null });
  // 切到别的标签：对方放开设备，切回来再打开
  s.setForeground(false);
  assert.deepEqual(mics(), [true, false]);
  assert.deepEqual(capture, ["start", "stop", "start", "stop"]);
  s.setForeground(true);
  assert.deepEqual(mics(), [true, false, true]);
  // 本机不允许用麦克风：开关关掉、告诉对方，原因留着；再打开时清掉
  s.setMicEnabled(false);
  refuse = "denied";
  s.setMicEnabled(true);
  await settle();
  assert.equal(s.micError, "denied");
  assert.equal(s.micEnabled, false);
  assert.equal(s.micLive, false);
  assert.deepEqual(mics(), [true, false, true, false, true, false]);
  refuse = null;
  s.setMicEnabled(true);
  assert.equal(s.micError, null);
  assert.equal(s.micLive, true);
  // 会话断了：停止采集，不用告诉（对方已经不在了）；对方不支持时什么也不发
  const sent = mics().length;
  s.sid = null;
  s.syncMic();
  assert.equal(capture.at(-1), "stop");
  assert.equal(mics().length, sent);
  s.sid = 8;
  s.micState = "unsupported";
  s.syncMic();
  assert.equal(mics().length, sent);
});

/** 用真正的 syncMic / syncAudio 的会话：本机麦克风、声音的开关记在 local 里 */
function callHarness(micState: string | null, micEnabled = false) {
  const h = sessionHarness();
  const s = h.session;
  const local: string[] = [];
  Object.assign(s, {
    sid: 7, state: "live", mode: "desktop", foreground: true,
    micEnabled, micState, micDetail: null, micError: null, micOn: false, callMicOn: false, micCapturing: false,
    callState: null, callDetail: null, inCall: false, callSince: null, micBeforeCall: false,
    audioEnabled: false, audioOn: false, notice: null, audioError: null,
    audio: { enable: () => local.push("play"), disable: () => local.push("silence") },
    mic: { start: async () => { local.push("record"); }, stop: () => local.push("stopRecording") },
  });
  delete s.syncMic;
  delete s.syncAudio;
  const sent = (cmd: string) => h.calls.filter((c) => Array.isArray(c) && c[0] === cmd).map((c) => c[2]);
  return { h, s, local, sent };
}

test("语音通话：对方说了才能打；发起时告诉对方、打开麦克风，接通了才发麦克风、开始计时；挂断时麦克风回到原样", () => {
  const { s, local, sent } = callHarness("noDriver");
  // 对方没允许、正在和别人通话：打不了
  s.onEvent({ type: "call", state: "notAllowed", detail: null });
  assert.equal(s.callState, "notAllowed");
  assert.equal(s.canCall, false);
  s.startCall();
  s.onEvent({ type: "call", state: "busy", detail: null });
  s.startCall();
  assert.deepEqual(sent("call"), []);
  assert.equal(s.inCall, false);

  s.onEvent({ type: "call", state: "ready", detail: null });
  assert.equal(s.canCall, true);
  s.startCall();
  assert.deepEqual(sent("call"), [true]);
  assert.equal(s.inCall, true);
  assert.equal(s.micEnabled, true);
  // 关着声音也要播放（对方说话混在远程声音里）；接通之前不发麦克风，也不让对方去准备虚拟麦克风
  assert.deepEqual(sent("audio"), [true]);
  assert.deepEqual(sent("mic"), []);
  assert.equal(s.callSince, null);
  // 发起之前的 ready 晚到了：接着等
  s.onEvent({ type: "call", state: "ready", detail: null });
  assert.equal(s.inCall, true);

  // 接通：开始计时、通过独立 callMic 发麦克风（绝不发 cmd: "mic"，不触碰虚拟麦克风）
  const before = Date.now();
  s.onEvent({ type: "call", state: "active", detail: null });
  assert.ok(typeof s.callSince === "number" && s.callSince >= before);
  assert.deepEqual(sent("mic"), []);
  assert.deepEqual(sent("callMic"), [true]);
  assert.deepEqual(local, ["play", "record"]);
  assert.equal(s.micLive, true);
  // 切到别的标签：通话不断
  s.setForeground(false);
  assert.deepEqual(sent("callMic"), [true]);
  assert.deepEqual(sent("audio"), [true]);
  s.setForeground(true);

  // 静音：不发声音，通话还在
  s.setCallMuted(true);
  assert.equal(s.callMuted, true);
  assert.equal(s.inCall, true);
  assert.deepEqual(sent("callMic"), [true, false]);
  s.setCallMuted(false);
  assert.equal(s.callMuted, false);
  assert.deepEqual(sent("callMic"), [true, false, true]);

  // 对方的设备出错在重试：先不发麦克风，通话和计时都留着；恢复后接着发
  const since = s.callSince;
  s.onEvent({ type: "call", state: "failed", detail: "0x88890004" });
  assert.equal(s.inCall, true);
  assert.equal(s.callDetail, "0x88890004");
  assert.equal(s.callSince, since);
  assert.deepEqual(sent("callMic"), [true, false, true, false]);
  s.onEvent({ type: "call", state: "active", detail: null });
  assert.equal(s.callSince, since);
  assert.deepEqual(sent("callMic"), [true, false, true, false, true]);

  // 挂断：告诉对方，麦克风回到通话前（关着），声音回到用户的开关（关着），全程从未发过 cmd: "mic"
  s.hangUp();
  assert.deepEqual(sent("call"), [true, false]);
  assert.equal(s.inCall, false);
  assert.equal(s.callSince, null);
  assert.equal(s.micEnabled, false);
  assert.deepEqual(sent("mic"), []);
  assert.deepEqual(sent("audio"), [true, false]);
  assert.equal(s.canCall, true);
  // 对方在收到挂断之前回的接通：再说一遍不要
  s.onEvent({ type: "call", state: "ready", detail: null });
  s.startCall();
  s.hangUp();
  s.onEvent({ type: "call", state: "active", detail: null });
  assert.deepEqual(sent("call"), [true, false, true, false, false]);
  assert.equal(s.inCall, false);
});

test("语音通话：通话前开着的虚拟麦克风挂断后恢复；切仅观看不断通话，仅观看也可通话；播接通与挂断提示音", () => {
  const { h, s, sent } = callHarness("ready", true);
  s.syncMic();
  assert.deepEqual(sent("mic"), [true]);
  s.onEvent({ type: "call", state: "ready", detail: null });
  // 发起通话：关掉虚拟麦克风转发；接通后走独立 callMic，不再发 cmd: "mic"
  s.startCall();
  assert.deepEqual(sent("mic"), [true, false]);
  s.onEvent({ type: "call", state: "active", detail: null });
  assert.deepEqual(sent("mic"), [true, false]);
  assert.deepEqual(sent("callMic"), [true]);
  assert.deepEqual(h.chimes, ["join"]);
  // 挂断后恢复之前开着的虚拟麦克风，并播挂断音
  s.hangUp();
  assert.equal(s.micEnabled, true);
  assert.deepEqual(sent("mic"), [true, false, true]);
  assert.deepEqual(h.chimes, ["join", "leave"]);

  // 对方关掉了允许通话：本机这边结束，不用再告诉对方
  s.onEvent({ type: "call", state: "ready", detail: null });
  s.startCall();
  s.onEvent({ type: "call", state: "active", detail: null });
  s.onEvent({ type: "call", state: "notAllowed", detail: null });
  assert.equal(s.inCall, false);
  assert.equal(s.callSince, null);
  assert.equal(s.micEnabled, true);
  assert.deepEqual(sent("call"), [true, false, true]);

  // 对方那边结束了（接通过之后回到 ready）
  s.onEvent({ type: "call", state: "ready", detail: null });
  s.startCall();
  s.onEvent({ type: "call", state: "active", detail: null });
  s.onEvent({ type: "call", state: "ready", detail: null });
  assert.equal(s.inCall, false);
  assert.equal(s.callSince, null);

  // 断线：通话结束，重连后不自动重拨
  s.startCall();
  s.onEvent({ type: "call", state: "active", detail: null });
  s.onEvent({ type: "closed", reason: { kind: "peerLeft" }, retry: false });
  assert.equal(s.inCall, false);
  assert.equal(s.callSince, null);
  assert.equal(s.micEnabled, true);
  assert.deepEqual(sent("call"), [true, false, true, true, true]);

  // 仅观看模式：可发起通话；通话中切仅观看不挂断、麦克风不断
  const other = callHarness("ready");
  other.s.mode = "viewOnly";
  other.s.onEvent({ type: "call", state: "ready", detail: null });
  assert.equal(other.s.callState, "ready");
  assert.equal(other.s.canCall, true);
  other.s.startCall();
  other.s.onEvent({ type: "call", state: "active", detail: null });
  assert.equal(other.s.inCall, true);
  assert.deepEqual(other.sent("mic"), []);
  assert.deepEqual(other.sent("callMic"), [true]);

  // 应用模式仍然不能通话
  const appSess = callHarness("ready");
  appSess.s.mode = "application";
  appSess.s.onEvent({ type: "call", state: "ready", detail: null });
  assert.equal(appSess.s.callState, null);
  appSess.s.startCall();
  assert.deepEqual(appSess.sent("call"), []);
});

test("扩展屏独立握手，保留分辨率，不能开启防窥或切回主屏", async () => {
  const attempts: any[] = [];
  const h = sessionHarness(async (_code, _resume, opts) => {
    attempts.push(plain(opts));
    return { sid: 7, resume: [] };
  });
  const s = h.session;
  const extension = { width: 2560, height: 1440 };
  Object.assign(s, { mode: "extension", extension, releaseAll() {} });
  await s.start();
  h.event({ type: "extension", state: "privacy" });
  s.setPrivacy(true);
  assert.equal(s.extensionState, "privacy");
  h.event({ type: "extension", state: "starting" });
  assert.equal(s.extensionState, "starting");
  const displays = [
    { index: 0, name: "Main", width: 1920, height: 1080, primary: true },
    { index: 1, name: "Virtual", ...extension, primary: false },
  ];
  s.wantName = "Main";
  h.event({ type: "displays", displays, current: 1, shown: [1] });
  h.event({ type: "extension", state: "on" });
  s.selectDisplay(0);
  s.setAllDisplays(true);
  s.updateView(true);
  assert.equal(s.currentDisplay, 1);
  assert.equal(s.cursorFor(s.input), "none");
  assert.equal(s.canPopOut(0), false);
  s.sid = null;
  await s.start();
  h.event({ type: "extension", state: "failed" });
  assert.equal(s.extensionState, "failed");
  assert.equal(attempts.length, 2);
  for (const opts of attempts) {
    assert.deepEqual(opts.extension, extension);
    assert.deepEqual(opts.view, []);
    assert.equal(opts.privacy, false);
  }
  assert.equal(h.calls.some((c) => ["view", "privacy", "extend"].includes(c[0])), false);
});

test("仅新版本独占扩展屏可切换方向，重连使用被控端确认的宽高", async () => {
  const sizes: any[] = [];
  const h = sessionHarness(async (_code, _resume, opts) => {
    sizes.push(plain(opts.extension));
    return { sid: 8, resume: [] };
  });
  const s = h.session;
  Object.assign(s, { mode: "extension", extension: { width: 1080, height: 2400, follow: true } });
  await s.start();
  s.state = "live";
  h.event({ type: "extension", state: "on" });
  s.orientExtension(true);
  h.event({ type: "extension", state: "on", landscape: false, shared: true });
  s.orientExtension(true);
  h.event({ type: "extension", state: "on", landscape: false, shared: false });
  s.orientExtension(false);
  s.setExtensionOrientation("landscape");
  h.event({ type: "extension", state: "starting", landscape: true });
  s.orientExtension(false);
  h.event({ type: "extension", state: "on", landscape: true });
  assert.equal(s.extensionOrientation, "landscape");
  assert.deepEqual(h.calls.filter((c) => c[0] === "orientExtension"), [["orientExtension", 8, true]]);
  s.sid = null;
  await s.start();
  assert.deepEqual(sizes, [{ width: 1080, height: 2400 }, { width: 2400, height: 1080 }]);
  assert.equal(s.extensionRotatable, false);
});

test("桌面和仅观看恢复本地显示方式，固定倍率与 Windows 缩放互不覆盖", () => {
  const h = sessionHarness();
  const saved = { virtualDisplay: { width: 0, height: 0, scale: 125, follow: false } };
  const s = h.create("desktop", undefined, saved);
  s.onDisplaySettingsChange = (patch: object) => Object.assign(saved, plain(patch));
  for (const [mode, zoom] of [["native", 1.5], ["native", 1], ["localFit", 1], ["fit", 1]] as const) {
    s.setScaleMode(mode, zoom);
    const next = h.create("viewOnly", undefined, saved);
    assert.deepEqual([next.scaleMode, next.zoom], [mode, zoom]);
  }
  assert.deepEqual(saved, { virtualDisplay: { width: 0, height: 0, scale: 125, follow: false }, viewStyle: null });
  assert.equal(h.calls.some(c => c[0] === "virtualDisplay"), false);
});

const windowsHello = { type: "hello", hostname: "PC", os: "Windows", platform: "windows", displays: [],
  current: 0, shown: [0], maxStreams: 1, actions: [], codecs: ["h264"] };
const primary = { width: 0, height: 0, scale: 0, follow: false };
const custom = { width: 2560, height: 1440, scale: 150, follow: false };
const displayReport = (state: string, settings = primary) => ({
  type: "virtualDisplay", status: { settings, state, width: 1920, height: 1080, scale: 125 },
});

test("只记住用户应用的虚拟屏请求，重连等能力和独占权限，恢复一次，不用读回值覆盖", async () => {
  const h = sessionHarness(async () => granted);
  const s = h.create("desktop");
  const changes: object[] = [];
  s.onDisplaySettingsChange = (patch: object) => changes.push(plain(patch));
  const sent = () => h.calls.filter(c => c[0] === "virtualDisplay").map(c => plain(c[2]));
  await s.start();
  h.event(windowsHello);
  h.event(displayReport("shared"));
  s.configureVirtualDisplay(custom);
  assert.deepEqual(changes, []);
  h.event(displayReport("prepared"));
  s.configureVirtualDisplay(custom);
  h.event(displayReport("ready", custom));
  assert.deepEqual(changes, [{ virtualDisplay: custom }]);
  assert.equal(s.virtualDisplay.scale, 125);
  h.event({ type: "closed", retry: true, reason: { kind: "serverLost" } });
  await s.start();
  h.event(windowsHello);
  h.event(displayReport("applying"));
  h.event(displayReport("shared"));
  assert.deepEqual(sent(), [custom]);
  h.event(displayReport("ready"));
  h.event(displayReport("prepared"));
  h.event(displayReport("scaleFailed", custom));
  assert.deepEqual(sent(), [custom, custom]);
  assert.deepEqual(changes, [{ virtualDisplay: custom }]);
  s.configureVirtualDisplay(primary);
  assert.deepEqual(changes.at(-1), { virtualDisplay: null });
  h.event({ type: "closed", retry: true, reason: { kind: "serverLost" } });
  await s.start();
  h.event(windowsHello);
  h.event(displayReport("prepared"));
  assert.deepEqual(sent(), [custom, custom, primary]);
});

test("从我的设备打开：虚拟屏能力早于 sid 或 Hello 也能恢复，断线重连已沿用选择则不重发", async () => {
  for (const early of ["status", "sid"]) {
    const h = sessionHarness();
    const s = h.create("desktop", undefined, { virtualDisplay: custom });
    const sent = () => h.calls.filter(c => c[0] === "virtualDisplay");
    const opening = s.start();
    if (early === "status") h.event(windowsHello);
    else { h.resolve(); await opening; }
    h.event(displayReport("prepared"));
    assert.deepEqual(sent(), []);
    if (early === "status") { h.resolve(); await opening; }
    else h.event(windowsHello);
    assert.deepEqual(sent(), [["virtualDisplay", 7, custom]]);
    h.event({ type: "closed", retry: true, reason: { kind: "serverLost" } });
    const retry = s.start();
    h.resolve();
    await retry;
    h.event(windowsHello);
    h.event(displayReport("ready", custom));
    assert.equal(sent().length, 1);
  }
});

test("跟随本机用当前屏幕恢复，旋转不改保存值，权限撤回或用户改选后丢弃在途读数", async () => {
  const h = sessionHarness(async () => granted);
  const saved = { virtualDisplay: { ...custom, follow: true } };
  const s = h.create("desktop", undefined, saved);
  const changes: object[] = [];
  s.onDisplaySettingsChange = (patch: object) => changes.push(plain(patch));
  const sent = () => h.calls.filter(c => c[0] === "virtualDisplay").map(c => plain(c[2]));
  s.setForeground(true);
  await s.start();
  h.event(windowsHello);
  h.event(displayReport("prepared"));
  const portrait = { width: 1080, height: 1920, scale: 150, follow: true };
  h.screenChanged!({ width: 8192, height: 8192 });
  assert.deepEqual(sent(), []);
  h.screenChanged!(portrait);
  h.event(displayReport("ready", portrait));
  h.screenChanged!(portrait);
  const landscape = { ...portrait, width: 1920, height: 1080 };
  h.screenChanged!(landscape);
  const late = h.screenChanged!;
  h.event(displayReport("shared", landscape));
  assert.equal(h.screenChanged, undefined);
  late(portrait);
  assert.deepEqual(sent(), [portrait, landscape]);
  assert.deepEqual(changes, []);
  h.event(displayReport("ready", landscape));
  const old = h.screenChanged!;
  s.configureVirtualDisplay(custom);
  old(portrait);
  assert.deepEqual(sent(), [portrait, landscape, custom]);
  assert.deepEqual(changes, [{ virtualDisplay: custom }]);
});

test("仅观看、扩展屏和远程应用不下发桌面虚拟屏偏好，扩展屏仍只手动改缩放", async () => {
  for (const mode of ["viewOnly", "extension", "application"]) {
    const h = sessionHarness(async () => granted);
    const ext = mode === "extension" ? { width: 1080, height: 1920 } : undefined;
    const s = h.create(mode, undefined, { virtualDisplay: custom, viewStyle: { mode: "localFit" } }, ext);
    s.onDisplaySettingsChange = () => assert.fail("不覆盖普通桌面的选择");
    await s.start();
    h.event(windowsHello);
    h.event(displayReport("ready"));
    s.configureVirtualDisplay(custom);
    assert.equal(h.calls.some(c => c[0] === "virtualDisplay"), false);
    if (mode === "viewOnly") {
      h.event({ type: "viewOnly", on: false, locked: false });
      h.event(displayReport("prepared"));
      assert.deepEqual(h.calls.filter(c => c[0] === "virtualDisplay"), [["virtualDisplay", 7, custom]]);
    } else {
      assert.equal(s.scaleMode, "fit");
      s.setScaleMode("native");
      if (ext) {
        const scale = { ...primary, scale: 125 };
        s.configureVirtualDisplay(scale);
        assert.deepEqual(h.calls.filter(c => c[0] === "virtualDisplay"), [["virtualDisplay", 7, scale]]);
      }
    }
  }
});

test("虚拟屏以被控端报告为准，旧端、共享、调整中及重连时不改显示设置", async () => {
  const h = sessionHarness(async () => ({ sid: 8, resume: [] }));
  const s = h.session;
  const settings = { width: 1600, height: 2560, scale: 150, follow: true };
  const status = { settings, state: "ready", width: 1600, height: 2560, scale: 125 };
  const report = (state: string) => h.event({ type: "virtualDisplay", status: { ...status, state } });
  const send = () => s.configureVirtualDisplay(settings);
  const sent = () => h.calls.filter((c) => c[0] === "virtualDisplay");
  await s.start();
  s.state = "live";
  send();
  report("shared");
  send();
  report("applying");
  send();
  assert.deepEqual(sent(), []);
  report("prepared");
  send();
  assert.deepEqual(sent(), [["virtualDisplay", 8, settings]]);
  report("ready");
  assert.equal(s.virtualDisplay.scale, 125);
  h.event({ type: "virtualDisplay", status: null });
  send();
  report("ready");
  s.sid = null;
  await s.start();
  assert.equal(s.virtualDisplay, null);
  assert.equal(sent().length, 1);
});

test("被控端静音和声音播放独立；只在对方支持时发送，重连等待新会话确认支持", async () => {
  const h = sessionHarness();
  const s = h.session;
  const sent = () => h.calls.filter((c) => c[0] === "hostMute");
  const report = (on: boolean, failed = false) => h.event({ type: "hostMute", on, failed });
  let connecting = s.start();
  h.resolve();
  await connecting;
  s.setHostMute(true);
  assert.deepEqual(sent(), []);
  report(false);
  assert.deepEqual(sent(), []);
  s.setHostMute(true);
  assert.deepEqual(sent(), [["hostMute", 7, true]]);
  report(true, true);
  assert.equal(s.hostMuteFailed, true);
  report(true);
  assert.equal(s.hostMuteFailed, false);
  s.setAudioEnabled(false);
  s.setAudioEnabled(true);
  assert.equal(s.hostMute, true);
  assert.equal(sent().length, 1);

  // 能力通知可以在 connect 返回前或后到达。两种顺序都只补发一次。
  for (const early of [true, false]) {
    const before = sent().length;
    s.sid = null;
    connecting = s.start();
    assert.equal(s.hostMute, null);
    if (early) report(false);
    assert.equal(sent().length, before);
    h.resolve();
    await connecting;
    if (!early) report(false);
    report(true);
    assert.deepEqual(sent().slice(before), [["hostMute", 7, true]]);
  }
  s.setHostMute(false);
  report(false);
  assert.deepEqual(sent().at(-1), ["hostMute", 7, false]);
  assert.equal(s.audioEnabled, true);
});

test("防窥模式：对方说了状态才能开；打开时先显示正在打开；开着时重连在连接选项里带上；对方说没能打开就关掉", async () => {
  let opts: any;
  const h = sessionHarness(async (_code, _resume, o) => {
    opts = o;
    return granted;
  });
  const s = h.session;
  Object.assign(s, { privacyWanted: false, privacyState: null, privacyDetail: null });
  await s.start();
  assert.equal(opts.privacy, false);
  const sent = () => h.calls.filter((c) => Array.isArray(c) && c[0] === "privacy");

  // 对方还没说（不是 Windows、版本旧）：不发
  s.setPrivacy(true);
  assert.deepEqual(sent(), []);
  h.event({ type: "privacy", state: "off", detail: null });
  assert.equal(s.privacyWanted, false);

  s.setPrivacy(true);
  assert.deepEqual(sent(), [["privacy", 7, true]]);
  assert.equal(s.privacyState, "starting");
  h.event({ type: "privacy", state: "on", detail: null });
  assert.equal(s.privacyWanted, true);

  // USB HID 就绪后只遮屏，不再声称对方的键鼠已停用；仍按开启状态重连。
  h.event({ type: "privacy", state: "screenOnly", detail: null });
  assert.equal(s.privacyWarning, true);
  assert.equal(s.privacyWanted, true);

  // 断线重连：在握手里就告诉对方接着开着，状态等对方重新说
  await s.start();
  assert.equal(opts.privacy, true);
  assert.equal(s.privacyState, null);
  assert.equal(sent().length, 1, "重连不另外发命令");

  // 对方没能打开（已经恢复原样）：关掉，下次重连不再要
  h.event({ type: "privacy", state: "failed", detail: "the virtual display didn't show up" });
  assert.equal(s.privacyWanted, false);
  assert.equal(s.privacyDetail, "the virtual display didn't show up");
  assert.equal(s.privacyWarning, true);
  await s.start();
  assert.equal(opts.privacy, false);
  assert.equal(s.privacyWarning, false);
});

test("防窥策略由对方执行：自动开启只同步状态，失败提示不覆盖其他提示", async () => {
  const h = sessionHarness(async () => granted);
  const s = h.session;
  await s.start();
  h.event({ type: "privacy", state: "starting", detail: null });
  h.event({ type: "privacy", state: "screenOnly", detail: null });
  assert.equal(s.privacyWarning, true);
  h.event({ type: "privacy", state: "on", detail: null });
  assert.equal(s.privacyWarning, false);
  assert.equal(s.privacyWanted, true);
  assert.equal(h.calls.some((c) => c[0] === "privacy"), false);
  h.event({ type: "privacy", state: "unavailable", detail: null });
  assert.equal(s.privacyWarning, false);
  s.notice = { kind: "noDisplays" };
  h.event({ type: "privacy", state: "unavailable", detail: "missing driver" });
  assert.equal(s.privacyWarning, true);
  s.dismissNotice();
  assert.equal(s.privacyWarning, false);
  assert.equal(s.notice.kind, "noDisplays");
  h.event({ type: "privacy", state: "failed", detail: "wireless display in use" });
  assert.equal(s.privacyWarning, true);
  h.event({ type: "privacy", state: "notAllowed", detail: null });
  assert.equal(s.privacyWarning, false);
  assert.equal(s.privacyWanted, false);
});

test("stale completion cannot finish a newer attempt", () => {
  const attempt = new ConnectionAttempt();
  const old = attempt.begin();
  attempt.invalidate();
  const current = attempt.begin();
  attempt.finish(old);
  assert.equal(attempt.accepts(old), false);
  assert.equal(attempt.accepts(current), true);
  assert.equal(attempt.attempting, true);
  attempt.finish(current);
  assert.equal(attempt.attempting, false);
});

test("关闭声音采集失败提示后切回标签不再弹出；声音菜单、其他问题和新会话仍然正常", () => {
  const h = sessionHarness();
  const a = h.create("desktop");
  const b = h.create("desktop");
  a.sid = 7;
  b.sid = 8;
  const failed = (s: typeof a, detail: string) => s.onEvent({ type: "notice", notice: { kind: "audioFailed", detail } });
  a.setForeground(true);
  failed(a, "no output");
  assert.equal(a.notice.kind, "audioFailed");
  a.dismissNotice();
  a.setForeground(false);
  assert.equal(a.audioError, null);
  b.setForeground(true);
  failed(b, "no output");
  assert.equal(b.notice.kind, "audioFailed");
  b.setForeground(false);
  a.setForeground(true);
  failed(a, "no output");
  assert.equal(a.notice, null);
  assert.equal(a.audioError, "no output");
  a.onEvent({ type: "notice", notice: { kind: "captureFailed", detail: "no screen" } });
  failed(a, "device busy");
  assert.equal(a.audioError, "device busy");
  a.onEvent({ type: "notice", notice: { kind: "audioRecovered" } });
  assert.equal(a.audioError, null);
  assert.equal(a.notice.kind, "captureFailed");
});

test("对方 Mac 走 Wi-Fi 的提示：不盖住别的提示，撤下时只撤自己，关掉过就不再提示", () => {
  const h = sessionHarness();
  const s = h.session;
  const awdl = (active: boolean) => s.onEvent({ type: "notice", notice: { kind: "awdl", active } });
  s.notice = null;
  awdl(true);
  assert.equal(s.notice?.kind, "awdl");
  // 对方插上了网线 / 暂停了 AWDL
  awdl(false);
  assert.equal(s.notice, null);
  // 正显示着别的提示：不盖住它，撤下时也不动它
  s.onEvent({ type: "notice", notice: { kind: "missingPermissions", screen: false, input: true } });
  awdl(true);
  assert.equal(s.notice?.kind, "missingPermissions");
  awdl(false);
  assert.equal(s.notice?.kind, "missingPermissions");
  s.dismissNotice();
  // 关掉了它：这个标签页里不再提示（重连之后对方会再说一遍）
  awdl(true);
  assert.equal(s.notice?.kind, "awdl");
  s.dismissNotice();
  awdl(false);
  awdl(true);
  assert.equal(s.notice, null);
  // 别的提示照常显示
  s.onEvent({ type: "notice", notice: { kind: "noDisplays" } });
  assert.equal(s.notice?.kind, "noDisplays");
});

test("对方电脑被标记成 Windows To Go 的提示：不盖住别的提示，关掉过就不再提示，和 Wi-Fi 的提示各管各的", () => {
  const h = sessionHarness();
  const s = h.session;
  const wtg = () => s.onEvent({ type: "notice", notice: { kind: "windowsToGo" } });
  s.notice = null;
  wtg();
  assert.equal(s.notice?.kind, "windowsToGo");
  s.dismissNotice();
  // 关掉了：重连时对方再说一遍也不再提示
  wtg();
  assert.equal(s.notice, null);
  // 关掉它不影响 Wi-Fi 的提示
  s.onEvent({ type: "notice", notice: { kind: "awdl", active: true } });
  assert.equal(s.notice?.kind, "awdl");
  // 正显示着别的提示：不盖住它
  const other = sessionHarness().session;
  other.onEvent({ type: "notice", notice: { kind: "noDisplays" } });
  other.onEvent({ type: "notice", notice: { kind: "windowsToGo" } });
  assert.equal(other.notice?.kind, "noDisplays");
});
