// The contents of kgpu BOs across a machine checkpoint (crates/gpu-executor
// `snapshot`) over the WebGL 2 double: one renderer reads each BO into
// snapshot bytes, and a second renderer, which stands for the GPU worker of
// the host that restores the machine, fills its new BOs from them. The color
// of a pbuffer, the store of a buffer and the texels of a texture are read
// the same way. No executor: each case calls the backend as the executor
// does.
import { describe, expect, it } from 'vitest';
import { EINVAL, EIO, ENOENT, createWebgl2Backend, type KgpuWebgl2Context } from './support/kgpu-webgl-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';

const COLOR_BIT = 0x4000, SCISSOR_TEST = 0x0c11, STATIC_DRAW = 0x88e4;
const TEXTURE_3D = 0x806f, TEXTURE_2D_ARRAY = 0x8c1a, RGB8 = 0x8051;
const TEXTURE_2D = 0x0de1, TEXTURE_CUBE_MAP = 0x8513, CUBE_MAP_POSITIVE_X = 0x8515, TEXTURE_BASE_LEVEL = 0x813c;
const RED = 0x1903, R8 = 0x8229, RG = 0x8227, RG8 = 0x822b, RGB = 0x1907, RGBA = 0x1908, RGBA8 = 0x8058, UNSIGNED_BYTE = 0x1401;
const RGB565 = 0x8d62, RENDERBUFFER = 0x8d41, COLOR_ATTACHMENT0 = 0x8ce0;
const ALPHA = 0x1906, LUMINANCE = 0x1909, LUMINANCE_ALPHA = 0x190a;
const SHORT_4_4_4_4 = 0x8033, SHORT_5_5_5_1 = 0x8034, SHORT_5_6_5 = 0x8363;
const TEXTURE = 0x1702, DEPTH_BIT = 0x100, STENCIL_BIT = 0x400, DEPTH_ATTACHMENT = 0x8d00, STENCIL_ATTACHMENT = 0x8d20, NEAREST = 0x2600;
const DEPTH_COMPONENT = 0x1902, DEPTH_COMPONENT16 = 0x81a5, DEPTH_COMPONENT24 = 0x81a6, UNSIGNED_SHORT = 0x1403;
const UNSIGNED_INT = 0x1405, DEPTH_STENCIL = 0x84f9, DEPTH24_STENCIL8 = 0x88f0, UNSIGNED_INT_24_8 = 0x84fa;
const RGBA16F = 0x881a, HALF_FLOAT = 0x140b, HALF_FLOAT_OES = 0x8d61;
const STENCIL_INDEX = 0x1901, STENCIL_INDEX8 = 0x8d48, FLOAT = 0x1406, R32F = 0x822e, RGBA32F = 0x8814;
const RGBA8UI = 0x8d7c, RGBA_INTEGER = 0x8d99, COLOR = 0x1800, CLEAR_UINT = 2;
const RED_INTEGER = 0x8d94, RG_INTEGER = 0x8228, BYTE = 0x1400, SHORT = 0x1402, R8I = 0x8231, RG32UI = 0x823c, RGBA16I = 0x8d88;
const RGB10_A2 = 0x8059, RGB10_A2UI = 0x906f, UNSIGNED_INT_2_10_10_10_REV = 0x8368, SRGB8_ALPHA8 = 0x8c43;

/** A renderer whose context 1 draws into BO `bo` (4x2), the frame of window
 * surface 1. */
function renderer(bo: number, rgbOnly: boolean, snapshot?: Uint8Array[]) {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
  const b = createWebgl2Backend(double, () => {}, snapshot ? { snapshot } : {});
  expect(b.createContext(1)).toBe(0);
  expect(b.boCreate(bo, 4, 2, rgbOnly)).toBe(0);
  const window = () => {
    expect(b.surfaceBo(1, 1, bo, 4, 2, rgbOnly, 0, 0, 0)).toBe(0);
    expect(b.surfaceColor(1, 1, bo)).toBe(0);
    b.bindSurface(1, 1);
  };
  const read = () => {
    const out = new Uint8Array(4 * 2 * 4);
    expect(b.readPixels(1, 0, 0, 4, 2, out)).toBe(0);
    return Array.from(out);
  };
  const lose = () => double.canvas.dispatchEvent(new Event('kgpu-test-lose'));
  return { b, window, read, lose, gl: double.gl as unknown as { getError(): number } };
}

/** Clear the left half of the bound 4x2 window to `left` and the bottom
 * right pixel to `corner`. */
function paint(b: ReturnType<typeof renderer>['b'], left: number[], corner: number[]) {
  b.setEnabled(1, SCISSOR_TEST, true);
  for (const [rect, color] of [[[0, 0, 2, 2], left], [[3, 0, 1, 1], corner]] as const) {
    b.scissor(1, ...rect);
    b.clearColor(1, ...color);
    expect(b.clear(1, COLOR_BIT)).toBe(0);
  }
  b.setEnabled(1, SCISSOR_TEST, false);
}

describe('kgpu WebGL 2 backend: BO contents across a checkpoint', () => {
  it.each([
    ['an RGBA BO', false, [0, 0, 0, 0]],
    ['an RGB BO', true, [0, 0, 0, 255]],
  ])('gives %s of a second renderer the pixels the first one drew', (_name, rgbOnly, untouched) => {
    const frozen = renderer(3, rgbOnly);
    frozen.window();
    paint(frozen.b, [1, 0, 0, 1], [0, 0, 1, 0.5]);
    const drawn = frozen.read();
    expect(drawn.slice(0, 4)).toEqual([255, 0, 0, 255]);
    expect(drawn.slice(8, 12)).toEqual(untouched);
    expect(frozen.b.boCreate(5, 1, 1, false)).toBe(0);
    expect(frozen.b.boRead(5, 1, 1)).toBe(0);
    expect(frozen.b.boRead(3, 4, 2)).toBe(4);
    expect(frozen.b.kept().map(run => run.byteLength)).toEqual([4, 32]);
    expect(frozen.read(), 'a read for a checkpoint leaves the BO as it was').toEqual(drawn);
    expect(frozen.gl.getError()).toBe(0);

    const copy = renderer(3, rgbOnly, frozen.b.kept());
    expect(copy.b.boFill(3, 4, 2, rgbOnly, 4)).toBe(0);
    copy.window();
    expect(copy.read()).toEqual(drawn);
    expect(copy.gl.getError()).toBe(0);

    // What the copy draws next lands on the restored pixels.
    paint(copy.b, [0, 1, 0, 1], [0, 0, 1, 0.5]);
    paint(frozen.b, [0, 1, 0, 1], [0, 0, 1, 0.5]);
    expect(copy.read()).toEqual(frozen.read());
  });

  it.each([
    ['an RGBA pbuffer', false],
    ['an RGB pbuffer', true],
  ])('reads the color of %s into snapshot bytes', (_name, rgb) => {
    const { b, read, gl } = renderer(3, false);
    expect(b.createSurface(1, 2, 4, 2, 0, 0, rgb)).toBe(0);
    b.bindSurface(1, 2);
    paint(b, [1, 0, 0, 1], [0, 0, 1, 0.5]);
    const drawn = read();
    expect(drawn.slice(0, 4)).toEqual([255, 0, 0, 255]);
    expect(b.surfaceRead(1, 2, 4, 2)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([drawn]);
    expect(read(), 'a read for a checkpoint leaves the pbuffer as it was, and bound').toEqual(drawn);
    expect(b.surfaceRead(1, 9, 4, 2), 'no such surface').toBe(-ENOENT);
    expect(gl.getError()).toBe(0);
  });

  it('reads the color of a renderbuffer into snapshot bytes', () => {
    const { b, read, gl } = renderer(3, false);
    expect(b.createRenderbuffer(1, 2)).toBe(0);
    expect(b.renderbufferStorage(1, 2, RGB565, 4, 2)).toBe(0);
    expect(b.createFramebuffer(1, 3)).toBe(0);
    expect(b.framebufferAttach(1, 3, COLOR_ATTACHMENT0, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    b.bindFramebuffer(1, 3);
    paint(b, [1, 0, 0, 1], [0, 0, 1, 0.5]);
    const drawn = read();
    expect(drawn.slice(0, 4)).toEqual([255, 0, 0, 255]);
    expect(b.renderbufferRead(1, 2, 4, 2, RGB565, 0)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([drawn]);
    expect(read(), 'a read for a checkpoint leaves the renderbuffer as it was').toEqual(drawn);
    expect(b.renderbufferRead(1, 9, 4, 2, RGB565, 0), 'no such renderbuffer').toBe(-ENOENT);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['16 bits of depth', DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT, [[0x00, 0x40], [0xff, 0xff]]],
    ['24 bits of depth', DEPTH_COMPONENT24, DEPTH_COMPONENT, UNSIGNED_INT, [[0x40, 0x00, 0x00, 0x40], [0xff, 0xff, 0xff, 0xff]]],
    ['24 bits of depth and 8 of stencil', DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8,
      [[0xa5, 0x00, 0x00, 0x40], [0x0f, 0xff, 0xff, 0xff]]],
  ])('gives a renderbuffer of %s of a second renderer the depth and stencil of the first one', (_name, internal, format, type, [most, corner]) => {
    const stencil = format === DEPTH_STENCIL;
    const points = stencil ? [DEPTH_ATTACHMENT, STENCIL_ATTACHMENT] : [DEPTH_ATTACHMENT];
    const mask = stencil ? DEPTH_BIT | STENCIL_BIT : DEPTH_BIT;
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.createRenderbuffer(1, 2)).toBe(0);
      expect(b.renderbufferStorage(1, 2, internal, 4, 2)).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      for (const point of points) expect(b.framebufferAttach(1, 3, point, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    };
    const frozen = renderer(3, false);
    made(frozen.b);
    frozen.b.bindFramebuffer(1, 3);
    for (const [rect, depth, index] of [[[0, 0, 4, 2], 0.25, 0xa5], [[3, 0, 1, 1], 1, 0x0f]] as const) {
      frozen.b.setEnabled(1, SCISSOR_TEST, true);
      frozen.b.scissor(1, ...rect);
      frozen.b.clearDepth(1, depth);
      frozen.b.clearStencil(1, index);
      expect(frozen.b.clear(1, mask)).toBe(0);
    }
    const texels = [most, most, most, corner, most, most, most, most].flat();
    expect(frozen.b.renderbufferDepthRead(1, 2, 4, 2, internal, format, type, 0)).toBe(0);
    expect(frozen.b.renderbufferDepthRead(1, 2, 4, 2, internal, format, type, 0), 'a read leaves the renderbuffer as it was')
      .toBe(texels.length);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([texels, texels]);
    expect(frozen.b.renderbufferDepthRead(1, 9, 4, 2, internal, format, type, 0), 'no such renderbuffer').toBe(-ENOENT);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // upload the texels into a texture and blit it into the renderbuffer.
    const { b, gl } = renderer(3, false);
    made(b);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 5, TEXTURE_2D, 0, internal, 4, 2, format, type, new Uint8Array(texels))).toBe(0);
    expect(b.createFramebuffer(1, 6)).toBe(0);
    for (const point of points) expect(b.framebufferAttach(1, 6, point, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    expect(b.blitFramebuffer(1, 6, 3, 0, 0, 4, 2, 0, 0, 4, 2, mask, NEAREST, 0, 0, 0, 0, 0)).toBe(0);
    expect(b.renderbufferDepthRead(1, 2, 4, 2, internal, format, type, 0)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([texels]);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['16 bits of depth', DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT, [[0x00, 0x40], [0xff, 0xff]]],
    ['24 bits of depth', DEPTH_COMPONENT24, DEPTH_COMPONENT, UNSIGNED_INT, [[0x40, 0x00, 0x00, 0x40], [0xff, 0xff, 0xff, 0xff]]],
    ['24 bits of depth and 8 of stencil', DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8,
      [[0xa5, 0x00, 0x00, 0x40], [0x0f, 0xff, 0xff, 0xff]]],
  ])('gives a texture of %s of a second renderer the depth and stencil of the first one', (_name, internal, format, type, [most, corner]) => {
    const stencil = format === DEPTH_STENCIL;
    const frozen = renderer(3, false);
    expect(frozen.b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(frozen.b.textureImage(1, 2, TEXTURE_2D, 0, internal, 4, 2, format, type, null)).toBe(0);
    expect(frozen.b.createFramebuffer(1, 3)).toBe(0);
    for (const point of stencil ? [DEPTH_ATTACHMENT, STENCIL_ATTACHMENT] : [DEPTH_ATTACHMENT]) {
      expect(frozen.b.framebufferAttach(1, 3, point, TEXTURE, 2, TEXTURE_2D, 0)).toBe(0);
    }
    frozen.b.bindFramebuffer(1, 3);
    for (const [rect, depth, index] of [[[0, 0, 4, 2], 0.25, 0xa5], [[3, 0, 1, 1], 1, 0x0f]] as const) {
      frozen.b.setEnabled(1, SCISSOR_TEST, true);
      frozen.b.scissor(1, ...rect);
      frozen.b.clearDepth(1, depth);
      frozen.b.clearStencil(1, index);
      expect(frozen.b.clear(1, stencil ? DEPTH_BIT | STENCIL_BIT : DEPTH_BIT)).toBe(0);
    }
    const texels = [most, most, most, corner, most, most, most, most].flat();
    expect(frozen.b.textureDepthRead(1, 2, TEXTURE_2D, 0, 4, 2, internal, format, type)).toBe(0);
    expect(frozen.b.textureDepthRead(1, 2, TEXTURE_2D, 0, 4, 2, internal, format, type), 'a read leaves the texture as it was')
      .toBe(texels.length);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([texels, texels]);
    expect(frozen.b.textureDepthRead(1, 9, TEXTURE_2D, 0, 4, 2, internal, format, type), 'no such texture').toBe(-ENOENT);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // upload the texels into the texture.
    const { b, gl } = renderer(3, false);
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 2, TEXTURE_2D, 0, internal, 4, 2, format, type, new Uint8Array(texels))).toBe(0);
    expect(b.textureDepthRead(1, 2, TEXTURE_2D, 0, 4, 2, internal, format, type)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([texels]);
    expect(gl.getError()).toBe(0);
  });

  it('gives a renderbuffer of RGBA half floats of a second renderer the floats of the first one', () => {
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.extension('EXT_color_buffer_float')).toBe(true);
      expect(b.createRenderbuffer(1, 2)).toBe(0);
      expect(b.renderbufferStorage(1, 2, RGBA16F, 4, 2)).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      expect(b.framebufferAttach(1, 3, COLOR_ATTACHMENT0, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
      b.bindFramebuffer(1, 3);
    };
    const frozen = renderer(3, false);
    made(frozen.b);
    frozen.b.clearColor(1, 0.5, 1.5, -2, 3);
    expect(frozen.b.clear(1, COLOR_BIT)).toBe(0);
    const texels = new Uint8Array(4 * 2 * 8), view = new DataView(texels.buffer);
    for (let at = 0; at < 4 * 2 * 4; at++) view.setFloat16(at * 2, [0.5, 1.5, -2, 3][at % 4]!, true);
    expect(frozen.b.renderbufferTexelRead(1, 2, 4, 2, RGBA, HALF_FLOAT)).toBe(0);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(frozen.b.renderbufferTexelRead(1, 9, 4, 2, RGBA, HALF_FLOAT), 'no such renderbuffer').toBe(-ENOENT);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // upload the texels into a texture and blit it into the renderbuffer.
    const { b, gl } = renderer(3, false);
    made(b);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 5, TEXTURE_2D, 0, RGBA16F, 4, 2, RGBA, HALF_FLOAT, texels)).toBe(0);
    expect(b.createFramebuffer(1, 6)).toBe(0);
    expect(b.framebufferAttach(1, 6, COLOR_ATTACHMENT0, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    expect(b.blitFramebuffer(1, 6, 3, 0, 0, 4, 2, 0, 0, 4, 2, COLOR_BIT, NEAREST, 0, 0, 0, 0, 0)).toBe(0);
    expect(b.renderbufferTexelRead(1, 2, 4, 2, RGBA, HALF_FLOAT)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(gl.getError()).toBe(0);
  });

  it('gives a renderbuffer of unsigned integers of a second renderer the integers of the first one', () => {
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.createRenderbuffer(1, 2)).toBe(0);
      expect(b.renderbufferStorage(1, 2, RGBA8UI, 4, 2)).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      expect(b.framebufferAttach(1, 3, COLOR_ATTACHMENT0, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
      b.bindFramebuffer(1, 3);
    };
    const frozen = renderer(3, false);
    made(frozen.b);
    expect(frozen.b.clearBuffer(1, COLOR, 0, CLEAR_UINT, [1, 20, 200, 255], 0, 0)).toBe(0);
    const texels = new Uint8Array(4 * 2 * 4).map((_, at) => [1, 20, 200, 255][at % 4]!);
    expect(frozen.b.renderbufferTexelRead(1, 2, 4, 2, RGBA_INTEGER, UNSIGNED_BYTE)).toBe(0);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // upload the texels into a texture and blit it into the renderbuffer.
    const { b, gl } = renderer(3, false);
    made(b);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 5, TEXTURE_2D, 0, RGBA8UI, 4, 2, RGBA_INTEGER, UNSIGNED_BYTE, texels)).toBe(0);
    expect(b.createFramebuffer(1, 6)).toBe(0);
    expect(b.framebufferAttach(1, 6, COLOR_ATTACHMENT0, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    expect(b.blitFramebuffer(1, 6, 3, 0, 0, 4, 2, 0, 0, 4, 2, COLOR_BIT, NEAREST, 0, 0, 0, 0, 0)).toBe(0);
    expect(b.renderbufferTexelRead(1, 2, 4, 2, RGBA_INTEGER, UNSIGNED_BYTE)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(gl.getError()).toBe(0);
  });

  it('gives a multisampled renderbuffer of a second renderer the resolve of the color of the first one', () => {
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.createRenderbuffer(1, 2)).toBe(0);
      expect(b.renderbufferStorageMultisample(1, 2, 4, RGB565, 4, 2)).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      expect(b.framebufferAttach(1, 3, COLOR_ATTACHMENT0, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    };
    const frozen = renderer(3, false);
    made(frozen.b);
    frozen.b.bindFramebuffer(1, 3);
    frozen.b.clearColor(1, 0, 1, 0, 1);
    expect(frozen.b.clear(1, COLOR_BIT)).toBe(0);
    paint(frozen.b, [1, 0, 0, 1], [0, 0, 1, 1]);
    const [left, rest, corner] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
    const drawn = [left, left, rest, corner, left, left, rest, rest].flat();
    // WebGL 2 reads no multisampled image: the read goes through a resolve.
    expect(frozen.b.renderbufferRead(1, 2, 4, 2, RGB565, 4)).toBe(0);
    expect(frozen.b.renderbufferRead(1, 2, 4, 2, RGB565, 4), 'a read leaves the renderbuffer as it was').toBe(drawn.length);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([drawn, drawn]);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // give each sample of a pixel its texel: no blit writes the samples.
    const { b, gl } = renderer(3, false);
    made(b);
    expect(b.framebufferColor(1, 3, 4, 2, new Uint8Array(drawn))).toBe(0);
    expect(b.renderbufferRead(1, 2, 4, 2, RGB565, 4)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([drawn]);
    expect(b.framebufferColor(1, 9, 4, 2, new Uint8Array(drawn)), 'no such framebuffer').toBe(-ENOENT);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['16 bits of depth', DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT, [[0x00, 0x40], [0xff, 0xff]]],
    ['24 bits of depth and 8 of stencil', DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8,
      [[0xa5, 0x00, 0x00, 0x40], [0x0f, 0xff, 0xff, 0xff]]],
  ])('gives a multisampled renderbuffer of %s of a second renderer a texel for each pixel', (_name, internal, format, type, [most, corner]) => {
    const stencil = format === DEPTH_STENCIL;
    const points = stencil ? [DEPTH_ATTACHMENT, STENCIL_ATTACHMENT] : [DEPTH_ATTACHMENT];
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.createRenderbuffer(1, 2)).toBe(0);
      expect(b.renderbufferStorageMultisample(1, 2, 4, internal, 4, 2)).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      for (const point of points) expect(b.framebufferAttach(1, 3, point, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    };
    const frozen = renderer(3, false);
    made(frozen.b);
    frozen.b.bindFramebuffer(1, 3);
    for (const [rect, depth, index] of [[[0, 0, 4, 2], 0.25, 0xa5], [[3, 0, 1, 1], 1, 0x0f]] as const) {
      frozen.b.setEnabled(1, SCISSOR_TEST, true);
      frozen.b.scissor(1, ...rect);
      frozen.b.clearDepth(1, depth);
      frozen.b.clearStencil(1, index);
      expect(frozen.b.clear(1, stencil ? DEPTH_BIT | STENCIL_BIT : DEPTH_BIT)).toBe(0);
    }
    const texels = [most, most, most, corner, most, most, most, most].flat();
    expect(frozen.b.renderbufferDepthRead(1, 2, 4, 2, internal, format, type, 4)).toBe(0);
    expect(frozen.b.renderbufferDepthRead(1, 2, 4, 2, internal, format, type, 4), 'a read leaves the renderbuffer as it was')
      .toBe(texels.length);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([texels, texels]);
    expect(frozen.gl.getError()).toBe(0);
    // The executor splits the texels of the checkpoint, and the renderer
    // draws the depth and the stencil into every sample: the top row, then
    // the bottom row, as the executor gives the rows of a large storage.
    const { b, gl } = renderer(3, false);
    made(b);
    const indices = (row: number[]) => (stencil ? Uint8Array.from(row) : null);
    expect(b.framebufferDepthStencil(1, 3, 0, 1, 4, 1, Float32Array.of(0.25, 0.25, 0.25, 0.25), indices([0xa5, 0xa5, 0xa5, 0xa5])))
      .toBe(0);
    expect(b.framebufferDepthStencil(1, 3, 0, 0, 4, 1, Float32Array.of(0.25, 0.25, 0.25, 1), indices([0xa5, 0xa5, 0xa5, 0x0f])))
      .toBe(0);
    expect(b.renderbufferDepthRead(1, 2, 4, 2, internal, format, type, 4)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([texels]);
    expect(b.framebufferDepthStencil(1, 3, 0, 0, 4, 1, Float32Array.of(0), null), 'a depth for each pixel').toBe(-EINVAL);
    expect(b.framebufferDepthStencil(1, 9, 0, 0, 1, 1, Float32Array.of(0), null), 'no such framebuffer').toBe(-ENOENT);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['one sample', 0],
    ['4 samples', 4],
  ])('gives a renderbuffer of stencil alone with %s of a second renderer the stencil of the first one', (_name, samples) => {
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.createRenderbuffer(1, 2)).toBe(0);
      const stored = samples
        ? b.renderbufferStorageMultisample(1, 2, samples, STENCIL_INDEX8, 4, 2)
        : b.renderbufferStorage(1, 2, STENCIL_INDEX8, 4, 2);
      expect(stored).toBe(0);
      expect(b.createFramebuffer(1, 3)).toBe(0);
      expect(b.framebufferAttach(1, 3, STENCIL_ATTACHMENT, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    };
    const frozen = renderer(3, false);
    made(frozen.b);
    frozen.b.bindFramebuffer(1, 3);
    for (const [rect, index] of [[[0, 0, 4, 2], 0xa5], [[3, 0, 1, 1], 0x0f]] as const) {
      frozen.b.setEnabled(1, SCISSOR_TEST, true);
      frozen.b.scissor(1, ...rect);
      frozen.b.clearStencil(1, index);
      expect(frozen.b.clear(1, STENCIL_BIT)).toBe(0);
    }
    const texels = [0xa5, 0xa5, 0xa5, 0x0f, 0xa5, 0xa5, 0xa5, 0xa5];
    expect(frozen.b.renderbufferDepthRead(1, 2, 4, 2, STENCIL_INDEX8, STENCIL_INDEX, UNSIGNED_BYTE, samples)).toBe(0);
    expect(frozen.b.renderbufferDepthRead(1, 2, 4, 2, STENCIL_INDEX8, STENCIL_INDEX, UNSIGNED_BYTE, samples), 'a read leaves the renderbuffer as it was')
      .toBe(texels.length);
    expect(frozen.b.kept().map(run => Array.from(run))).toEqual([texels, texels]);
    expect(frozen.gl.getError()).toBe(0);
    // No texture has stencil alone, so no blit brings the texels of the
    // checkpoint: the renderer draws them into every sample.
    const { b, gl } = renderer(3, false);
    made(b);
    expect(b.framebufferDepthStencil(1, 3, 0, 0, 4, 2, null, Uint8Array.from(texels))).toBe(0);
    expect(b.renderbufferDepthRead(1, 2, 4, 2, STENCIL_INDEX8, STENCIL_INDEX, UNSIGNED_BYTE, samples)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([texels]);
    expect(b.framebufferDepthStencil(1, 3, 0, 0, 4, 1, null, Uint8Array.of(0)), 'a stencil index for each pixel').toBe(-EINVAL);
    expect(gl.getError()).toBe(0);
  });

  it('writes stencil alone into a renderbuffer of depth and stencil, and leaves its depth', () => {
    const { b, gl } = renderer(3, false);
    expect(b.createRenderbuffer(1, 2)).toBe(0);
    expect(b.renderbufferStorage(1, 2, DEPTH24_STENCIL8, 4, 2)).toBe(0);
    expect(b.createFramebuffer(1, 3)).toBe(0);
    for (const point of [DEPTH_ATTACHMENT, STENCIL_ATTACHMENT]) {
      expect(b.framebufferAttach(1, 3, point, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    }
    b.bindFramebuffer(1, 3);
    b.clearDepth(1, 0.25);
    expect(b.clear(1, DEPTH_BIT | STENCIL_BIT)).toBe(0);
    expect(b.framebufferDepthStencil(1, 3, 0, 0, 4, 2, null, new Uint8Array(8).fill(0xa5))).toBe(0);
    expect(b.renderbufferDepthRead(1, 2, 4, 2, DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8, 0)).toBe(0);
    expect(Array.from(b.kept()[0]!)).toEqual(Array.from({ length: 8 }, () => [0xa5, 0x00, 0x00, 0x40]).flat());
    expect(gl.getError()).toBe(0);
  });

  it('gives a multisampled window of a second renderer a texel for each pixel, and leaves its color BO', () => {
    const made = (b: ReturnType<typeof renderer>['b']) => {
      expect(b.boCreate(4, 4, 2, false)).toBe(0);
      expect(b.surfaceBo(1, 5, 3, 4, 2, false, 24, 8, 4)).toBe(0);
      expect(b.surfaceColor(1, 5, 4)).toBe(0);
      b.bindSurface(1, 5);
    };
    const depthRead = (b: ReturnType<typeof renderer>['b']) =>
      b.surfaceDepthRead(1, 5, 4, 2, DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8, 4);
    const frozen = renderer(3, false);
    made(frozen.b);
    frozen.b.clearColor(1, 0, 1, 0, 1);
    frozen.b.clearDepth(1, 0.25);
    frozen.b.clearStencil(1, 0xa5);
    expect(frozen.b.clear(1, COLOR_BIT | DEPTH_BIT | STENCIL_BIT)).toBe(0);
    paint(frozen.b, [1, 0, 0, 1], [0, 0, 1, 0.5]);
    const [left, rest, corner] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 128]];
    const drawn = [left, left, rest, corner, left, left, rest, rest].flat();
    const blank = new Array(4 * 2 * 4).fill(0);
    // The draws went to the samples: a read of the window gives its color
    // BO, which no resolve has written.
    expect(frozen.read()).toEqual(blank);
    expect(frozen.b.surfaceSamplesRead(1, 5, 4, 2)).toBe(0);
    expect(depthRead(frozen.b)).toBe(drawn.length);
    const [color, texels] = frozen.b.kept();
    expect(Array.from(color!)).toEqual(drawn);
    expect(new Set(new Uint32Array(texels!.slice().buffer))).toEqual(new Set([0x400000a5]));
    expect(frozen.read(), 'a read for a checkpoint leaves the color BO as it was').toEqual(blank);
    expect(frozen.b.surfaceSamplesRead(1, 9, 4, 2), 'no such surface').toBe(-ENOENT);
    frozen.window();
    expect(frozen.b.surfaceSamplesRead(1, 1, 4, 2), 'a window with one sample').toBe(-ENOENT);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // give the texels to the samples of the bound window.
    const { b, read, gl } = renderer(3, false);
    made(b);
    expect(b.framebufferColor(1, 0, 4, 2, color!)).toBe(0);
    expect(b.framebufferDepthStencil(1, 0, 0, 0, 4, 2, new Float32Array(8).fill(0.25), new Uint8Array(8).fill(0xa5))).toBe(0);
    expect(read()).toEqual(blank);
    expect(b.surfaceSamplesRead(1, 5, 4, 2)).toBe(0);
    expect(depthRead(b)).toBe(drawn.length);
    expect(b.kept()).toEqual([color, texels]);
    expect(b.surfaceResolve(1, 5)).toBe(0);
    expect(read(), 'a resolve gives the color BO the samples').toEqual(drawn);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['a pbuffer', false],
    ['a window', true],
  ])('gives %s of a second renderer the depth and stencil of the first one', (_name, window) => {
    const made = (b: ReturnType<typeof renderer>['b']) => {
      if (window) {
        expect(b.boCreate(4, 4, 2, false)).toBe(0);
        expect(b.surfaceBo(1, 5, 3, 4, 2, false, 24, 8, 0)).toBe(0);
        expect(b.surfaceColor(1, 5, 4)).toBe(0);
      } else {
        expect(b.createSurface(1, 5, 4, 2, 24, 8, false)).toBe(0);
      }
      b.bindSurface(1, 5);
    };
    const read = (b: ReturnType<typeof renderer>['b']) =>
      b.surfaceDepthRead(1, 5, 4, 2, DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8, 0);
    const frozen = renderer(3, false);
    made(frozen.b);
    for (const [rect, depth, index] of [[[0, 0, 4, 2], 0.25, 0xa5], [[3, 0, 1, 1], 1, 0x0f]] as const) {
      frozen.b.setEnabled(1, SCISSOR_TEST, true);
      frozen.b.scissor(1, ...rect);
      frozen.b.clearDepth(1, depth);
      frozen.b.clearStencil(1, index);
      expect(frozen.b.clear(1, DEPTH_BIT | STENCIL_BIT)).toBe(0);
    }
    expect(read(frozen.b)).toBe(0);
    const texels = frozen.b.kept()[0]!;
    expect(new Set(new Uint32Array(texels.slice().buffer))).toEqual(new Set([0x400000a5, 0xffffff0f]));
    expect(read(frozen.b), 'a read leaves the surface as it was').toBe(texels.length);
    expect(frozen.b.kept()[1]).toEqual(texels);
    expect(frozen.b.surfaceDepthRead(1, 9, 4, 2, DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8, 0), 'no such surface')
      .toBe(-ENOENT);
    expect(frozen.gl.getError()).toBe(0);
    // The streams of the checkpoint (crates/gpu-executor/src/carry.rs)
    // upload the texels into a texture and blit it into the bound surface.
    const { b, gl } = renderer(3, false);
    made(b);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 5, TEXTURE_2D, 0, DEPTH24_STENCIL8, 4, 2, DEPTH_STENCIL, UNSIGNED_INT_24_8, texels)).toBe(0);
    expect(b.createFramebuffer(1, 6)).toBe(0);
    for (const point of [DEPTH_ATTACHMENT, STENCIL_ATTACHMENT]) {
      expect(b.framebufferAttach(1, 6, point, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    }
    expect(b.blitFramebuffer(1, 6, 0, 0, 0, 4, 2, 0, 0, 4, 2, DEPTH_BIT | STENCIL_BIT, NEAREST, 0, 0, 0, 0, 0)).toBe(0);
    expect(read(b)).toBe(0);
    expect(b.kept()).toEqual([texels]);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['other data', 0],
    ['elements', 1],
  ])('reads the store of a buffer of %s into snapshot bytes', (_name, twin) => {
    const { b, gl, lose } = renderer(3, false);
    const store = [1, 2, 3, 4, 5];
    expect(b.createBuffer(1, 2, twin)).toBe(0);
    expect(b.bufferData(1, 2, twin, store.length, STATIC_DRAW, new Uint8Array(store))).toBe(0);
    expect(b.storeRead(1, 2, twin, store.length)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([store]);
    expect(b.storeRead(1, 2, 1 - twin, store.length), 'no such twin').toBe(-ENOENT);
    expect(gl.getError()).toBe(0);
    lose();
    expect(b.storeRead(1, 2, twin, store.length), 'a lost renderer holds no store').toBe(-EIO);
  });

  it('reads the texels of each image of a texture into snapshot bytes', () => {
    const { b, gl, lose } = renderer(3, false);
    const images = [[1, 2, 3, 4, 5, 6, 7, 8], [9, 10, 11, 12]];
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureParam(1, 2, TEXTURE_BASE_LEVEL, 1)).toBe(0);
    for (const [level, texels] of images.entries()) {
      const width = texels.length / 4;
      expect(b.textureImage(1, 2, TEXTURE_2D, level, RGBA, width, 1, RGBA, UNSIGNED_BYTE, new Uint8Array(texels))).toBe(0);
      expect(b.textureRead(1, 2, TEXTURE_2D, level, 0, width, 1, RGBA, UNSIGNED_BYTE)).toBe(level * 8);
    }
    expect(b.kept().map(run => Array.from(run))).toEqual(images);
    expect(b.textureRead(1, 9, TEXTURE_2D, 0, 0, 2, 1, RGBA, UNSIGNED_BYTE), 'no such texture').toBe(-ENOENT);
    expect(gl.getError()).toBe(0);
    lose();
    expect(b.textureRead(1, 2, TEXTURE_2D, 0, 0, 2, 1, RGBA, UNSIGNED_BYTE), 'a lost renderer holds no texels').toBe(-EIO);
  });

  it('reads the texels of each image of a storage into snapshot bytes', () => {
    const { b, gl } = renderer(3, false);
    const images = [[1, 2, 3, 4, 5, 6, 7, 8], [9, 10, 11, 12]];
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.texStorage(1, 2, TEXTURE_2D, images.length, RGBA8, 2, 1, 1)).toBe(0);
    for (const [level, texels] of images.entries()) {
      const width = texels.length / 4;
      expect(b.textureSubImage(1, 2, TEXTURE_2D, level, 0, 0, width, 1, RGBA, UNSIGNED_BYTE, new Uint8Array(texels))).toBe(0);
      expect(b.textureRead(1, 2, TEXTURE_2D, level, 0, width, 1, RGBA, UNSIGNED_BYTE)).toBe(level * 8);
    }
    expect(b.kept().map(run => Array.from(run))).toEqual(images);
    expect(gl.getError()).toBe(0);
  });

  it('reads the texels of each face of a cube map into snapshot bytes', () => {
    const { b, gl } = renderer(3, false);
    const faces = [0, 1, 2, 3, 4, 5].map(face => [face, 2, 3, 4]);
    expect(b.createTexture(1, 2, TEXTURE_CUBE_MAP)).toBe(0);
    for (const [face, texel] of faces.entries()) {
      const target = CUBE_MAP_POSITIVE_X + face;
      expect(b.textureImage(1, 2, target, 0, RGBA, 1, 1, RGBA, UNSIGNED_BYTE, new Uint8Array(texel))).toBe(0);
    }
    for (const face of faces.keys()) {
      expect(b.textureRead(1, 2, CUBE_MAP_POSITIVE_X + face, 0, 0, 1, 1, RGBA, UNSIGNED_BYTE)).toBe(face * 4);
    }
    expect(b.kept().map(run => Array.from(run))).toEqual(faces);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['a 3D texture', TEXTURE_3D],
    ['a 2D array texture', TEXTURE_2D_ARRAY],
  ])('reads the texels of each layer of %s into snapshot bytes', (_name, target) => {
    const { b, gl } = renderer(3, false);
    const layers = [[1, 2, 3, 4, 5, 6], [7, 8, 9, 10, 11, 12], [13, 14, 15, 16, 17, 18]];
    expect(b.createTexture(1, 2, target)).toBe(0);
    expect(b.texImage3D(1, 2, target, 0, RGB8, 2, 1, 3, RGB, UNSIGNED_BYTE, new Uint8Array(layers.flat()))).toBe(0);
    for (const layer of layers.keys()) {
      expect(b.textureRead(1, 2, target, 0, layer, 2, 1, RGB, UNSIGNED_BYTE)).toBe(layer * 6);
    }
    expect(b.kept().map(run => Array.from(run))).toEqual(layers);
    expect(gl.getError()).toBe(0);
  });

  it('reads the texels of an image of RGB bytes into snapshot bytes as tight rows', () => {
    const { b, gl } = renderer(3, false);
    const texels = [1, 2, 3, 4, 5, 6];
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 2, TEXTURE_2D, 0, RGB, 2, 1, RGB, UNSIGNED_BYTE, new Uint8Array(texels))).toBe(0);
    expect(b.textureRead(1, 2, TEXTURE_2D, 0, 0, 2, 1, RGB, UNSIGNED_BYTE)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([texels]);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['RGB of 5-6-5 shorts', RGB, RGB, SHORT_5_6_5, [0x34, 0x12, 0xcd, 0xab]],
    ['RGBA of 4-4-4-4 shorts', RGBA, RGBA, SHORT_4_4_4_4, [0x34, 0x12, 0xcd, 0xab]],
    ['RGBA of 5-5-5-1 shorts', RGBA, RGBA, SHORT_5_5_5_1, [0x34, 0x12, 0xcd, 0xab]],
    ['red bytes', R8, RED, UNSIGNED_BYTE, [7, 9]],
    ['red-green bytes', RG8, RG, UNSIGNED_BYTE, [1, 2, 3, 4]],
    ['luminance bytes', LUMINANCE, LUMINANCE, UNSIGNED_BYTE, [7, 9]],
    ['alpha bytes', ALPHA, ALPHA, UNSIGNED_BYTE, [7, 9]],
    ['luminance-alpha bytes', LUMINANCE_ALPHA, LUMINANCE_ALPHA, UNSIGNED_BYTE, [1, 2, 3, 4]],
  ])('reads the texels of an image of %s into snapshot bytes as it took them', (_name, internal, format, type, texels) => {
    const { b, gl } = renderer(3, false);
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 2, TEXTURE_2D, 0, internal, 2, 1, format, type, new Uint8Array(texels))).toBe(0);
    expect(b.textureRead(1, 2, TEXTURE_2D, 0, 0, 2, 1, format, type)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([texels]);
    expect(gl.getError()).toBe(0);
  });

  it('reads the texels of an image of RGBA half floats into snapshot bytes as it took them', () => {
    const { b, gl } = renderer(3, false);
    const texels = new Uint8Array(16), view = new DataView(texels.buffer);
    [0.2, 0.4, 0.6, 1, -1, 0.5, 65504, 0].forEach((value, at) => view.setFloat16(at * 2, value, true));
    // The executor enables the extension when it starts: WebGL 2 reads an
    // image of floats only with it.
    expect(b.extension('EXT_color_buffer_float')).toBe(true);
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 2, TEXTURE_2D, 0, RGBA16F, 2, 1, RGBA, HALF_FLOAT, texels)).toBe(0);
    expect(b.textureRead(1, 2, TEXTURE_2D, 0, 0, 2, 1, RGBA, HALF_FLOAT_OES)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(gl.getError()).toBe(0);
  });

  it.each([
    ['RGBA', RGBA32F, RGBA, [0.25, 100000.5, -3, 1, 0, 0.5, 1e30, 0]],
    ['red', R32F, RED, [100000.5, -3]],
  ])('reads the texels of an image of %s floats into snapshot bytes as it took them', (_name, internal, format, floats) => {
    const { b, gl } = renderer(3, false);
    const texels = new Uint8Array(Float32Array.from(floats).buffer);
    expect(b.extension('EXT_color_buffer_float')).toBe(true);
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 2, TEXTURE_2D, 0, internal, 2, 1, format, FLOAT, texels)).toBe(0);
    expect(b.textureRead(1, 2, TEXTURE_2D, 0, 0, 2, 1, format, FLOAT)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(gl.getError()).toBe(0);
  });

  const words = [(1 | 1023 << 10 | 512 << 20 | 3 << 30) >>> 0, 0x12345678];
  it.each([
    ['unsigned bytes of RGBA', RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE, Uint8Array.of(1, 20, 200, 255, 0, 7, 9, 128)],
    ['signed shorts of RGBA', RGBA16I, RGBA_INTEGER, SHORT, Int16Array.of(-1, 2, -32768, 32767, 0, 1, -2, 3)],
    ['unsigned words of red and green', RG32UI, RG_INTEGER, UNSIGNED_INT, Uint32Array.of(0xffffffff, 1, 0x80000000, 7)],
    ['signed bytes of red', R8I, RED_INTEGER, BYTE, Int8Array.of(-1, 127)],
    ['RGB10_A2UI', RGB10_A2UI, RGBA_INTEGER, UNSIGNED_INT_2_10_10_10_REV, Uint32Array.from(words)],
    ['RGB10_A2', RGB10_A2, RGBA, UNSIGNED_INT_2_10_10_10_REV, Uint32Array.from(words)],
    ['SRGB8_ALPHA8', SRGB8_ALPHA8, RGBA, UNSIGNED_BYTE, Uint8Array.of(1, 2, 3, 4, 5, 6, 7, 8)],
  ])('reads the texels of an image of %s into snapshot bytes as it took them', (_name, internal, format, type, values) => {
    const { b, gl } = renderer(3, false);
    const texels = new Uint8Array(values.buffer);
    expect(b.createTexture(1, 2, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 2, TEXTURE_2D, 0, internal, 2, 1, format, type, texels)).toBe(0);
    expect(b.textureRead(1, 2, TEXTURE_2D, 0, 0, 2, 1, format, type)).toBe(0);
    expect(b.kept().map(run => Array.from(run))).toEqual([Array.from(texels)]);
    expect(gl.getError()).toBe(0);
  });

  it('refuses contents that its snapshot bytes do not hold', () => {
    const frozen = renderer(3, false);
    expect(frozen.b.boRead(3, 4, 2)).toBe(0);
    const copy = renderer(3, false, frozen.b.kept());
    expect(copy.b.boFill(3, 4, 2, false, 1)).toBe(-EINVAL);
    copy.b.snapshotRelease();
    expect(copy.b.boFill(3, 4, 2, false, 0), 'the shell let the bytes go').toBe(-EINVAL);
    expect(renderer(3, false).b.boFill(3, 4, 2, false, 0), 'a renderer started without a snapshot').toBe(-EINVAL);
  });
});
