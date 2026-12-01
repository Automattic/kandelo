// The Modeset pane's status line, from the display's stats slots.

/** Who draws the display, from stats slot 7: the kernel worker's 2D blit
 *  (1), its WebGL2 scanout presenter (2), a GL program that owns the canvas
 *  (3), or the kgpu GPU worker's presenter on a kgpu display machine (4,
 *  Rust GPU slice 6 ruling H4). 0 means nothing is drawing. */
export const KMS_RENDERER_LABELS: Readonly<Record<number, string>> = { 1: "2d", 2: "webgl2", 3: "webgl2-gl", 4: "kgpu" };

export interface KmsStatusStats {
  width: number;
  height: number;
  commitCount: number;
  lastFrameUs: number;
  renderer: number;
}

/** The dock's status text: the scanout size, flips, frame time and
 *  presenter, or the wait for the first flip. */
export function kmsStatusLabel(stats: KmsStatusStats): string {
  if (!(stats.width > 0 && stats.height > 0)) return "waiting for PAGE_FLIP";
  const renderer = KMS_RENDERER_LABELS[stats.renderer];
  return `${stats.width}×${stats.height} · ${stats.commitCount} flips · ${stats.lastFrameUs}µs`
    + (renderer ? ` · ${renderer}` : "");
}
