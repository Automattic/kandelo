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

const controls = (page: Page) => page.locator(".kdemo-surface-controls").filter({ hasText: "flips" }).first();
const presents = async (page: Page) => Number(await kmsSurface(page).getAttribute("data-kms-present-count") ?? 0);
const owner = async (page: Page) => Number(await kmsSurface(page).getAttribute("data-kms-owner-pid") ?? 0);
const gpuWorkers = (page: Page) => page.workers().filter(worker => /gpu-worker/.test(worker.url())).length;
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
 * GPU worker retires with it. */
async function switchToShellRetiresGpuWorker(page: Page): Promise<void> {
  const before = gpuWorkers(page);
  if (await page.evaluate(() => document.pointerLockElement !== null)) await page.keyboard.press("Escape");
  const previousId = new URL(page.url()).searchParams.get("computer");
  await configureNewComputer(page, "shell");
  await page.getByLabel("Computer name", { exact: true }).fill("Shell after a kgpu desktop");
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("computer") !== previousId, { timeout: 240_000 }).toBe(true);
  await expect.poll(async () => (await currentComputerMetadata(page)).profileId, { timeout: 240_000 }).toBe("shell");
  await expect(page.locator(".kmprogress-card")).toHaveCount(0, { timeout: 240_000 });
  // Playwright lists the page's dedicated workers; a GPU worker nested in
  // the kernel worker may not be listed, so the check applies when one is.
  test.info().annotations.push({ type: "gpu-workers", description: `${before} before the switch, ${gpuWorkers(page)} after` });
  if (before > 0) await expect.poll(() => gpuWorkers(page), { timeout: 30_000 }).toBe(0);
}

test("cage is a kgpu display machine: Foot draws, takes keys, and the switch retires the GPU worker", async ({ page }) => {
  test.setTimeout(600_000);
  const seen = watch(page);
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
  expect((await syslog(page)) + seen.console.join("\n")).not.toMatch(OLD_STACK_REFUSAL);
  await switchToShellRetiresGpuWorker(page);
  expect(seen.errors).toEqual([]);
});

test("sway is a kgpu display machine: two Foots tile, and a click aimed through the geometry focuses one", async ({ page }) => {
  test.setTimeout(900_000);
  const seen = watch(page);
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
  await waitForSwayFootPrompt(page, canvas, 2, 180_000);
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
  expect((await syslog(page)) + seen.console.join("\n")).not.toMatch(OLD_STACK_REFUSAL);
  await switchToShellRetiresGpuWorker(page);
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
