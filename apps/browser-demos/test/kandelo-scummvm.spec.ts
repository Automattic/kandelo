import { setInternalsOpen } from "./support/dock";
// ScummVM on /dev/dri/card0, and the two channels that feed it.
//
// The demo carries no game data, so what these tests prove is the plumbing:
// the scummvm package's [[runtime_files]] reach /usr/share/scummvm
// as the shell image's lazy files, the guest owns the pointer, the config lands somewhere
// ScummVM can rewrite, and uploads pass through the shared content detector.
// Unknown archives stay ordinary downloads while the launcher keeps running.
// Reading the guest filesystem through the
// demo's own shell keeps the assertions on real system state rather than on
// pixels the offscreen KMS canvas makes unreliable to sample.

import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { execFileSync } from "node:child_process";
import { gotoApp, gotoMachineOrSkip, waitForMachineBootInput } from "./support/kandelo-machine";
import { kmsGeometry, modePixelToClient, modePixels, sinkCanvas } from "./support/kms-geometry";
import { armReplayCapture, markReplayCapture, recordingReplays } from "./support/kgpu-replay-capture";
import { isLauncher, painted } from "./support/scummvm-paint";

/** The [[runtime_files]] packages/registry/scummvm/package.toml declares. */
const RUNTIME_FILE_NAMES = [
  "scummremastered.zip",
  "scummmodern.zip",
  "scummclassic.zip",
  "gui-icons.dat",
  "fonts.dat",
];

let zipDir = "";
let zipPath = "";

test.beforeAll(() => {
  // Metasyntactic payload: the chain under test is offer → handler → extract,
  // and nothing in it reads what the bytes mean.
  zipDir = mkdtempSync(join(tmpdir(), "kandelo-scummvm-exchange-"));
  const gameDir = join(zipDir, "foo");
  execFileSync("mkdir", ["-p", gameDir]);
  writeFileSync(join(gameDir, "bar.000"), "baz\n");
  writeFileSync(join(gameDir, "bar.001"), "qux\n");
  zipPath = join(zipDir, "foo.zip");
  execFileSync("zip", ["-qr", zipPath, "foo"], { cwd: zipDir });
});

test.afterAll(() => {
  if (zipDir) rmSync(zipDir, { recursive: true, force: true });
});

/**
 * Show the Internals syslog, the demo canvas, or the machine's terminal.
 * Internals is an overlay toggle in the dock (aria-pressed); showing the demo
 * or the terminal means closing it and selecting that view.
 */
async function openSurface(page: Page, label: "Internals" | "Graphics" | "Terminal") {
  if (label === "Internals") await waitForMachineBootInput(page);
  await setInternalsOpen(page, label === "Internals");
  if (label !== "Internals") {
    const view = page
      .getByLabel("Computer views")
      .getByRole("button", { name: label, exact: true });
    if ((await view.getAttribute("aria-current")) !== "true") await view.click();
  }
}

async function syslogText(page: Page): Promise<string> {
  const lines = await page.locator(".ksys-line").allInnerTexts();
  return lines.join("\n");
}

const canvasLocator = (page: Page) =>
  page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first();

/**
 * Boot the ScummVM machine the way a visitor does: through its gallery row.
 * The image declares /usr/bin/scummvm as the machine's command, which
 * execs the engine once SDL's environment and the user's config are set. It
 * runs grouped on the computer's kgpu display, and loads each engine plugin
 * through its grouped variant (Rust GPU slice 7 Task 9).
 */
async function bootScummvm(page: Page) {
  await gotoMachineOrSkip(page, "scummvm");

  await openSurface(page, "Internals");
  await expect
    .poll(() => syslogText(page), { timeout: 180_000 })
    .toMatch(/running \/usr\/bin\/scummvm/);
  expect(await syslogText(page), "scummvm setup reported failure")
    .not.toMatch(/configured command failed/);

  await openSurface(page, "Graphics");
  const canvas = canvasLocator(page);
  await expect(canvas).toBeVisible({ timeout: 60_000 });
  // The canvas can be visible before the display owner has presented a frame.
  // Wait for the launcher before opening a probe terminal or using its controls.
  await expect.poll(async () => isLauncher(await painted(page)), {
    timeout: 120_000, intervals: [2_000],
  }).toBe(true);
  return canvas;
}

/** The active terminal; inactive tabs retain their screen and parser state. */
async function terminalText(page: Page): Promise<string> {
  return page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").evaluate(
    (node) => node.textContent ?? "",
  );
}

/** Observe the owner's real quit without selecting or repairing the view. */
async function expectTerminalAfterQuit(page: Page) {
  const views = page.getByLabel("Computer views");
  await expect(views.getByRole("button", { name: "Terminal", exact: true }))
    .toHaveAttribute("aria-current", "true", { timeout: 60_000 });
  await expect(views.getByRole("button", { name: "Graphics", exact: true })).toBeDisabled();
  await expect(page.locator(".kmodeset-surface")).toHaveAttribute("data-kms-owner-pid", "0");
  await expect(page.getByTestId("kms-dock-action-freeware")).toHaveCount(0);
  await expect(page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows")).toBeVisible();
}

/** The new owner must restore Demo itself before its controls are inspected. */
async function expectReplacementDisplay(page: Page, previousOwner: string | null) {
  try {
    await expect.poll(async () => {
      const owner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
      return Number(owner) > 0 && owner !== previousOwner;
    }, { timeout: 300_000 }).toBe(true);
  } catch (error) {
    const terminal = page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows");
    const output = await terminal.isVisible() ? await terminal.innerText() : "Terminal is not visible";
    await test.info().attach("replacement-terminal", { body: output, contentType: "text/plain" });
    console.error(`Replacement did not acquire the display:\n${output}`);
    throw error;
  }
  await expect(page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true }))
    .toHaveAttribute("aria-current", "true");
  await expect(page.getByTestId("kms-dock-action-progress")).toHaveCount(0, { timeout: 60_000 });
  const play = page.getByTestId("kms-dock-action-freeware");
  await expect(play).toHaveText("Play a freeware game ▾");
  await expect(play).toBeVisible();
  await expect(play).toBeEnabled();
  await expect(page.getByTestId("kms-dock-action-error")).toHaveCount(0);
}

/**
 * A success marker the terminal can only show as command OUTPUT.
 *
 * The screen holds the echoed command line as well as its output, so a plain
 * `echo GUI_DATA_OK` would satisfy `toContain("GUI_DATA_OK")` even when the
 * test failed. Splitting the word across a printf format and an argument keeps
 * the joined string out of the echoed line.
 */
function marker(prefix: string, suffix: string): string {
  return `printf '${prefix}_%s\\n' ${suffix}`;
}

/**
 * Run one command in a shell of its own and resolve with the screen text.
 * The machine's terminal is running ScummVM in the foreground, so the probes
 * open a second terminal ("New terminal" in the dock) the first time.
 */
let probeTerminalOpen = false;
async function runInShell(page: Page, command: string): Promise<string> {
  await openSurface(page, "Terminal");
  if (!probeTerminalOpen) {
    // The new tab becomes active while the machine's terminal remains
    // mounted but hidden. Wait for the active tab's own login prompt.
    await page.getByRole("button", { name: "New terminal", exact: true }).click();
    await expect
      .poll(() => terminalText(page), { timeout: 60_000 })
      .toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
    expect(await terminalText(page), "the probe shell is ScummVM's terminal")
      .not.toMatch(/\/usr\/bin\/scummvm/);
    probeTerminalOpen = true;
  }
  await expect(page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows")).toBeVisible({
    timeout: 60_000,
  });
  await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-screen").click();
  // insertText, not type: keyboard.type drops spaces into this terminal.
  await page.keyboard.insertText(command);
  await page.keyboard.press("Enter");
  return terminalText(page);
}

test.beforeEach(() => {
  probeTerminalOpen = false;
});

test("the packaged GUI data reaches the guest and the guest owns the pointer", async ({ page }) => {
  test.setTimeout(300_000);
  await armReplayCapture(page);
  const canvas = await bootScummvm(page);
  if (recordingReplays) await markReplayCapture(page, "scummvm-launcher");

  // ScummVM draws its own cursor, so the browser must not draw a second one.
  await expect(canvas).toHaveCSS("cursor", "none");

  // Every declared runtime file is installed at the guest path the manifest
  // names. `test -s` also rejects a zero-length file, which is what a broken
  // staging path produced before the package declared these artifacts.
  const probe = RUNTIME_FILE_NAMES
    .map((name) => `test -s /usr/share/scummvm/${name}`)
    .join(" && ");
  await runInShell(page, `${probe} && ${marker("GUI_DATA", "OK")}`);
  await expect.poll(() => terminalText(page), { timeout: 60_000 })
    .toContain("GUI_DATA_OK");

  // ScummVM rewrites its config whenever the launcher changes, so the file it
  // reports using must be writable by the demo user it runs as.
  await runInShell(
    page,
    `test -w /home/maker/scummvm.ini && ${marker("CONFIG", "WRITABLE")}`,
  );
  await expect.poll(() => terminalText(page), { timeout: 60_000 })
    .toContain("CONFIG_WRITABLE");
});

test("Load game data preserves an unrecognized archive as a download", async ({ page }) => {
  test.setTimeout(300_000);
  await bootScummvm(page);

  await openSurface(page, "Graphics");
  const button = page.getByTestId("kms-exchange-button");
  await expect(button).toBeVisible();
  await expect(button).toHaveText(/load game data/i);
  const owner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
  expect(Number(owner)).toBeGreaterThan(0);

  // The authored fixture is not a detected game. The shared importer must
  // preserve its original bytes and leave the running launcher in place.
  await page.getByTestId("kms-exchange-input").setInputFiles(zipPath);
  await expect.poll(
    () => page.getByTestId("exchange-batch-status").last().textContent(),
    { timeout: 180_000 },
  ).toBe("saved to ~/Downloads/foo.zip");
  await runInShell(page, 'sha256sum "$HOME/Downloads/foo.zip"');
  await expect.poll(() => terminalText(page), { timeout: 60_000 })
    .toContain(createHash("sha256").update(readFileSync(zipPath)).digest("hex"));
  await openSurface(page, "Graphics");
  await expect(page.locator(".kmodeset-surface")).toHaveAttribute("data-kms-owner-pid", owner!);
  await expect(canvasLocator(page)).toBeVisible();
});

// The freeware menu's Beneath a Steel Sky: stop its actual display owner,
// and the in-machine `scummvm-play` fetches the game through the guest's
// normal HTTPS path (the CORS proxy in a browser), verifies its pinned
// SHA-256, and starts it, loading the Sky engine plugin. @slow: it downloads
// 69 MB from downloads.scummvm.org through the proxy.
test("Beneath a Steel Sky from the freeware menu fetches the game and starts it @slow", async ({ page }) => {
  test.setTimeout(600_000);
  await bootScummvm(page);

  await openSurface(page, "Graphics");
  const play = page.getByTestId("kms-dock-action-freeware");
  await expect(play).toHaveText("Play a freeware game ▾");
  // The image's action comes before the generic upload control.
  await expect(page.locator(".kdemo-surface-action").first())
    .toHaveAttribute("data-testid", "kms-dock-action-freeware");
  const previousOwner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");

  await play.click();
  await page.getByTestId("kms-dock-menu-entry-steel-sky").click();
  // A replacement really quits the old engine. Its terminal carries the
  // script's progress until a new process owns the display again.
  await expectTerminalAfterQuit(page);
  await expect.poll(() => terminalText(page), { timeout: 120_000 })
    .toMatch(/scummvm-play: Downloading Beneath a Steel Sky[\s\S]*\d+%/);
  await expectReplacementDisplay(page, previousOwner);

  // The machine's own terminal carries the script's progress.
  await openSurface(page, "Terminal");
  await expect
    .poll(() => terminalText(page), { timeout: 300_000 })
    .toMatch(/scummvm-play: Starting Beneath a Steel Sky/);
  // The screen text has no line breaks, so name the script's failure lines
  // exactly; ScummVM's own start-up output contains the word "Failed".
  expect(await terminalText(page)).not.toMatch(
    /scummvm-play: (Download failed|Checksum mismatch|Unpacking failed)/,
  );

  // The engine now running is the one the script started, on the target
  // ScummVM detected in the verified data, which kept its licence readme.
  await runInShell(
    page,
    "G=/var/games/scummvm/steel-sky"
      + " && T=$(cat $G/.targets)"
      + " && for f in /proc/[0-9]*/cmdline; do tr '\\0' ' ' < $f; echo; done"
      + " | grep -q -- \"^/usr/libexec/scummvm .* $T \""
      + " && test -s \"$(find $G -name sky.dsk | head -n1)\""
      + " && test -s \"$(find $G -name readme.txt | head -n1)\""
      + ` && ${marker("STEEL_SKY", "RUNNING")}`,
  );
  await expect.poll(() => terminalText(page), { timeout: 60_000 })
    .toContain("STEEL_SKY_RUNNING");

  // A running process is not a running game: the display must be receiving
  // frames. The dock badge reports the KMS page-flip count, which the
  // replacement engine drives once its intro starts.
  await openSurface(page, "Graphics");
  const badge = page.locator(".kdemo-surface-badge").first();
  await expect.poll(async () => {
    const flips = /(\d+) flips/i.exec(await badge.innerText());
    return flips ? Number(flips[1]) : 0;
  }, { timeout: 180_000, intervals: [2_000, 5_000] }).toBeGreaterThan(50);
});

test("Flight of the Amazon Queen runs from its single MP3 talkie ZIP @slow", async ({ page }) => {
  test.setTimeout(600_000);
  await page.addInitScript(() => {
    const connect = AudioWorkletNode.prototype.connect;
    Object.defineProperty(AudioWorkletNode.prototype, "connect", {
      configurable: true,
      value: function (this: AudioWorkletNode, ...args: unknown[]) {
        const result = Reflect.apply(connect, this, args);
        if (args[0] instanceof AudioDestinationNode) {
          const analyser = this.context.createAnalyser();
          const mute = this.context.createGain();
          mute.gain.value = 0;
          this.connect(analyser);
          analyser.connect(mute);
          mute.connect(this.context.destination);
          const samples = new Float32Array(analyser.fftSize);
          window.setInterval(() => {
            analyser.getFloatTimeDomainData(samples);
            if (samples.some((sample) => Math.abs(sample) > 0.001)) {
              (window as Window & { queenAudioSawSignal?: boolean }).queenAudioSawSignal = true;
            }
          }, 50);
        }
        return result;
      },
    });
  });
  await bootScummvm(page);

  await openSurface(page, "Graphics");
  const previousOwner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
  await page.getByTestId("kms-dock-action-freeware").click();
  await page.evaluate(() => {
    (window as Window & { queenAudioSawSignal?: boolean }).queenAudioSawSignal = false;
  });
  await page.getByTestId("kms-dock-menu-entry-fotaq").click();
  await expectTerminalAfterQuit(page);
  await expect.poll(() => terminalText(page), { timeout: 120_000 })
    .toMatch(/scummvm-play: Downloading Flight of the Amazon Queen[\s\S]*\d+%/);
  await expectReplacementDisplay(page, previousOwner);

  await openSurface(page, "Terminal");
  await expect.poll(() => terminalText(page), { timeout: 300_000 })
    .toMatch(/scummvm-play: Starting Flight of the Amazon Queen|Illegal instruction/);
  const launchText = await terminalText(page);
  expect(launchText).toMatch(/scummvm-play: Starting Flight of the Amazon Queen/);
  expect(launchText).not.toContain("Illegal instruction");
  await runInShell(page, `test -s /var/games/scummvm/fotaq/queen.1c && test ! -e /var/games/scummvm/fotaq/queen.tbl && ${marker("QUEEN_DATA", "PRESENT")}`);
  await expect.poll(() => terminalText(page), { timeout: 60_000 })
    .toContain("QUEEN_DATA_PRESENT");

  await openSurface(page, "Graphics");
  await expect(page.locator("[data-audio-state]").first()).toHaveAttribute(
    "data-audio-state",
    "running",
    { timeout: 30_000 },
  );
  await expect.poll(() => page.evaluate(() =>
    (window as Window & { queenAudioSawSignal?: boolean }).queenAudioSawSignal ?? false
  ), { timeout: 90_000 }).toBe(true);
  const badge = page.locator(".kdemo-surface-badge").first();
  await expect.poll(async () => {
    const flips = /(\d+) flips/i.exec(await badge.innerText());
    return flips ? Number(flips[1]) : 0;
  }, { timeout: 180_000, intervals: [2_000, 5_000] }).toBeGreaterThan(50);
});

// The freeware menu lists the image's catalog: every game the machine can
// fetch, plus the ones this build cannot run, disabled with the reason.
test("the freeware menu lists the catalog and marks unrunnable games", async ({ page }) => {
  test.setTimeout(300_000);
  await bootScummvm(page);

  await openSurface(page, "Graphics");
  const menuButton = page.getByTestId("kms-dock-action-freeware");
  await expect(menuButton).toHaveAttribute("aria-expanded", "false");
  await menuButton.click();
  const menu = page.getByTestId("kms-dock-menu-freeware");
  await expect(menu.getByRole("menuitem")).toHaveCount(28);
  await expect(page.getByTestId("kms-dock-menu-entry-steel-sky"))
    .toContainText("69 MB");
  const unrunnable = page.getByTestId("kms-dock-menu-entry-broken-sword-25");
  await expect(unrunnable).toBeDisabled();
  await expect(unrunnable).toContainText("Theora");
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
});

// A menu entry end to end, on the smallest catalog game (59 KB): ScummVM's
// own detection adds it, and starting it loads the ADL engine plugin from
// /usr/lib/scummvm. @slow: it downloads from downloads.scummvm.org through
// the proxy.
test("a freeware menu entry fetches its game and starts it on its engine plugin @slow", async ({ page }) => {
  test.setTimeout(600_000);
  await bootScummvm(page);

  await openSurface(page, "Graphics");
  const previousOwner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
  await page.getByTestId("kms-dock-action-freeware").click();
  await page.getByTestId("kms-dock-menu-entry-mystery-house").click();
  await expectReplacementDisplay(page, previousOwner);

  await openSurface(page, "Terminal");
  await expect
    .poll(() => terminalText(page), { timeout: 300_000 })
    .toMatch(/scummvm-play: Starting Hi-Res Adventure #1: Mystery House/);

  // The game, not the launcher it replaced, is presenting frames.
  await openSurface(page, "Graphics");
  const badge = page.locator(".kdemo-surface-badge").first();
  const flips = async () => {
    const match = /(\d+) flips/i.exec(await badge.innerText());
    return match ? Number(match[1]) : 0;
  };
  const started = await flips();
  await expect.poll(flips, { timeout: 180_000, intervals: [2_000, 5_000] })
    .toBeGreaterThan(started + 20);
});

// Play-through (Rust GPU slice 7 Task 6): a person saves Mystery House from
// ScummVM's global main menu, changes the game, loads the save back, and
// returns to the launcher. The menu is Ctrl+F5 (the global keymap's MENU
// action, backends/events/default/default-events.cpp); plain F5 is the
// engine keymap's game menu, which the ADL engine does not bind
// (engines/adl/metaengine.cpp binds only Ctrl+Q). ScummVM reads the
// modifier state when it translates a key (SDL_GetModState in
// backends/events/sdl/sdl2-events.cpp), not from the key event, so Ctrl is
// held while F5 is read, as a person holds it; a chord released within a
// few milliseconds can be translated without Ctrl. The game's 640 x 480
// mode is aimed and read through the published geometry (J12), and each
// step waits for the pixels that show it. @slow: the game is fetched from
// downloads.scummvm.org through the proxy.
test("Mystery House saves, loads and returns to the launcher from the global main menu @slow", async ({ page }) => {
  test.setTimeout(600_000);
  await bootScummvm(page);
  // A marker older than any save this case writes: the save check below
  // accepts only a file newer than it, never one from an earlier session.
  await runInShell(page, `touch /tmp/mh-case-start && ${marker("CASE", "STARTED")}`);
  await expect.poll(() => terminalText(page), { timeout: 60_000 }).toContain("CASE_STARTED");
  await openSurface(page, "Graphics");
  const previousOwner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
  await page.getByTestId("kms-dock-action-freeware").click();
  await page.getByTestId("kms-dock-menu-entry-mystery-house").click();
  await expectReplacementDisplay(page, previousOwner);
  const canvas = sinkCanvas(page);
  await expect.poll(async () => (await kmsGeometry(page)).mode, { timeout: 120_000 })
    .toEqual({ width: 640, height: 480 });

  const region = (x: number, y: number, width: number, height: number) =>
    modePixels(page, canvas, x, y, width, height);
  const count = (pixels: number[], test: (r: number, g: number, b: number) => boolean) => {
    let n = 0;
    for (let i = 0; i < pixels.length; i += 4) if (test(pixels[i]!, pixels[i + 1]!, pixels[i + 2]!)) n++;
    return n;
  };
  const white = (r: number, g: number, b: number) => r > 200 && g > 200 && b > 200;
  const changed = (a: number[], b: number[]) => count(a.map((v, i) => Math.abs(v - b[i]!)), (r, g, bb) => Math.max(r, g, bb) > 40);
  // ScummVM's dialogs are its theme's orange; the game draws none.
  const menuOpen = async () => count(await region(200, 60, 40, 40),
    (r, g, b) => r > 180 && g > 80 && g < 140 && b < 60) > 1200;
  // The pane asks for pointer lock on a click, and a locked pointer moves
  // the guest by relative motion with no page position to aim from; leave
  // it, as a person does with Escape, before each aimed click.
  const clickMode = async (x: number, y: number) => {
    await page.evaluate(() => document.exitPointerLock());
    const point = await modePixelToClient(page, canvas, x, y);
    await page.mouse.move(point.x, point.y, { steps: 4 });
    await page.mouse.click(point.x, point.y);
  };
  const openMainMenu = async () => {
    await canvas.focus();
    await page.keyboard.down("Control");
    await page.keyboard.press("F5");
    await expect.poll(menuOpen, { timeout: 30_000 }).toBe(true);
    await page.keyboard.up("Control");
  };

  // The freeware release shows a timed "HI-RES #1" splash, waits for a key
  // at its public-domain notice, then asks for G on a separate title screen.
  // The notice's block cursor appears below the last line once it accepts input.
  const whiteIn = async (y: number, height: number) => count(await region(0, y, 640, height), white);
  const titleLogoVisible = async () => count(await region(112, 218, 70, 88),
    (r, g, b) => g > 125 && g > r * 1.8 && g > b * 1.6) > 64;
  const gamePage = async () =>
    await whiteIn(390, 25) > 300 && await whiteIn(445, 15) > 200 && !(await titleLogoVisible());
  await expect.poll(async () =>
    count(await region(0, 403, 18, 22), white) > 120 && await whiteIn(440, 21) < 100,
  { timeout: 120_000 }).toBe(true);
  await canvas.focus();
  await page.keyboard.press("Enter");
  // The splash shares the green Sierra logo, but its large footer fills the
  // otherwise empty band above the title screen's narrow text prompt.
  await expect.poll(async () => await titleLogoVisible()
    && await whiteIn(378, 55) < 100 && await whiteIn(440, 21) > 600,
  { timeout: 90_000 }).toBe(true);
  await page.keyboard.press("g");
  await page.keyboard.press("Enter");
  await expect.poll(gamePage, { timeout: 60_000 }).toBe(true);

  // Save into a new slot. ADL takes a save only once the game runs.
  await openMainMenu();
  await clickMode(320, 208); // Save
  // The save chooser's grid: "New Save" is the first tile.
  await expect.poll(async () => count(await region(60, 60, 90, 80),
    (r, g, b) => r > 100 && r < 160 && g < 40 && b < 30), { timeout: 30_000 }).toBeGreaterThan(5_000);
  await clickMode(106, 103);
  // The description prompt; Enter accepts the default description.
  await expect.poll(async () => count(await region(180, 205, 280, 20),
    (r, g, b) => r > 230 && g > 210 && b > 150 && b < 220), { timeout: 30_000 }).toBeGreaterThan(1_000);
  await page.keyboard.press("Enter");
  await expect.poll(menuOpen, { timeout: 30_000 }).toBe(false);
  // The locked canvas covers the dock; leave the lock to reach the shell.
  await page.evaluate(() => document.exitPointerLock());
  await runInShell(page, `find /home/maker /var/games -name 'hires1-apple2.s00' -size +0 -newer /tmp/mh-case-start | grep -q . && ${marker("SAVE", "WRITTEN")}`);
  await expect.poll(() => terminalText(page), { timeout: 60_000 }).toContain("SAVE_WRITTEN");
  await openSurface(page, "Graphics");
  const saved = await region(0, 380, 640, 80);

  // Change the game's text, then load the save back.
  await canvas.focus();
  await page.keyboard.type("xyzzy");
  await page.keyboard.press("Enter");
  await expect.poll(async () => changed(saved, await region(0, 380, 640, 80)), { timeout: 30_000 })
    .toBeGreaterThan(500);
  await openMainMenu();
  await clickMode(320, 180); // Load
  // The first tile's cream caption appears once the restore chooser has a save
  // to show. The thumbnail itself can be almost entirely black.
  await expect.poll(async () => count(await region(20, 165, 160, 12),
    (r, g, b) => r > 230 && g > 210 && b > 150 && b < 220), { timeout: 30_000 })
    .toBeGreaterThan(500);
  await clickMode(106, 103);
  await expect.poll(menuOpen, { timeout: 30_000 }).toBe(false);
  // The restored room's text is the saved one again; only the prompt's
  // blinking cursor may differ.
  await expect.poll(async () => changed(saved, await region(0, 380, 640, 80)), { timeout: 30_000 })
    .toBeLessThan(400);

  // Return to the launcher, which lists the game, selected.
  await openMainMenu();
  await clickMode(320, 377); // Return to Launcher
  // The selected row is green behind the game's black title text.
  await expect.poll(async () => count(await region(40, 126, 400, 12),
    (r, g, b) => r < 60 && g > 160 && b < 90), { timeout: 60_000 }).toBeGreaterThan(1_500);
  await page.screenshot({ path: test.info().outputPath("scummvm-launcher-after-game.png"), scale: "css" });
});

// Every engine in the freeware chooser starts, each from its smallest
// catalog game (Rust GPU slice 7 Task 9). The Sky, Queen and ADL engines
// are covered by the cases above. Each engine is a plugin the grouped
// ScummVM loads through its grouped variant, so a plugin the translator or
// the loader cannot carry fails here, on the engine that needs it: ScummVM
// reports a plugin it cannot load as "Error running game: Could not find
// suitable engine plugin". So does an engine whose data file the package
// lacks ("Unable to locate the 'lure.dat' engine data file"). Both are
// dialogs over a black screen, which the frame check below refuses.
//
// When detection finds more than one target, scummvm-play opens the
// launcher instead, and the case starts the target of the catalog's engine
// through the page's KMS terminal, as the game importer starts a game: a
// WAGE collection is several games, and The Griffon Legend's archive also
// matches the Glk engine's Level 9 detection (its objectdb.dat), an engine
// this build leaves out. @slow: each game is fetched from
// downloads.scummvm.org through the proxy.
const FREEWARE_CATALOG = JSON.parse(readFileSync(
  new URL("../../../packages/registry/shell/scummvm-freeware-games.json", import.meta.url), "utf8")) as {
  games: Array<{ id: string; title: string; engine: string }>;
};
// Dráscula's freeware release has no CD audio tracks, and ScummVM says so in
// a dialog when the game starts; a person dismisses it with its OK button.
const DISMISS_AT_START = new Set(["drascula"]);
for (const id of ["drascula", "dreamweb", "god-of-thunder", "griffon", "lure", "nippon-safes", "sfinx",
  "soltys", "the-interview", "wage-collection"]) {
  const game = FREEWARE_CATALOG.games.find((entry) => entry.id === id)!;
  test(`the ${game.engine} engine starts ${game.title} from the freeware menu @slow`, async ({ page }) => {
    test.setTimeout(900_000);
    await bootScummvm(page);
    await openSurface(page, "Graphics");
    const previousOwner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
    await page.getByTestId("kms-dock-action-freeware").click();
    await page.getByTestId(`kms-dock-menu-entry-${id}`).click();
    // The script's next ScummVM owns the display once the game is fetched,
    // verified and detected; its last line says which way it started.
    await expectReplacementDisplay(page, previousOwner);
    await openSurface(page, "Terminal");
    await expect
      .poll(() => terminalText(page), { timeout: 300_000, intervals: [2_000, 5_000] })
      .toMatch(/scummvm-play: (Starting |Opening the ScummVM launcher)/);
    const launcher = /scummvm-play: Opening the ScummVM launcher/.test(await terminalText(page));
    expect(await terminalText(page)).not.toMatch(
      /scummvm-play: (Download failed|Checksum mismatch|Unpacking failed)/,
    );
    // The catalog engine's target, from the config ScummVM's detection wrote.
    const target = `T=$(awk -v e=${game.engine} '/^\\[/{s=substr($0,2,length($0)-2)} $0=="engineid="e{print s; exit}' /home/maker/scummvm.ini)`;
    if (launcher) {
      // The launcher holds the display; the page's KMS terminal replaces it
      // with the target. That terminal becomes the visible one, so the check
      // here is the replacement display and its command line.
      await openSurface(page, "Graphics");
      const launcherOwner = await page.locator(".kmodeset-surface").getAttribute("data-kms-owner-pid");
      await runInShell(page, `${target} && kandelo-page-terminal --display=kms "scummvm $T"`);
      await expectReplacementDisplay(page, launcherOwner);
      await openSurface(page, "Terminal");
      await expect.poll(() => terminalText(page), { timeout: 120_000 }).toMatch(/scummvm \S/);
    } else {
      // The engine running is the game's target, not the launcher.
      await runInShell(
        page,
        `${target} && test -n "$T"`
          + " && for f in /proc/[0-9]*/cmdline; do tr '\\0' ' ' < $f; echo; done"
          + " | grep -q -- \"^/usr/libexec/scummvm .*$T \""
          + ` && ${marker("ENGINE", "RUNNING")}`,
      );
      await expect.poll(() => terminalText(page), { timeout: 120_000 }).toContain("ENGINE_RUNNING");
    }
    await openSurface(page, "Graphics");
    const canvas = sinkCanvas(page);
    await expect.poll(async () => (await kmsGeometry(page)).mode, { timeout: 120_000 })
      .toEqual({ width: 640, height: 480 });
    const frame = async () => {
      const pixels = await modePixels(page, canvas, 0, 0, 640, 480);
      let dialog = 0, lit = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        const [r, g, b] = [pixels[i]!, pixels[i + 1]!, pixels[i + 2]!];
        // ScummVM's dialog face is its theme's cream, a warm white that no
        // game here draws in quantity (WAGE's white is neutral).
        if (r > 235 && g > 222 && b > 170 && b < 215) dialog++;
        if (Math.max(r, g, b) > 40) lit++;
      }
      return { dialog, lit };
    };
    if (DISMISS_AT_START.has(id)) {
      await expect.poll(async () => (await frame()).dialog, { timeout: 120_000 }).toBeGreaterThan(5_000);
      // The button is the theme's dark red inside the dialog: aim at its
      // centre in mode pixels, through the published geometry (J12), with
      // the pointer unlocked so the page position maps.
      const pixels = await modePixels(page, canvas, 0, 0, 640, 480);
      let sx = 0, sy = 0, n = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        if (pixels[i]! > 90 && pixels[i + 1]! < 60 && pixels[i + 2]! < 40) {
          sx += (i / 4) % 640; sy += Math.floor(i / 4 / 640); n++;
        }
      }
      expect(n, "the dialog's OK button").toBeGreaterThan(500);
      await page.evaluate(() => document.exitPointerLock());
      const point = await modePixelToClient(page, canvas, Math.round(sx / n), Math.round(sy / n));
      await page.mouse.move(point.x, point.y, { steps: 4 });
      await page.mouse.click(point.x, point.y);
    }
    // The game draws: no dialog over its screen, and a lit frame (a still
    // first screen counts; WAGE's games wait for the player).
    await expect.poll(async () => {
      const { dialog, lit } = await frame();
      return dialog < 2_000 && lit > 20_000;
    }, { timeout: 180_000, intervals: [2_000, 5_000] }).toBe(true);
  });
}
