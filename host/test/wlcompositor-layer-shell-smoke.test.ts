/**
 * PR15 gate: zwlr_layer_shell_v1 in the wlcompositor, driven by its two real
 * consumers — kbar (the status bar) and klauncher (the app launcher).
 *
 * Three things must hold for a shell component to work at all:
 *   1. The compositor anchors the surface where the client asked, at the size
 *      it dictated (the `LAYER ns=… x= y= w= h=` marker).
 *   2. Its exclusive zone shrinks the window work area: the windows below tile
 *      into the output MINUS the bar, so nothing is ever covered. Asserted by
 *      recomputing the dwindle partition of the reduced area here.
 *   3. Exclusive keyboard interactivity really takes the keyboard: keys typed
 *      while klauncher is up filter its list instead of reaching the window
 *      that had focus, and Enter dispatches the entry's exec through kwlctl.
 *
 * Skips if the binaries aren't built (bare checkout).
 */
import { describe, expect, it } from "vitest";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { tryResolveBinary } from "../src/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { evdevRangeRecord, evdevRecords } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clientBin = tryResolveBinary("programs/wlclient-test.wasm");
const kbarBin = tryResolveBinary("programs/kbar.wasm");
const klauncherBin = tryResolveBinary("programs/wayland-demo/klauncher.wasm");
const kwlctlBin = tryResolveBinary("programs/kwlctl.wasm");
const hasBinaries = !!compositorBin && !!clientBin && !!kbarBin && !!klauncherBin
  && !!kwlctlBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;

// Must match BAR_H in kbar.c and the gap constants in wlcompositor.c.
const BAR_H = 30;
const GAP_OUTER = 12;
const GAP_INNER = 8;

// evdev keycodes (linux/input-event-codes.h).
const EV_KEY = 0x01;
const EV_SYN = 0x00;
const EV_ABS = 0x03;
const SYN_REPORT = 0x00;
const ABS_X = 0x00;
const ABS_Y = 0x01;
const KEY_T = 20;
const KEY_ENTER = 28;
const BTN_LEFT = 0x110;

// The input canvas matches the compositor's output, so an injected absolute
// coordinate maps 1:1 to the cursor position. This point sits inside the bar's
// top strip, which is what surface_at() resolves a click there to.
const BAR_POINT_X = 960;
const BAR_POINT_Y = 15;

// Bottom-left of the canvas: on the tiled window and well clear of the
// 520x320 launcher klauncher centres on the output.
const WINDOW_POINT_X = 40;
const WINDOW_POINT_Y = 1040;

interface Rect { x: number; y: number; w: number; h: number }

function parseTiles(text: string, count: number): Rect[] {
  const tiles: Rect[] = [];
  const re = new RegExp(
    `TILE n=${count} i=(\\d+) x=(-?\\d+) y=(-?\\d+) w=(\\d+) h=(\\d+)`, "g");
  for (let m = re.exec(text); m; m = re.exec(text)) {
    tiles[Number(m[1])] = {
      x: Number(m[2]), y: Number(m[3]), w: Number(m[4]), h: Number(m[5]),
    };
  }
  return tiles;
}

// Mirror of the C compute_tiling(), over whatever work area is left.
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
describe.skip("wlcompositor — wlr-layer-shell shell components", () => {
  it.skipIf(!hasBinaries)(
    "kbar anchors across the top and its exclusive zone shrinks the tiling area",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kbarBytes = loadBytes(kbarBin!);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        host.spawn(kbarBytes, ["kbar"], {}).then(({ exit }) => exit);
        await waitFor(out, /KBAR_READY /, 20_000, dump);
        // kbar prints KBAR_READY once it commits its first buffer; the
        // compositor prints LAYER once it processes that commit, which is
        // strictly later.
        await waitFor(out, /LAYER ns=bar /, 20_000, dump);

        // 1) Anchored full-width along the top edge at the height it asked for.
        const layer = out.value.match(
          /LAYER ns=bar layer=(\d+) x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)/);
        expect(layer, `no bar LAYER marker.\n${dump()}`).not.toBeNull();
        expect(Number(layer![1]), "bar should sit on the top layer").toBe(2);
        expect({
          x: Number(layer![2]), y: Number(layer![3]),
          w: Number(layer![4]), h: Number(layer![5]),
        }).toEqual({ x: 0, y: 0, w: CANVAS_W, h: BAR_H });

        // The bar renders at the size the compositor dictated.
        expect(out.value, `bar size mismatch.\n${dump()}`)
          .toMatch(new RegExp(`KBAR_READY w=${CANVAS_W} h=${BAR_H}`));

        // 2) Windows tile into the output MINUS the bar's exclusive zone.
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /TILE n=2 i=1 /, 20_000, dump);

        const tiles = parseTiles(out.value, 2);
        const expected = computeTiling(
          { x: 0, y: BAR_H, w: CANVAS_W, h: CANVAS_H - BAR_H }, 2);
        expect(tiles, `tiling ignored the exclusive zone.\n${dump()}`)
          .toEqual(expected);
        for (const t of tiles)
          expect(t.y, `window overlaps the bar.\n${dump()}`)
            .toBeGreaterThanOrEqual(BAR_H);

      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "klauncher takes the keyboard exclusively, filters, and execs on Enter",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const klauncherBytes = loadBytes(klauncherBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      // A two-entry registry: typing "t" must narrow it to one.
      const appsDir = makeHostScratchTempRoot("kandelo-apps-");
      mkdirSync(appsDir, { recursive: true });
      writeFileSync(join(appsDir, "terminal.conf"),
        "name = Terminal\nexec = /usr/bin/wlterm\n");
      writeFileSync(join(appsDir, "clock.conf"),
        "name = Clock\nexec = /usr/bin/wlclock\n");

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;
      const tap = (code: number) => {
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
      };

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // A window owns the keyboard first — the launcher has to take it away.
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /KBD_FOCUS app_id=/, 20_000, dump);

        host.spawn(klauncherBytes, ["klauncher"], {
          env: [`KLAUNCHER_APPS_DIR=${appsDir}`],
        }).then(({ exit }) => exit);
        await waitFor(out, /KLAUNCHER_READY n=2/, 20_000, dump);
        await waitFor(out, /LAYER ns=launcher /, 20_000, dump);

        // Overlay layer, centred, at the size it asked for.
        const layer = out.value.match(/LAYER ns=launcher layer=(\d+) /);
        expect(layer, `no launcher LAYER marker.\n${dump()}`).not.toBeNull();
        expect(Number(layer![1]), "launcher should sit on the overlay layer")
          .toBe(3);

        // Typing goes to the launcher, not to the window that had focus.
        tap(KEY_T);
        await waitFor(out, /KLAUNCHER_FILTER q=t n=1/, 10_000, dump);

        // Enter hands the entry's command to the compositor over kwlctl and
        // dismisses the launcher. The compositor reports the launch either
        // way; this VFS has no /usr/bin/wlterm staged, so what is
        // asserted is that the dispatch arrived with the right command.
        tap(KEY_ENTER);
        await waitFor(out, /KLAUNCHER_EXEC cmd=\/usr\/bin\/wlterm/,
          10_000, dump);
        await waitFor(out, /KWLCTL_EXEC(_FAILED)? "\/usr\/bin\/wlterm"/,
          10_000, dump);
        await waitFor(out, "KLAUNCHER_EXIT", 10_000, dump);

        // The desktop survives the launcher going away: its layer surface is
        // torn down while the window below still holds a session, and the
        // compositor keeps serving.
        host.spawn(kwlctlBytes, ["kwlctl", "clients"], {}).then(({ exit }) => exit);
        await waitFor(out, /\[\{"address"/, 10_000, dump);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "a click cannot take the keyboard from an exclusive layer-shell grab",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const klauncherBytes = loadBytes(klauncherBin!);

      const appsDir = makeHostScratchTempRoot("kandelo-apps-");
      mkdirSync(appsDir, { recursive: true });
      writeFileSync(join(appsDir, "terminal.conf"),
        "name = Terminal\nexec = /usr/bin/wlterm\n");
      writeFileSync(join(appsDir, "clock.conf"),
        "name = Clock\nexec = /usr/bin/wlclock\n");

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;
      const tap = (code: number) => {
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
      };

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // A window holds the keyboard until the launcher takes it away.
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /KBD_FOCUS app_id=/, 20_000, dump);

        host.spawn(klauncherBytes, ["klauncher"], {
          env: [`KLAUNCHER_APPS_DIR=${appsDir}`],
        }).then(({ exit }) => exit);
        await waitFor(out, /KLAUNCHER_READY n=2/, 20_000, dump);
        await waitFor(out, /LAYER ns=launcher /, 20_000, dump);

        // Click the window behind the launcher. Click-to-focus would hand the
        // keyboard back to it, but the launcher's grab is exclusive, and
        // wlr-layer-shell-v1 makes that focus unconditional so a lock screen
        // cannot be clicked past.
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_X, WINDOW_POINT_X]));
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_Y, WINDOW_POINT_Y]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_KEY, BTN_LEFT, 1]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_KEY, BTN_LEFT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));

        // The keystroke still filters the launcher's list rather than
        // reaching the window under the cursor.
        tap(KEY_T);
        await waitFor(out, /KLAUNCHER_FILTER q=t n=1/, 10_000, dump);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "clicking the bar leaves it out of the window stack",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kbarBytes = loadBytes(kbarBin!);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        host.spawn(kbarBytes, ["kbar"], {}).then(({ exit }) => exit);
        await waitFor(out, /LAYER ns=bar /, 20_000, dump);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /TILE n=1 i=0 /, 20_000, dump);

        // Click-to-focus raises whatever surface_at() returns, and that
        // includes the bar — the path a user takes when they press one of the
        // bar's workspace buttons.
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_X, BAR_POINT_X]));
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_Y, BAR_POINT_Y]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_KEY, BTN_LEFT, 1]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_KEY, BTN_LEFT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));

        // The next window re-tiles, which is when a bar that had slipped into
        // the window stack would claim a tile of its own.
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /TILE n=2 i=1 /, 20_000, dump);

        expect(out.value, `the bar took a tile.\n${dump()}`)
          .not.toMatch(/TILE n=3 /);

        // The two windows still partition the output minus the bar's
        // exclusive zone: the bar kept the strip layer_place() gave it.
        expect(parseTiles(out.value, 2), `tiling moved.\n${dump()}`)
          .toEqual(computeTiling(
            { x: 0, y: BAR_H, w: CANVAS_W, h: CANVAS_H - BAR_H }, 2));
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
