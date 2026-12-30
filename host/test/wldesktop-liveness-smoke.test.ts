/**
 * Wayland desktop liveness gate: PAGE_FLIPs keep flowing at the
 * animation rate across drag-paint strokes.
 *
 * The other wl* smokes assert one-shot markers (STROKE, MOVE_GRAB), which
 * all still pass while the desktop is visibly frozen — they never notice
 * that compositing stopped. This test watches the kernel's KMS commit
 * counter (stats SAB slot 5) and demands a healthy flip rate, which is
 * exactly the signal that caught two real freezes:
 *
 *  1. Blocking-poll timeout starvation (kernel/driver.ts,
 *     blockingWaitDeadlines): the EAGAIN retry loop recomputed the
 *     poll/ppoll deadline on every 10 ms wake, so wlclock's
 *     `poll(fds, 1, 40)` self-pacing NEVER timed out on an otherwise
 *     idle desktop — the clock froze at ~0.5 fps instead of 10.
 *  2. munmap length-rounding leak (crates/kernel/src/memory.rs): the
 *     compositor maps/unmaps its 1920*1080*4-byte scanout bo every
 *     frame; the byte-exact (unrounded) munmap stranded a sub-page tail
 *     remnant that fragmented the gap, leaking ~8.3MB of address space
 *     per frame until gbm_bo_map hit ENOMEM at ~124 flips and the
 *     desktop froze for good.
 *
 * Pointer input uses the browser bridge's exact EV_ABS injection
 * (kernel-host.ts sendPointer: ABS_X/ABS_Y + SYN, then button
 * edges), so this also exercises the pattern real browser users hit.
 *
 * Skips if the binaries aren't built (bare checkout).
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { evdevRecords } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clockBin = tryResolveBinary("programs/wayland-demo/wlclock.wasm");
const paintBin = tryResolveBinary("programs/wayland-demo/wlpaint.wasm");
const hasBinaries = !!compositorBin && !!clockBin && !!paintBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;

// linux/input-event-codes.h
const EV_SYN = 0x00;
const EV_KEY = 0x01;
const EV_ABS = 0x03;
const SYN_REPORT = 0x00;
const ABS_X = 0x00;
const ABS_Y = 0x01;
const BTN_LEFT = 0x110;

// wlpaint at its placement slot; canvas below CSD bar (28) + toolbar (36).
const PAINT_X = 1080;
const PAINT_Y = 560;

// wlclock redraws every 100 ms → ~20 flips per 2 s window when healthy.
// The starved failure mode produced 0–2. Threshold 5 keeps headroom for
// slow CI without ever passing a starved desktop.
const WINDOW_MS = 2_000;
const MIN_FLIPS_PER_WINDOW = 5;

function loadBytes(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

async function waitFor(
  ref: { value: string },
  pattern: string | RegExp,
  timeoutMs: number,
  context: () => string,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (typeof pattern === "string"
      ? ref.value.includes(pattern)
      : pattern.test(ref.value)) return;
    await new Promise((r) => setTimeout(r, 5));
  }
  throw new Error(`Timed out waiting for ${String(pattern)}.\n${context()}`);
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

// Skipped: every machine is a kgpu display machine, which refuses an
// ordinary process's dumb buffer (`refuse_ordinary_dumb`), and wlcompositor
// and its clients run as ordinary processes here. wlcompositor links the
// SDK's Rust GL driver since the Rust GPU switch (slice 8 Task 7), but these
// smokes still launch it and its clients ordinary. They run again when they
// launch them grouped, as the wlroots session smokes do (plan K5), or when
// exec admits a program into a group (follow-up M3).
describe.skip("wayland desktop liveness — flips keep flowing across drag strokes", () => {
  it.skipIf(!hasBinaries)(
    "PAGE_FLIP commits advance at animation rate before, during, and after drag-paints",
    async () => {
      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeComputer({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () =>
        `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      // Browser sendPointer: state the position, then SYN.
      const moveAbs = (x: number, y: number) => {
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_X, Math.ceil(x * 65535 / (CANVAS_W - 1))]));
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_Y, Math.ceil(y * 65535 / (CANVAS_H - 1))]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
      };
      // >25 ms between button edges so libinput debounce forwards them.
      const DEBOUNCE_SETTLE_MS = 40;
      const button = async (state: 0 | 1) => {
        internals(host).reportInput(evdevRecords([1, EV_KEY, BTN_LEFT, state]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
        await sleep(DEBOUNCE_SETTLE_MS);
      };

      try {
        await host.start({ from: "host" });
        // Match the monitor used by the strokes. The absolute device's
        // range is independent and stays fixed when the scanout changes.
        internals(host).kmsSetDisplaySize(1, CANVAS_W, CANVAS_H);

        const statsSab = new SharedArrayBuffer(8 * 4);
        const stats = new Int32Array(statsSab);
        internals(host).kmsAttachStats(1, statsSab);
        const commits = () => Atomics.load(stats, 5);

        host.spawn(loadBytes(compositorBin!), ["wlcompositor"], {}).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        host.spawn(loadBytes(clockBin!), ["wlclock"], {}).then(({ exit }) => exit);
        await waitFor(out, "WLCLOCK_READY", 20_000, dump);
        host.spawn(loadBytes(paintBin!), ["wlpaint"], {}).then(({ exit }) => exit);
        await waitFor(out, "WLPAINT_READY", 20_000, dump);

        // Idle baseline: wlclock alone must drive a healthy flip rate.
        const c0 = commits();
        await sleep(WINDOW_MS);
        const c1 = commits();
        expect(
          c1 - c0,
          `idle desktop under-flipping (wlclock starved?).\n${dump()}`,
        ).toBeGreaterThanOrEqual(MIN_FLIPS_PER_WINDOW);

        // Repeated drag-paint strokes; the desktop must stay live after
        // each one. Four attempts kept the pre-fix failure reproduction
        // rate at 100% while staying CI-cheap.
        for (let attempt = 1; attempt <= 4; attempt++) {
          const x0 = PAINT_X + 70;
          const y0 = PAINT_Y + 100 + (attempt % 4) * 40;
          moveAbs(x0, y0);
          await button(1);
          await waitFor(out, /WLPAINT_STROKE x=\d+ y=\d+/, 10_000, dump);
          for (let i = 1; i <= 25; i++) {
            moveAbs(x0 + i * 14, y0 + i * 8);
            await sleep(8);
          }
          await button(0);

          const f0 = commits();
          await sleep(WINDOW_MS);
          const f1 = commits();
          expect(
            f1 - f0,
            `flips stalled after drag ${attempt} (frozen desktop).\n${dump()}`,
          ).toBeGreaterThanOrEqual(MIN_FLIPS_PER_WINDOW);
        }
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    120_000,
  );
});
