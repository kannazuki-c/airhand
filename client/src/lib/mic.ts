// 本机麦克风的采集（主线程只负责打开和关掉）：getUserMedia → AudioWorklet（mic-worklet.ts：混成单声道、换成 48 kHz、
// 每 20 ms 一块）→ 经 MessageChannel 直接交给控制台的 Worker（mic-encoder.ts：编成 Opus、打包、发给控制端服务）。
//
// 被控端把这些声音放进它的虚拟麦克风 Airhand Microphone，那台电脑上的程序就听得到
// （协议见 crates/airhand-proto/src/session.rs 的"麦克风"）。打开浏览器的回声消除：远程的声音从这台电脑的扬声器放出来，
// 不会再被麦克风录回去。
import workletUrl from "./mic-worklet?worker&url";
import type { MicControl } from "./mic-worklet";

/** 本机为什么采集不了：浏览器不支持、没允许、没有麦克风、别的原因 */
export type MicError = "unsupported" | "denied" | "noDevice" | "failed";

function errorOf(e: unknown): MicError {
  const name = e instanceof DOMException ? e.name : "";
  if (name === "NotAllowedError" || name === "SecurityError") return "denied";
  if (name === "NotFoundError" || name === "OverconstrainedError") return "noDevice";
  return "failed";
}

export class MicCapture {
  /** 麦克风没了（拔掉了、被系统收回了）或编码器不可用：采集已经停了 */
  onEnded: ((error: MicError) => void) | null = null;

  private gen = 0;
  private stream: MediaStream | null = null;
  private ctx: AudioContext | null = null;
  private node: AudioWorkletNode | null = null;
  private currentDeviceId = "";
  /** 把采集到的声音接到 Worker 上；null = 停止 */
  private readonly attach: (port: MessagePort | null) => void;

  constructor(attach: (port: MessagePort | null) => void) {
    this.attach = attach;
  }

  get running(): boolean {
    return this.node !== null;
  }

  /** 开始采集（第一次会请用户允许使用麦克风）。支持指定 deviceId（"" = 系统默认）。失败时抛出 MicError */
  async start(deviceId = ""): Promise<void> {
    if (this.running) return;
    const gen = ++this.gen;
    if (!navigator.mediaDevices?.getUserMedia || typeof AudioWorkletNode === "undefined" || typeof AudioContext === "undefined") {
      throw "unsupported" satisfies MicError;
    }
    const audio: MediaTrackConstraints = {
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
      channelCount: 1,
      ...(deviceId ? { deviceId: { ideal: deviceId } } : {}),
    };
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio });
    } catch (e) {
      if (gen !== this.gen) return;
      throw errorOf(e);
    }
    this.currentDeviceId = deviceId;
    if (gen !== this.gen) {
      for (const t of stream.getTracks()) t.stop();
      return;
    }
    // 不指定采样率：有的浏览器不允许把麦克风接到采样率不一样的 AudioContext 上，换成 48 kHz 由音频线程做
    let ctx: AudioContext | undefined;
    try {
      ctx = new AudioContext({ latencyHint: "interactive" });
      await ctx.audioWorklet.addModule(workletUrl);
      if (gen !== this.gen) throw new Error("stopped");
      const node = new AudioWorkletNode(ctx, "airhand-mic", {
        numberOfInputs: 1,
        numberOfOutputs: 1,
        outputChannelCount: [1],
      });
      ctx.createMediaStreamSource(stream).connect(node);
      // 输出的是静音：接上扬声器只是为了让音频线程一直处理它
      node.connect(ctx.destination);
      const pipe = new MessageChannel();
      node.port.onmessage = (e) => {
        if (gen !== this.gen || e.data.type !== "unsupported") return;
        this.stop();
        this.onEnded?.("unsupported");
      };
      node.port.postMessage({ port: pipe.port2 } satisfies MicControl, [pipe.port2]);
      this.attach(pipe.port1);
      this.stream = stream;
      this.ctx = ctx;
      this.node = node;
      void ctx.resume().catch(() => {});
    } catch (e) {
      for (const t of stream.getTracks()) t.stop();
      void ctx?.close().catch(() => {});
      if (gen !== this.gen) return;
      console.warn("can't start the microphone", e);
      throw "failed" satisfies MicError;
    }
    stream.getAudioTracks()[0]?.addEventListener("ended", () => {
      if (gen !== this.gen) return;
      this.stop();
      this.onEnded?.("noDevice");
    });
  }

  /** 通话或麦克风转发中热切换输入设备（设备 ID 变化时无缝重开） */
  async switchDevice(deviceId = ""): Promise<void> {
    if (!this.running || this.currentDeviceId === deviceId) return;
    this.stop();
    await this.start(deviceId);
  }

  stop() {
    this.gen++;
    if (this.node) {
      this.attach(null);
      this.node.port.postMessage({ port: null } satisfies MicControl);
      this.node.disconnect();
      this.node = null;
    }
    void this.ctx?.close().catch(() => {});
    this.ctx = null;
    for (const t of this.stream?.getTracks() ?? []) t.stop();
    this.stream = null;
  }
}
