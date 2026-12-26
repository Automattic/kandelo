/**
 * OSS virtual channels on the Node host: several guest processes open
 * /dev/dsp at once, each gets its own stream, and the kernel mixes them into
 * the one device stream the paced Node sink consumes.
 *
 * The tone writers use constant sample levels whose sums decompose uniquely,
 * so every consumed device frame says exactly which streams it contains.
 */
import { beforeAll, describe, expect, it } from "vitest";
import { NodePcmDriver } from "../src/audio/node-pcm-driver";
import {
  pcmControlWords,
  readConsumerPosition,
  readProducerPosition,
  type PcmTransportDescriptor,
} from "../src/audio/pcm-transport";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { resolveBinary } from "../src/binary-resolver";
import type { CentralizedKernelWorker } from "../src/kernel-worker";
import { runCentralizedProgram } from "./centralized-test-helper";
import { deviceSamples } from "./pcm-device-oracle";
import { ensureSdlDspFixtures } from "./sdl-dsp-fixtures";

interface ToneResult {
  value: number;
  frames: number;
  rate: number;
  channels: number;
  format: string;
  capacity: number;
  max_delay: number;
  min_delay_running: number;
  over_capacity: number;
  delay_after_sync: number;
  played_bytes: number;
  elapsed_ms: number;
}

interface MixRun {
  exitCode: number;
  stdout: string;
  stderr: string;
  elapsedMs: number;
  device: Int16Array;
  tones: ToneResult[];
  drained: boolean;
}

async function runMix(specs: string[], timeoutMs = 60_000): Promise<MixRun> {
  const chunks: Uint8Array[] = [];
  let kernel: CentralizedKernelWorker | null = null;
  let driver: NodePcmDriver | null = null;
  let transport: PcmTransportDescriptor | null = null;
  let startedAt: number | undefined;
  try {
    const result = await runCentralizedProgram({
      programPath: resolveBinary("programs/dsp_mix_test.wasm"),
      argv: ["dsp_mix_test", "multi", ...specs],
      env: ["SDL_AUDIODRIVER=dsp"],
      timeout: timeoutMs,
      io: new NodePlatformIO(),
      onStarted: () => { startedAt = performance.now(); },
      onKernelReady: async (ready) => {
        kernel = ready;
        transport = ready.claimPcmTransport(false);
        driver = new NodePcmDriver({
          clockUpdate: (frames) => ready.pcmClockUpdate(frames),
          onConsume: ({ bytes }) => chunks.push(bytes.slice()),
        });
        await driver.prepare(transport);
      },
    });
    const elapsedMs = performance.now() - (startedAt ?? performance.now());
    const words = pcmControlWords(transport!);
    const drained = await (kernel as CentralizedKernelWorker | null)!.waitForPcmDrain(1000);
    expect(readConsumerPosition(words)).toBe(readProducerPosition(words));
    const total = chunks.reduce((n, c) => n + c.byteLength, 0);
    const bytes = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.byteLength;
    }
    const tones = result.stdout
      .split("\n")
      .filter((line) => line.startsWith("DSP_MIX_RESULT "))
      .map((line) => JSON.parse(line.slice("DSP_MIX_RESULT ".length)) as ToneResult);
    return {
      exitCode: result.exitCode,
      stdout: result.stdout,
      stderr: result.stderr,
      elapsedMs,
      device: deviceSamples(bytes),
      tones,
      drained,
    };
  } finally {
    await (driver as NodePcmDriver | null)?.close().catch(() => {});
    (kernel as CentralizedKernelWorker | null)?.shutdownPcmTransport();
  }
}

/** Device frames whose level includes each stream's level bit. */
function decompose(device: Int16Array, levels: number[]) {
  const counts = levels.map(() => 0);
  let silentInside = 0;
  let all = 0;
  const frames = device.length / 2;
  let first = -1;
  let last = -1;
  for (let f = 0; f < frames; f++) {
    const left = device[2 * f]!;
    expect(device[2 * f + 1], `frame ${f} channels differ`).toBe(left);
    // Find the unique subset of levels summing to this frame.
    let subset = -1;
    for (let mask = 0; mask < 1 << levels.length; mask++) {
      const sum = levels.reduce((s, l, i) => s + (mask & (1 << i) ? l : 0), 0);
      if (sum === left) subset = mask;
    }
    expect(subset, `frame ${f} level ${left} is not a sum of stream levels`).toBeGreaterThanOrEqual(0);
    if (subset !== 0) {
      if (first < 0) first = f;
      last = f;
    }
    levels.forEach((_, i) => { if (subset & (1 << i)) counts[i]++; });
    if (subset === (1 << levels.length) - 1) all++;
  }
  for (let f = Math.max(first, 0); f <= last; f++) {
    if (device[2 * f] === 0) silentInside++;
  }
  return { counts, all, silentInside, first, last };
}

describe("OSS virtual channels on Node", () => {
  it("sums two simultaneous writers and plays every frame of each exactly once", async () => {
    const run = await runMix(["tone 1000 48000", "tone 2000 48000"]);
    expect(run.exitCode, run.stderr).toBe(0);
    expect(run.drained).toBe(true);
    const { counts, all } = decompose(run.device, [1000, 2000]);
    expect(counts).toEqual([48_000, 48_000]);
    // They played together, not one after the other.
    expect(all).toBeGreaterThan(48_000 * 0.8);
    expect(run.elapsedMs).toBeLessThan(1_900);
    expect(run.tones).toHaveLength(2);
    for (const tone of run.tones) {
      // Each stream answers for itself: its delay never exceeds its own
      // buffer, SYNC waits for its own audio, GETOPTR counts its own bytes.
      expect(tone.over_capacity).toBe(0);
      expect(tone.max_delay).toBeLessThanOrEqual(tone.capacity);
      expect(tone.max_delay).toBeGreaterThan(0);
      expect(tone.delay_after_sync).toBe(0);
      expect(tone.played_bytes).toBe(48_000 * 4);
      expect(tone.elapsed_ms).toBeGreaterThanOrEqual(900);
    }
  }, 90_000);

  it("converts and sums three writers in different formats and rates", async () => {
    // U8 136 is +8 above silence: 8 << 8 = 2048 at the device.
    const run = await runMix([
      "tone 1000 48000",
      "tone 136 22050 22050 1 u8",
      "tone 5000 44100 44100 2 s16le",
    ]);
    expect(run.exitCode, run.stderr).toBe(0);
    const { counts, all } = decompose(run.device, [1000, 2048, 5000]);
    expect(counts[0]).toBe(48_000);
    // One second at 22.05 / 44.1 kHz becomes one second at 48 kHz, plus at
    // most the held final input frame.
    expect(counts[1]).toBeGreaterThanOrEqual(48_000);
    expect(counts[1]).toBeLessThanOrEqual(48_003);
    expect(counts[2]).toBeGreaterThanOrEqual(48_000);
    expect(counts[2]).toBeLessThanOrEqual(48_002);
    // They overlapped; the three children start at slightly different times.
    expect(all).toBeGreaterThan(48_000 * 0.5);
    const byValue = new Map(run.tones.map((t) => [t.value, t]));
    expect(byValue.get(136)).toMatchObject({ rate: 22_050, channels: 1, format: "u8", played_bytes: 22_050 });
    expect(byValue.get(5000)).toMatchObject({ rate: 44_100, played_bytes: 44_100 * 4 });
    for (const tone of run.tones) {
      // A resampled stream's delay may also include the one input frame its
      // converter holds for interpolation.
      const frameBytes = tone.channels * (tone.format === "u8" ? 1 : 2);
      expect(tone.max_delay).toBeLessThanOrEqual(tone.capacity + frameBytes);
      expect(tone.delay_after_sync).toBe(0);
    }
  }, 90_000);

  it("keeps the other streams playing through one stream's underrun", async () => {
    // The 2000 stream stops writing for 300 ms a quarter of the way in.
    const run = await runMix(["tone 1000 48000", "tone 2000 48000 48000 2 s16le 12000 300"]);
    expect(run.exitCode, run.stderr).toBe(0);
    const { counts } = decompose(run.device, [1000, 2000]);
    expect(counts).toEqual([48_000, 48_000]);
    // Within the 1000 stream's span the device was never silent: the paused
    // stream played silence for its gap and the other kept playing.
    let first = -1;
    let last = -1;
    for (let f = 0; f < run.device.length / 2; f++) {
      const v = run.device[2 * f]!;
      if (v === 1000 || v === 3000) {
        if (first < 0) first = f;
        last = f;
      }
    }
    let gapFramesOfFirst = 0;
    for (let f = first; f <= last; f++) {
      const v = run.device[2 * f]!;
      if (v !== 1000 && v !== 3000) gapFramesOfFirst++;
    }
    expect(gapFramesOfFirst).toBe(0);
    // The paused stream's own gap is real: its frames span more than one
    // second of device time.
    let first2 = -1;
    let last2 = -1;
    for (let f = 0; f < run.device.length / 2; f++) {
      const v = run.device[2 * f]!;
      if (v === 2000 || v === 3000) {
        if (first2 < 0) first2 = f;
        last2 = f;
      }
    }
    expect(last2 - first2 + 1).toBeGreaterThan(48_000 + 48_000 * 0.25);
  }, 90_000);

  describe("upstream SDL OSS backends", () => {
    beforeAll(() => ensureSdlDspFixtures(), 20 * 60_000);

    it("runs the upstream SDL2 and SDL3 dsp backends at the same time", async () => {
      // This host serves the host filesystem to the guest, so each child
      // execs the fixture by its host path.
      const run = await runMix([
        resolveBinary("programs/sdl-dsp-test/sdl2-dsp-test.wasm"),
        resolveBinary("programs/sdl-dsp-test/sdl3-dsp-test.wasm"),
      ]);
      expect(run.exitCode, `${run.stdout}\n${run.stderr}`).toBe(0);
      const reports = run.stdout
        .split("\n")
        .filter((line) => line.startsWith("SDL_DSP_RESULT "))
        .map((line) => JSON.parse(line.slice("SDL_DSP_RESULT ".length)) as { sdl_major: number; paced: boolean; elapsed_ms: number });
      expect(reports.map((r) => r.sdl_major).sort()).toEqual([2, 3]);
      for (const report of reports) {
        expect(report.paced).toBe(true);
        expect(report.elapsed_ms).toBeGreaterThanOrEqual(750);
        expect(report.elapsed_ms).toBeLessThan(2_500);
      }
      // Concurrent, not serialized behind one another's device ownership.
      expect(run.elapsedMs).toBeLessThan(4_000);
      // Both streams reached the device: frames carrying the SDL3 triangle
      // (stereo-antisymmetric before mixing) were summed with the SDL2 U8
      // pattern (identical on both channels).
      let mixed = 0;
      for (let f = 0; f < run.device.length / 2; f++) {
        const l = run.device[2 * f]!;
        const r = run.device[2 * f + 1]!;
        if (l !== -r && l !== r) mixed++;
      }
      expect(mixed).toBeGreaterThan(24_000);
    }, 120_000);
  });
});
