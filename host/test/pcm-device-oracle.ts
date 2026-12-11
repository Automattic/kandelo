/**
 * Independent model of how the kernel's OSS virtual channel converts one
 * stream into the 48 kHz stereo S16 device stream
 * (crates/runtime-core/src/audio/mixer.rs `Converter`): linear
 * interpolation in 32.32 fixed point, mono duplicated to both channels, and
 * the final input frame held for its own interval when the stream drains.
 *
 * A lone stream that never underruns is converted continuously, so its
 * device bytes must equal this model exactly.
 */
export const DEVICE_RATE = 48_000;

export type StreamFormat = "u8" | "s16le" | "s16be";

const ONE = 1n << 32n;

function decode(
  pcm: Uint8Array,
  format: StreamFormat,
  channels: 1 | 2,
): Array<[number, number]> {
  const sampleBytes = format === "u8" ? 1 : 2;
  const frameBytes = sampleBytes * channels;
  const view = new DataView(pcm.buffer, pcm.byteOffset, pcm.byteLength);
  const sample = (at: number): number =>
    format === "u8"
      ? (pcm[at]! - 128) << 8
      : view.getInt16(at, format === "s16le");
  const frames: Array<[number, number]> = [];
  for (let at = 0; at + frameBytes <= pcm.byteLength; at += frameBytes) {
    const left = sample(at);
    frames.push([left, channels === 1 ? left : sample(at + sampleBytes)]);
  }
  return frames;
}

/** Device bytes (little-endian S16 stereo) for one fully drained stream. */
export function convertToDevice(
  pcm: Uint8Array,
  format: StreamFormat,
  rate: number,
  channels: 1 | 2,
): Uint8Array {
  const frames = decode(pcm, format, channels);
  const step = (BigInt(rate) << 32n) / BigInt(DEVICE_RATE);
  const out: number[] = [];
  if (frames.length === 0) return new Uint8Array(0);
  let a = frames[0]!;
  let next = 1;
  let phase = 0n;
  for (;;) {
    while (phase >= ONE) {
      if (next >= frames.length) return toBytes(out);
      a = frames[next++]!;
      phase -= ONE;
    }
    let frame: [number, number];
    if (phase === 0n || next >= frames.length) {
      frame = a;
    } else {
      const b = frames[next]!;
      const lerp = (x: number, y: number) =>
        Number(BigInt(x) + ((BigInt(y - x) * phase) >> 32n));
      frame = [lerp(a[0], b[0]), lerp(a[1], b[1])];
    }
    out.push(frame[0], frame[1]);
    phase += step;
  }
}

function toBytes(samples: number[]): Uint8Array {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  samples.forEach((s, i) => view.setInt16(i * 2, s, true));
  return bytes;
}

/** Interleaved device samples from little-endian device bytes. */
export function deviceSamples(bytes: Uint8Array): Int16Array {
  const out = new Int16Array(bytes.byteLength >> 1);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let i = 0; i < out.length; i++) out[i] = view.getInt16(i * 2, true);
  return out;
}

export function equalBytes(a: Uint8Array, b: Uint8Array): boolean {
  if (a.byteLength !== b.byteLength) return false;
  for (let i = 0; i < a.byteLength; i++) if (a[i] !== b[i]) return false;
  return true;
}
