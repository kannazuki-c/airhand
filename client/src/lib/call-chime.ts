// 控制端自定义通话提示音（与被控端 chime.rs 保持一致的柔和双音）：
// * join：上行 C5 (523.25Hz) → G5 (783.99Hz)
// * leave：下行 E5 (659.25Hz) → C5 (523.25Hz)

type AudioContextWithSink = AudioContext & {
  setSinkId?: (sinkId: string) => Promise<void>;
};

const NOTES: Record<"join" | "leave", [number, number][]> = {
  join: [
    [523.25, 0.095],
    [783.99, 0.155],
  ],
  leave: [
    [659.25, 0.09],
    [523.25, 0.16],
  ],
};

/** 播放柔和的接通 / 挂断提示音（支持用户选定的播放设备，Node 测试环境安全静默） */
export function playCallChime(kind: "join" | "leave", sinkId = "", volumePct = 100): void {
  if (typeof window === "undefined" || typeof AudioContext === "undefined") return;
  const gain = Math.min(1.5, Math.max(0, volumePct) / 100);
  if (gain <= 0.01) return;

  let ctx: AudioContextWithSink;
  try {
    ctx = new AudioContext({ latencyHint: "interactive" });
  } catch {
    return;
  }

  const run = async () => {
    try {
      if (sinkId && typeof ctx.setSinkId === "function") {
        await ctx.setSinkId(sinkId).catch(() => {});
      }
      if (ctx.state === "suspended") {
        await ctx.resume().catch(() => {});
      }
      const notes = NOTES[kind];
      let t = ctx.currentTime + 0.01;
      for (const [freq, dur] of notes) {
        const master = ctx.createGain();
        master.gain.setValueAtTime(0.0001, t);
        master.gain.linearRampToValueAtTime(0.2 * gain, t + 0.008);
        master.gain.exponentialRampToValueAtTime(0.0001, t + dur);
        master.connect(ctx.destination);

        // 基波
        const o1 = ctx.createOscillator();
        o1.type = "sine";
        o1.frequency.setValueAtTime(freq, t);
        o1.connect(master);
        o1.start(t);
        o1.stop(t + dur + 0.01);

        // 轻微二次泛音，圆润清脆
        const o2 = ctx.createOscillator();
        const g2 = ctx.createGain();
        g2.gain.value = 0.18;
        o2.type = "sine";
        o2.frequency.setValueAtTime(freq * 2, t);
        o2.connect(g2);
        g2.connect(master);
        o2.start(t);
        o2.stop(t + dur + 0.01);

        t += dur;
      }
      window.setTimeout(() => {
        void ctx.close().catch(() => {});
      }, 450);
    } catch {
      void ctx.close().catch(() => {});
    }
  };
  void run();
}
