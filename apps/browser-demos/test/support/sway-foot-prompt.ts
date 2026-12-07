import { createRequire } from 'node:module';
import { expect, type Locator, type Page } from '../../playwright-test';
import { swayFootPromptReady, type Pixels, type SwayPromptTarget } from './sway-foot-prompt-pixels';
import { kmsGeometry, modePixelToClient } from './kms-geometry';

export { matchesSwayFootPrompt } from './sway-foot-prompt-pixels';

const { PNG } = createRequire(import.meta.url)('playwright-core/lib/utilsBundle') as {
  PNG: { sync: { read(bytes: Buffer): Pixels } };
};

/**
 * Observe the window the next keys will reach, in Sway's initial
 * horizontal layout: a focused Foot showing its Bash prompt in `tile` of
 * `windows` tiles, and, when given, swaybar's `workspaceButton` focused.
 *
 * WHY the caller names the tile and workspace (slice 7 Task 3e, U3): Sway
 * acts on a key some time after the page sends it. Before Alt+Enter maps
 * the new Foot, the old Foot fills the output with its own focused prompt
 * in tile 0; before Alt+2 switches, workspace 1's Foot is still the
 * focused prompt. A check that any focused prompt is enough passed on the
 * old window, and the next line went to whichever window Sway focused
 * while it was typed (`.context/s7t3e/`).
 */
export async function waitForSwayFootPrompt(page: Page, canvas: Locator, windows: number, timeout = 30_000,
  target: SwayPromptTarget = {}) {
  if (!Number.isInteger(windows) || windows < 1 || windows > 12) throw Error('Unsupported Sway prompt geometry');
  // A caller whose keys may reach whichever Foot is focused says so ('any'):
  // the pointer can move Sway's focus (focus follows the mouse).
  if (windows > 1 && target.tile === undefined) throw Error("Name the tile of the window to be typed into, or 'any'");
  if (typeof target.tile === 'number' && (!Number.isInteger(target.tile) || target.tile < 0 || target.tile >= windows)) {
    throw Error('The tile is outside the layout');
  }
  await expect.poll(async () => {
    const pixels = PNG.sync.read(await page.screenshot({ timeout: 5000 }));
    const viewport = page.viewportSize();
    if (!viewport || pixels.width !== viewport.width) throw Error('Sway prompt requires a visible 1x desktop');
    // The mode's own rectangle, from the geometry the pane publishes: the
    // canvas element can be a fraction of a pixel taller than the mode it
    // shows, and the bar is read from the mode's last rows.
    const g = await kmsGeometry(page);
    const first = await modePixelToClient(page, canvas, 0, 0);
    const last = await modePixelToClient(page, canvas, g.mode.width - 1, g.mode.height - 1);
    const sx = (last.x - first.x) / Math.max(1, g.mode.width - 1), sy = (last.y - first.y) / Math.max(1, g.mode.height - 1);
    const box = { x: first.x - sx / 2, y: first.y - sy / 2, width: sx * g.mode.width, height: sy * g.mode.height };
    // Process creation does not prove Bash reached its first input prompt.
    return swayFootPromptReady(pixels, box, windows, target);
  }, { timeout, message: `Focused Foot must render its Bash prompt in tile ${target.tile ?? 0} of ${windows}`
    + (target.workspaceButton === undefined ? '' : ` on workspace button ${target.workspaceButton}`)
    + ' before shell input' }).toBe(true);
}
