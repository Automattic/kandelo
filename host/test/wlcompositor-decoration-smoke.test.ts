/**
 * PR14e gate: the wlcompositor's zxdg_decoration_manager_v1 support.
 *
 * The compositor advertises the decoration manager and negotiates the mode by
 * layout: DWINDLE forces SERVER_SIDE (a tiled window has no titlebar, so
 * clients drop their CSD), while FLOATING grants CLIENT_SIDE (a draggable
 * titlebar stays). wlclient-test, run with WLC_DECOR=1, binds the manager,
 * creates a toplevel decoration, requests a mode, and prints the negotiated
 * mode from the configure event. Both layouts are asserted here.
 *
 * Decoration negotiation is a client<->compositor protocol entirely inside the
 * kernel — no host/src change. Skips if the binaries aren't built.
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { evdevRangeRecord } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clientBin = tryResolveBinary("programs/wlclient-test.wasm");
const hasBinaries = !!compositorBin && !!clientBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;

function loadBytes(path: string): ArrayBuffer {
  const buf = readFileSync(path);
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

async function waitFor(
  ref: { value: string },
  needle: string,
  timeoutMs: number,
  context: () => string,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (ref.value.includes(needle)) return;
    await new Promise((r) => setTimeout(r, 5));
  }
  throw new Error(`Timed out waiting for ${JSON.stringify(needle)}.\n${context()}`);
}

// Skipped: every machine is a kgpu display machine, which refuses an
// ordinary process's dumb buffer (`refuse_ordinary_dumb`), and wlcompositor
// and its clients run as ordinary processes here. wlcompositor links the
// SDK's Rust GL driver since the Rust GPU switch (slice 8 Task 7), but these
// smokes still launch it and its clients ordinary. They run again when they
// launch them grouped, as the wlroots session smokes do (plan K5), or when
// exec admits a program into a group (follow-up M3).
describe.skip("wlcompositor — server-side decoration negotiation", () => {
  it.skipIf(!hasBinaries)(
    "a client requesting decorations is configured SERVER_SIDE",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);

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

        host.spawn(clientBytes, ["wlclient-test"], { env: ["WLC_DECOR=1"] }).then(({ exit }) => exit);
        await waitFor(out, "DECOR_MODE server_side", 20_000, dump);
        expect(out.value, `client-side decoration leaked.\n${dump()}`)
          .not.toContain("DECOR_MODE client_side");

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "the floating desktop is configured CLIENT_SIDE (draggable titlebar)",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);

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

        // No WLC_LAYOUT → the default FLOATING desktop.
        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {}).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        host.spawn(clientBytes, ["wlclient-test"], { env: ["WLC_DECOR=1"] }).then(({ exit }) => exit);
        await waitFor(out, "DECOR_MODE client_side", 20_000, dump);
        expect(out.value, `server-side decoration leaked into floating.\n${dump()}`)
          .not.toContain("DECOR_MODE server_side");

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
