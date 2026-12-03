// Aiming at and sampling a KMS mode on a kgpu display machine's sink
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
 * published viewport (`width` x `height` samples). */
export async function modePixels(page: Page, canvas: Locator, x: number, y: number, width: number, height: number): Promise<number[]> {
  const g = await kmsGeometry(page);
  const source = kmsModeSourceRect(g, await canvas.evaluate((element: HTMLCanvasElement) => element.width), x, y, width, height);
  return canvas.evaluate((element: HTMLCanvasElement, at: number[]) => {
    const [w, h, sx, sy, sw, sh] = at as [number, number, number, number, number, number];
    const context = new OffscreenCanvas(w, h).getContext("2d")!;
    context.drawImage(element, sx, sy, sw, sh, 0, 0, w, h);
    return Array.from(context.getImageData(0, 0, w, h).data);
  }, [width, height, source.x, source.y, source.width, source.height]);
}
