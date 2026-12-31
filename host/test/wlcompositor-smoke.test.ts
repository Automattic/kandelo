/**
 * PR6 gate: the wlcompositor Wayland server composites a client's shared
 * buffer to card0 and routes libinput input to the focused client.
 *
 * Spawns TWO programs under one NodeComputer — the compositor
 * (programs/wlcompositor/wlcompositor.c) and a raw libwayland-client test
 * client (programs/wlcompositor/wlclient-test.c) — that talk over a real
 * AF_UNIX socket at /tmp/wayland-0. This is the first end-to-end exercise
 * of the whole top-of-stack:
 *
 *   - cross-process AF_UNIX pathname socket (bind/listen/accept ↔ connect)
 *   - the client's renderD128 dumb-bo pixels crossing the process boundary
 *     via its prime-fd + SCM_RIGHTS as the wl_shm pool fd, which the
 *     compositor maps like any wl_shm pool and CPU-blits onto the card0
 *     scanout bo; the compositor samples the composited pixel and we assert
 *     it is the client's red. (wlcompositor-shm-memfd-smoke.test.ts covers
 *     the ordinary memfd pool.)
 *   - xdg_shell toplevel configure/ack + wl_surface.frame pacing (the
 *     client's frame callback only fires after a real KMS flip).
 *   - the wl_keyboard keymap fd built by the compositor's libxkbcommon.
 *   - host-injected libinput key + pointer button fanned out to the
 *     client's wl_keyboard / wl_pointer (the real libinput consumer).
 *
 * Both processes exit 0; the compositor shuts down when its last client
 * disconnects. Skips if the binaries aren't built (bare checkout).
 */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { evdevRangeRecord, evdevRecords } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clientBin = tryResolveBinary("programs/wlclient-test.wasm");
const hasBinaries = !!compositorBin && !!clientBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;

// The v2 compositor is a floating-window desktop: an unmatched app_id gets
// the first cascade slot (160,120), and a pointer button is routed to the
// surface UNDER the cursor (not broadcast). The wlclient-test window is
// 200×150, so move the cursor inside it before pressing.
const POINT_X = 260;
const POINT_Y = 200;

// linux/input-event-codes.h
const EV_SYN = 0x00;
const EV_KEY = 0x01;
const EV_ABS = 0x03;
const SYN_REPORT = 0x00;
const ABS_X = 0x00;
const ABS_Y = 0x01;
const KEY_A = 30;
const BTN_LEFT = 0x110;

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
describe.skip("wlcompositor — server composites + routes input to a client", () => {
  it.skipIf(!hasBinaries)(
    "client buffer lands on card0 red; injected key + button reach the client",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);

      // The compositor's and client's stdout markers are disjoint, so one
      // combined buffer is unambiguous and robust to pid attribution.
      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeComputer({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });

      const dump = () =>
        `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        // --- compositor (server) ---
        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {}).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // --- client ---
        const clientExit = host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);

        // Client bound all globals, uploaded a buffer, and the compositor
        // flipped it (frame callback fired) before printing CLIENT_READY.
        await waitFor(out, "CLIENT_READY\n", 20_000, dump);

        // The compositor mapped the client's prime-fd pool and composited
        // the shared bytes — the sampled pixel is the client's red.
        await waitFor(out, "COMPOSITE_SAMPLE", 5_000, dump);
        const sample = out.value.match(/COMPOSITE_SAMPLE x=\d+ y=\d+ px=0x([0-9a-f]{8})/);
        expect(sample, `no composite sample.\n${dump()}`).not.toBeNull();
        const px = parseInt(sample![1], 16);
        expect(px & 0xffffff, `composited pixel not red (0x${px.toString(16)})\n${dump()}`)
          .toBe(0xff0000);
        expect(out.value).toMatch(/FLIP fb=\d+ first=1/);

        // wp_presentation: the advertised clock is CLOCK_MONOTONIC (1) and
        // the feedback resolved as `presented` on the flip that mapped the
        // client — never `discarded` for a visible window.
        expect(out.value).toContain("PRESENTATION_CLOCK id=1");
        expect(out.value).toMatch(/PRESENTED sec=\d+ nsec=\d+ refresh=\d+ seq=\d+/);
        expect(out.value).not.toContain("PRESENTATION_DISCARDED");

        // Inject a keyboard key on event0 (routed to the keyboard-focused
        // window) and — after moving the cursor over the window — a pointer
        // button on event1 (routed to the surface under the cursor).
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_A, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_X, POINT_X]));
        internals(host).reportInput(evdevRecords([1, EV_ABS, ABS_Y, POINT_Y]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([1, EV_KEY, BTN_LEFT, 1]));
        internals(host).reportInput(evdevRecords([1, EV_SYN, SYN_REPORT, 0]));

        const clientCode = await Promise.race([
          clientExit,
          new Promise<number>((_, reject) =>
            setTimeout(() => reject(new Error(`client timed out.\n${dump()}`)), 25_000)),
        ]);
        expect(clientCode, `client exit.\n${dump()}`).toBe(0);

        // The client compiled the compositor's xkb keymap, found the
        // full-terminal keys (F1, Delete), and saw both events.
        expect(out.value).toContain("KEYMAP_SYMS f1=1 delete=1");
        expect(out.value).toMatch(/KEYMAP format=1 size=\d+ ok=1/);
        expect(out.value).toMatch(new RegExp(`GOT_KEY key=${KEY_A} state=1`));
        expect(out.value).toMatch(new RegExp(`GOT_BTN button=${BTN_LEFT} state=1`));
        expect(out.value).toContain("CLIENT_OK");

        // The compositor exits cleanly once its last client disconnects.
        const compCode = await Promise.race([
          compExit,
          new Promise<number>((_, reject) =>
            setTimeout(() => reject(new Error(`compositor timed out.\n${dump()}`)), 10_000)),
        ]);
        expect(compCode, `compositor exit.\n${dump()}`).toBe(0);
        expect(out.value).toContain("COMPOSITOR_LAST_CLIENT_GONE");
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
