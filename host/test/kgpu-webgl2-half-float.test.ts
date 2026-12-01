// Half-float images on the kgpu WebGL 2 backend (stream version 21, Rust
// GPU slice 6: GL_OES_texture_half_float, its _linear variant and
// GL_EXT_color_buffer_half_float), over the WebGL 2 double. No executor:
// each case calls the backend as the executor's lowered commands would
// (HALF_FLOAT_OES already spelled HALF_FLOAT, RGBA half sized RGBA16F).
// The double is strict where WebGL 2 is: it renders to RGBA16F only once
// EXT_color_buffer_float is enabled, reads a floating-point buffer only as
// RGBA/FLOAT, and does not clamp its clear.
import { describe, expect, it } from 'vitest';
import { createWebgl2Backend, type KgpuWebgl2Context } from '../src/kgpu/webgl2-backend';
import { createWebGL2Context } from './support/kgpu-webgl2-double';

const TEXTURE_2D = 0x0de1, RGBA = 0x1908, RGB = 0x1907, LUMINANCE = 0x1909;
const HALF_FLOAT = 0x140b, RGBA16F = 0x881a, FLOAT = 0x1406, UNSIGNED_BYTE = 0x1401;
const RENDERBUFFER = 0x8d41, TEXTURE = 0x1702, COLOR_ATTACHMENT0 = 0x8ce0, COLOR_BUFFER_BIT = 0x4000;

function backend() {
  const double = createWebGL2Context() as unknown as KgpuWebgl2Context;
  const gl = double.gl as unknown as { getError(): number };
  const b = createWebgl2Backend(double, () => {});
  expect(b.createContext(1)).toBe(0);
  return { b, gl };
}

/** Half-float bits of `v` (little-endian), as a guest uploads them. */
function halves(values: number[]): Uint8Array {
  const out = new Uint8Array(values.length * 2), view = new DataView(out.buffer);
  values.forEach((v, i) => view.setFloat16(i * 2, v, true));
  return out;
}

describe('kgpu WebGL 2 backend: half-float images', () => {
  it('extension_enables_ext_color_buffer_float', () => {
    const { b } = backend();
    expect(b.extension('EXT_color_buffer_float')).toBe(true);
    expect(b.extension('WEBGL_not_an_extension')).toBe(false);
  });

  it('half_float_textures_upload_as_16_bit_elements', () => {
    const { b, gl } = backend();
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 5, TEXTURE_2D, 0, RGBA16F, 2, 1, RGBA, HALF_FLOAT, halves([1, 2, 3, 4, -1, 0.5, 65504, 0]))).toBe(0);
    expect(b.textureSubImage(1, 5, TEXTURE_2D, 0, 1, 0, 1, 1, RGBA, HALF_FLOAT, halves([9, 8, 7, 6]))).toBe(0);
    expect(gl.getError()).toBe(0);
    // WebGL 2 has no unsized half-float row (ES 3.0.6 Table 3.2), which is
    // why the guest driver sends every half-float image as RGBA.
    for (const format of [RGB, LUMINANCE]) {
      b.textureImage(1, 5, TEXTURE_2D, 1, format, 1, 1, format, HALF_FLOAT, null);
      expect(gl.getError(), String(format)).toBe(0x0502);
    }
  });

  it('rgba16f_renders_clears_unclamped_and_reads_as_floats', () => {
    const { b, gl } = backend();
    expect(b.createRenderbuffer(1, 2)).toBe(0);
    expect(b.renderbufferStorage(1, 2, RGBA16F, 2, 2)).toBe(0);
    expect(b.createFramebuffer(1, 3)).toBe(0);
    expect(b.framebufferAttach(1, 3, COLOR_ATTACHMENT0, RENDERBUFFER, 2, RENDERBUFFER, 0)).toBe(0);
    b.bindFramebuffer(1, 3);
    // Without EXT_color_buffer_float WebGL 2 cannot render to it.
    b.clearColor(1, 2.5, -1, 0.25, 1);
    b.clear(1, COLOR_BUFFER_BIT);
    expect(gl.getError()).toBe(0x0506); // INVALID_FRAMEBUFFER_OPERATION
    expect(b.extension('EXT_color_buffer_float')).toBe(true);
    expect(b.clear(1, COLOR_BUFFER_BIT)).toBe(0);
    expect(gl.getError()).toBe(0);
    const out = new Uint8Array(2 * 2 * 16);
    expect(b.readPixels(1, 0, 0, 2, 2, out, FLOAT)).toBe(0);
    expect(gl.getError()).toBe(0);
    expect(Array.from(new Float32Array(out.buffer).subarray(0, 4))).toEqual([2.5, -1, 0.25, 1]);
    // A floating-point buffer is not readable as bytes.
    expect(b.readPixels(1, 0, 0, 2, 2, new Uint8Array(16), UNSIGNED_BYTE)).toBe(0);
    expect(gl.getError()).toBe(0x0502);
  });

  it('rgba16f_texture_is_a_float_color_attachment', () => {
    const { b, gl } = backend();
    expect(b.extension('EXT_color_buffer_float')).toBe(true);
    expect(b.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(b.textureImage(1, 5, TEXTURE_2D, 0, RGBA16F, 1, 1, RGBA, HALF_FLOAT, null)).toBe(0);
    expect(b.createFramebuffer(1, 3)).toBe(0);
    expect(b.framebufferAttach(1, 3, COLOR_ATTACHMENT0, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    b.bindFramebuffer(1, 3);
    b.clearColor(1, 0.5, 1.5, -2, 3);
    expect(b.clear(1, COLOR_BUFFER_BIT)).toBe(0);
    const out = new Uint8Array(16);
    expect(b.readPixels(1, 0, 0, 1, 1, out, FLOAT)).toBe(0);
    expect(Array.from(new Float32Array(out.buffer))).toEqual([0.5, 1.5, -2, 3]);
    expect(gl.getError()).toBe(0);
  });
});
