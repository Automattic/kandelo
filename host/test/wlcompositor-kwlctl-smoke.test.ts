/**
 * PR14c gate: the wlcompositor's kwlctl control + event socket (/tmp/kwlctl-0),
 * the hyprctl analog.
 *
 * Spawns the compositor in dwindle mode plus three clients, then drives the
 * kwlctl CLI (programs/wlcompositor/kwlctl.c) over the control socket:
 *
 *   - `kwlctl clients` returns JSON for the three windows whose geometry equals
 *     the dwindle partition (proves the query surface reflects the layout);
 *   - `kwlctl --listen` streams the `event>>data` line emitted when
 *     `kwlctl dispatch workspace 2` switches workspace (proves the event bus);
 *   - `kwlctl dispatch exec wlclient-test` forks+execs a fourth client through
 *     the compositor (proves dispatch exec; the kernel resolves the exec target);
 *   - the Hyprland IPC pair (/tmp/hypr/wlcompositor/.socket.sock + .socket2.sock)
 *     answers `j/`-prefixed queries in hyprctl -j shapes and streams the same
 *     events with no handshake — the surface Waybar's hyprland modules consume.
 *
 * kwlctl talks to the compositor entirely inside the kernel (a client<->server
 * UNIX socket), so there is no host/src change — the dual-host parity rule is
 * not triggered. Skips if the binaries aren't built.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { evdevRangeRecord } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clientBin = tryResolveBinary("programs/wlclient-test.wasm");
const kwlctlBin = tryResolveBinary("programs/kwlctl.wasm");
const hasBinaries = !!compositorBin && !!clientBin && !!kwlctlBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;
const GAP_OUTER = 12;
const GAP_INNER = 8;

interface Rect { x: number; y: number; w: number; h: number }

// Mirror of the C compute_tiling() (see wlcompositor-tiling-smoke.test.ts).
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
describe.skip("wlcompositor — kwlctl control + event IPC", () => {
  it.skipIf(!hasBinaries)(
    "clients JSON matches dwindle; dispatch drives workspace + exec; --listen streams events",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeComputer({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      const runKwlctl = (args: string[]) =>
        host.spawn(kwlctlBytes, ["kwlctl", ...args], {}).then(({ exit }) => exit);

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /TILE n=3 i=2 /, 20_000, dump);

        // --- kwlctl clients: JSON geometry equals the dwindle partition. ---
        const clientsCode = await runKwlctl(["clients"]);
        expect(clientsCode, `kwlctl clients exit.\n${dump()}`).toBe(0);
        const arrMatch = out.value.match(/(\[\{"address"[^\n]*\])/);
        expect(arrMatch, `no clients JSON.\n${dump()}`).not.toBeNull();
        const windows = JSON.parse(arrMatch![1]) as Array<{
          workspace: { id: number };
          at: [number, number];
          size: [number, number];
          focused: boolean;
        }>;
        expect(windows.length, `expected 3 windows.\n${dump()}`).toBe(3);
        const expected = computeTiling({ x: 0, y: 0, w: CANVAS_W, h: CANVAS_H }, 3);
        windows.forEach((w, i) => {
          expect(w.workspace.id, `window ${i} workspace`).toBe(1);
          expect({ x: w.at[0], y: w.at[1], w: w.size[0], h: w.size[1] },
            `window ${i} geometry.\n${dump()}`).toEqual(expected[i]);
        });
        expect(windows.filter((w) => w.focused).length,
          `exactly one focused.\n${dump()}`).toBe(1);

        // --- workspaces query: all three windows sit on the active ws 1. ---
        const wsCode = await runKwlctl(["workspaces"]);
        expect(wsCode, `kwlctl workspaces exit.\n${dump()}`).toBe(0);
        const wsMatch = out.value.match(/(\[\{"id"[^\n]*\])/);
        expect(wsMatch, `no workspaces JSON.\n${dump()}`).not.toBeNull();
        const workspaces = JSON.parse(wsMatch![1]) as Array<{
          id: number; windows: number; active: boolean;
        }>;
        expect(workspaces).toContainEqual(
          expect.objectContaining({ id: 1, windows: 3, active: true }));

        // --- Hyprland socket1: hyprctl -j shapes behind the j/ prefix. ---
        const hyprEnv = ["KWLCTL_SOCKET=/tmp/hypr/wlcompositor/.socket.sock"];
        const awCode = await (await host.spawn(
          kwlctlBytes, ["kwlctl", "j/activeworkspace"], { env: hyprEnv })).exit;
        expect(awCode, `j/activeworkspace exit.\n${dump()}`).toBe(0);
        const awMatch = out.value.match(/\n(\{"id":1,"name":"1"[^\n]*\})\n/);
        expect(awMatch, `no activeworkspace JSON.\n${dump()}`).not.toBeNull();
        const activeWs = JSON.parse(awMatch![1]) as {
          monitor: string; windows: number; active: boolean;
        };
        expect(activeWs.monitor).toBe("virtual-0");
        expect(activeWs.windows).toBe(3);
        const monCode = await (await host.spawn(
          kwlctlBytes, ["kwlctl", "j/monitors"], { env: hyprEnv })).exit;
        expect(monCode, `j/monitors exit.\n${dump()}`).toBe(0);
        const monMatch = out.value.match(/(\[\{"id":0,"name":"virtual-0"[^\n]*\])/);
        expect(monMatch, `no monitors JSON.\n${dump()}`).not.toBeNull();
        const monitors = JSON.parse(monMatch![1]) as Array<{
          focused: boolean; activeWorkspace: { id: number };
        }>;
        expect(monitors[0].focused).toBe(true);
        expect(monitors[0].activeWorkspace.id).toBe(1);

        // --- Hyprland socket2 streams events from the first byte on. ---
        host.spawn(kwlctlBytes, ["kwlctl", "--listen"], {
          env: ["KWLCTL_SOCKET=/tmp/hypr/wlcompositor/.socket2.sock"],
        }).then(({ exit }) => exit);
        await waitFor(out, "HYPR_LISTENER", 10_000, dump);

        // --- --listen streams the workspace event fired by a dispatch. ---
        runKwlctl(["--listen"]); // background; drains until compositor exits
        await waitFor(out, "listening", 10_000, dump);

        const dispCode = await runKwlctl(["dispatch", "workspace", "2"]);
        expect(dispCode, `dispatch workspace exit.\n${dump()}`).toBe(0);
        await waitFor(out, "workspace>>2", 10_000, dump);
        await waitFor(out, "workspacev2>>2,2", 10_000, dump);

        // --- dispatch exec spawns a fourth client through the compositor.
        const execCode = await runKwlctl(
          ["dispatch", "exec", clientBin!]);
        expect(execCode, `dispatch exec exit.\n${dump()}`).toBe(0);
        await waitFor(out, "CLIENT_CONNECTED count=4", 20_000, dump);

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
