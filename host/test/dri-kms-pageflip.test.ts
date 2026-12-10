import { describe, it, expect } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { resolveBinary } from "../src/binary-resolver";
import { VBLANK_PERIOD_MS } from "../src/dri/vblank-clock";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const programBinary = resolveBinary("programs/kms-pageflip-smoke.wasm");

const EVENT_LINE = /event type=(\d+) length=(\d+) user_data=0x([0-9a-f]+) seq=(\d+) crtc=(\d+)/;

describe("dri kms page-flip → vblank event round-trip", () => {
  it(
    "PAGE_FLIP delivers DRM_EVENT_FLIP_COMPLETE via poll(POLLIN) + read",
    async () => {
      const result = await runCentralizedProgram({
        programPath: programBinary!,
        argv: ["kms-pageflip-smoke"],
        grouped: true,
        timeout: 5_000,
      });

      expect(
        result.exitCode,
        `stdout=${result.stdout} stderr=${result.stderr}`,
      ).toBe(0);

      const m = result.stdout.match(EVENT_LINE);
      expect(m, `no event line. stdout=${result.stdout}`).not.toBeNull();
      expect(parseInt(m![1], 10)).toBe(2); // DRM_EVENT_FLIP_COMPLETE
      expect(parseInt(m![2], 10)).toBe(32);
      expect(BigInt("0x" + m![3])).toBe(0xdeadbeefcafe1234n);
      expect(parseInt(m![4], 10)).toBeGreaterThanOrEqual(1);
      expect(parseInt(m![5], 10)).toBe(1);
    },
    // WHY 30 s: booting the Node kernel worker (NodeKernelHost.init) takes
    // about 6 s on a development machine, past vitest's 5 s default, while
    // the program's flip round trip takes about 0.1 s (measured
    // 2026-11-30). The sibling worker-thread KMS tests (dri-kms-cursor,
    // dri-kms-modes) have carried 30 s and longer for the same boot.
    30_000,
  );
});

describe("KMS flips on a kgpu display machine with a live GPU worker (Rust GPU slice 6 Task 7)", () => {
  it(
    "vblanks_from_live_gpu_worker",
    async () => {
      // Ruling H10: the program runs grouped (the helper converts it with
      // the SDK translator, as a package's grouped output is made) in a
      // memory group, so the display machine's GPU worker starts over the
      // null backend and its vblank clock completes the flips. Before
      // slice 6 these programs ran ordinary, the device stayed down, and
      // the kernel worker's down-mode timer completed them.
      const { programPath, cleanup } = compileSdkFixture(
        new URL("../../programs/kgpu-kms-dumb.c", import.meta.url), [], { forkInstrument: true });
      try {
        const result = await runCentralizedProgram({
          programPath, argv: ["kgpu-kms-dumb", "60"], timeout: 60_000,
          grouped: true, captureGpuStatus: true,
        });
        expect(result.exitCode, result.stdout + result.stderr).toBe(0);
        expect(result.stdout).toContain("kms ok");
        // The source the kernel latched. On a display machine the kernel
        // counts the kernel worker's timer vblanks only while the device
        // is down (runtime-core dri::retire_vblank), and the kernel worker
        // starts that timer only when the GPU host reports the device down
        // (`onDown`). One GPU worker that never reset ran throughout, so
        // every vblank that completed a flip was the GPU worker's: each
        // arrived as one of its completion records.
        // The status is read after the program exits. Its group ended with
        // it, so the worker that served it is being stopped or is stopped;
        // that is not a reset, and the device is not down.
        const status = result.gpuStatus;
        expect(status, JSON.stringify(status)).toMatchObject({ workersStarted: 1, resets: 0 });
        expect(["running", "resetting", "parked"], JSON.stringify(status)).toContain(status!.state);
        expect(result.hostDiagnostics.map(d => d.message).join("\n")).not.toMatch(/kgpu: no memory group has the GPU/);
        const flips = result.stdout.split("\n").filter(line => line.startsWith("flip "))
          .map(line => line.split(" ").slice(1).map(Number));
        expect(flips).toHaveLength(60);
        expect(status!.completions, JSON.stringify(status)).toBeGreaterThanOrEqual(flips.at(-1)![0]! - flips[0]![0]!);
        // The rate, as slice 5 D3 judges it: the time per vblank between
        // consecutive flips (a flip the program issued late spans more
        // than one vblank), whose median is the mode's 60 Hz period.
        const steps = flips.slice(1).map(([seq], i) => seq! - flips[i]![0]!);
        expect(steps.every(step => step >= 1), result.stdout).toBe(true);
        const gaps = flips.slice(1).map(([, us], i) => (us! - flips[i]![1]!) / 1000 / steps[i]!);
        const median = [...gaps].sort((a, b) => a - b)[gaps.length >> 1]!;
        expect(Math.abs(median - VBLANK_PERIOD_MS), JSON.stringify(gaps)).toBeLessThanOrEqual(0.5);
      } finally { cleanup(); }
    },
    // The ~6 s kernel boot (see above), the fixture's SDK compile and
    // translation, and 60 flips at 60 Hz.
    120_000,
  );
});
