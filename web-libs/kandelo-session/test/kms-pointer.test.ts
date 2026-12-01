// Pointer geometry on a KMS pane (Rust GPU slice 6 Task 4): the frame a
// kgpu display machine shows is display-sized, with the program's mode
// letterboxed in it at the rectangle Rust chose (stats slots 10-15). The
// numbers below are crates/gpu-executor `letterbox` results for the
// sizes named, so a page point maps to the mode pixel under it.
import { describe, expect, it } from "vitest";
import {
  formatKmsGeometry, kmsClientToModePixel, kmsModePixelToClient, kmsPointerGeometry, parseKmsGeometry,
} from "../src/kms-pointer";

/** A stats view with the frame size and, if given, the mode and its rectangle. */
function stats(frame: [number, number], mode?: [number, number], viewport?: [number, number, number, number]): Int32Array {
  const s = new Int32Array(new SharedArrayBuffer(64));
  s[2] = frame[0];
  s[3] = frame[1];
  if (mode && viewport) [...mode, ...viewport].forEach((v, i) => { s[10 + i] = v; });
  return s;
}

describe("kms pointer geometry", () => {
  it("maps_a_16_9_mode_in_a_4_3_pane", () => {
    // modeset's fixed 1920x1080 in a 1024x768 display: letterboxed to
    // [0, 96, 1024, 576]. The canvas is laid out at half size (HiDPI).
    const g = kmsPointerGeometry(stats([1024, 768], [1920, 1080], [0, 96, 1024, 576]))!;
    expect(g.mode).toEqual({ width: 1920, height: 1080 });
    const rect = { left: 10, top: 20, width: 512, height: 384 };
    expect(kmsClientToModePixel(rect, g, 10 + 256, 20 + 192)).toEqual({ x: 960, y: 540 });
    // The rectangle's top left is the mode's origin, not 1/8 of the way down.
    expect(kmsClientToModePixel(rect, g, 10, 20 + 48)).toEqual({ x: 0, y: 0 });
    // A point on the bar above clamps to the mode's top edge.
    expect(kmsClientToModePixel(rect, g, 10 + 256, 20 + 10)).toEqual({ x: 960, y: 0 });
    const corner = kmsClientToModePixel(rect, g, 10 + 511.5, 20 + 48 + 287.5)!;
    expect(corner.x).toBeCloseTo(1918.125);
    expect(corner.y).toBeCloseTo(1078.125);
  });

  it("maps_a_4_3_mode_in_a_16_9_pane", () => {
    // 640x480 in a 1280x720 display: pillarboxed to [160, 0, 960, 720].
    const g = kmsPointerGeometry(stats([1280, 720], [640, 480], [160, 0, 960, 720]))!;
    const rect = { left: 0, top: 0, width: 1280, height: 720 };
    expect(kmsClientToModePixel(rect, g, 160, 0)).toEqual({ x: 0, y: 0 });
    expect(kmsClientToModePixel(rect, g, 640, 360)).toEqual({ x: 320, y: 240 });
    expect(kmsClientToModePixel(rect, g, 100, 360)).toEqual({ x: 0, y: 240 });
    const corner = kmsClientToModePixel(rect, g, 1118, 718)!;
    expect(corner.x).toBeCloseTo(638.667, 2);
    expect(corner.y).toBeCloseTo(478.667, 2);
    expect(kmsClientToModePixel(rect, g, 1279, 719)).toEqual({ x: 639, y: 479 });
  });

  it("fits_the_frame_into_a_canvas_of_another_shape", () => {
    // The canvas box is wider than the frame (CSS contain): the frame is
    // centered in it, then the mode in the frame.
    const g = kmsPointerGeometry(stats([1280, 720], [640, 480], [160, 0, 960, 720]))!;
    const rect = { left: 0, top: 0, width: 1600, height: 720 };
    expect(kmsClientToModePixel(rect, g, 160 + 160, 0)).toEqual({ x: 0, y: 0 });
  });

  it("a_frame_without_a_published_mode_is_the_mode", () => {
    // Every presenter but kgpu's leaves slots 10-15 zero: the frame is
    // the scanout, as before.
    const g = kmsPointerGeometry(stats([960, 540]))!;
    expect(g).toEqual({ frame: { width: 960, height: 540 }, mode: { width: 960, height: 540 },
      viewport: { x: 0, y: 0, width: 960, height: 540 } });
    expect(kmsClientToModePixel({ left: 0, top: 0, width: 480, height: 270 }, g, 240, 135)).toEqual({ x: 480, y: 270 });
  });

  it("no_frame_no_coordinates", () => {
    expect(kmsPointerGeometry(stats([0, 0], [640, 480], [0, 0, 640, 480]))).toBeNull();
    const g = kmsPointerGeometry(stats([640, 480]))!;
    expect(kmsClientToModePixel({ left: 0, top: 0, width: 0, height: 10 }, g, 0, 0)).toBeNull();
  });
});

describe("mode pixel to client point (Task 4 review m2)", () => {
  it("inverts kmsClientToModePixel through a letterbox, and round-trips its published form", () => {
    // A 1024x768 mode letterboxed into a 1920x1080 frame (Rust's
    // letterbox: [256, 0, 1440, 1080]), shown in a 960x600 canvas.
    const geometry = { frame: { width: 1920, height: 1080 }, mode: { width: 1024, height: 768 },
      viewport: { x: 256, y: 0, width: 1440, height: 1080 } };
    const rect = { left: 10, top: 20, width: 960, height: 600 };
    for (const [x, y] of [[0, 0], [1023, 767], [924, 713], [512, 100]] as const) {
      const at = kmsModePixelToClient(rect, geometry, x, y);
      const back = kmsClientToModePixel(rect, geometry, at.x, at.y)!;
      expect([Math.floor(back.x), Math.floor(back.y)]).toEqual([x, y]);
    }
    expect(parseKmsGeometry(formatKmsGeometry(geometry))).toEqual(geometry);
    expect(parseKmsGeometry("")).toBeNull();
    expect(formatKmsGeometry(null)).toBe("");
  });
});

