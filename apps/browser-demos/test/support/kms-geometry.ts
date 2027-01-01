// Aiming at and sampling a KMS mode on a kgpu display computer's sink
// canvas (Rust GPU slice 7 Task 3, ruling J12). The sink canvas carries
// the presenter's frames, letterboxed into the pane; the pane publishes
// the mode, the frame and the viewport the mode occupies in it as
// `data-kms-geometry`, which Rust decides. Aims and samples go through
// that geometry and `kmsModePixelToClient`, never through an assumption
// that the canvas fits the mode's aspect.
import { kmsModePixelToClient, parseKmsGeometry, type KmsPointerGeometry } from "../../../../web-libs/kandelo-session/src/kms-pointer";
import { expect, type Locator, type Page } from "../../playwright-test";
import { kmsModeClientRect, kmsModeSourceRect, type ClientRect } from "./kms-geometry-math";

export { kmsModeClientRect, kmsModeSourceRect, type ClientRect };

/** The visible computer's KMS surface and its sink canvas. */
export const kmsSurface = (page: Page) => page.locator(".kcomputer-view-primary-slot:not(.is-hidden) .kmodeset-surface").first();
export const sinkCanvas = (page: Page) => kmsSurface(page).locator(".kmodeset-canvas").first();

/** The geometry the pane publishes, once it has one. */
export async function kmsGeometry(page: Page): Promise<KmsPointerGeometry> {
  let parsed: KmsPointerGeometry | null = null;
  await expect.poll(async () => (parsed = parseKmsGeometry(await kmsSurface(page).getAttribute("data-kms-geometry"))) !== null,
    { timeout: 60_000 }).toBe(true);
  return parsed!;
}

/** The client point that mode pixel (`x`, `y`) is shown at. */
export async function modePixelToClient(page: Page, canvas: Locator, x: number, y: number): Promise<{ x: number; y: number }> {
  const g = await kmsGeometry(page);
  const box = (await canvas.boundingBox())!;
  return kmsModePixelToClient({ left: box.x, top: box.y, width: box.width, height: box.height }, g, x, y);
}

/** The client rectangle the mode occupies on `canvas`. Offsets a spec
 * measures from the program's own edges are taken from this box, not
 * from the canvas's, whose frame may carry letterbox bars. */
export async function modeBox(page: Page, canvas: Locator = sinkCanvas(page)): Promise<ClientRect> {
  const g = await kmsGeometry(page);
  return kmsModeClientRect((await canvas.boundingBox())!, g);
}

/** `position`, measured from the mode's top left (in CSS pixels), as a
 * position relative to `canvas`'s own box, for `canvas.click()`. */
export async function canvasPosition(page: Page, canvas: Locator, position: { x: number; y: number }) {
  const box = (await canvas.boundingBox())!;
  const mode = kmsModeClientRect(box, await kmsGeometry(page));
  return { x: mode.x - box.x + position.x, y: mode.y - box.y + position.y };
}

/** The mode's pixels in the rectangle (`x`, `y`, `width`, `height`), in
 * mode pixels, as RGBA bytes read from the sink canvas through the
 * published viewport (`width` x `height` samples).
 *
 * The pixels are read in the task that checks the geometry they were
 * aimed through is still the published one. On a kgpu display the pane
 * writes each frame's geometry in the task that shows the frame, so the
 * pixels and the geometry describe the same frame; reading them in
 * separate tasks once paired a resized frame with the previous frame's
 * geometry. */
export async function modePixels(page: Page, canvas: Locator, x: number, y: number, width: number, height: number): Promise<number[]> {
  for (let attempt = 0; attempt < 5; attempt++) {
    await kmsGeometry(page);
    const seen = await canvas.evaluate((element: HTMLCanvasElement) => ({
      geometry: element.closest(".kmodeset-surface")?.getAttribute("data-kms-geometry") ?? "",
      backing: element.width,
    }));
    const g = parseKmsGeometry(seen.geometry);
    if (!g) continue;
    const source = kmsModeSourceRect(g, seen.backing, x, y, width, height);
    const read = await canvas.evaluate((element: HTMLCanvasElement, at: { expect: string; backing: number; r: number[] }) => {
      // The same task reads the geometry and the pixels: a frame shown in
      // between, with another geometry, makes the caller recompute.
      const geometry = element.closest(".kmodeset-surface")?.getAttribute("data-kms-geometry") ?? "";
      if (geometry !== at.expect || element.width !== at.backing) return null;
      const [w, h, sx, sy, sw, sh] = at.r as [number, number, number, number, number, number];
      const context = new OffscreenCanvas(w, h).getContext("2d")!;
      context.drawImage(element, sx, sy, sw, sh, 0, 0, w, h);
      return Array.from(context.getImageData(0, 0, w, h).data);
    }, { expect: seen.geometry, backing: seen.backing, r: [width, height, source.x, source.y, source.width, source.height] });
    if (read) return read;
  }
  throw new Error("the KMS frame kept changing while its pixels were read");
}

/** Wait until the display shows what the pane last asked for: the page's
 * CSS transitions (the dock's width follows a viewport change over
 * 180 ms, and each step re-sizes the pane) have ended, and the kgpu
 * pane reports its shown frame settled on the kernel's answer to its
 * newest display report (`data-kms-display-settled`). Two animation
 * frames first, so a viewport change has started its transitions. */
export async function kmsDisplaySettled(page: Page): Promise<void> {
  await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect.poll(() => page.evaluate(() => document.getAnimations()
    .filter(a => a instanceof CSSTransition && a.playState === "running").length),
    { timeout: 10_000 }).toBe(0);
  await expect(kmsSurface(page)).toHaveAttribute("data-kms-display-settled", "true", { timeout: 30_000 });
}

/** Move the page pointer from `from` to `to` in `steps` moves, one per
 * animation frame of the page. WHY: Playwright paces the steps of one
 * `mouse.move` differently per engine. Firefox sends them about 8 ms
 * apart, WebKit within about 0.3 ms (slice 7 round 12b, the modeset drag
 * diagnostic). The page sends the same motion records on both, but a
 * program that samples its pointer once per frame saw eight frames of
 * motion on Firefox and one on WebKit. modeset splats once per frame that
 * moved, with a fixed dye per splat that fades with a half-life near
 * 0.35 s, so the WebKit drag left an eighth of Firefox's dye. A person's
 * browser delivers pointer motion about once per animation frame, so one
 * step per frame gives every engine a person's drag. (The surface's
 * present count is not a per-frame signal: the pane publishes its stats a
 * few times a second, and pacing on it spread the drag over 2 s.) */
export async function moveOnFrames(page: Page, from: { x: number; y: number }, to: { x: number; y: number },
  steps: number): Promise<void> {
  for (let step = 1; step <= steps; step++) {
    await page.mouse.move(from.x + ((to.x - from.x) * step) / steps, from.y + ((to.y - from.y) * step) / steps);
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => resolve())));
  }
}
