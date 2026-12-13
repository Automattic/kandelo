// The raylib computer: raylib-gallery and an upstream example, both
// OpenGL ES 3.0 programs on the Rust GL driver, presenting through the
// GPU worker on a kgpu display machine. The gallery takes keyboard input,
// runs the selected example as its own process, and returns when the
// example exits on Escape.
//
// What proves OpenGL ES 3.0 here: raylib logs the context's own GL_VERSION
// at InitWindow (rlgl's device information), and the machine's terminal
// shows that output. An OpenGL ES 2.0 context reports "OpenGL ES 2.0
// kandelo-gl" and fails the check.
import { kmsSurface, sinkCanvas } from "./support/kms-geometry";
import { setInternalsOpen } from "./support/dock";
import { expect, type Locator, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoMachine } from "./support/kandelo-machine";
import { terminalHistoryMatching } from "./support/terminal-history";

// Each raylib window logs these in order: InitWindow's first line, then
// rlgl's device information with the context's GL_VERSION. A sequence of
// them in the terminal names each process's context, which a count of
// version lines cannot: the history is read page by page, and a line on
// a page boundary is read twice.
const INIT = /Initializing raylib \d/;
const ES3_VERSION = /> Version:\s+OpenGL ES 3\.0 kandelo-gl/;
const EXAMPLE_EXIT = /raylib-gallery: core_2d_camera_platformer exited with status 0/;
const presents = async (page: Page) => Number(await kmsSurface(page).getAttribute("data-kms-present-count") ?? 0);

async function showView(page: Page, name: "Graphics" | "Terminal") {
  await setInternalsOpen(page, false);
  const view = page.getByLabel("Computer views").getByRole("button", { name, exact: true });
  // Choose Terminal explicitly even when it is the automatic fallback during
  // the display handoff. The gallery can regain its display while we read.
  await view.click();
  await expect(view).toHaveAttribute("aria-current", "true");
}
const showGraphics = (page: Page) => showView(page, "Graphics");

/** Lines that must appear in this order, with anything between them. */
const sequence = (...lines: RegExp[]) => new RegExp(lines.map(line => line.source).join("[\\s\\S]*"));

/** The machine's terminal history, scrollback included, read until the
 * pattern matches or to its top: an example prints enough to scroll
 * earlier lines out of the visible rows. Reading pages through the
 * terminal's keyboard focuses it, so the display takes the keyboard back
 * after. */
async function terminalHistory(page: Page, pattern: RegExp): Promise<string> {
  await showView(page, "Terminal");
  const text = await terminalHistoryMatching(page.locator(".kshell-terminal-slot:not([hidden])").first(), pattern);
  await showGraphics(page);
  await sinkCanvas(page).focus();
  return text;
}
const logged = async (page: Page, ...lines: RegExp[]) => {
  const pattern = sequence(...lines);
  return pattern.test(await terminalHistory(page, pattern));
};

/** The sink canvas drawn into a 64 x 64 2D canvas, as RGBA bytes. */
async function sinkPixels(canvas: Locator): Promise<number[]> {
  return canvas.evaluate((element: HTMLCanvasElement) => {
    const context = new OffscreenCanvas(64, 64).getContext("2d")!;
    context.drawImage(element, 0, 0, 64, 64);
    return Array.from(context.getImageData(0, 0, 64, 64).data);
  });
}

/** A key held for a few presented frames, as a person holds one: raylib
 * samples key state once per frame, so a press released within the frame
 * it began in is never seen. Frames may pause while the key hands the
 * display between the gallery and an example, so a key still held after a
 * minute is released anyway; the caller's own checks judge the outcome. */
async function hold(page: Page, key: string) {
  await page.keyboard.down(key);
  const held = await presents(page);
  await expect.poll(() => presents(page), { timeout: 60_000 }).toBeGreaterThan(held + 3).catch(() => undefined);
  await page.keyboard.up(key);
}

function changed(before: number[], after: number[]): number {
  let count = 0;
  for (let i = 0; i < before.length; i += 4) {
    if (Math.max(Math.abs(before[i]! - after[i]!), Math.abs(before[i + 1]! - after[i + 1]!),
      Math.abs(before[i + 2]! - after[i + 2]!)) > 8) count++;
  }
  return count;
}

test("raylib gallery runs an example on OpenGL ES 3.0 and returns", async ({ page }) => {
  test.setTimeout(600_000);
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("console", message => {
    if (message.type() === "error" || /GL_INVALID_|GL_OUT_OF_MEMORY|WebGL: INVALID_/.test(message.text())) {
      errors.push(message.text());
    }
  });
  await gotoMachine(page, "raylib");
  await showGraphics(page);

  // The gallery presents on the kgpu presenter.
  const canvas = sinkCanvas(page);
  await expect(canvas).toBeVisible({ timeout: 240_000 });
  await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
    .then(text => text.join(" ")), { timeout: 240_000 }).toMatch(/·\s*kgpu\b/i);
  await expect.poll(() => presents(page), { timeout: 240_000 }).toBeGreaterThan(0);
  await expect.poll(() => logged(page, INIT, ES3_VERSION), { timeout: 120_000 }).toBe(true);
  const gallery = await sinkPixels(canvas);
  await canvas.screenshot({ path: test.info().outputPath("gallery.png") });

  // Enter runs the first example, core_2d_camera_platformer, whose
  // picture differs from the list, on its own ES 3.0 context. The click
  // that focuses the display lands on the title: a click on the list runs
  // the row under it, and moving over the list selects that row.
  await canvas.click({ position: { x: 8, y: 8 } });
  await hold(page, "Enter");
  await expect.poll(() => logged(page, INIT, ES3_VERSION, INIT, ES3_VERSION),
    { timeout: 180_000 }).toBe(true);
  const before = await presents(page);
  await expect.poll(() => presents(page), { timeout: 60_000 }).toBeGreaterThan(before + 10);
  await expect.poll(async () => changed(gallery, await sinkPixels(canvas)), { timeout: 60_000 }).toBeGreaterThan(64);
  await canvas.screenshot({ path: test.info().outputPath("example.png") });

  // Escape ends the example; the gallery reports its exit and draws again.
  await hold(page, "Escape");
  await expect.poll(() => logged(page, INIT, ES3_VERSION, INIT, ES3_VERSION, EXAMPLE_EXIT, INIT, ES3_VERSION),
    { timeout: 120_000 }).toBe(true);
  const after = await presents(page);
  await expect.poll(() => presents(page), { timeout: 60_000 }).toBeGreaterThan(after);

  // The whole history: a sequence that never appears reads to the top.
  const terminal = await terminalHistory(page, /(?!)/);
  expect(terminal).not.toMatch(/kandelo-gl: |WARNING: (SHADER|GL|DISPLAY|FBO)/);
  expect(errors).toEqual([]);
});
