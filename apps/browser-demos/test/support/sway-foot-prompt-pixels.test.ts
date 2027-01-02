import assert from "node:assert/strict";
import test from "node:test";
import { focusedPromptTiles, focusedWorkspaceButton, swayFootPromptMask, swayFootPromptReady } from "./sway-foot-prompt-pixels.ts";

// Synthetic 1x Sway frames, not captured screenshots: Foot tiles with a
// title bar (focused blue #285577 or unfocused grey) and the Bash prompt
// glyph mask in the first row, and swaybar with one-character workspace
// buttons. Slice 7 Task 3e (U3): the prompt check passed on the window a
// pending Alt+Enter or Alt+2 was about to replace.
type Color = readonly [number, number, number];
const FOCUSED: Color = [40, 85, 119], UNFOCUSED: Color = [68, 68, 68], TERMINAL: Color = [36, 36, 36];
const BAR: Color = [50, 50, 50], BORDER: Color = [76, 120, 153], WHITE: Color = [255, 255, 255];
const W = 1280, H = 612, BAR_TOP = 580;
const box = { x: 0, y: 0, width: W, height: H };

function frame() { return { width: W, height: H, data: new Uint8Array(W * H * 4) }; }
function fill(image: ReturnType<typeof frame>, x0: number, y0: number, x1: number, y1: number, color: Color) {
  for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) image.data.set([...color, 255], (y * W + x) * 4);
}
/** A Foot tile from `x0` to `x1` with its prompt in the first row. */
function foot(image: ReturnType<typeof frame>, x0: number, x1: number, focused: boolean) {
  fill(image, x0, 0, x1, 25, focused ? FOCUSED : UNFOCUSED);
  fill(image, x0, 25, x1, BAR_TOP, TERMINAL);
  // Sway's window border, in the focused blue for the focused window,
  // runs down both sides and along the bottom, just above the bar.
  const border = focused ? FOCUSED : UNFOCUSED;
  fill(image, x0, 25, x0 + 2, BAR_TOP, border); fill(image, x1 - 2, 25, x1, BAR_TOP, border);
  fill(image, x0, BAR_TOP - 2, x1, BAR_TOP, border);
  const { width, height, template } = swayFootPromptMask;
  template.forEach((white, index) => {
    if (white) fill(image, x0 + 2 + index % width, 32 + Math.floor(index / width), x0 + 3 + index % width, 33 + Math.floor(index / width), WHITE);
  });
  void height;
}
/** swaybar with `count` buttons, the `focused`-th (1-based) focused, each
 * a 20x30 face inside a one-pixel border, abutting, with a digit-like glyph. */
function bar(image: ReturnType<typeof frame>, count: number, focused: number) {
  fill(image, 0, BAR_TOP, W, H, BAR);
  for (let index = 0; index < count; index++) {
    const left = index * 22;
    fill(image, left, BAR_TOP + 1, left + 22, BAR_TOP + 31, index + 1 === focused ? BORDER : UNFOCUSED);
    fill(image, left + 1, BAR_TOP + 2, left + 21, BAR_TOP + 30, index + 1 === focused ? FOCUSED : [34, 34, 34]);
    fill(image, left + 9, BAR_TOP + 9, left + 13, BAR_TOP + 22, WHITE);
  }
}

test("before Alt+Enter maps the new Foot, the old one's prompt is not the new tile's", () => {
  const image = frame();
  foot(image, 0, W, true); bar(image, 1, 1);
  // The old check accepted a focused prompt in any tile; the old Foot fills
  // the output, so its prompt sits where tile 0 of two would.
  assert.deepEqual(focusedPromptTiles(image, box, 2), [0]);
  assert.equal(swayFootPromptReady(image, box, 2, { tile: 1 }), false);
  // Once Sway tiles and focuses the new Foot on the right, it is.
  foot(image, 0, W / 2, false); foot(image, W / 2, W, true);
  assert.deepEqual(focusedPromptTiles(image, box, 2), [1]);
  assert.equal(swayFootPromptReady(image, box, 2, { tile: 1 }), true);
});

test("before Alt+2 switches, workspace 1's Foot is not workspace 2's", () => {
  const image = frame();
  foot(image, 0, W, true); bar(image, 2, 1);
  assert.equal(focusedWorkspaceButton(image, box), 1);
  assert.equal(swayFootPromptReady(image, box, 1), true);
  assert.equal(swayFootPromptReady(image, box, 1, { workspaceButton: 2 }), false);
  bar(image, 2, 2);
  assert.equal(focusedWorkspaceButton(image, box), 2);
  assert.equal(swayFootPromptReady(image, box, 1, { workspaceButton: 2 }), true);
});

test("'any' accepts whichever tile Sway focused, and still checks the workspace", () => {
  const image = frame();
  foot(image, 0, W / 2, true); foot(image, W / 2, W, false); bar(image, 2, 1);
  assert.equal(swayFootPromptReady(image, box, 2, { tile: 1 }), false);
  assert.equal(swayFootPromptReady(image, box, 2, { tile: "any" }), true);
  assert.equal(swayFootPromptReady(image, box, 2, { tile: "any", workspaceButton: 2 }), false);
});

test("a focus ring around the desktop does not hide the bar", () => {
  const image = frame();
  foot(image, 0, W, true); bar(image, 2, 2);
  const RING: Color = [153, 200, 255];
  fill(image, 0, 0, 1, H, RING); fill(image, W - 1, 0, W, H, RING); fill(image, 0, H - 1, W, H, RING);
  fill(image, W - 3, H - 3, W, H, [114, 143, 177]);
  assert.equal(focusedWorkspaceButton(image, box), 2);
});

test("a focused title bar is not read as the focused workspace button", () => {
  const image = frame();
  foot(image, 0, W, true);
  fill(image, 0, BAR_TOP, W, H, BAR);
  assert.equal(focusedWorkspaceButton(image, box), null);
});

test("a prompt with a command behind it is not bare", () => {
  const image = frame();
  foot(image, 0, W, true); bar(image, 1, 1);
  // The cursor stands a cell behind the prompt.
  fill(image, 102, 26, 112, 47, WHITE);
  assert.equal(swayFootPromptReady(image, box, 1, { bare: true }), true);
  assert.equal(swayFootPromptReady(image, box, 1, { bare: false }), false);
  fill(image, 122, 32, 130, 44, WHITE);
  assert.equal(swayFootPromptReady(image, box, 1, { bare: true }), false);
  assert.equal(swayFootPromptReady(image, box, 1, { bare: false }), true);
  assert.equal(swayFootPromptReady(image, box, 1), true);
});
