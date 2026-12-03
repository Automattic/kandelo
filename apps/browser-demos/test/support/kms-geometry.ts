// Aiming at and sampling a KMS mode on a kgpu display machine's sink
// canvas (Rust GPU slice 7 Task 3, ruling J12). The sink canvas carries
// the presenter's frames, letterboxed into the pane; the pane publishes
// the mode, the frame and the viewport the mode occupies in it as
// `data-kms-geometry`, which Rust decides. Aims and samples go through
// that geometry and `kmsModePixelToClient`, never through an assumption
// that the canvas fits the mode's aspect.
import { kmsModePixelToClient, parseKmsGeometry, type KmsPointerGeometry } from "../../../../web-libs/kandelo-session/src/kms-pointer";
import { expect, type Locator, type Page } from "../../playwright-test";

/** The visible machine's KMS surface and its sink canvas. */
export const kmsSurface = (page: Page) => page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-surface").first();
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

/** The mode's pixels in the rectangle (`x`, `y`, `width`, `height`), in
 * mode pixels, as RGBA bytes read from the sink canvas through the
 * published viewport (`width` x `height` samples). */
export async function modePixels(page: Page, canvas: Locator, x: number, y: number, width: number, height: number): Promise<number[]> {
  const g = await kmsGeometry(page);
  return canvas.evaluate((element: HTMLCanvasElement, at: number[]) => {
    const [x0, y0, w, h, fw, mw, mh, vx, vy, vw, vh] = at as [number, number, number, number, number, number, number, number, number, number, number];
    const sx = element.width / fw;
    const context = new OffscreenCanvas(w, h).getContext("2d")!;
    context.drawImage(element, (vx + x0 * vw / mw) * sx, (vy + y0 * vh / mh) * sx, w * vw / mw * sx, h * vh / mh * sx, 0, 0, w, h);
    return Array.from(context.getImageData(0, 0, w, h).data);
  }, [x, y, width, height, g.frame.width, g.mode.width, g.mode.height, g.viewport.x, g.viewport.y, g.viewport.width, g.viewport.height]);
}
