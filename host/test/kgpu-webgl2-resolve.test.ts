// Multisampled blits onto a surface stored the other way up (stream version
// 24's `BlitResolve`), over the WebGL 2 double, which refuses a
// multisampled read's blit unless its rectangles are the same, as WebGL 2
// does. No executor: each case calls the backend with the rectangles and
// resolve the guest driver sends when a 4x4 framebuffer object of four
// samples is blitted onto a 4x4 window, which is stored top row first.
import { describe, expect, it } from 'vitest';
import { createWebgl2Backend, type KgpuWebgl2Context } from './support/kgpu-webgl-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';

const RENDERBUFFER = 0x8d41, RGBA8 = 0x8058, DEPTH24_STENCIL8 = 0x88f0;
const COLOR0 = 0x8ce0, DEPTH = 0x8d00, STENCIL = 0x8d20;
const COLOR_BIT = 0x4000, DEPTH_BIT = 0x100, STENCIL_BIT = 0x400, NEAREST = 0x2600;
const SCISSOR_TEST = 0x0c11, READ_FRAMEBUFFER_BINDING = 0x8caa, INVALID_OPERATION = 0x0502;
const DIRECT = [0, 0, 0, 0, 0];

interface Values { depth: Float32Array; stencil: Uint8Array }

/** A backend whose context 1 has a bound 4x4 surface with depth and
 * stencil, and framebuffer object 2 with four samples of RGBA8 and
 * DEPTH24_STENCIL8 whose row y is red y * 0.2, depth y / 4 and stencil
 * y + 1. Renderbuffers the double creates and deletes are recorded. */
function setup() {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
  const gl = double.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
  const created: unknown[] = [], deleted = new Set<unknown>();
  const create = gl.createRenderbuffer!.bind(gl), drop = gl.deleteRenderbuffer!.bind(gl);
  gl.createRenderbuffer = () => { const rb = create(); created.push(rb); return rb; };
  gl.deleteRenderbuffer = (rb: unknown) => { deleted.add(rb); drop(rb); };
  const b = createWebgl2Backend(double, () => {});
  expect(b.createContext(1)).toBe(0);
  expect(b.createSurface(1, 1, 4, 4, 24, 8, false)).toBe(0);
  b.bindSurface(1, 1);
  for (const [rb, format] of [[5, RGBA8], [6, DEPTH24_STENCIL8]] as const) {
    expect(b.createRenderbuffer(1, rb)).toBe(0);
    expect(b.renderbufferStorageMultisample(1, rb, 4, format, 4, 4)).toBe(0);
  }
  expect(b.createFramebuffer(1, 2)).toBe(0);
  expect(b.framebufferAttach(1, 2, COLOR0, RENDERBUFFER, 5, RENDERBUFFER, 0)).toBe(0);
  for (const point of [DEPTH, STENCIL]) expect(b.framebufferAttach(1, 2, point, RENDERBUFFER, 6, RENDERBUFFER, 0)).toBe(0);
  b.bindFramebuffer(1, 2);
  b.setEnabled(1, SCISSOR_TEST, 1);
  for (let y = 0; y < 4; y++) {
    b.scissor(1, 0, y, 4, 1);
    b.clearColor(1, y * 0.2, 0, 0, 1);
    b.clearDepth(1, y / 4);
    b.clearStencil(1, y + 1);
    expect(b.clear(1, COLOR_BIT | DEPTH_BIT | STENCIL_BIT)).toBe(0);
  }
  b.setEnabled(1, SCISSOR_TEST, 0);
  // The surface: blue, depth 1, stencil 0.
  b.bindFramebuffer(1, 0);
  b.clearColor(1, 0, 0, 1, 1);
  b.clearDepth(1, 1);
  b.clearStencil(1, 0);
  expect(b.clear(1, COLOR_BIT | DEPTH_BIT | STENCIL_BIT)).toBe(0);
  expect(gl.getError!()).toBe(0);
  /** The surface's pixels, rows in storage order, and its depth and
   * stencil values as the double holds them. */
  const surface = () => {
    b.bindFramebuffer(1, 0);
    const out = new Uint8Array(4 * 4 * 4);
    expect(b.readPixels(1, 0, 0, 4, 4, out)).toBe(0);
    const fb = gl.getParameter!(READ_FRAMEBUFFER_BINDING) as { depth: Values };
    return { pixels: out, depth: Array.from(fb.depth.depth), stencil: Array.from(fb.depth.stencil) };
  };
  return { b, gl, created, deleted, surface };
}

const red = (y: number) => Math.round(y * 0.2 * 255);

describe('kgpu WebGL 2 backend: multisample resolves onto a flipped surface', () => {
  it('a_direct_blit_of_mirrored_rectangles_from_a_multisampled_read_is_refused', () => {
    // dEQP fbo.invalidate.sub.unbind_blit_msaa_color's blit, sent without
    // a resolve: WebGL 2 refuses it, and the run's check would report the
    // refusal.
    const { b, gl } = setup();
    expect(b.blitFramebuffer(1, 2, 0, [0, 0, 4, 4], [0, 4, 4, 0], COLOR_BIT, NEAREST, DIRECT)).toBe(0);
    expect(gl.getError!()).toBe(INVALID_OPERATION);
  });

  it('resolves_then_mirrors_color_depth_and_stencil', () => {
    const { b, gl, created, deleted, surface } = setup();
    const before = created.length;
    const mask = COLOR_BIT | DEPTH_BIT | STENCIL_BIT;
    const resolve = [4, 4, RGBA8, DEPTH24_STENCIL8, DEPTH24_STENCIL8];
    expect(b.blitFramebuffer(1, 2, 0, [0, 0, 4, 4], [0, 4, 4, 0], mask, NEAREST, resolve)).toBe(0);
    expect(gl.getError!()).toBe(0);
    // Storage row r of the surface is GL row 3 - r, which the guest
    // resolved from the object's row 3 - r: the guest sees it unmirrored.
    const { pixels, depth, stencil } = surface();
    for (let r = 0; r < 4; r++) {
      for (let x = 0; x < 4; x++) {
        const at = r * 4 + x;
        expect(Array.from(pixels.subarray(at * 4, at * 4 + 4)), `${x},${r}`).toEqual([red(3 - r), 0, 0, 255]);
        expect(depth[at]).toBe((3 - r) / 4);
        expect(stencil[at]).toBe(3 - r + 1);
      }
    }
    // One depth-stencil image and one color image, both let go.
    const scratch = created.slice(before);
    expect(scratch.length).toBe(2);
    expect(scratch.every(rb => deleted.has(rb))).toBe(true);
  });

  it('the_scissor_limits_only_the_mirrored_copy', () => {
    // GL rectangle (1, 0)-(3, 2) of the object onto the same of the
    // window, whose storage rows 2 and 3 it is; the context's scissor
    // (at storage y) keeps column 1 of them. The resolve is not
    // scissored: it would otherwise lose the object's rows 0 and 1.
    const { b, gl, surface } = setup();
    b.setEnabled(1, SCISSOR_TEST, 1);
    b.scissor(1, 0, 2, 2, 2);
    const resolve = [3, 2, RGBA8, 0, 0];
    expect(b.blitFramebuffer(1, 2, 0, [1, 0, 3, 2], [1, 4, 3, 2], COLOR_BIT, NEAREST, resolve)).toBe(0);
    expect(gl.getError!()).toBe(0);
    const { pixels } = surface();
    const blue = [0, 0, 255, 255];
    for (let r = 0; r < 4; r++) {
      for (let x = 0; x < 4; x++) {
        const at = r * 4 + x;
        const want = x === 1 && r >= 2 ? [red(3 - r), 0, 0, 255] : blue;
        expect(Array.from(pixels.subarray(at * 4, at * 4 + 4)), `${x},${r}`).toEqual(want);
      }
    }
  });

  it('a_blit_within_one_image_copies_the_framebuffer_first', () => {
    // WebGL 2 refuses a blit whose read and draw buffers are one image;
    // ES 3.0 defines it with the rectangles apart and leaves overlapping
    // ones undefined. The guest sends a copy of the whole framebuffer:
    // the blit reads the image as it was, whatever it overwrites.
    const { b, gl } = setup();
    expect(b.createRenderbuffer(1, 7)).toBe(0);
    expect(b.renderbufferStorage(1, 7, RGBA8, 4, 4)).toBe(0);
    expect(b.createFramebuffer(1, 3)).toBe(0);
    expect(b.framebufferAttach(1, 3, COLOR0, RENDERBUFFER, 7, RENDERBUFFER, 0)).toBe(0);
    const rows = () => {
      b.bindFramebuffer(1, 3);
      b.setEnabled(1, SCISSOR_TEST, 1);
      for (let y = 0; y < 4; y++) {
        b.scissor(1, 0, y, 4, 1);
        b.clearColor(1, y * 0.2, 0, 0, 1);
        expect(b.clear(1, COLOR_BIT)).toBe(0);
      }
      b.setEnabled(1, SCISSOR_TEST, 0);
    };
    const reds = () => {
      b.bindFramebuffer(1, 3);
      const out = new Uint8Array(4 * 4 * 4);
      expect(b.readPixels(1, 0, 0, 4, 4, out)).toBe(0);
      return [0, 1, 2, 3].map(y => out[y * 16]);
    };
    rows();
    expect(b.blitFramebuffer(1, 3, 3, [0, 0, 4, 2], [0, 2, 4, 4], COLOR_BIT, NEAREST, DIRECT)).toBe(0);
    expect(gl.getError!()).toBe(INVALID_OPERATION);
    const copy = [4, 4, RGBA8, 0, 0];
    expect(b.blitFramebuffer(1, 3, 3, [0, 0, 4, 2], [0, 2, 4, 4], COLOR_BIT, NEAREST, copy)).toBe(0);
    expect(gl.getError!()).toBe(0);
    expect(reds()).toEqual([red(0), red(1), red(0), red(1)]);
    // Overlapping: rows 1 to 3 take the old rows 0 to 2.
    rows();
    expect(b.blitFramebuffer(1, 3, 3, [0, 0, 4, 3], [0, 1, 4, 4], COLOR_BIT, NEAREST, copy)).toBe(0);
    expect(gl.getError!()).toBe(0);
    expect(reds()).toEqual([red(0), red(0), red(1), red(2)]);
  });
});
