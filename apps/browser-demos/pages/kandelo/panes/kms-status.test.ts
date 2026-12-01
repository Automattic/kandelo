import assert from "node:assert/strict";
import { test } from "node:test";
import { kmsStatusLabel } from "./kms-status";

const frame = { width: 1280, height: 720, commitCount: 12, lastFrameUs: 345 };

test("renderer_label_kgpu: the pane names the kgpu presenter (stats slot 7 = 4)", () => {
  assert.equal(kmsStatusLabel({ ...frame, renderer: 4 }), "1280×720 · 12 flips · 345µs · kgpu");
});

test("the kernel worker's presenters keep their labels, and none is named without a frame", () => {
  assert.equal(kmsStatusLabel({ ...frame, renderer: 2 }), "1280×720 · 12 flips · 345µs · webgl2");
  assert.equal(kmsStatusLabel({ ...frame, renderer: 0 }), "1280×720 · 12 flips · 345µs");
  assert.equal(kmsStatusLabel({ ...frame, width: 0, renderer: 4 }), "waiting for PAGE_FLIP");
});
