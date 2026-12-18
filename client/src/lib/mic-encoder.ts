// 一个会话的麦克风编码（在 Worker 里，见 console-worker.ts）：音频线程（mic-worklet.ts）经端口直接送来 48 kHz
// 单声道 PCM，每 20 ms 一块；WebCodecs 或 libopus 编成 Opus，打成声音包（media.ts 的 audioPacket）发出去。
// 带上之前几包的副本、加密、走哪条路是控制端服务的事（见 crates/airhand-link/src/controller/mod.rs 的"麦克风"）。
import { AUDIO_FRAME, AUDIO_RATE, audioPacket } from "./media.ts";
import { OpusStream } from "./opus.ts";

/** Opus 48 kHz 单声道，每包 20 ms，48 kbps：全频带人声清晰饱满 */
const FRAME_US = (AUDIO_FRAME * 1e6) / AUDIO_RATE;
const MIC_CONFIG = {
  codec: "opus",
  sampleRate: AUDIO_RATE,
  numberOfChannels: 1,
  bitrate: 48_000,
  opus: { frameDuration: FRAME_US },
} satisfies AudioEncoderConfig;

/** 一个 Opus 包最多这么大（airhand_proto::media::MAX_OPUS_PACKET 的下限，32 kbps 的包只有一百来字节） */
const MAX_OPUS = 900;

interface Frame {
  pcm: Float32Array<ArrayBuffer>;
  captureUs: number;
}

export class MicEncoder {
  private port: MessagePort | null = null;
  private seq = 0;
  private nextUs = 0;
  /** 打好的声音包交给谁（Worker 把它发给控制端服务） */
  private readonly out: (packet: Uint8Array) => void;
  private readonly encoder = new OpusStream<Frame>({
    maxQueue: 10,
    unsupported: () => this.port?.postMessage({ type: "unsupported" }),
    native: async (next, fail) => {
      if (typeof AudioEncoder === "undefined" || typeof AudioData === "undefined"
        || !(await AudioEncoder.isConfigSupported(MIC_CONFIG)).supported) return null;
      const send = this.packetizer();
      const encoder = new AudioEncoder({
        output: (chunk) => {
          if (chunk.byteLength > MAX_OPUS) {
            next();
            return;
          }
          try {
            const opus = new Uint8Array(chunk.byteLength);
            chunk.copyTo(opus);
            const frame = next();
            if (frame) send(frame.captureUs, opus);
          } catch (e) {
            fail(e);
          }
        },
        error: fail,
      });
      const close = () => { if (encoder.state !== "closed") encoder.close(); };
      try {
        encoder.configure(MIC_CONFIG);
      } catch (e) {
        close();
        throw e;
      }
      return {
        push: ({ pcm, captureUs }) => {
          const data = new AudioData({
            format: "f32-planar", sampleRate: AUDIO_RATE, numberOfChannels: 1,
            numberOfFrames: AUDIO_FRAME, timestamp: captureUs, data: pcm,
          });
          try {
            encoder.encode(data);
          } finally {
            data.close();
          }
        },
        close,
      };
    },
    wasm: async (opus) => {
      const encoder = await opus.createEncoder({
        sampleRate: AUDIO_RATE, channels: 1, frameSize: AUDIO_FRAME,
        application: opus.Application.Voip, bitrate: MIC_CONFIG.bitrate,
      });
      const send = this.packetizer();
      return {
        push: ({ pcm, captureUs }) => send(captureUs, encoder.encodeFloat(pcm, { maxPacketBytes: MAX_OPUS })),
        close: () => encoder.free(),
      };
    },
  });

  constructor(out: (packet: Uint8Array) => void) {
    this.out = out;
  }

  /** 开始 / 停止（主线程打开、关闭了这个会话的麦克风） */
  setPort(port: MessagePort | null) {
    this.port?.close();
    this.port = port;
    if (!port) {
      this.encoder.stop();
      return;
    }
    this.encoder.start();
    // 收到 PCM 就按采样数计时，不受异步初始化、换编码器影响。重新打开时也不能早于上一包。
    let first = true;
    port.onmessage = (e: MessageEvent<Float32Array<ArrayBuffer>>) => {
      if (this.port !== port || e.data.length !== AUDIO_FRAME) return;
      if (first) {
        this.nextUs = Math.max(this.nextUs, Math.round((performance.timeOrigin + performance.now()) * 1000));
        first = false;
      }
      this.encoder.push({ pcm: e.data, captureUs: this.nextUs });
      this.nextUs += FRAME_US;
    };
  }

  /** 新编码器的第一包标记为 start，序号在整个会话中连续 */
  private packetizer() {
    let start = true;
    return (captureUs: number, opus: Uint8Array) => {
      this.seq = (this.seq + 1) >>> 0;
      this.out(audioPacket({ seq: this.seq, start, captureUs }, opus));
      start = false;
    };
  }
}
