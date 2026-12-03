// Pure geometry behind `kms-geometry.ts` (Rust GPU slice 7 Task 4), kept
// free of Playwright so `node --test` can check it. Every rectangle comes
// from the geometry the pane publishes (`data-kms-geometry`: the frame, the
// mode, and the viewport Rust chose for the mode inside the frame) and the
// canvas's layout box; nothing here re-derives the letterbox.
import { kmsModePixelToClient, type KmsPointerGeometry } from "../../../../web-libs/kandelo-session/src/kms-pointer";

export interface ClientRect { x: number; y: number; width: number; height: number }

/** The client rectangle the mode occupies on a canvas laid out at `box`:
 * the outer edges of its first and last pixels. Specs that measure offsets
 * in CSS pixels from the program's own edges measure them from here. */
export function kmsModeClientRect(box: ClientRect, geometry: KmsPointerGeometry): ClientRect {
  const rect = { left: box.x, top: box.y, width: box.width, height: box.height };
  const first = kmsModePixelToClient(rect, geometry, -0.5, -0.5);
  const end = kmsModePixelToClient(rect, geometry, geometry.mode.width - 0.5, geometry.mode.height - 0.5);
  return { x: first.x, y: first.y, width: end.x - first.x, height: end.y - first.y };
}

/** The source rectangle, in the canvas's backing pixels, that shows the
 * mode rectangle (`x`, `y`, `width`, `height`). The backing store holds the
 * frame, possibly scaled uniformly (`canvasWidth` / frame width). */
export function kmsModeSourceRect(geometry: KmsPointerGeometry, canvasWidth: number,
  x: number, y: number, width: number, height: number): ClientRect {
  const { frame, mode, viewport } = geometry;
  const s = canvasWidth / frame.width;
  return {
    x: (viewport.x + x * viewport.width / mode.width) * s,
    y: (viewport.y + y * viewport.height / mode.height) * s,
    width: width * viewport.width / mode.width * s,
    height: height * viewport.height / mode.height * s,
  };
}
