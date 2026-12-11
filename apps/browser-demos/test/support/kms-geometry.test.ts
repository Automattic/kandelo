import assert from "node:assert/strict";
import test from "node:test";
import { kmsClientToModePixel, kmsModePixelToClient, type KmsPointerGeometry } from "../../../../web-libs/kandelo-session/src/kms-pointer.ts";
import { kmsModeClientRect, kmsModeSourceRect } from "./kms-geometry-math.ts";

// Geometries as panes published them in slice 6 and 7 runs (the frame is
// the GPU worker's display-sized frame, in device pixels; the viewport is
// crates/gpu-executor `letterbox`'s rectangle for the mode in it):
// - Freeciv at 1440 x 1000 CSS, 1x: frame 960 x 594, mode 960 x 540,
//   letterboxed 27 rows down (smoke note, "What the remaining failures are").
// - The same at 2x: every frame number doubles, the mode stays 960 x 540.
// - Freeciv's 852 x 480 mode in a 1280 x 612 frame: pillarboxed at
//   [96, 0, 1088, 612] (slice 7 Task 0 Step 5), a non-uniform rounding.
const letterbox1x: KmsPointerGeometry = {
  frame: { width: 960, height: 594 }, mode: { width: 960, height: 540 },
  viewport: { x: 0, y: 27, width: 960, height: 540 },
};
const letterbox2x: KmsPointerGeometry = {
  frame: { width: 1920, height: 1188 }, mode: { width: 960, height: 540 },
  viewport: { x: 0, y: 54, width: 1920, height: 1080 },
};
const pillarbox: KmsPointerGeometry = {
  frame: { width: 1280, height: 612 }, mode: { width: 852, height: 480 },
  viewport: { x: 96, y: 0, width: 1088, height: 612 },
};
// The canvas's CSS layout box: the frame at 1 CSS pixel per device pixel
// (1x) or 2 (2x), placed where the pane puts it.
const box1x = { x: 240, y: 50, width: 960, height: 594 };
const box2x = { x: 240, y: 50, width: 960, height: 594 };
const boxPillar = { x: 0, y: 0, width: 1280, height: 612 };

const close = (actual: number, expected: number, message?: string) =>
  assert.ok(Math.abs(actual - expected) < 1e-9, `${message ?? ""} ${actual} != ${expected}`);

test("the mode's client rectangle skips the letterbox bars at 1x and 2x", () => {
  for (const [g, box] of [[letterbox1x, box1x], [letterbox2x, box2x]] as const) {
    const r = kmsModeClientRect(box, g);
    close(r.x, 240); close(r.y, 50 + 27); close(r.width, 960); close(r.height, 540);
  }
});

test("the mode's client rectangle skips the pillarbox bars", () => {
  const r = kmsModeClientRect(boxPillar, pillarbox);
  close(r.x, 96); close(r.y, 0); close(r.width, 1088); close(r.height, 612);
});

test("a canvas wider than its frame's aspect centres the frame first", () => {
  // The pane lays the canvas out larger than the frame's aspect; the frame
  // is fitted (`contain`) and centred, then the viewport applies inside it.
  const r = kmsModeClientRect({ x: 0, y: 0, width: 1440, height: 594 }, letterbox1x);
  close(r.x, 240); close(r.y, 27); close(r.width, 960); close(r.height, 540);
});

test("mode pixels round-trip through client points", () => {
  for (const [g, box] of [[letterbox1x, box1x], [letterbox2x, box2x], [pillarbox, boxPillar]] as const) {
    const rect = { left: box.x, top: box.y, width: box.width, height: box.height };
    for (const [x, y] of [[0, 0], [g.mode.width - 1, g.mode.height - 1], [g.mode.width - 100, g.mode.height - 32], [283, 220]]) {
      const client = kmsModePixelToClient(rect, g, x!, y!);
      const back = kmsClientToModePixel(rect, g, client.x, client.y)!;
      assert.deepEqual([Math.floor(back.x), Math.floor(back.y)], [x, y], `${JSON.stringify(g.frame)} ${x},${y}`);
      // The point lies inside the mode's client rectangle.
      const r = kmsModeClientRect(box, g);
      assert.ok(client.x > r.x && client.x < r.x + r.width && client.y > r.y && client.y < r.y + r.height);
    }
  }
});

test("mode rectangles map to the canvas backing store's pixels", () => {
  // 1x: one backing pixel per frame pixel; the mode starts 27 rows down.
  assert.deepEqual(kmsModeSourceRect(letterbox1x, 960, 0, 0, 960, 540), { x: 0, y: 27, width: 960, height: 540 });
  // 2x: the frame is twice the mode, so a mode pixel is 2 x 2 backing pixels.
  assert.deepEqual(kmsModeSourceRect(letterbox2x, 1920, 10, 20, 30, 40), { x: 20, y: 54 + 40, width: 60, height: 80 });
  // A backing store scaled from the frame (half size) scales the rectangle.
  assert.deepEqual(kmsModeSourceRect(letterbox2x, 960, 10, 20, 30, 40), { x: 10, y: 27 + 20, width: 30, height: 40 });
  // Pillarbox: x starts at the bar's width and scales by 1088 / 852.
  const s = kmsModeSourceRect(pillarbox, 1280, 852 / 2, 0, 1, 1);
  close(s.x, 96 + 544); close(s.y, 0); close(s.width, 1088 / 852); close(s.height, 612 / 480);
});
