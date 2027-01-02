// Pointer geometry for a KMS display pane: which pixels of the program's
// mode a point on the page names.
//
// WHY from the stats slots: on a kgpu display computer the GPU worker's
// presenter draws display-sized frames with the mode letterboxed inside
// (crates/gpu-executor `letterbox`), so the frame size (slots 2/3) is not
// the mode's. Rust decides that rectangle and KgpuHost publishes it with
// the mode in slots 10-15 (Rust GPU slice 6 Task 4); the page only maps
// through it and never re-derives the letterbox. Every other presenter
// leaves those slots 0, and there the frame is the mode.

/** Where a program's mode lies on the canvas's frame. */
export interface KmsPointerGeometry {
  /** The frame the canvas shows, in its own pixels (slots 2/3). */
  frame: { width: number; height: number };
  /** The scanout mode: pointer positions are its pixels. */
  mode: { width: number; height: number };
  /** The rectangle of the frame the mode fills, from its top left. */
  viewport: { x: number; y: number; width: number; height: number };
}

/** The geometry a display's stats slots describe, or null before its
 * first frame: input has no coordinate space until then. */
export function kmsPointerGeometry(stats: Int32Array): KmsPointerGeometry | null {
  const width = Atomics.load(stats, 2), height = Atomics.load(stats, 3);
  if (!(width > 0 && height > 0)) return null;
  const frame = { width, height };
  if (stats.length >= 16) {
    const mode = { width: Atomics.load(stats, 10), height: Atomics.load(stats, 11) };
    const viewport = {
      x: Atomics.load(stats, 12), y: Atomics.load(stats, 13),
      width: Atomics.load(stats, 14), height: Atomics.load(stats, 15),
    };
    if (mode.width > 0 && mode.height > 0 && viewport.width > 0 && viewport.height > 0) {
      return { frame, mode, viewport };
    }
  }
  return { frame, mode: frame, viewport: { x: 0, y: 0, ...frame } };
}

/** The mode pixel under a client point, for a canvas laid out in `rect`
 * that shows the frame fitted inside it with its aspect kept (`contain`).
 * A point outside the mode's rectangle (on a bar) is clamped to the
 * nearest edge pixel. Null if the canvas has no area. */
export function kmsClientToModePixel(
  rect: { left: number; top: number; width: number; height: number },
  geometry: KmsPointerGeometry,
  clientX: number,
  clientY: number,
): { x: number; y: number } | null {
  if (!(rect.width > 0 && rect.height > 0)) return null;
  const { frame, mode, viewport } = geometry;
  const scale = Math.min(rect.width / frame.width, rect.height / frame.height);
  const frameX = (clientX - (rect.left + (rect.width - frame.width * scale) / 2)) / scale;
  const frameY = (clientY - (rect.top + (rect.height - frame.height * scale) / 2)) / scale;
  const clamp = (v: number, max: number) => Math.min(Math.max(v, 0), max);
  return {
    x: clamp(((frameX - viewport.x) * mode.width) / viewport.width, mode.width - 1),
    y: clamp(((frameY - viewport.y) * mode.height) / viewport.height, mode.height - 1),
  };
}

/** The client point at the centre of mode pixel (`x`, `y`): the inverse
 * of `kmsClientToModePixel` for a canvas laid out in `rect`. Specs use it
 * to aim at a program's own pixels through the published geometry. */
export function kmsModePixelToClient(
  rect: { left: number; top: number; width: number; height: number },
  geometry: KmsPointerGeometry,
  x: number,
  y: number,
): { x: number; y: number } {
  const { frame, mode, viewport } = geometry;
  const scale = Math.min(rect.width / frame.width, rect.height / frame.height);
  const frameX = viewport.x + ((x + 0.5) * viewport.width) / mode.width;
  const frameY = viewport.y + ((y + 0.5) * viewport.height) / mode.height;
  return {
    x: rect.left + (rect.width - frame.width * scale) / 2 + frameX * scale,
    y: rect.top + (rect.height - frame.height * scale) / 2 + frameY * scale,
  };
}

/** The geometry as the KMS pane publishes it on its surface
 * (`data-kms-geometry`: frame, mode and viewport, eight integers), or null
 * before the first frame. */
export function formatKmsGeometry(geometry: KmsPointerGeometry | null): string {
  if (geometry === null) return "";
  const { frame, mode, viewport } = geometry;
  return [frame.width, frame.height, mode.width, mode.height, viewport.x, viewport.y, viewport.width, viewport.height]
    .join(" ");
}

export function parseKmsGeometry(text: string | null): KmsPointerGeometry | null {
  const v = (text ?? "").trim().split(/\s+/).map(Number);
  if (v.length !== 8 || !v.every(Number.isInteger)) return null;
  return {
    frame: { width: v[0]!, height: v[1]! },
    mode: { width: v[2]!, height: v[3]! },
    viewport: { x: v[4]!, y: v[5]!, width: v[6]!, height: v[7]! },
  };
}
