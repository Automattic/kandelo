// The four standalone GL computers on kgpu display machines (Rust GPU
// slice 6 Task 4, ruling H0's smoke). Each profile boots as a grouped
// program on a kgpu display machine, presents through the GPU worker's
// presenter and the display sink, takes one input it visibly acts on, and
// retires its GPU worker when another computer replaces it.
//
// WHY one smoke per profile and not the demo specs: those check each
// program's own behavior, which is slice 7's bring-up. This checks only
// what slice 6 promises: the program starts and presents on kgpu. What it
// finds after the first frame is recorded in
// docs/measurements/2026-12-01-kgpu-demos-smoke.md, not fixed here.
import { kmsModePixelToClient, parseKmsGeometry, type KmsPointerGeometry } from "../../../web-libs/kandelo-session/src/kms-pointer";
import { test } from "./support/persistent-page";
import { setInternalsOpen } from "./support/dock";
import { expect, type Locator, type Page } from "../playwright-test";
import { gotoMachine } from "./support/kandelo-machine";
import { configureNewComputer, currentComputerMetadata } from "./support/computer-library";
import { runTerminalCommand } from "./support/terminal-command";

const surface = (page: Page) => page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-surface").first();
const sinkCanvas = (page: Page) => surface(page).locator(".kmodeset-canvas").first();
const controls = (page: Page) => page.locator(".kdemo-surface-controls")
  .filter({ has: page.locator(".kdemo-surface-title", { hasText: /MODESET/ }) }).first();
const presents = async (page: Page) => Number(await surface(page).getAttribute("data-kms-present-count") ?? 0);

/** The sink canvas drawn into a 2D canvas (`size` x `size`), as RGBA
 * bytes. 256 keeps a cursor or a highlighted button visible. */
async function sinkPixels(canvas: Locator, size = 64): Promise<number[]> {
  return canvas.evaluate((element: HTMLCanvasElement, size: number) => {
    const context = new OffscreenCanvas(size, size).getContext("2d")!;
    context.drawImage(element, 0, 0, size, size);
    return Array.from(context.getImageData(0, 0, size, size).data);
  }, size);
}

/** How many of the 64 x 64 pixels differ from the first by more than 8. */
function nonUniform(pixels: number[]): number {
  let count = 0;
  for (let i = 4; i < pixels.length; i += 4) {
    if (Math.max(Math.abs(pixels[i]! - pixels[0]!), Math.abs(pixels[i + 1]! - pixels[1]!),
      Math.abs(pixels[i + 2]! - pixels[2]!)) > 8) count++;
  }
  return count;
}

function changed(before: number[], after: number[]): number {
  let count = 0;
  for (let i = 0; i < before.length; i += 4) {
    if (Math.max(Math.abs(before[i]! - after[i]!), Math.abs(before[i + 1]! - after[i + 1]!),
      Math.abs(before[i + 2]! - after[i + 2]!)) > 8) count++;
  }
  return count;
}

/** The canvas as the page shows it (a screenshot, 64 x 64), as
 * kandelo-modeset.spec.ts reads the fluid. */
async function shownPixels(page: Page, canvas: Locator): Promise<number[]> {
  const png = await canvas.screenshot();
  return page.evaluate(async (base64) => {
    const bytes = Uint8Array.from(atob(base64), char => char.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const context = new OffscreenCanvas(64, 64).getContext("2d")!;
    context.drawImage(bitmap, 0, 0, 64, 64);
    bitmap.close();
    return Array.from(context.getImageData(0, 0, 64, 64).data);
  }, png.toString("base64"));
}

/** Strongly colored pixels (kandelo-modeset.spec.ts's criterion): fluid
 * dye, never the dark background. */
function coloredPixels(pixels: number[]): number {
  let count = 0;
  for (let i = 0; i < pixels.length; i += 4) {
    const high = Math.max(pixels[i]!, pixels[i + 1]!, pixels[i + 2]!);
    const low = Math.min(pixels[i]!, pixels[i + 1]!, pixels[i + 2]!);
    if (high > 64 && high - low > 40) count++;
  }
  return count;
}

/** The memory group's admission counters from Internals' Config tab. */
async function groupProcesses(page: Page): Promise<number> {
  await setInternalsOpen(page, true);
  await page.getByRole("tab", { name: "Procs", exact: true }).click();
  await page.getByRole("tab", { name: "Config", exact: true }).click();
  const read = () => page.locator(".ktable tbody tr").evaluateAll(rows => Object.fromEntries(rows.flatMap(row => {
    const cells = row.querySelectorAll("td"), name = cells[0]?.textContent ?? "";
    return cells.length === 2 && name.startsWith("kandelo.memory_group.") ? [[name.slice(21), cells[1]!.textContent ?? ""]] : [];
  })));
  let processes = 0;
  await expect.poll(async () => (processes = Number((await read())["admission.processes"] ?? 0)), { timeout: 30_000 })
    .toBeGreaterThan(0);
  await setInternalsOpen(page, false);
  const graphics = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.isEnabled() && await graphics.getAttribute("aria-current") !== "true") await graphics.click();
  return processes;
}

/** Hover across the canvas at `y` (a fraction of its height) from `x0`
 * to `x1`, as a pointer would, until the program redraws. */
async function sweep(page: Page, canvas: Locator, y: number, x0: number, x1: number): Promise<void> {
  const box = (await canvas.boundingBox())!;
  for (let step = 0; step <= 8; step++) {
    await page.mouse.move(box.x + box.width * (x0 + (x1 - x0) * step / 8), box.y + box.height * y, { steps: 4 });
  }
}

type Input = (page: Page, canvas: Locator) => Promise<void>;

/** One input event each program visibly acts on (ruling H0). */
const INPUTS: Record<string, Input> = {
  // A held drag splats dye into the fluid, as kandelo-modeset.spec.ts does.
  // modeset seeds two splats at frame 0 that keep moving for seconds, so
  // the check waits for them to fade (no colored pixel) before the drag,
  // and then requires fresh color, which only input puts there (Task 4
  // review I2).
  modeset: async (page, canvas) => {
    await expect.poll(async () => coloredPixels(await shownPixels(page, canvas)),
      { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBe(0);
    const box = (await canvas.boundingBox())!;
    // As kandelo-modeset.spec.ts drives it: focus first (WebKit refuses
    // the pane's pointer lock without it), and keep moving while held
    // until frames show the dye, since a fast down/move/up can fit
    // between guest frames.
    await canvas.focus();
    await page.mouse.move(box.x + box.width * 0.45, box.y + box.height * 0.55);
    await page.mouse.down();
    let right = true;
    try {
      await expect.poll(async () => {
        const before = await presents(page);
        await page.mouse.move(box.x + box.width * (right ? 0.51 : 0.45), box.y + box.height * (right ? 0.51 : 0.55),
          { steps: 8 });
        right = !right;
        await expect.poll(() => presents(page), { timeout: 10_000, intervals: [50, 100, 250] }).toBeGreaterThan(before + 1);
        return coloredPixels(await shownPixels(page, canvas));
      }, { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBeGreaterThan(16);
    } finally {
      await page.mouse.up();
    }
  },
  // ESC quits the playground, which hands the machine back to its terminal.
  sdl2: async (page, canvas) => {
    await canvas.focus();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("button", { name: "Terminal", exact: true }))
      .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
  },
  // A click on the main menu's Options entry opens its dialog. Both the
  // click and the check aim at Freeciv's own pixels through the geometry
  // the pane publishes from Rust (Task 4 review m2): the entry 100 px left
  // of the mode's right edge and 55 px above its bottom
  // (kandelo-freeciv.spec.ts `menuPosition`), and the centred dialog's
  // light titlebar 148 mode px above the mode's centre, between its
  // "Options" title and its close button (observed on Firefox at 852x480,
  // 2026-12-01).
  freeciv: async (page, canvas) => {
    const geometry = async () => {
      let parsed: KmsPointerGeometry | null = null;
      await expect.poll(async () => (parsed = parseKmsGeometry(await surface(page).getAttribute("data-kms-geometry"))) !== null)
        .toBe(true);
      return parsed!;
    };
    const g = await geometry();
    const titlebar = () => canvas.evaluate((element: HTMLCanvasElement, at: number[]) => {
      // Mode pixels [x0, x0 + 100) of row y, through the published
      // viewport into the frame the canvas holds.
      const [x0, y, fw, mw, mh, vx, vy, vw, vh] = at as [number, number, number, number, number, number, number, number, number];
      const sx = element.width / fw;
      const context = new OffscreenCanvas(100, 1).getContext("2d")!;
      context.drawImage(element, (vx + x0 * vw / mw) * sx, (vy + y * vh / mh) * sx, 100 * vw / mw * sx, sx, 0, 0, 100, 1);
      const pixels = context.getImageData(0, 0, 100, 1).data;
      let light = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        if (pixels[i]! > 220 && pixels[i + 1]! > 210 && pixels[i + 2]! > 180) light++;
      }
      return light;
    }, [g.mode.width / 2 - 40, g.mode.height / 2 - 148, g.frame.width, g.mode.width, g.mode.height,
      g.viewport.x, g.viewport.y, g.viewport.width, g.viewport.height]);
    expect(await titlebar()).toBeLessThan(95);
    const box = (await canvas.boundingBox())!;
    const at = kmsModePixelToClient({ left: box.x, top: box.y, width: box.width, height: box.height }, g,
      g.mode.width - 100, g.mode.height - 55);
    await page.mouse.click(at.x, at.y);
    await expect.poll(titlebar, { timeout: 60_000, intervals: [500, 1_000, 2_000] }).toBeGreaterThanOrEqual(95);
  },
  // The pointer moves ScummVM's cursor and highlights the launcher's
  // buttons under it; a click lands in the game list.
  scummvm: async (page, canvas) => {
    const before = await sinkPixels(canvas, 256);
    const box = (await canvas.boundingBox())!;
    await expect.poll(async () => {
      await page.mouse.click(box.x + box.width * 0.4, box.y + box.height * 0.4);
      await sweep(page, canvas, 0.3, 0.75, 0.95);
      await sweep(page, canvas, 0.6, 0.95, 0.75);
      return changed(before, await sinkPixels(canvas, 256));
    }, { timeout: 60_000, intervals: [500, 1_000, 2_000] }).toBeGreaterThan(16);
  },
};

/** Replace this computer with a new shell computer from the Library, as a
 * user switches machines in the same page. */
async function switchToShell(page: Page): Promise<void> {
  if (await page.evaluate(() => document.pointerLockElement !== null)) await page.keyboard.press("Escape");
  const previousId = new URL(page.url()).searchParams.get("computer");
  await configureNewComputer(page, "shell");
  await page.getByLabel("Computer name", { exact: true }).fill("Shell after kgpu");
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("computer") !== previousId, { timeout: 240_000 }).toBe(true);
  await expect.poll(async () => (await currentComputerMetadata(page)).profileId, { timeout: 240_000 }).toBe("shell");
  await expect(page.locator(".kmprogress-card")).toHaveCount(0, { timeout: 240_000 });
}

const gpuWorkers = (page: Page) => page.workers().filter(worker => /gpu-worker/.test(worker.url())).length;

for (const profile of ["modeset", "sdl2", "freeciv", "scummvm"]) {
  test(`${profile} boots and presents on a kgpu display machine`, async ({ page }, info) => {
    test.setTimeout(600_000);
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];
    page.on("console", message => { if (message.type() === "error") consoleErrors.push(message.text()); });
    page.on("pageerror", error => pageErrors.push(error.message));
    await gotoMachine(page, profile);

    // The surface controls name the kgpu presenter, and frames arrive.
    await expect(controls(page)).toBeVisible({ timeout: 240_000 });
    await expect.poll(() => controls(page).innerText(), { timeout: 240_000 }).toMatch(/·\s*kgpu\b/i);
    const canvas = sinkCanvas(page);
    await expect(canvas).toBeVisible({ timeout: 60_000 });
    await expect.poll(() => presents(page), { timeout: 240_000 }).toBeGreaterThan(0);
    const first = await presents(page);
    const firstAt = Date.now();
    // The presenter redraws only on change, so a still scene (ScummVM's
    // idle launcher) presents once; it must present again after its input
    // (below). The animated programs must keep presenting.
    if (profile !== "scummvm") {
      await expect.poll(() => presents(page), { timeout: 30_000 }).toBeGreaterThanOrEqual(first + 30);
      info.annotations.push({ type: "presents", description: `+30 in ${Date.now() - firstAt} ms` });
    }

    // The sink canvas shows a picture, not one flat color.
    await expect.poll(async () => nonUniform(await sinkPixels(canvas)), { timeout: 60_000 }).toBeGreaterThan(16);
    const status = await controls(page).innerText();
    info.annotations.push({ type: "status", description: status.replace(/\s+/g, " ") });

    // The machine's memory group admits a process. This is a group-wide
    // counter, not this program by name (no page surface lists a group's
    // participants); that the presenting program is a member follows from
    // the kgpu frames above, since kgpu serves only group members (H2).
    expect(await groupProcesses(page)).toBeGreaterThan(0);
    const workersBefore = gpuWorkers(page);
    info.annotations.push({ type: "gpu-workers-visible", description: String(workersBefore) });
    console.log(`[kgpu-smoke] ${info.project.name} ${profile}: ${workersBefore} GPU worker(s) listed before the switch`);

    // One input it visibly acts on.
    const beforeInput = await presents(page);
    await INPUTS[profile]!(page, sinkCanvas(page));
    if (profile === "scummvm") expect(await presents(page)).toBeGreaterThan(beforeInput);

    // A machine switch retires the GPU worker with the machine.
    await switchToShell(page);
    if (workersBefore > 0) await expect.poll(() => gpuWorkers(page), { timeout: 30_000 }).toBe(0);
    console.log(`[kgpu-smoke] ${info.project.name} ${profile}: ${gpuWorkers(page)} GPU worker(s) listed after the switch`);

    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  });
}

// Slice 6 review I2: a framebuffer Activity on a display machine. fbdoom
// draws on /dev/fb0 with no GL and has no grouped output, so the display
// machine starts it ordinary (`launchBackendOnMachine` groups only KMS
// launches); grouped, its exec failed with ENOEXEC.
test("a framebuffer Activity runs on a kgpu display machine", async ({ page }) => {
  test.setTimeout(600_000);
  const pageErrors: string[] = [];
  page.on("pageerror", error => pageErrors.push(error.message));
  await gotoMachine(page, "modeset");
  await expect.poll(() => presents(page), { timeout: 240_000 }).toBeGreaterThan(0);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await panel.getByRole("button", { name: "Apps & Tools", exact: true }).click();
  const doom = panel.locator('[data-image-activity="doom"]');
  await expect(doom.getByRole("button", { name: "Start", exact: true })).toBeEnabled();
  await doom.getByRole("button", { name: "Start", exact: true }).click();
  await expect(panel).not.toBeVisible({ timeout: 120_000 });
  const canvas = page.locator("canvas.kframebuffer-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 120_000 });
  await expect.poll(() => canvas.evaluate((element: HTMLCanvasElement) => {
    const pixels = element.getContext("2d")!.getImageData(0, 0, element.width, element.height).data;
    const colors = new Set<number>();
    for (let offset = 0; offset < pixels.length; offset += 4) {
      colors.add((pixels[offset]! << 16) | (pixels[offset + 1]! << 8) | pixels[offset + 2]!);
      if (colors.size > 8) break;
    }
    return colors.size;
  }), { timeout: 180_000 }).toBeGreaterThan(8);
  await expect(page.locator(".kdemo-surface-title").filter({ hasText: "/DEV/FB0" })).toContainText(/pid \d+/, { timeout: 60_000 });
  await expect(page.locator(".xterm-rows").filter({ hasText: "Exec format error" })).toHaveCount(0);
  expect(pageErrors).toEqual([]);
});

// Maintainer ruling 2026-12-02: the terminal a user lands in after the
// machine's command exits is ordinary, so any package runs there, and a GL
// program typed there fails with the driver's one diagnostic naming how to
// start it grouped. The command itself ran grouped in its own right.
test("the shell after the Freeciv client quits is ordinary", async ({ page }) => {
  test.setTimeout(600_000);
  const pageErrors: string[] = [];
  page.on("pageerror", error => pageErrors.push(error.message));
  await gotoMachine(page, "freeciv");
  await expect.poll(() => presents(page), { timeout: 240_000 }).toBeGreaterThan(30);
  let g: KmsPointerGeometry | null = null;
  await expect.poll(async () => (g = parseKmsGeometry(await surface(page).getAttribute("data-kms-geometry"))) !== null)
    .toBe(true);
  // The main menu's Quit entry, 100 mode px left of the right edge and 32
  // above the bottom (kandelo-freeciv.spec.ts `menuPosition`), aimed through
  // the geometry the pane publishes.
  const box = (await sinkCanvas(page).boundingBox())!;
  const quit = kmsModePixelToClient({ left: box.x, top: box.y, width: box.width, height: box.height }, g!,
    g!.mode.width - 100, g!.mode.height - 32);
  await page.mouse.click(quit.x, quit.y);
  await expect(page.getByLabel("Computer views").getByRole("button", { name: "Terminal", exact: true }))
    .toHaveAttribute("aria-current", "true", { timeout: 60_000 });
  // The KMS pane is hidden behind the terminal now; it still reports its
  // (absent) owner.
  const display = page.locator(".kmodeset-surface").first();
  await expect(display).toHaveAttribute("data-kms-owner-pid", "0");
  await expect.poll(() => page.locator(".kshell-host:visible .xterm-rows").first().textContent(), { timeout: 60_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
  // findutils has no grouped output: in a grouped terminal its exec failed
  // with ENOEXEC (Task 9).
  const listing = await runTerminalCommand(page, "find /usr/share -maxdepth 1 > /tmp/share-list && wc -l < /tmp/share-list");
  expect(Number(listing.output.trim().split(/\s+/).pop())).toBeGreaterThan(1);
  const client = await runTerminalCommand(page,
    "status=0; freeciv 2>&1 || status=$?; printf 'freeciv exit %s\\n' \"$status\"", /freeciv exit \d+/);
  expect(client.output).toContain("kandelo-gl: eglInitialize: the GPU serves only memory-group programs, and this process is not one (EOPNOTSUPP); "
    + "on a kgpu display computer, start it from the dock or with `kandelo-page-terminal --display=kms COMMAND`");
  // The terminal's rows join without newlines, so count the prefix.
  expect(client.output.split("kandelo-gl: ")).toHaveLength(2);
  await expect(display).toHaveAttribute("data-kms-owner-pid", "0");
  expect(pageErrors).toEqual([]);
});
