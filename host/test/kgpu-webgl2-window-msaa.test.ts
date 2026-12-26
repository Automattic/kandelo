// A multisampled window surface (stream version 24's `SurfaceBo` with
// samples and `SurfaceResolve`) over the WebGL 2 double, which, as WebGL 2
// does, never reads, copies or blits from multisampled storage except a
// blit rectangle for rectangle into the same color format. No executor:
// each case calls the backend as the guest driver's commands would for a
// 4x4 window of four samples with depth and stencil.
import { describe, expect, it } from 'vitest';
import { createWebgl2Backend, type KgpuWebgl2Context } from './support/kgpu-webgl-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';

const TEXTURE = 0x1702, TEXTURE_2D = 0x0de1, RGBA = 0x1908, UNSIGNED_BYTE = 0x1401, RENDERBUFFER = 0x8d41;
const RGB8 = 0x8051, RGBA8 = 0x8058, DEPTH24_STENCIL8 = 0x88f0, COLOR0 = 0x8ce0;
const COLOR_BIT = 0x4000, DEPTH_BIT = 0x100, STENCIL_BIT = 0x400, NEAREST = 0x2600, SCISSOR_TEST = 0x0c11;
const INVALID_OPERATION = 0x0502, ENOENT = 2;

interface Rb { format: number; samples?: number }

/** A backend whose context 1 has window surface 1 of anchor BO 50 (4x4,
 * RGB alone when `rgbOnly`), with depth 24, stencil 8 and four samples,
 * frame BO 51 attached, bound and cleared to red. The double's
 * renderbuffers and framebuffers created and deleted are recorded. */
function setup(rgbOnly = false) {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
  const gl = double.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
  const created: unknown[] = [], deleted = new Set<unknown>();
  for (const [make, drop] of [['createRenderbuffer', 'deleteRenderbuffer'], ['createFramebuffer', 'deleteFramebuffer']]) {
    const create = gl[make]!.bind(gl), destroy = gl[drop]!.bind(gl);
    gl[make] = () => { const object = create(); created.push(object); return object; };
    gl[drop] = (object: unknown) => { deleted.add(object); destroy(object); };
  }
  const b = createWebgl2Backend(double, () => {});
  expect(b.createContext(1)).toBe(0);
  expect(b.boCreate(50, 4, 4, rgbOnly)).toBe(0);
  expect(b.boCreate(51, 4, 4, rgbOnly)).toBe(0);
  const before = created.length;
  expect(b.surfaceBo(1, 1, 50, 4, 4, rgbOnly, 24, 8, 4)).toBe(0);
  const storage = created.slice(before);
  expect(b.surfaceColor(1, 1, 51)).toBe(0);
  b.bindSurface(1, 1);
  b.clearColor(1, 1, 0, 0, 1);
  b.clearDepth(1, 0.5);
  b.clearStencil(1, 7);
  expect(b.clear(1, COLOR_BIT | DEPTH_BIT | STENCIL_BIT)).toBe(0);
  expect(gl.getError!()).toBe(0);
  /** The window's pixels as a read of it returns them. */
  const read = () => {
    const out = new Uint8Array(4 * 4 * 4);
    expect(b.readPixels(1, 0, 0, 4, 4, out)).toBe(0);
    return out;
  };
  return { b, gl, created, deleted, storage, read };
}

const every = (pixels: Uint8Array, rgba: number[]) => {
  for (let i = 0; i < pixels.length; i += 4) expect(Array.from(pixels.subarray(i, i + 4)), `${i / 4}`).toEqual(rgba);
};

describe('kgpu WebGL 2 backend: a multisampled window', () => {
  it('keeps_color_depth_and_stencil_samples_for_its_anchor', () => {
    const { storage } = setup();
    // Two renderbuffers of four samples (color, then depth-stencil) and
    // two framebuffers: the samples' and the resolved frame's.
    const rbs = storage.filter(o => (o as Rb).format !== undefined) as Rb[];
    expect(rbs.map(rb => [rb.format, rb.samples])).toEqual([[RGBA8, 4], [DEPTH24_STENCIL8, 4]]);
    expect(storage.length - rbs.length).toBe(2);
  });

  it('draws_into_its_samples_and_reads_its_frame_once_resolved', () => {
    const { b, gl, read } = setup();
    // The clear reached the samples alone: the frame is still zero, and a
    // read of it is no multisampled read, which WebGL 2 would refuse.
    every(read(), [0, 0, 0, 0]);
    expect(gl.getError!()).toBe(0);
    // A context scissor does not limit the resolve, which is of the whole
    // window.
    b.setEnabled(1, SCISSOR_TEST, 1);
    b.scissor(1, 0, 0, 1, 1);
    expect(b.surfaceResolve(1, 1)).toBe(0);
    expect(gl.getError!()).toBe(0);
    every(read(), [255, 0, 0, 255]);
  });

  it('an_rgb_window_resolves_into_its_rgb_frame', () => {
    // WebGL 2 resolves only into the samples' own color format: an RGB8
    // frame needs RGB8 samples.
    const { b, gl, storage, read } = setup(true);
    expect((storage[0] as Rb).format).toBe(RGB8);
    expect(b.surfaceResolve(1, 1)).toBe(0);
    expect(gl.getError!()).toBe(0);
    every(read(), [255, 0, 0, 255]);
  });

  it('copies_read_the_resolved_frame', () => {
    const { b, gl } = setup();
    expect(b.surfaceResolve(1, 1)).toBe(0);
    expect(b.createTexture(1, 9, TEXTURE_2D)).toBe(0);
    expect(b.textureCopy(1, 9, TEXTURE_2D, 0, RGBA, 0, 0, 4, 4)).toBe(0);
    expect(gl.getError!()).toBe(0);
    // Read back through a framebuffer object of the copy.
    expect(b.createFramebuffer(1, 3)).toBe(0);
    expect(b.framebufferAttach(1, 3, COLOR0, TEXTURE, 9, TEXTURE_2D, 0)).toBe(0);
    b.bindFramebuffer(1, 3);
    const out = new Uint8Array(4 * 4 * 4);
    expect(b.readPixels(1, 0, 0, 4, 4, out, UNSIGNED_BYTE)).toBe(0);
    every(out, [255, 0, 0, 255]);
  });

  it('a_blit_from_it_resolves_its_samples_and_a_blit_into_it_is_refused', () => {
    const { b, gl } = setup();
    expect(b.createRenderbuffer(1, 7)).toBe(0);
    expect(b.renderbufferStorage(1, 7, RGBA8, 4, 4)).toBe(0);
    expect(b.createFramebuffer(1, 3)).toBe(0);
    expect(b.framebufferAttach(1, 3, COLOR0, RENDERBUFFER, 7, RENDERBUFFER, 0)).toBe(0);
    // Mirrored, as the window is stored top row first: the guest driver
    // sends the resolve.
    const resolve = [4, 4, RGBA8, 0, 0];
    expect(b.blitFramebuffer(1, 0, 3, [0, 4, 4, 0], [0, 0, 4, 4], COLOR_BIT, NEAREST, resolve)).toBe(0);
    expect(gl.getError!()).toBe(0);
    b.bindFramebuffer(1, 3);
    const out = new Uint8Array(4 * 4 * 4);
    expect(b.readPixels(1, 0, 0, 4, 4, out)).toBe(0);
    every(out, [255, 0, 0, 255]);
    // WebGL 2 never blits into multisampled storage, which the guest
    // driver refuses first (ES 3.0.6 §4.3.3).
    expect(b.blitFramebuffer(1, 3, 0, [0, 0, 4, 4], [0, 0, 4, 4], COLOR_BIT, NEAREST, [0, 0, 0, 0, 0])).toBe(0);
    expect(gl.getError!()).toBe(INVALID_OPERATION);
  });

  it('a_resolve_needs_a_multisampled_window_with_a_frame', () => {
    const { b } = setup();
    expect(b.surfaceColor(1, 1, 0xffff_ffff)).toBe(0);
    expect(b.surfaceResolve(1, 1)).toBe(-ENOENT);
    expect(b.surfaceResolve(1, 2)).toBe(-ENOENT);
    expect(b.surfaceBo(1, 2, 51, 4, 4, false, 24, 8, 0)).toBe(0);
    expect(b.surfaceColor(1, 2, 51)).toBe(0);
    expect(b.surfaceResolve(1, 2)).toBe(-ENOENT);
  });

  it('frees_its_samples_with_its_anchor_and_its_framebuffers_with_it', () => {
    const { b, created, deleted, storage } = setup();
    b.destroySurface(1, 1);
    const [color, depth, samples, resolved] = storage;
    expect(deleted.has(samples)).toBe(true);
    expect(deleted.has(resolved)).toBe(true);
    // The anchor's storage outlives the surface, for the window's next
    // one, until the anchor goes.
    expect(deleted.has(color)).toBe(false);
    expect(deleted.has(depth)).toBe(false);
    b.boDestroy(50);
    expect(deleted.has(color)).toBe(true);
    expect(deleted.has(depth)).toBe(true);
    expect(created.filter(o => (o as Rb).format !== undefined).every(rb => deleted.has(rb))).toBe(true);
  });
});
