/**
 * PR14d gate: the wlcompositor's config-file keybind engine.
 *
 * Two paths:
 *   1. No config file -> generic default binds (BINDS_LOADED source=default).
 *      Injecting SUPER+3 / SUPER+1 via evdev drives the workspace dispatcher
 *      (observed on the kwlctl --listen stream), and SUPER+J cycles keyboard
 *      focus between windows (observed via kwlctl activewindow).
 *   2. A hyprland.conf-shaped file pointed at by WLC_CONFIG is parsed
 *      (BINDS_LOADED source=<path>); its custom `SUPER, 5, workspace, 7`
 *      binding fires workspace 7 — proving config -> behavior, not the default.
 *
 * The keybind engine intercepts bound combos in the compositor's keyboard path
 * before the focused client, so this is entirely in-kernel — no host/src change.
 * Skips if the binaries aren't built.
 */
import { describe, expect, it } from "vitest";
import { readFileSync, writeFileSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { tryResolveBinary } from "../src/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { evdevRangeRecord, evdevRecords } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clientBin = tryResolveBinary("programs/wlclient-test.wasm");
const kwlctlBin = tryResolveBinary("programs/kwlctl.wasm");
const hasBinaries = !!compositorBin && !!clientBin && !!kwlctlBin;

const CANVAS_W = 1920;
const CANVAS_H = 1080;

// evdev keycodes (linux/input-event-codes.h).
const EV_KEY = 0x01;
const EV_SYN = 0x00;
const SYN_REPORT = 0x00;
const KEY_1 = 2;
const KEY_3 = 4;
const KEY_5 = 6;
const KEY_W = 17;
const KEY_J = 36;
const KEY_K = 37;
const KEY_2 = 3;
const KEY_LEFTMETA = 125; // SUPER
const KEY_LEFTCTRL = 29; // CTRL
const KEY_LEFTALT = 56; // ALT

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
describe.skip("wlcompositor — config-file keybind engine", () => {
  it.skipIf(!hasBinaries)(
    "default binds drive workspace + focus-cycle dispatchers via evdev",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;
      const activeAddress = async (): Promise<string> => {
        out.value = out.value.replace(/\{"address"[^\n]*/g, ""); // clear stale
        await (await host.spawn(kwlctlBytes, ["kwlctl", "activewindow"], {})).exit;
        const m = out.value.match(/\{"address":"([^"]+)"/);
        expect(m, `no activewindow.\n${dump()}`).not.toBeNull();
        return m![1];
      };

      const tap = (code: number) => {
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTMETA, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTMETA, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
      };

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        // No WLC_CONFIG -> generic defaults.
        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        expect(out.value, `not default binds.\n${dump()}`)
          .toMatch(/BINDS_LOADED n=\d+ source=default/);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /TILE n=2 i=1 /, 20_000, dump);

        host.spawn(kwlctlBytes, ["kwlctl", "--listen"], {}).then(({ exit }) => exit);
        await waitFor(out, "listening", 10_000, dump);

        // SUPER+3 -> workspace 3, SUPER+1 -> workspace 1 (default binds).
        tap(KEY_3);
        await waitFor(out, "workspace>>3", 10_000, dump);
        tap(KEY_1);
        await waitFor(out, "workspace>>1", 10_000, dump);

        // SUPER+J (cyclenext) / SUPER+K (cycleprev) move focus and back.
        const before = await activeAddress();
        tap(KEY_J);
        await waitFor(out, "activewindow>>", 10_000, dump);
        const after = await activeAddress();
        expect(after, `cyclenext did not move focus.\n${dump()}`).not.toBe(before);
        tap(KEY_K);
        const restored = await activeAddress();
        expect(restored, `cycleprev did not restore focus.\n${dump()}`).toBe(before);

        // SUPER+W (killactive) closes the focused window; it exits and ws 1
        // re-tiles down to the single remaining window.
        tap(KEY_W);
        await waitFor(out, "CLIENT_CLOSED", 10_000, dump);
        await waitFor(out, /TILE n=1 /, 10_000, dump);

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "a WLC_CONFIG file is parsed and its custom bind overrides the default",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      const dir = makeHostScratchTempRoot("wlc-conf-");
      const confPath = join(dir, "wlcompositor.conf");
      // SUPER+5 -> workspace 7 (the default would be workspace 5).
      writeFileSync(confPath,
        "# kandelo test config\nbind = SUPER, 5, workspace, 7\n");

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      const tap = (code: number) => {
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTMETA, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTMETA, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
      };

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle", `WLC_CONFIG=${confPath}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        expect(out.value, `config not parsed.\n${dump()}`)
          .toContain(`BINDS_LOADED n=1 source=${confPath}`);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, "CLIENT_CONNECTED count=1", 20_000, dump);

        host.spawn(kwlctlBytes, ["kwlctl", "--listen"], {}).then(({ exit }) => exit);
        await waitFor(out, "listening", 10_000, dump);

        // The parsed bind sends SUPER+5 to workspace 7, not the default 5.
        tap(KEY_5);
        await waitFor(out, "workspace>>7", 10_000, dump);
        expect(out.value).not.toContain("workspace>>5");

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  // A browser reserves SUPER (Cmd/Win), so the demo also binds CTRL; this
  // gates that the bind engine matches the CTRL modifier. The key is a LETTER
  // on purpose: xkb_keysym_from_name("W") resolves to the uppercase keysym,
  // but binds are matched against the lowercase base-level keysym, so without
  // the parse-time fold `bind = CTRL, W` silently never fires (a digit bind
  // has no case and wouldn't catch the regression).
  it.skipIf(!hasBinaries)(
    "a CTRL + letter bind fires (the browser-usable modifier, case-folded)",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      const dir = makeHostScratchTempRoot("wlc-conf-");
      const confPath = join(dir, "wlcompositor.conf");
      writeFileSync(confPath, "bind = CTRL, W, workspace, 4\n");

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      const tapCtrl = (code: number) => {
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTCTRL, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTCTRL, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
      };

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle", `WLC_CONFIG=${confPath}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        expect(out.value, `config not parsed.\n${dump()}`)
          .toContain(`BINDS_LOADED n=1 source=${confPath}`);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, "CLIENT_CONNECTED count=1", 20_000, dump);

        host.spawn(kwlctlBytes, ["kwlctl", "--listen"], {}).then(({ exit }) => exit);
        await waitFor(out, "listening", 10_000, dump);

        tapCtrl(KEY_W);
        await waitFor(out, "workspace>>4", 10_000, dump);

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  // The Omarchy-menu modifier: bind matching is exact-mods, so with both a
  // CTRL and a CTRL ALT bind on the same key, holding ALT selects the ALT one.
  it.skipIf(!hasBinaries)(
    "a CTRL ALT bind fires and shadows the CTRL bind on the same key",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      const dir = makeHostScratchTempRoot("wlc-conf-");
      const confPath = join(dir, "wlcompositor.conf");
      writeFileSync(confPath,
        "bind = CTRL, 2, workspace, 3\nbind = CTRL ALT, 2, workspace, 6\n");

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

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle", `WLC_CONFIG=${confPath}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        expect(out.value, `config not parsed.\n${dump()}`)
          .toContain(`BINDS_LOADED n=2 source=${confPath}`);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, "CLIENT_CONNECTED count=1", 20_000, dump);

        host.spawn(kwlctlBytes, ["kwlctl", "--listen"], {}).then(({ exit }) => exit);
        await waitFor(out, "listening", 10_000, dump);

        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTCTRL, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTALT, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_2, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_2, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTALT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTCTRL, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));

        await waitFor(out, "workspace>>6", 10_000, dump);
        expect(out.value).not.toContain("workspace>>3");

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  // The `/?demo=hyprland` "new pane" flow: an `exec` bind launches an app when
  // its key is pressed (CTRL+K=clock, CTRL+P=paint, CTRL+Return=terminal). This
  // gates that a CTRL exec bind actually spawns a NEW client — the keybind
  // engine dispatches ACT_EXEC → posix_spawnp, and the spawned client connects
  // (count bumps). Under raw NodePlatformIO the kernel resolves the target
  // through the real host path. The bind's
  // exec command lives in the compositor's 64-byte `param` buffer, so the
  // target is a short /tmp symlink to the resolver-cached client wasm.
  it.skipIf(!hasBinaries)(
    "a CTRL exec bind launches a new client (the demo's new-pane keybind)",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);

      const dir = makeHostScratchTempRoot("wlc-conf-");
      const confPath = join(dir, "wlcompositor.conf");
      const execTarget = join(makeHostScratchTempRoot("wlc-bind-"), "client.wasm");
      symlinkSync(clientBin!, execTarget);
      // Mirror HYPRLAND_WLCOMPOSITOR_CONF's launch bind shape (exec an
      // absolute path); point CTRL+K (the clock bind) at wlclient-test.
      writeFileSync(confPath,
        `bind = CTRL, K, exec, ${execTarget}\n`);

      const out = { value: "" };
      const err = { value: "" };
      const host = new NodeKernelHost({
        onStdout: (_pid, data) => { out.value += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { err.value += new TextDecoder().decode(data); },
      });
      const dump = () => `--- stdout ---\n${out.value}\n--- stderr ---\n${err.value}`;

      const tapCtrl = (code: number) => {
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTCTRL, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 1]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, code, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
        internals(host).reportInput(evdevRecords([0, EV_KEY, KEY_LEFTCTRL, 0]));
        internals(host).reportInput(evdevRecords([0, EV_SYN, SYN_REPORT, 0]));
      };

      try {
        await host.start({ from: "host" });
        internals(host).reportInput(evdevRangeRecord(CANVAS_W, CANVAS_H));

        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_LAYOUT=dwindle", `WLC_CONFIG=${confPath}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        expect(out.value, `config not parsed.\n${dump()}`)
          .toContain(`BINDS_LOADED n=1 source=${confPath}`);

        // One client already mapped so the compositor is live (count=1).
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, "CLIENT_CONNECTED count=1", 20_000, dump);

        // CTRL+K fires the exec bind; the compositor spawns the app and the new
        // client connects (count=2), proving the launch keybind path.
        tapCtrl(KEY_K);
        await waitFor(out, `KWLCTL_EXEC "${execTarget}"`, 10_000, dump);
        await waitFor(out, "CLIENT_CONNECTED count=2", 20_000, dump);

        void compExit;
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
