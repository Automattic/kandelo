/**
 * PR24 gate, notification side: upstream mako 1.10.0 with ordinary
 * shared-memory pools and declared link/callback portability patches
 * (packages/registry/mako/patches/) runs as a
 * layer-shell client under wlcompositor while owning
 * org.freedesktop.Notifications on the PR22 dbus-daemon session bus.
 *
 * The flow, and what each step proves:
 *
 *   - mako connects via stock wl_display_connect() (XDG_RUNTIME_DIR=/tmp
 *     → /tmp/wayland-0), binds wl_output v4 + layer-shell, and opens the
 *     session bus through basu's sd-bus (EXTERNAL auth, SO_PEERCRED);
 *   - glib_gdbus_smoke --notify sends a full-signature Notify
 *     (susssasa{sv}i) and mako replies with the assigned id — gdbus
 *     client and sd-bus server interoperate over the daemon;
 *   - mako maps its notification as a wlr-layer-shell surface (the
 *     compositor's LAYER ns=notifications marker) and renders it with
 *     pango/cairo through its upstream shared-memory pool path;
 *   - makoctl dismiss round-trips mako's private fr.emersion.Mako
 *     interface, and mako exits clean on SIGTERM (signalfd path).
 *
 * The orchestrating dash script execs each program by its absolute host
 * path: exec reads its target from the kernel VFS, which the Node host's
 * VFS maps onto the host filesystem, so the resolver's cached wasm is
 * reachable there directly. The legacy compositor and session bus are
 * excluded from the default package set. Set KANDELO_REQUIRE_MAKO_SMOKE=1
 * after building wayland-demo and dbus explicitly to require this test.
 */
import { describe, expect, it } from "vitest";
import {
  copyFileSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { localBinariesDir, resolveBinary, tryResolveBinary } from "../src/shared/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { evdevRangeRecord } from "../src/input/host-input";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(__dirname, "../..");
const INCONSOLATA = join(
  REPO_ROOT,
  "third_party/Inconsolata-Regular.ttf",
);

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const daemonBin = tryResolveBinary("programs/dbus/dbus-daemon.wasm");
if ((!compositorBin || !daemonBin) && process.env.KANDELO_REQUIRE_MAKO_SMOKE === "1") {
  throw new Error("Build wayland-demo and dbus explicitly before running the mako smoke");
}
// This is a normal SDK-built program fixture, not a package output in the
// SourceOnly projection. NodeComputer still checks its program ABI.
const notifyBin = join(localBinariesDir(), "programs/wasm32/glib_gdbus_smoke.wasm");

const CANVAS_W = 1920;
const CANVAS_H = 1080;

// Unique per run: the kernel's /tmp is host-backed and persists across
// hosts, so a failed run's leftover socket node would EADDRINUSE the
// next daemon.
const BUS_SOCKET = `/tmp/dbus-mako-${process.pid}.socket`;

const SESSION_CONF = `<busconfig>
  <type>session</type>
  <listen>unix:path=${BUS_SOCKET}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>`;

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
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`timed out waiting for "${needle}".\n${context()}`);
}

// Skipped: every machine is a kgpu display machine, which refuses an
// ordinary process's dumb buffer (`refuse_ordinary_dumb`), and wlcompositor
// and its clients run as ordinary processes here. wlcompositor links the
// SDK's Rust GL driver since the Rust GPU switch (slice 8 Task 7), but these
// smokes still launch it and its clients ordinary. They run again when they
// launch them grouped, as the wlroots session smokes do (plan K5), or when
// exec admits a program into a group (follow-up M3).
describe.skip("mako — upstream notification daemon on wlcompositor + dbus", () => {
  it(
    "owns org.freedesktop.Notifications, maps a layer-shell notification, answers makoctl",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const dashBin = resolveBinary("programs/dash.wasm");
      const makoBin = resolveBinary("programs/mako/mako.wasm");
      const makoctlBin = resolveBinary("programs/mako/makoctl.wasm");
      const dashBytes = loadBytes(dashBin);

      const root = makeHostScratchTempRoot("kandelo-mako-");
      const fontDir = join(root, "fonts");
      mkdirSync(fontDir);
      copyFileSync(INCONSOLATA, join(fontDir, "Inconsolata-Regular.ttf"));
      const confPath = join(root, "fonts.conf");
      writeFileSync(
        confPath,
        `<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>${fontDir}</dir>
  <alias>
    <family>monospace</family>
    <prefer><family>Inconsolata</family></prefer>
  </alias>
</fontconfig>
`,
      );

      // Host-side gate: the guest sees the host filesystem, so the test
      // releases makoctl only after it has seen the toast mapped. Without
      // it the script dismisses the notification while mako is still
      // laying out its first toast, and the map it is asserting never
      // happens.
      const toastSeen = join(root, "toast-seen");

      const script = [
        `printf '%s\\n' '${SESSION_CONF}' > /tmp/mako-session.conf`,
        `${daemonBin} --config-file=/tmp/mako-session.conf --nofork &`,
        `daemon_pid=$!`,
        `i=0`,
        `while [ ! -S ${BUS_SOCKET} ] && [ $i -lt 20000 ]; do i=$((i+1)); done`,
        `export DBUS_SESSION_BUS_ADDRESS=unix:path=${BUS_SOCKET}`,
        `${makoBin} &`,
        `mako_pid=$!`,
        // Retry until mako owns the name; the first success IS the
        // gate's notification.
        `tries=0`,
        `until ${notifyBin} --notify 2>/tmp/notify.err; do`,
        `  tries=$((tries+1))`,
        `  [ $tries -ge 60 ] && break`,
        `  j=0; while [ $j -lt 20000 ]; do j=$((j+1)); done`,
        `done`,
        `[ $tries -ge 60 ] && while read l; do echo "notify.err: $l"; done < /tmp/notify.err`,
        `while [ ! -e ${toastSeen} ]; do :; done`,
        `${makoctlBin} dismiss --all && echo MAKOCTL_OK`,
        `kill $mako_pid`,
        `wait $mako_pid`,
        `echo MAKO_EXIT=$?`,
        `kill $daemon_pid`,
        `exit 0`,
      ].join("\n");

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

        // A scale-2 output, so the toast has a scale to discover. mako reads
        // it from wl_surface.enter and sizes its buffer from it, which is why
        // the enter has to arrive before the first frame.
        const compExit = host.spawn(compositorBytes, ["wlcompositor"], {
          env: ["WLC_SCALE=2"],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        const dashExit = host.spawn(dashBytes, ["dash", "-c", script], {
          env: [
            "PATH=/bin",
            "HOME=/root",
            "XDG_RUNTIME_DIR=/tmp",
            `FONTCONFIG_FILE=${confPath}`,
          ],
        }).then(({ exit }) => exit);

        // mako connected to the compositor and the bus, the Notify round
        // trip resolved with the first assigned id.
        await waitFor(out, "NOTIFY_ID id=1", 60_000, dump);

        // The notification mapped as a wlr-layer-shell surface and the
        // compositor anchored + configured it.
        await waitFor(out, "LAYER ns=notifications", 20_000, dump);
        const layer = out.value.match(/LAYER ns=notifications layer=\d+ x=\d+ y=\d+ w=(\d+) h=(\d+)/);
        expect(layer, `no layer geometry.\n${dump()}`).not.toBeNull();
        expect(parseInt(layer![1], 10)).toBeGreaterThan(0);
        expect(parseInt(layer![2], 10)).toBeGreaterThan(0);

        // The toast drew at the output's scale, and drew at it first: a toast
        // lives for one frame, so a scale-1 frame is a permanently soft toast.
        // Reaching this also proves mako's second set_size was answered — it
        // asks for a toast one pixel shorter once it knows the scale, and it
        // blocks until the configure for that size comes back.
        await waitFor(out, "BUFFER_SCALE app=notifications scale=2", 20_000, dump);
        expect(out.value, "the toast drew a frame at scale 1 first")
          .not.toContain("BUFFER_SCALE app=notifications scale=1");
        writeFileSync(toastSeen, "");

        // makoctl spoke fr.emersion.Mako over the same bus.
        await waitFor(out, "MAKOCTL_OK", 30_000, dump);

        // mako exits clean on SIGTERM (signalfd), then the orchestration.
        await waitFor(out, "MAKO_EXIT=0", 30_000, dump);
        const dashCode = await Promise.race([
          dashExit,
          new Promise<number>((_, reject) =>
            setTimeout(() => reject(new Error(`dash timed out.\n${dump()}`)), 30_000)),
        ]);
        expect(dashCode, `dash exit.\n${dump()}`).toBe(0);

        // mako was the compositor's only client; its exit ends the session.
        const compCode = await Promise.race([
          compExit,
          new Promise<number>((_, reject) =>
            setTimeout(() => reject(new Error(`compositor timed out.\n${dump()}`)), 10_000)),
        ]);
        expect(compCode, `compositor exit.\n${dump()}`).toBe(0);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    180_000,
  );
});
