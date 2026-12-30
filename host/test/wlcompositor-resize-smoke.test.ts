/**
 * Client resize gate: a libkwl window honours the tiling compositor's dictated
 * geometry.
 *
 * The tiling-smoke test proves the compositor computes the right partition and
 * emits TILE markers, but its raw wlclient-test clients ignore the dictated
 * size. This test closes that gap with real libkwl clients (wlclock): under
 * WLC_LAYOUT=dwindle the compositor sends each window an xdg configure with its
 * tile size; libkwl reallocates its buffers and posts KWL_RESIZE, and wlclock
 * prints `WLCLOCK_RESIZE w=.. h=..`. We assert those dims equal the dwindle
 * partition computed here (the same rule as tiling-smoke) — so the whole
 * compositor→client resize path is verified end to end, not just the
 * compositor's math. With one window it fills the whole gapped work area; a
 * second window forces both down to the two-way split.
 *
 * wlclock (not wlterm) is used so the test needs no forkpty'd shell. Skips if
 * the binaries aren't built.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { evdevRangeRecord } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clockBin = tryResolveBinary("programs/wayland-demo/wlclock.wasm");
const paintBin = tryResolveBinary("programs/wayland-demo/wlpaint.wasm");
const hasBinaries = !!compositorBin && !!clockBin;
const hasPaint = !!compositorBin && !!paintBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;

// Must match TILE_GAP_OUTER / TILE_GAP_INNER in wlcompositor.c.
const GAP_OUTER = 12;
const GAP_INNER = 8;

interface Rect { x: number; y: number; w: number; h: number }

// Mirror of the C compute_tiling() — see wlcompositor-tiling-smoke.test.ts.
function computeTiling(area: Rect, n: number): Rect[] {
  const out: Rect[] = [];
  if (n <= 0) return out;
  let region: Rect = {
    x: area.x + GAP_OUTER,
    y: area.y + GAP_OUTER,
    w: Math.max(1, area.w - 2 * GAP_OUTER),
    h: Math.max(1, area.h - 2 * GAP_OUTER),
  };
  for (let i = 0; i < n; i++) {
    if (i === n - 1) { out.push(region); break; }
    const near: Rect = { ...region };
    const rest: Rect = { ...region };
    if (region.w >= region.h) {
      const half = Math.max(1, Math.floor((region.w - GAP_INNER) / 2));
      near.w = half;
      rest.x = region.x + half + GAP_INNER;
      rest.w = region.w - half - GAP_INNER;
    } else {
      const half = Math.max(1, Math.floor((region.h - GAP_INNER) / 2));
      near.h = half;
      rest.y = region.y + half + GAP_INNER;
      rest.h = region.h - half - GAP_INNER;
    }
    out.push(near);
    region = rest;
  }
  return out;
}

function loadBytes(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

async function waitFor(
  ref: { value: string },
  needle: string | RegExp,
  timeoutMs: number,
  context: () => string,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  const hit = () =>
    typeof needle === "string" ? ref.value.includes(needle) : needle.test(ref.value);
  while (Date.now() < deadline) {
    if (hit()) return;
    await new Promise((r) => setTimeout(r, 5));
  }
  throw new Error(`Timed out waiting for ${needle}.\n${context()}`);
}

// Skipped: every machine is a kgpu display machine, which refuses an
// ordinary process's dumb buffer (`refuse_ordinary_dumb`), and wlcompositor
// and its clients run as ordinary processes here. wlcompositor links the
// SDK's Rust GL driver since the Rust GPU switch (slice 8 Task 7), but these
// smokes still launch it and its clients ordinary. They run again when they
// launch them grouped, as the wlroots session smokes do (plan K5), or when
// exec admits a program into a group (follow-up M3).
describe.skip("wlcompositor — libkwl clients resize to the dictated tile", () => {
  it.skipIf(!hasBinaries)(
    "one window fills the work area; a second splits both to the two-way partition",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clockBytes = loadBytes(clockBin!);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeComputer({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // One window: the sole tile is the whole gapped work area. Under
        // server-side decoration (forced in dwindle) the content fills the
        // full surface, so the resize dims equal the tile exactly.
        host.spawn(clockBytes, ["wlclock"], {}).then(({ exit }) => exit);
        const [solo] = computeTiling({ x: 0, y: 0, w: CANVAS_W, h: CANVAS_H }, 1);
        await waitFor(out, `WLCLOCK_RESIZE w=${solo.w} h=${solo.h}`, 20_000, dump);

        // Second window: dwindle splits the work area along its longer (x)
        // axis, so BOTH windows are reconfigured to the same half-width tile.
        host.spawn(clockBytes, ["wlclock"], {}).then(({ exit }) => exit);
        const two = computeTiling({ x: 0, y: 0, w: CANVAS_W, h: CANVAS_H }, 2);
        expect(two[0].w, "expected an x-axis split").toBe(two[1].w);

        // Both clients end up at the two-way tile size — the first shrinks
        // from the solo tile and the second maps straight into its half. The
        // two markers race, so wait for both.
        const halvedClock = `WLCLOCK_RESIZE w=${two[0].w} h=${two[0].h}`;
        await waitFor(out, new RegExp(`${halvedClock}[\\s\\S]*${halvedClock}`),
          20_000, dump);

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  // wlpaint originally rendered a fixed 640×420 island regardless of its tile
  // (it ignored KWL_RESIZE), so under dwindle it drew in the corner and left
  // the rest of the tile as stale/blank buffer — reported as the paint window
  // "not taking the whole width and height". It now honors KWL_RESIZE like
  // wlclock/wlterm: this gates that WLPAINT_RESIZE reports the dwindle tile
  // size, i.e. the toolbar+canvas fill the whole slot.
  it.skipIf(!hasPaint)(
    "wlpaint resizes to fill its dwindle tile (WLPAINT_RESIZE = the partition)",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const paintBytes = loadBytes(paintBin!);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeComputer({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // Sole window → the whole gapped work area. A fixed-size wlpaint would
        // never emit WLPAINT_RESIZE at all (it would sit at 640×420), so this
        // marker alone proves the client now honors the dictated tile size.
        host.spawn(paintBytes, ["wlpaint"], {}).then(({ exit }) => exit);
        await waitFor(out, "WLPAINT_READY", 20_000, dump);
        const [solo] = computeTiling({ x: 0, y: 0, w: CANVAS_W, h: CANVAS_H }, 1);
        await waitFor(out, `WLPAINT_RESIZE w=${solo.w} h=${solo.h}`, 20_000, dump);

        // A second window splits the work area; both wlpaint tiles reconfigure
        // to the same half-width slot.
        host.spawn(paintBytes, ["wlpaint"], {}).then(({ exit }) => exit);
        const two = computeTiling({ x: 0, y: 0, w: CANVAS_W, h: CANVAS_H }, 2);
        expect(two[0].w, "expected an x-axis split").toBe(two[1].w);

        // Both wlpaint windows reconfigure to the half-width slot; the two
        // markers race, so wait for both.
        const halvedPaint = `WLPAINT_RESIZE w=${two[0].w} h=${two[0].h}`;
        await waitFor(out, new RegExp(`${halvedPaint}[\\s\\S]*${halvedPaint}`),
          20_000, dump);

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
