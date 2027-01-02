/** Test-only, pure RGBA oracles for Sway's Foot prompt and workspace bar. */
import { swayFootPromptRows } from '../fixtures/sway-foot-prompt.ts';
import { workspaceButtonPixels } from './sway-workspace-pixels.ts';

export interface Pixels { width: number; height: number; data: Uint8Array }
const width = 97, height = 13;
const template = swayFootPromptRows.flatMap(row => Array.from({ length: width }, (_, x) =>
  (parseInt(row[x >> 2], 16) & (8 >> (x & 3))) !== 0));
if (template.length !== width * height || !template.some(Boolean)) throw Error('Invalid Sway Foot prompt mask');

/** The prompt glyph mask, for synthetic test frames. */
export const swayFootPromptMask = { width, height, template } as const;

export function matchesSwayFootPrompt(pixels: Pixels, left: number, top: number, focused = true): boolean {
  if (left < 0 || top < 30 || left + width > pixels.width || top + height > pixels.height) return false;
  if (focused) {
    const at = ((top - 30) * pixels.width + left + 5) * 4;
    // An inactive terminal's retained prompt cannot authorize typing into a new window.
    if (!(pixels.data[at + 2] > pixels.data[at] + 30 && pixels.data[at + 1] > pixels.data[at] + 15)) return false;
  }
  return template.every((white, index) => {
    const at = ((top + Math.floor(index / width)) * pixels.width + left + index % width) * 4;
    return (Math.min(pixels.data[at], pixels.data[at + 1], pixels.data[at + 2]) > 150) === white;
  });
}

export interface SwayPromptTarget {
  tile?: number | 'any';
  workspaceButton?: number;
  /** `true`: nothing but the cursor behind the prompt, because the command of a
   * prompt that is still on the screen has the same glyphs before it. `false`:
   * something stands behind it, so what was typed is on the screen. */
  bare?: boolean;
}
export interface DesktopBox { x: number; y: number; width: number; height: number }

/** Whether the line of a prompt at `left`, `top` is empty behind the cursor, as far as `right`. */
function emptyBehindPrompt(pixels: Pixels, left: number, top: number, right: number): boolean {
  const cursor = 20;
  for (let y = top; y < top + height; y++) {
    for (let x = left + width + cursor; x < right; x++) {
      const at = (y * pixels.width + x) * 4;
      if (Math.min(pixels.data[at], pixels.data[at + 1], pixels.data[at + 2]) > 150) return false;
    }
  }
  return true;
}

/** The tiles of Sway's initial horizontal layout of `windows` windows
 * whose first row shows a focused Foot's Bash prompt. */
export function focusedPromptTiles(pixels: Pixels, box: DesktopBox, windows: number, bare?: boolean): number[] {
  const tiles: number[] = [];
  for (let tile = 0; tile < windows; tile++) {
    const left = box.x + box.width * tile / windows;
    search: for (let y = Math.round(box.y) + 30; y <= Math.round(box.y) + 36; y++) {
      for (let x = Math.floor(left); x <= Math.ceil(left) + 5; x++) {
        if (!matchesSwayFootPrompt(pixels, x, y)) continue;
        const right = Math.floor(left + box.width / windows) - 8;
        if (bare === undefined || emptyBehindPrompt(pixels, x, y, right) === bare) tiles.push(tile);
        break search;
      }
    }
  }
  return tiles;
}

/** Which of swaybar's workspace buttons (1-based, left to right) is the
 * focused one, at 1x with one-character workspace names; null if none is.
 * Only the bar's rows are read: a focused title bar and the focused
 * window's border have the same blue. The bar is the run of rows at the
 * bottom of the desktop whose right end has the bar's own background,
 * sampled a few rows up from the corner, where an engine may round the
 * canvas's focus ring (Chromium); the status text ends before the edge. */
export function focusedWorkspaceButton(pixels: Pixels, box: DesktopBox, maximumBarHeight = 80): number | null {
  const x0 = Math.max(0, Math.round(box.x)), bottom = Math.min(pixels.height, Math.round(box.y + box.height)) - 1;
  const w = Math.min(pixels.width - x0, Math.round(box.width));
  if (w <= 2 || bottom < 0) return null;
  const edge = x0 + w - 2, reference = bottom - 4;
  if (edge < x0 || reference < 0) return null;
  const same = (y: number) => [0, 1, 2].every(c => pixels.data[(y * pixels.width + edge) * 4 + c] === pixels.data[(reference * pixels.width + edge) * 4 + c]);
  let top = reference;
  while (top > Math.max(0, bottom - maximumBarHeight) && same(top - 1)) top--;
  const h = bottom - top + 1;
  const data = new Uint8Array(w * h * 4);
  for (let y = 0; y < h; y++) data.set(pixels.data.subarray(((top + y) * pixels.width + x0) * 4, ((top + y) * pixels.width + x0 + w) * 4), y * w * 4);
  const button = workspaceButtonPixels({ width: w, height: h, data });
  if (button === null) return null;
  // Each button is its blue face inside a border, and the buttons abut, so
  // the face's left edge over the button pitch gives its position.
  const border = Math.max(1, Math.round(button.width / 20));
  return Math.round(button.x / (button.width + 2 * border)) + 1;
}

/** Whether `pixels` show the target the caller is about to type into: a
 * focused Foot prompt in `tile` of `windows` tiles (or in any of them, for
 * a caller whose keys may reach whichever Foot is focused), on the focused
 * workspace named by `workspaceButton` when given. */
export function swayFootPromptReady(pixels: Pixels, box: DesktopBox, windows: number,
  target: SwayPromptTarget = {}): boolean {
  const tiles = focusedPromptTiles(pixels, box, windows, target.bare);
  if (target.tile === 'any' ? tiles.length === 0 : !tiles.includes(target.tile ?? 0)) return false;
  return target.workspaceButton === undefined || focusedWorkspaceButton(pixels, box) === target.workspaceButton;
}
