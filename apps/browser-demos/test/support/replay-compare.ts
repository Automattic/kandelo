// Image comparison for the kgpu regression replays (Rust GPU slice 7,
// ruling J8; test/kgpu-replay.spec.ts). Pure functions over RGBA pixels, so
// the page runs them on the replay's frame and Node tests them directly.

export interface RgbaImage {
  width: number;
  height: number;
  /** Row-major RGBA bytes, `width * height * 4` of them. */
  data: Uint8Array | Uint8ClampedArray;
}

/** The plan's tolerance: a channel may differ by 2/255, and at most 0.1%
 * of the pixels may have a channel beyond that. */
export const CHANNEL_TOLERANCE = 2;
export const PIXEL_FRACTION = 0.001;

/** Why `image` cannot be an expected image, or null. One flat colour
 * would let a replay pass that drew nothing but a clear (review focus 5). */
export function refuseExpected(image: RgbaImage): string | null {
  if (image.width <= 0 || image.height <= 0 || image.data.length !== image.width * image.height * 4) {
    return `an expected image must be ${image.width}x${image.height} RGBA pixels`;
  }
  const d = image.data;
  for (let i = 4; i < d.length; i += 4) {
    if (d[i] !== d[0] || d[i + 1] !== d[1] || d[i + 2] !== d[2] || d[i + 3] !== d[3]) return null;
  }
  return `the expected image is one flat colour (${d[0]}, ${d[1]}, ${d[2]}, ${d[3]}): it proves nothing`;
}

export interface Comparison {
  ok: boolean;
  /** Pixels with a channel beyond the tolerance. */
  over: number;
  total: number;
  maxDelta: number;
  /** Why it failed, for the report. */
  reason?: string;
  /** Red where a pixel is over the tolerance, else the expected image
   * dimmed: attached on failure. */
  diff: Uint8ClampedArray;
}

export function compareImages(actual: RgbaImage, expected: RgbaImage): Comparison {
  const total = expected.width * expected.height;
  const refused = refuseExpected(expected);
  if (refused) return { ok: false, over: total, total, maxDelta: 255, reason: refused, diff: new Uint8ClampedArray(total * 4) };
  if (actual.width !== expected.width || actual.height !== expected.height) {
    return {
      ok: false, over: total, total, maxDelta: 255, diff: new Uint8ClampedArray(total * 4),
      reason: `the replay drew ${actual.width}x${actual.height}; the expected image is ${expected.width}x${expected.height}`,
    };
  }
  const a = actual.data, e = expected.data;
  const diff = new Uint8ClampedArray(total * 4);
  let over = 0, maxDelta = 0;
  for (let p = 0; p < total; p++) {
    const i = p * 4;
    let worst = 0;
    for (let c = 0; c < 4; c++) worst = Math.max(worst, Math.abs(a[i + c]! - e[i + c]!));
    maxDelta = Math.max(maxDelta, worst);
    if (worst > CHANNEL_TOLERANCE) {
      over++;
      diff.set([255, 0, 0, 255], i);
    } else {
      diff.set([e[i]! >> 2, e[i + 1]! >> 2, e[i + 2]! >> 2, 255], i);
    }
  }
  const ok = over <= total * PIXEL_FRACTION;
  return {
    ok, over, total, maxDelta, diff,
    ...(ok ? {} : { reason: `${over} of ${total} pixels differ by more than ${CHANNEL_TOLERANCE}/255 (max ${maxDelta})` }),
  };
}
