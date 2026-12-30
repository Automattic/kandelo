/**
 * PR17 gate: the Omarchy-shaped theme system.
 *
 * A theme is a directory holding one theme.conf that the compositor and every
 * shell client read. This asserts the three things that makes it a system
 * rather than a colour constant:
 *   1. The configured theme is loaded at startup and its gaps really drive the
 *      layout — the tiling partition is recomputed with the theme's numbers.
 *   2. `kwlctl dispatch theme next` cycles the installed themes live, and the
 *      new gaps re-tile the desktop without a restart.
 *   3. The switch is broadcast on the kwlctl event stream, so kbar (and any
 *      other shell client) reloads its own palette from the same file.
 *
 * Skips if the binaries aren't built (bare checkout).
 */
import { describe, expect, it } from "vitest";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { tryResolveBinary } from "../src/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { evdevRangeRecord, evdevRecords } from "../src/input/host-input";

const compositorBin = tryResolveBinary("programs/wayland-demo/wlcompositor.wasm");
const clientBin = tryResolveBinary("programs/wlclient-test.wasm");
const kbarBin = tryResolveBinary("programs/kbar.wasm");
const kwlctlBin = tryResolveBinary("programs/kwlctl.wasm");
const hasBinaries = !!compositorBin && !!clientBin && !!kbarBin && !!kwlctlBin;
const wltermBin = tryResolveBinary("programs/wayland-demo/wlterm.wasm");
const dashBin = tryResolveBinary("programs/dash.wasm");
const hasWlterm =
  hasBinaries && !!wltermBin && !!dashBin && existsSync(dashBin!);
const launcherBin = tryResolveBinary("programs/wayland-demo/klauncher.wasm");

// evdev keycodes (linux/input-event-codes.h).
const EV_KEY = 0x01;
const EV_SYN = 0x00;
const SYN_REPORT = 0x00;
const KEY_ESC = 1;
const KEY_ENTER = 28;
const KEY_DOWN = 108;

const CANVAS_W = 1920;
const CANVAS_H = 1080;
const BAR_H = 30;   // must match BAR_H in kbar.c

// Two themes with deliberately different gaps, so a switch is observable in
// the geometry and not only in a colour nobody can see from a smoke test.
const THEMES: Record<string, { gapsIn: number; gapsOut: number }> = {
  "aaa-wide": { gapsIn: 24, gapsOut: 40 },
  "bbb-tight": { gapsIn: 2, gapsOut: 4 },
};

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

function computeTiling(area: Rect, n: number, gapOut: number, gapIn: number): Rect[] {
  const out: Rect[] = [];
  if (n <= 0) return out;
  let region: Rect = {
    x: area.x + gapOut,
    y: area.y + gapOut,
    w: Math.max(1, area.w - 2 * gapOut),
    h: Math.max(1, area.h - 2 * gapOut),
  };
  for (let i = 0; i < n; i++) {
    if (i === n - 1) { out.push(region); break; }
    const near: Rect = { ...region };
    const rest: Rect = { ...region };
    if (region.w >= region.h) {
      const half = Math.max(1, Math.floor((region.w - gapIn) / 2));
      near.w = half;
      rest.x = region.x + half + gapIn;
      rest.w = region.w - half - gapIn;
    } else {
      const half = Math.max(1, Math.floor((region.h - gapIn) / 2));
      near.h = half;
      rest.y = region.y + half + gapIn;
      rest.h = region.h - half - gapIn;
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

// A theme root holding both palettes, plus the compositor config selecting one.
function stageThemes(): { themeDir: string; confPath: string } {
  const root = makeHostScratchTempRoot("kandelo-themes-");
  for (const [name, t] of Object.entries(THEMES)) {
    mkdirSync(join(root, name), { recursive: true });
    writeFileSync(join(root, name, "theme.conf"),
      [
        `# ${name}`,
        "border_active = 0xff0000",
        "wallpaper_top = 0x101010",
        "wallpaper_bottom = 0x202020",
        "bar = 0x161822",
        "foreground = 0xc8cedc",
        "accent = 0x7aa2f7",
        `gaps_in = ${t.gapsIn}`,
        `gaps_out = ${t.gapsOut}`,
        "",
      ].join("\n"));
  }
  const confPath = join(root, "wlcompositor.conf");
  writeFileSync(confPath, "theme = aaa-wide\nbind = SUPER, Return, exec, wlterm\n");
  return { themeDir: root, confPath };
}

// Skipped: every machine is a kgpu display machine, which refuses an
// ordinary process's dumb buffer (`refuse_ordinary_dumb`), and wlcompositor
// and its clients run as ordinary processes here. wlcompositor links the
// SDK's Rust GL driver since the Rust GPU switch (slice 8 Task 7), but these
// smokes still launch it and its clients ordinary. They run again when they
// launch them grouped, as the wlroots session smokes do (plan K5), or when
// exec admits a program into a group (follow-up M3).
describe.skip("wlcompositor — theme system", () => {
  it.skipIf(!hasBinaries)(
    "loads the configured theme, cycles to the next one live, and tells clients",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const clientBytes = loadBytes(clientBin!);
      const kbarBytes = loadBytes(kbarBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);
      const { themeDir, confPath } = stageThemes();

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
          env: [
            "WLC_LAYOUT=dwindle",
            `WLC_CONFIG=${confPath}`,
            `WLC_THEME_DIR=${themeDir}`,
          ],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // 1) The configured theme is live, and its gaps drive the layout.
        expect(out.value, `config theme not loaded.\n${dump()}`)
          .toMatch(/THEME aaa-wide/);

        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        host.spawn(clientBytes, ["wlclient-test"], {}).then(({ exit }) => exit);
        await waitFor(out, /TILE n=2 i=1 /, 20_000, dump);
        expect(parseTiles(out.value, 2), `wide-gap tiling mismatch.\n${dump()}`)
          .toEqual(computeTiling({ x: 0, y: 0, w: CANVAS_W, h: CANVAS_H }, 2,
            THEMES["aaa-wide"].gapsOut, THEMES["aaa-wide"].gapsIn));

        // A shell client subscribes to the stream before the switch.
        host.spawn(kbarBytes, ["kbar"], { env: [`KANDELO_THEME_DIR=${themeDir}`] }).then(({ exit }) => exit);
        await waitFor(out, /KBAR_THEME name=aaa-wide/, 20_000, dump);
        // The initial palette must follow the acknowledged subscription;
        // otherwise an immediate theme switch can disappear before listening.
        expect(out.value.indexOf("KBAR_LISTENING"), dump()).toBeGreaterThanOrEqual(0);
        expect(out.value.indexOf("KBAR_LISTENING"), dump()).toBeLessThan(
          out.value.indexOf("KBAR_THEME name=aaa-wide"),
        );
        // The bar's exclusive zone counts once the compositor processes its
        // first commit and prints LAYER, strictly after kbar's KBAR_READY.
        // The theme switch below arrives on another socket and can win that
        // race.
        await waitFor(out, /LAYER ns=bar /, 20_000, dump);

        // 2) Cycle to the next installed theme without a restart.
        out.value = "";
        await (await host.spawn(kwlctlBytes, ["kwlctl", "dispatch", "theme", "next"], {})).exit;
        await waitFor(out, /THEME bbb-tight/, 10_000, dump);
        await waitFor(out, /TILE n=2 i=1 /, 10_000, dump);
        // The bar is up by now, so the new gaps apply to the work area left
        // under its exclusive zone — theme and layer-shell compose.
        expect(parseTiles(out.value, 2), `re-tile ignored new gaps.\n${dump()}`)
          .toEqual(computeTiling({ x: 0, y: BAR_H, w: CANVAS_W, h: CANVAS_H - BAR_H },
            2, THEMES["bbb-tight"].gapsOut, THEMES["bbb-tight"].gapsIn));

        // 3) The bar reloaded its own palette off the broadcast.
        await waitFor(out, /KBAR_THEME name=bbb-tight/, 10_000, dump);

        // Cycling wraps back around the installed set, in both directions.
        await (await host.spawn(kwlctlBytes, ["kwlctl", "dispatch", "theme", "next"], {})).exit;
        await waitFor(out, /THEME aaa-wide/, 10_000, dump);
        out.value = "";
        await (await host.spawn(kwlctlBytes, ["kwlctl", "dispatch", "theme", "prev"], {})).exit;
        await waitFor(out, /THEME bbb-tight/, 10_000, dump);

        // An unknown theme is refused and leaves the live one alone. Anchored:
        // kbar's KBAR_THEME marker from the prev-switch may straggle in.
        out.value = "";
        await (await host.spawn(kwlctlBytes, ["kwlctl", "dispatch", "theme", "nope"], {})).exit;
        await waitFor(out, "err no such theme", 10_000, dump);
        expect(out.value, `a failed switch changed the theme.\n${dump()}`)
          .not.toMatch(/^THEME /m);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "reports the live theme and the installed set over kwlctl",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);
      const { themeDir, confPath } = stageThemes();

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
          env: [
            "WLC_LAYOUT=dwindle",
            `WLC_CONFIG=${confPath}`,
            `WLC_THEME_DIR=${themeDir}`,
          ],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        out.value = "";
        await (await host.spawn(kwlctlBytes, ["kwlctl", "theme"], {})).exit;
        await waitFor(out, /\{"name":/, 10_000, dump);
        const json = out.value.match(/\{"name":[^\n]*\}/);
        expect(json, `no theme JSON.\n${dump()}`).not.toBeNull();
        expect(JSON.parse(json![0])).toEqual({
          name: "aaa-wide",
          themes: ["aaa-wide", "bbb-tight"],
        });
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "renders a theme's image wallpaper and falls back to the gradient",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      // Three themes: an image wallpaper, a plain gradient, and a wallpaper
      // key pointing at a file that does not exist.
      const root = makeHostScratchTempRoot("kandelo-wallpaper-");
      const kwlp = Buffer.alloc(12 + 16 * 16 * 4);
      kwlp.write("KWLP", 0, "ascii");
      kwlp.writeUInt32LE(16, 4);
      kwlp.writeUInt32LE(16, 8);
      for (let i = 0; i < 16 * 16; i++)
        kwlp.writeUInt32LE(0xff3366cc, 12 + i * 4);
      for (const [name, lines] of Object.entries({
        "aaa-image": ["wallpaper = background.kwlp"],
        "bbb-gradient": ["wallpaper_top = 0x101010", "wallpaper_bottom = 0x202020"],
        "ccc-broken": ["wallpaper = missing.kwlp"],
      })) {
        mkdirSync(join(root, name), { recursive: true });
        writeFileSync(join(root, name, "theme.conf"), lines.join("\n") + "\n");
      }
      writeFileSync(join(root, "aaa-image", "background.kwlp"), kwlp);
      const confPath = join(root, "wlcompositor.conf");
      writeFileSync(confPath, "theme = aaa-image\n");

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
          env: [`WLC_CONFIG=${confPath}`, `WLC_THEME_DIR=${root}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);
        // The 16x16 source is square and the output is 16:9, so the crop takes
        // the full width and a centred 9-row band — the stager cannot know the
        // mode, so the compositor is what makes the image fit it undistorted.
        await waitFor(out, "WALLPAPER image w=16 h=16 crop=16x9+0+3", 10_000, dump);

        out.value = "";
        await (await host.spawn(kwlctlBytes,
          ["kwlctl", "dispatch", "theme", "bbb-gradient"], {})).exit;
        await waitFor(out, "WALLPAPER gradient", 10_000, dump);

        // A wallpaper file that fails to load degrades to the gradient
        // instead of keeping the previous theme's image.
        out.value = "";
        await (await host.spawn(kwlctlBytes,
          ["kwlctl", "dispatch", "theme", "ccc-broken"], {})).exit;
        await waitFor(out, "WALLPAPER gradient", 10_000, dump);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasWlterm)(
    "a gap change smaller than a terminal cell still recommits the window",
    async () => {
      // kwl_apply_resize destroys the buffer the compositor holds before the
      // client redraws, so a resize the terminal considers a no-op (cols and
      // rows unchanged) must still commit — or the window stays invisible
      // until the shell prints again. Three 1px gap steps guarantee at least
      // one step that keeps the cell grid: each shrinks the tile by 2px, so
      // across three steps the width crosses at most one cell boundary and
      // the height at most one.
      const compositorBytes = loadBytes(compositorBin!);
      const wltermBytes = loadBytes(wltermBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);

      const gapsOut = [8, 9, 10, 11];
      const root = makeHostScratchTempRoot("kandelo-smallgap-");
      for (const out_ of gapsOut) {
        mkdirSync(join(root, `g${out_}`), { recursive: true });
        writeFileSync(join(root, `g${out_}`, "theme.conf"),
          `gaps_in = 8\ngaps_out = ${out_}\n`);
      }
      const confPath = join(root, "wlcompositor.conf");
      writeFileSync(confPath, `theme = g${gapsOut[0]}\n`);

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
          env: [
            "WLC_LAYOUT=dwindle",
            `WLC_CONFIG=${confPath}`,
            `WLC_THEME_DIR=${root}`,
          ],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        host.spawn(
          wltermBytes,
          ["wlterm", dashBin!, "-c", "printf 'READY\\n'; read x"],
          { env: ["PATH=/usr/bin:/bin", "HOME=/root", "TERM=vt100"] },
        ).then(({ exit }) => exit);
        await waitFor(out, "WLTERM_READY", 20_000, dump);
        await waitFor(out, /WLTERM_RESIZE cols=\d+ rows=\d+/, 20_000, dump);

        for (const out_ of gapsOut.slice(1)) {
          out.value = "";
          await (await host.spawn(kwlctlBytes,
            ["kwlctl", "dispatch", "theme", `g${out_}`], {})).exit;
          await waitFor(out, /WLTERM_RESIZE cols=\d+ rows=\d+/, 10_000, dump);
        }
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries)(
    "a theme switch spawns the configured notifier",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const kwlctlBytes = loadBytes(kwlctlBin!);
      const { themeDir, confPath } = stageThemes();
      appendFileSync(confPath, "notify = /usr/bin/knotify\n");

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
          env: [`WLC_CONFIG=${confPath}`, `WLC_THEME_DIR=${themeDir}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // The switch spawns `<notify> Theme <name>`. This VFS stages no
        // knotify binary, so what is asserted is that the hook fired with
        // the right program — the launch itself is the browser gate's job.
        await (await host.spawn(kwlctlBytes,
          ["kwlctl", "dispatch", "theme", "bbb-tight"], {})).exit;
        await waitFor(out, "THEME bbb-tight", 10_000, dump);
        await waitFor(out, /KWLCTL_EXEC(_FAILED)? "\/usr\/bin\/knotify"/,
          10_000, dump);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );

  it.skipIf(!hasBinaries || !launcherBin)(
    "the Omarchy menu descends into the theme list and dispatches a switch",
    async () => {
      const compositorBytes = loadBytes(compositorBin!);
      const launcherBytes = loadBytes(launcherBin!);
      const { themeDir, confPath } = stageThemes();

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
          env: [`WLC_CONFIG=${confPath}`, `WLC_THEME_DIR=${themeDir}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "COMPOSITOR_UP", 20_000, dump);

        // --menu opens at the root (Apps, Theme) with the keyboard held
        // exclusively, so the taps below go to the menu, not a window.
        host.spawn(launcherBytes, ["klauncher", "--menu"], {
          env: [`KANDELO_THEME_DIR=${themeDir}`],
        }).then(({ exit }) => exit);
        await waitFor(out, "KLAUNCHER_LEVEL root", 20_000, dump);
        await waitFor(out, "KLAUNCHER_READY n=2", 20_000, dump);

        // Down + Enter selects "Theme"; the submenu lists the installed set
        // read from `kwlctl theme`.
        tap(KEY_DOWN);
        tap(KEY_ENTER);
        await waitFor(out, "KLAUNCHER_LEVEL themes", 10_000, dump);

        // ESC in a submenu goes back to the root, not out of the menu.
        out.value = "";
        tap(KEY_ESC);
        await waitFor(out, "KLAUNCHER_LEVEL root", 10_000, dump);
        tap(KEY_DOWN);
        tap(KEY_ENTER);
        await waitFor(out, "KLAUNCHER_LEVEL themes", 10_000, dump);

        // Enter on the first entry dispatches the switch and dismisses.
        tap(KEY_ENTER);
        await waitFor(out, "KLAUNCHER_THEME name=aaa-wide", 10_000, dump);
        await waitFor(out, "THEME aaa-wide", 10_000, dump);
        await waitFor(out, "KLAUNCHER_EXIT", 10_000, dump);
      } finally {
        await host.destroy().catch(() => {});
      }
    },
    60_000,
  );
});
