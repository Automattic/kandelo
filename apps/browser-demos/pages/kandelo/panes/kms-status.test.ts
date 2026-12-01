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

test("kgpu_status_shows_the_mode: a kgpu frame is display-sized, so the label names the program's mode", () => {
  assert.equal(kmsStatusLabel({ ...frame, modeWidth: 1920, modeHeight: 1080, renderer: 4 }),
    "1920×1080 · 12 flips · 345µs · kgpu");
  assert.equal(kmsStatusLabel({ ...frame, modeWidth: 0, modeHeight: 0, renderer: 4 }),
    "1280×720 · 12 flips · 345µs · kgpu");
});
