// Cage, Sway and Sway with SFWBar as kgpu display machines (Rust GPU
// slice 7 Task 3, rulings J2, J5, J7 and J12). wlroots' GLES2 renderer
// runs on kandelo-gl in the compositor's memory group; its frames are kgpu
// BOs committed as display records, which the GPU worker's presenter
// shows on the sink canvas. The retargeted desktop specs
// (kandelo-cage, kandelo-sway, kandelo-sfwbar, kandelo-memory-switch) keep
// their own behavior checks; this spec checks what the display machine
// adds: the presenter, aims through the published geometry, SFWBar's
// absence of GL, and the GPU worker's retirement at a machine switch.
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { setInternalsOpen } from "./support/dock";
import { gotoMachine, waitForMachineBootInput } from "./support/kandelo-machine";
import { configureNewComputer, currentComputerMetadata } from "./support/computer-library";
import { kmsGeometry, kmsSurface, modePixels, modePixelToClient, sinkCanvas } from "./support/kms-geometry";
import { typePhysicalText } from "./support/physical-typing";
import { waitForSwayFootPrompt } from "./support/sway-foot-prompt";
import { isLauncher, painted } from "./support/scummvm-paint";
import { gpuWorkerSnapshot, installGpuWorkerProbe, nestedListed, realmGpuWorkers } from "./support/gpu-worker-probe";
import { armReplayCapture, markReplayCapture } from "./support/kgpu-replay-capture";

const controls = (page: Page) => page.locator(".kdemo-surface-controls").filter({ hasText: "flips" }).first();
const presents = async (page: Page) => Number(await kmsSurface(page).getAttribute("data-kms-present-count") ?? 0);
const owner = async (page: Page) => Number(await kmsSurface(page).getAttribute("data-kms-owner-pid") ?? 0);
const OLD_STACK_REFUSAL = /old-stack GL is not served/;

function differing(a: number[], b: number[]): number {
  let count = 0;
  for (let i = 0; i < a.length; i += 4) {
    if (Math.max(Math.abs(a[i]! - b[i]!), Math.abs(a[i + 1]! - b[i + 1]!), Math.abs(a[i + 2]! - b[i + 2]!)) > 8) count++;
  }
  return count;
}
function nonUniform(pixels: number[]): number {
  return differing(pixels, pixels.map((_, i) => pixels[i % 4]!));
}

/** Errors the page and the console report, and the syslog. */
function watch(page: Page): { errors: string[]; console: string[] } {
  const errors: string[] = [], console: string[] = [];
  page.on("pageerror", error => errors.push(error.stack ?? error.message));
  page.on("console", message => {
    console.push(message.text());
    if (message.type() === "error") errors.push(message.text());
  });
  return { errors, console };
}
async function syslog(page: Page): Promise<string> {
  // A click on the display captures the pointer; release it the way a
  // user does before using the page's controls.
  if (await page.evaluate(() => document.pointerLockElement !== null)) await page.keyboard.press("Escape");
  await waitForMachineBootInput(page);
  await setInternalsOpen(page, true);
  const text = (await page.locator(".ksys-line").allInnerTexts()).join("\n");
  await setInternalsOpen(page, false);
  const graphics = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.isEnabled() && await graphics.getAttribute("aria-current") !== "true") await graphics.click();
  return text;
}

/** The desktop is up on the display machine: the presenter is kgpu (J12:
 * it was the kernel worker's webgl2-gl), the compositor masters the
 * display, frames arrive, and the sink shows a picture. */
async function presentsOnKgpu(page: Page): Promise<void> {
  await expect(controls(page)).toBeVisible({ timeout: 240_000 });
  await expect.poll(() => controls(page).innerText(), { timeout: 240_000 }).toMatch(/\bkgpu\b/i);
  await expect.poll(() => owner(page), { timeout: 240_000 }).toBeGreaterThan(0);
  await expect.poll(() => presents(page), { timeout: 240_000 }).toBeGreaterThan(0);
  const g = await kmsGeometry(page);
  await expect.poll(async () => nonUniform(await modePixels(page, sinkCanvas(page), 0, 0, 64, 64).catch(() => [])),
    { timeout: 120_000 }).toBeGreaterThan(0);
  expect(g.mode.width).toBeGreaterThan(0);
}

/** Replace this computer with a new shell computer; the display machine's
 * GPU worker retires with it. The GPU worker is nested in the kernel
 * worker, which Playwright lists on Chromium and Firefox but not on WebKit
 * (Task 3 review I4), so the retirement is read from the kernel realm's own
 * reports (gpu-worker-probe.ts, as kandelo-memory-switch.spec.ts does): the
 * desktop's realm made one GPU worker, terminated it, and then ended; where
 * the engine lists nested workers, none is left either. Needs
 * installGpuWorkerProbe before the machine boots. */
async function switchToShellRetiresGpuWorker(page: Page, browserName: string): Promise<void> {
  const during = await gpuWorkerSnapshot(page);
  const desktopRealms = during.liveRealms.filter(id => (during.realms[id]?.created ?? 0) > 0);
  expect(desktopRealms.length, JSON.stringify(during)).toBe(1);
  expect(realmGpuWorkers(during), JSON.stringify(during)).toBe(1);
  const listing = nestedListed(browserName);
  if (listing) expect(during.listed, JSON.stringify(during)).toBe(1);
  if (await page.evaluate(() => document.pointerLockElement !== null)) await page.keyboard.press("Escape");
  const previousId = new URL(page.url()).searchParams.get("computer");
  await configureNewComputer(page, "shell");
  await page.getByLabel("Computer name", { exact: true }).fill("Shell after a kgpu desktop");
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("computer") !== previousId, { timeout: 240_000 }).toBe(true);
  await expect.poll(async () => (await currentComputerMetadata(page)).profileId, { timeout: 240_000 }).toBe("shell");
  await expect(page.locator(".kmprogress-card")).toHaveCount(0, { timeout: 240_000 });
  await expect.poll(async () => {
    const after = await gpuWorkerSnapshot(page);
    return {
      reports: desktopRealms.map(id => after.realms[id]),
      realmLive: desktopRealms.some(id => after.liveRealms.includes(id)),
      listed: listing ? after.listed : 0,
    };
  }, { timeout: 60_000 }).toEqual({ reports: [{ created: 1, terminated: 1 }], realmLive: false, listed: 0 });
  test.info().annotations.push({ type: "gpu-worker-retirement", description: listing
    ? "listed 1 -> 0; realm created 1, terminated 1, then ended"
    : "realm created 1, terminated 1, then ended (nested workers not listed on this engine)" });
}

test("cage is a kgpu display machine: Foot draws, takes keys, and the switch retires the GPU worker", async ({ page, browserName }) => {
  test.setTimeout(600_000);
  const seen = watch(page);
  await installGpuWorkerProbe(page);
  await armReplayCapture(page);
  await gotoMachine(page, "cage");
  await presentsOnKgpu(page);
  const canvas = sinkCanvas(page);
  const g = await kmsGeometry(page);
  // Foot fills the output; typing reaches it: its shell echoes the keys.
  await canvas.focus();
  await expect(canvas).toBeFocused();
  const before = await modePixels(page, canvas, 0, 0, Math.min(400, g.mode.width), Math.min(120, g.mode.height));
  await expect.poll(async () => {
    await typePhysicalText(page, "echo kgpu-cage\n", { delay: 40 });
    return differing(before, await modePixels(page, canvas, 0, 0, Math.min(400, g.mode.width), Math.min(120, g.mode.height)));
  }, { timeout: 120_000, intervals: [2_000] }).toBeGreaterThan(50);
  await markReplayCapture(page, "cage-foot");
  expect((await syslog(page)) + seen.console.join("\n")).not.toMatch(OLD_STACK_REFUSAL);
  await switchToShellRetiresGpuWorker(page, browserName);
  expect(seen.errors).toEqual([]);
});

test("sway is a kgpu display machine: two Foots tile, and a click aimed through the geometry focuses one", async ({ page, browserName }) => {
  test.setTimeout(900_000);
  const seen = watch(page);
  await installGpuWorkerProbe(page);
  await armReplayCapture(page);
  await gotoMachine(page, "sway");
  await presentsOnKgpu(page);
  const canvas = sinkCanvas(page);
  await waitForSwayFootPrompt(page, canvas, 1, 180_000);
  await canvas.focus();
  // Alt+Return opens a second Foot, which Sway tiles to the right and
  // focuses.
  await page.keyboard.down("Alt");
  await page.keyboard.press("Enter");
  await page.keyboard.up("Alt");
  await waitForSwayFootPrompt(page, canvas, 2, 180_000, { tile: 1 });
  const g = await kmsGeometry(page);
  // Sway's focused title bar is blue (#285577); an unfocused one is grey.
  const leftTitleFocused = async () => {
    const pixels = await modePixels(page, canvas, 8, 0, 48, 24);
    for (let row = 0; row < 24; row++) {
      let blue = 0;
      for (let x = 0; x < 48; x++) {
        const at = (row * 48 + x) * 4;
        if (pixels[at + 2]! > pixels[at]! + 30 && pixels[at + 1]! > pixels[at]! + 15) blue++;
      }
      if (blue > 40) return true;
    }
    return false;
  };
  await expect.poll(leftTitleFocused, { timeout: 30_000 }).toBe(false);
  // A click on the left Foot, aimed in mode pixels through the published
  // geometry (J12), focuses it.
  const at = await modePixelToClient(page, canvas, Math.round(g.mode.width / 4), Math.round(g.mode.height / 2));
  await page.mouse.click(at.x, at.y);
  await expect.poll(leftTitleFocused, { timeout: 30_000 }).toBe(true);
  await markReplayCapture(page, "sway-two-foots");
  expect((await syslog(page)) + seen.console.join("\n")).not.toMatch(OLD_STACK_REFUSAL);
  await switchToShellRetiresGpuWorker(page, browserName);
  expect(seen.errors).toEqual([]);
});

test("desktop_recovers_after_gpu_reset: Sway draws again after its GPU worker loses its WebGL context", async ({ page }) => {
  // J5 (slice 7 Task 3, Open decision 2): wlroots learns of a lost context
  // only from glGetGraphicsResetStatusKHR at its next render pass, then
  // Sway makes a new renderer. The loss is real: the page's spec-only hook
  // (`__kandeloSpecGpuTestHooks`, read only by a development build) makes
  // the first GPU worker call WEBGL_lose_context.loseContext() once it has
  // handled LOSE_AFTER records, so the worker fails and KgpuHost and the
  // kernel reset and restart the device. Cage has no renderer-lost
  // listener (correction 3), so this is Sway's case only.
  test.setTimeout(900_000);
  // Past Sway's start and Foot's first frames; typing supplies the rest.
  const LOSE_AFTER = 600;
  await page.addInitScript((loseContextAfter) => {
    (globalThis as { __kandeloSpecGpuTestHooks?: unknown }).__kandeloSpecGpuTestHooks = { loseContextAfter };
    // The device state as the KMS pane shows it: each notice text, and
    // "up" when the notice goes away (the kernel reports the device up).
    const states: string[] = [];
    (globalThis as { __gpuStates?: string[] }).__gpuStates = states;
    new MutationObserver(() => {
      const text = document.querySelector('[data-testid="kms-gpu-state"]')?.textContent ?? "up";
      if (states.at(-1) !== text && (states.length > 0 || text !== "up")) states.push(text);
    }).observe(document, { subtree: true, childList: true, characterData: true });
  }, LOSE_AFTER);
  const states = () => page.evaluate(() => [...((globalThis as { __gpuStates?: string[] }).__gpuStates ?? [])]);
  const seen = watch(page);
  await gotoMachine(page, "sway");
  await presentsOnKgpu(page);
  const canvas = sinkCanvas(page);
  await waitForSwayFootPrompt(page, canvas, 1, 180_000);
  await canvas.focus();
  // Each echoed line is a Foot frame Sway composites: records, until the
  // worker loses its context.
  await expect.poll(async () => {
    await typePhysicalText(page, "echo kgpu-reset\n", { delay: 20 });
    return (await states()).some(state => /restarting/.test(state));
  }, { timeout: 300_000, intervals: [500] }).toBe(true);
  // The kernel decides the restart: the pane's notice goes, the device is
  // up again on a new worker. A down device would keep its notice.
  await expect.poll(states, { timeout: 30_000 }).toEqual(["GPU reset 1; restarting", "up"]);
  const upAt = Date.now();
  // Within 10 s Sway draws again, with no reboot: Ctrl+L clears Foot,
  // whose prompt returns to the top of its tile only in a frame drawn after
  // the loss, by the renderer Sway made when wlroots reported it.
  await canvas.focus();
  try {
    await expect.poll(async () => {
      await page.keyboard.press("Control+KeyL");
      try { await waitForSwayFootPrompt(page, canvas, 1, 1_500); return true; } catch { return false; }
    }, { timeout: 10_000, intervals: [0] }).toBe(true);
  } finally {
    // What Sway and the page reported, for a desktop that stays dark.
    await test.info().attach("console.txt", { body: seen.console.join("\n"), contentType: "text/plain" });
    await page.getByLabel("Computer views").getByRole("button", { name: "Terminal", exact: true }).click();
    await test.info().attach("terminal.txt", {
      body: await page.locator(".kshell-host:visible .xterm-rows").first().innerText().catch(String), contentType: "text/plain" });
    await page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true }).click();
  }
  console.log(`KGPU_DESKTOP_REDRAWN_AFTER_RESET_MS ${Date.now() - upAt}`);
  // wlroots' own report of the loss (WLR_ERROR, on the machine terminal).
  await setInternalsOpen(page, false);
  await page.getByLabel("Computer views").getByRole("button", { name: "Terminal", exact: true }).click();
  await expect.poll(async () => (await page.locator(".kshell-host:visible .xterm-rows").first().innerText()),
    { timeout: 10_000 }).toMatch(/GPU reset \(/);
  expect(await states()).toEqual(["GPU reset 1; restarting", "up"]);
  // The errors are the reports of the loss this case caused: the worker's
  // failure names the lost context, and a WebGL call the executor made
  // after the loss (before the browser's event) answered EIO.
  expect(seen.errors.filter(error => !/^kgpu: .*: EIO$/.test(error)))
    .toEqual(["GPU worker failed: WebGL context lost"]);
});

interface SwayNode {
  type?: string; name?: string | null; app_id?: string | null; pid?: number; scale?: number;
  rect?: { x: number; y: number; width: number; height: number };
  window_rect?: { x: number; y: number; width: number; height: number };
  geometry?: { width: number; height: number };
  nodes?: SwayNode[]; floating_nodes?: SwayNode[];
}

/** A file under /tmp as the Internals VFS tab reads it (the kernel-owned
 * read path), once its content matches `expected`. */
async function readTmpFile(page: Page, name: string, expected: RegExp): Promise<string> {
  if (await page.evaluate(() => document.pointerLockElement !== null)) await page.keyboard.press("Escape");
  await setInternalsOpen(page, true);
  await page.getByRole("tab", { name: "VFS", exact: true }).click();
  await page.getByRole("button", { name: "/", exact: true }).click();
  const row = (label: string) => page.locator(".ktable tbody tr").filter({
    has: page.locator("td:first-child", { hasText: new RegExp(`^${label}$`) }),
  }).first();
  await row("tmp/").click();
  const preview = page.locator("pre").filter({ hasText: expected });
  await expect.poll(async () => {
    await page.getByRole("button", { name: "refresh", exact: true }).click();
    if (await row(name).count() !== 1) return false;
    await row(name).click();
    return preview.isVisible();
  }, { timeout: 90_000, intervals: [500, 1_000] }).toBe(true);
  const text = await preview.innerText();
  await test.info().attach(name, { body: text, contentType: "application/json" });
  await setInternalsOpen(page, false);
  const graphics = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.getAttribute("aria-current") !== "true") await graphics.click();
  return text;
}

/** The first view whose app id or title matches `pattern` in a `swaymsg -t
 * get_tree` reply, whether tiled or floating, with its output's scale and
 * whether it floats. */
function swayView(tree: SwayNode, pattern: RegExp): { view: SwayNode; floating: boolean; output?: SwayNode } | undefined {
  let found: { view: SwayNode; floating: boolean; output?: SwayNode } | undefined;
  const visit = (node: SwayNode, output: SwayNode | undefined, floating: boolean) => {
    if (found) return;
    const out = node.type === "output" ? node : output;
    if ((node.type === "con" || node.type === "floating_con") && node.pid
      && pattern.test(`${node.app_id ?? ""} ${node.name ?? ""}`)) {
      found = { view: node, floating, output: out };
      return;
    }
    for (const child of node.nodes ?? []) visit(child, out, floating);
    for (const child of node.floating_nodes ?? []) visit(child, out, true);
  };
  visit(tree, undefined, false);
  return found;
}

/** Where a view's content lies in mode pixels. Sway's `rect` is the
 * container's box in layout coordinates and `window_rect` the content's
 * box relative to it (inside the border and title bar), so the content's
 * absolute origin is their sum, less the output's origin, times its scale.
 * (The tree's `geometry` is the view's natural size, fixed at map, not
 * its committed size: sway 1.12 desktop/xdg_shell.c:481.) */
function contentInMode(found: { view: SwayNode; output?: SwayNode }): { x: number; y: number; width: number; height: number } {
  const { view, output } = found;
  const scale = output?.scale ?? 1;
  const { width, height } = view.window_rect!;
  return {
    x: Math.round((view.rect!.x + view.window_rect!.x - (output?.rect?.x ?? 0)) * scale),
    y: Math.round((view.rect!.y + view.window_rect!.y - (output?.rect?.y ?? 0)) * scale),
    width: Math.round(width * scale), height: Math.round(height * scale),
  };
}

const mean = (pixels: number[]) => [0, 1, 2].map(c => pixels.filter((_, i) => i % 4 === c).reduce((a, b) => a + b, 0)
  / (pixels.length / 4));
/** Sway's wallpaper in this image is blue. */
const wallpaperBlue = (pixels: number[]) => { const [r, , b] = mean(pixels); return b! > r! + 40; };

/** Type a `swaymsg -r -t get_tree` into the focused Foot and read the reply. */
async function swayTree(page: Page, file: string): Promise<SwayNode> {
  await typePhysicalText(page, `swaymsg -r -t get_tree > /tmp/${file}\n`, { delay: 40 });
  await page.screenshot({ path: test.info().outputPath(`${file}-typed.png`) });
  return JSON.parse(await readTmpFile(page, file, /^\s*\{[\s\S]*\}\s*$/)) as SwayNode;
}

/** An absolute click in mode pixels, uncaptured. A click on the display
 * captures the pointer, and a locked pointer reports only relative motion
 * (kandelo-scummvm-wayland.spec.ts), so capture is released first; the
 * pointer moves to the target and rests before the button, so the guest's
 * cursor is there when the press arrives. */
async function clickModePixel(page: Page, canvas: ReturnType<typeof sinkCanvas>, x: number, y: number): Promise<void> {
  await page.evaluate(() => { if (document.pointerLockElement) document.exitPointerLock(); });
  await expect.poll(() => page.evaluate(() => document.pointerLockElement === null)).toBe(true);
  const at = await modePixelToClient(page, canvas, x, y);
  await page.mouse.move(at.x - 20, at.y - 20);
  await page.mouse.move(at.x, at.y, { steps: 5 });
  await page.waitForTimeout(500);
  await page.mouse.down();
  await page.waitForTimeout(80);
  await page.mouse.up();
  await page.evaluate(() => { if (document.pointerLockElement) document.exitPointerLock(); });
}

test("freeciv_in_sway: Freeciv floats in its 640x480 window inside Sway, renders, and takes an aimed click", async ({ page }) => {
  // Slice 7 Task 3, ruling T2: Freeciv's SDL2 client asks for a fixed
  // 640x480 window, so Sway floats it (min = max size) rather than tiling
  // it; that is Sway's behavior, not a defect. It starts from Sway
  // (`swaymsg exec`), so it is Sway's child in Sway's memory group, as a
  // dock launch is, and renders on kandelo-gl.
  test.setTimeout(1_200_000);
  const seen = watch(page);
  await gotoMachine(page, "sway");
  await presentsOnKgpu(page);
  const canvas = sinkCanvas(page);
  await waitForSwayFootPrompt(page, canvas, 1, 180_000);
  await canvas.focus();
  await typePhysicalText(page, "swaymsg 'workspace 2; exec /usr/bin/freeciv'\n", { delay: 40 });
  const g = await kmsGeometry(page);
  // Workspace 2 is shown (the wallpaper), then Freeciv's picture covers its
  // middle: neither the wallpaper nor Foot.
  const middle = () => modePixels(page, canvas, g.mode.width / 2 - 8, g.mode.height / 2 - 8, 16, 16);
  await expect.poll(async () => wallpaperBlue(await middle()), { timeout: 60_000, message: "workspace 2 is shown" }).toBe(true);
  await expect.poll(async () => !wallpaperBlue(await middle()), { timeout: 600_000, intervals: [2_000] }).toBe(true);
  // Query Sway from Foot on workspace 1, then return.
  await page.keyboard.press("Alt+1");
  await waitForSwayFootPrompt(page, canvas, 1, 60_000, { workspaceButton: 1 });
  const found = swayView(await swayTree(page, "fc-tree"), /freeciv/i);
  expect(found, "Freeciv's view is in Sway's tree").toBeDefined();
  test.info().annotations.push({ type: "freeciv-view", description: JSON.stringify({ floating: found!.floating,
    rect: found!.view.rect, window: found!.view.window_rect, geometry: found!.view.geometry }) });
  expect(found!.floating, "Sway floats a fixed-size window").toBe(true);
  expect({ width: found!.view.geometry!.width, height: found!.view.geometry!.height }).toEqual({ width: 640, height: 480 });
  await canvas.focus();
  await page.keyboard.press("Alt+2");
  const win = contentInMode(found!);
  const drawn = () => modePixels(page, canvas, win.x, win.y, win.width, win.height);
  // It renders in its window: Freeciv's picture is not uniform, and the
  // wallpaper shows around it.
  await expect.poll(async () => nonUniform(await drawn()), { timeout: 60_000 }).toBeGreaterThan(win.width * win.height / 4);
  expect(wallpaperBlue(await modePixels(page, canvas, 4, g.mode.height / 2, 16, 16))).toBe(true);
  await test.info().attach("freeciv-in-sway.png", { body: await page.screenshot(), contentType: "image/png" });
  // An aimed click on the main menu's Options entry (its bottom-right
  // column, kandelo-freeciv.spec.ts `menuPosition`: 100 px from the
  // right, 55 from the bottom) opens the Options dialog: a parchment
  // panel over the middle of the window, where the globe was.
  const pale = async () => {
    const pixels = await modePixels(page, canvas, win.x + win.width / 2 - 40, win.y + win.height / 2 - 20, 80, 40);
    let count = 0;
    for (let i = 0; i < pixels.length; i += 4) if (pixels[i]! > 160 && pixels[i + 1]! > 140 && pixels[i + 2]! > 110) count++;
    return count / (pixels.length / 4);
  };
  expect(await pale(), "no panel before the click").toBeLessThan(0.5);
  await clickModePixel(page, canvas, win.x + win.width - 100, win.y + win.height - 55);
  await expect.poll(pale, { timeout: 60_000, intervals: [500, 1_000] }).toBeGreaterThan(0.5);
  await test.info().attach("freeciv-in-sway-options.png", { body: await page.screenshot(), contentType: "image/png" });
  await canvas.focus();
  await page.keyboard.press("Escape");
  await expect.poll(pale, { timeout: 60_000, intervals: [500, 1_000] }).toBeLessThan(0.5);
  expect(seen.errors).toEqual([]);
});

test("tiled_sdl_client_resizes: ScummVM inside Sway commits its new size when a second window halves its tile", async ({ page }) => {
  // J7 (slice 7 Task 3, ruling T2): a resizable SDL2 Wayland client on
  // kandelo-gl inside a kgpu Sway is tiled; a second window halves its
  // tile, and its next committed buffer has the new size. Sway's tree
  // reports the client's committed geometry (`geometry`) beside the tile's
  // content area (`window_rect`). ScummVM's window is resizable (Freeciv's
  // is fixed, so Sway floats it: freeciv_in_sway). A failure here is
  // evidence for Open decision 4, not a reason to weaken the case.
  test.setTimeout(1_200_000);
  const seen = watch(page);
  await gotoMachine(page, "sway");
  await presentsOnKgpu(page);
  const canvas = sinkCanvas(page);
  await waitForSwayFootPrompt(page, canvas, 1, 180_000);
  await canvas.focus();
  await typePhysicalText(page, "swaymsg 'workspace 2; exec /usr/bin/scummvm'\n", { delay: 40 });
  const g = await kmsGeometry(page);
  const middle = () => modePixels(page, canvas, g.mode.width / 2 - 8, g.mode.height / 2 - 8, 16, 16);
  await expect.poll(async () => wallpaperBlue(await middle()), { timeout: 60_000, message: "workspace 2 is shown" }).toBe(true);
  // ScummVM maps its first frame at its own 640x480, then applies Sway's
  // tile size once its event loop runs, after its startup (30 to 90 s on
  // Node, WAYLAND_DEBUG: configure(1276, 935) is acked with the resized
  // buffers in the same pump as its first launcher frame;
  // .context/s7t3d/svm-wayland-debug-2.txt). It must stay shown until
  // then: a hidden surface gets no frame callbacks, so an SDL client
  // waiting in its swap for one pumps no events until it is shown again.
  await expect.poll(async () => isLauncher(await painted(page)), { timeout: 600_000, intervals: [2_000] }).toBe(true);
  // The committed size is read from the picture, not from Sway's tree:
  // the tree's `geometry` is the view's natural size, fixed when it maps
  // (sway 1.12 desktop/xdg_shell.c:481, ipc-json.c:606), so it stays
  // 640x480 for a tiled client however it resizes. Sway clips a surface
  // larger than its tile and centres a smaller one, so the launcher's
  // right button column (dark red) drawn against the tile's right edge
  // says the client drew a buffer of the tile's width: an unresized
  // buffer would show its game list there (clipped) or nothing (centred).
  const rightColumn = async (box: { x: number; y: number; width: number; height: number }) => {
    const x = box.x + box.width - 150, y = box.y + Math.round(box.height * 0.25);
    const pixels = await modePixels(page, canvas, x, y, 140, Math.round(box.height * 0.6));
    let red = 0;
    for (let i = 0; i < pixels.length; i += 4) {
      if (pixels[i]! > 90 && pixels[i + 1]! < 60 && pixels[i + 2]! < 50 && pixels[i]! > 2 * pixels[i + 1]!) red++;
    }
    return red;
  };
  const tile = { x: 0, y: 0, width: g.mode.width, height: g.mode.height };
  await expect.poll(() => rightColumn(tile), { timeout: 300_000, intervals: [2_000] }).toBeGreaterThan(300);
  await test.info().attach("scummvm-alone.png", { body: await page.screenshot(), contentType: "image/png" });
  await page.keyboard.press("Alt+1");
  await waitForSwayFootPrompt(page, canvas, 1, 60_000, { workspaceButton: 1 });
  const alone = swayView(await swayTree(page, "svm-tree-alone"), /scummvm/i);
  expect(alone, "ScummVM's view is in Sway's tree").toBeDefined();
  test.info().annotations.push({ type: "scummvm-alone", description: JSON.stringify({ floating: alone!.floating,
    rect: alone!.view.rect, window: alone!.view.window_rect, natural: alone!.view.geometry }) });
  expect(alone!.floating, "a resizable window is tiled").toBe(false);
  const aloneBox = contentInMode(alone!);
  expect(aloneBox.width).toBeGreaterThan(g.mode.width * 0.9);
  // A second window on workspace 2 halves ScummVM's tile; ScummVM idles
  // in its event loop now, so it takes the configure at its next pump.
  // The keys were never lost (slice 7 Task 3e, U3): in the four Firefox
  // runs where Alt+Enter followed Alt+2 at once, both took effect about a
  // second later (.context/s7t3d/tiled/race/svm-tree-halved-typed.png,
  // test-failed-2.png), after a prompt check that accepted any focused
  // Foot had passed on workspace 1's. The check now names the new Foot's
  // tile and workspace.
  await canvas.focus();
  await page.keyboard.press("Alt+2");
  await expect.poll(async () => isLauncher(await painted(page)), { timeout: 60_000, message: "Alt+2 shows workspace 2" })
    .toBe(true);
  await page.keyboard.press("Alt+Enter");
  await waitForSwayFootPrompt(page, canvas, 2, 180_000, { tile: 1, workspaceButton: 2 });
  const halved = swayView(await swayTree(page, "svm-tree-halved"), /scummvm/i);
  expect(halved).toBeDefined();
  test.info().annotations.push({ type: "scummvm-halved", description: JSON.stringify({ floating: halved!.floating,
    rect: halved!.view.rect, window: halved!.view.window_rect }) });
  const halvedBox = contentInMode(halved!);
  expect(halvedBox.width).toBeLessThan(aloneBox.width * 0.6);
  await canvas.focus();
  await expect.poll(() => rightColumn(halvedBox), { timeout: 60_000, intervals: [1_000] }).toBeGreaterThan(300);
  await test.info().attach("scummvm-halved.png", { body: await page.screenshot(), contentType: "image/png" });
  expect(seen.errors).toEqual([]);
});

test("sfwbar_makes_no_gl_call: Sway with SFWBar paints with no old-stack GL refusal", async ({ page }) => {
  // Slice 7 J6 and Task 0 correction 9 (the Task 2 review I4 deferral):
  // SFWBar uses GTK's wl_shm path, no GtkGLArea or GDK_GL, so on a kgpu
  // display machine it never reaches GL. A GL call from it would be the
  // old stack's (it does not link kandelo-gl), which the kernel refuses
  // with the line below.
  test.setTimeout(600_000);
  const seen = watch(page);
  await gotoMachine(page, "sway-sfwbar");
  await presentsOnKgpu(page);
  const presented = await presents(page);
  await page.waitForTimeout(60_000);
  expect((await syslog(page)) + seen.console.join("\n")).not.toMatch(OLD_STACK_REFUSAL);
  // The panel painted: the desktop kept presenting and is not one color.
  const g = await kmsGeometry(page);
  expect(await presents(page)).toBeGreaterThan(presented);
  expect(nonUniform(await modePixels(page, sinkCanvas(page), 0, g.mode.height - 40, Math.min(512, g.mode.width), 40)))
    .toBeGreaterThan(16);
  expect(seen.errors).toEqual([]);
});
