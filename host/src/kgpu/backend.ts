/**
 * The platform renderer a GPU worker drives on the Rust executor's behalf.
 *
 * Ownership: the executor (crates/gpu-executor) decides what runs; a backend
 * only performs it on one platform (WebGL 2, or nothing). The GPU worker
 * adapts a backend to the executor's `kgpu_backend` imports, including the
 * copy of read-back pixels into the memory group's backing, so a backend
 * never sees a guest address, an extent or executor memory.
 *
 * Status-returning calls answer 0 or a negative errno, as the imports do.
 */
import { ERRNO } from "../generated/abi.ts";

export interface KgpuBackend {
  /** Accept a context, which holds no surface yet. */
  createContext(context: number): number;
  /** Release a context and every surface it still holds. */
  destroyContext(context: number): void;
  /** Allocate a `width`x`height` RGBA8 surface named `surface` (nonzero,
   * unique within its context) in the context, with `depthBits` of depth
   * and `stencilBits` of stencil buffer: 0/0, 24/0 or 24/8. */
  createSurface(context: number, surface: number, width: number, height: number, depthBits: number, stencilBits: number): number;
  /** Release one surface; if it was bound, none is bound. */
  destroySurface(context: number, surface: number): void;
  /** Make `surface` the target of later clears and reads; 0 = none. */
  bindSurface(context: number, surface: number): void;
  viewport(context: number, x: number, y: number, w: number, h: number): void;
  clearColor(context: number, r: number, g: number, b: number, a: number): void;
  /** The rest of the context's clear-time state, one field per call (the
   * executor's `SetState`); booleans arrive as 0 or 1. Each persists until
   * changed and applies to the context's later clears. */
  scissor(context: number, x: number, y: number, w: number, h: number): void;
  /** `cap` is SCISSOR_TEST (0x0c11) or DITHER (0x0bd0). */
  setEnabled(context: number, cap: number, on: number): void;
  colorMask(context: number, r: number, g: number, b: number, a: number): void;
  depthMask(context: number, on: number): void;
  stencilMask(context: number, front: number, back: number): void;
  clearDepth(context: number, depth: number): void;
  clearStencil(context: number, stencil: number): void;
  /** Clear the bound surface's buffers in `mask` under the context's state. */
  clear(context: number, mask: number): void;
  /** Read `w`x`h` RGBA8 pixels of the context's bound surface into `out`
   * (`w*h*4` bytes, rows bottom to top as GL reads them). */
  readPixels(context: number, x: number, y: number, w: number, h: number, out: Uint8Array): number;
  /** Create texture `texture` of `target` (TEXTURE_2D 0x0de1 or
   * TEXTURE_CUBE_MAP 0x8513) in the context, with no images and GL's
   * initial parameters. */
  createTexture(context: number, texture: number, target: number): number;
  destroyTexture(context: number, texture: number): void;
  /** Specify an image of `face` (TEXTURE_2D or a cube face) from tight-row
   * `pixels`, bottom row first, or with unspecified contents for null. The
   * executor has checked every argument against GLES 2.0 and WebGL 2. */
  textureImage(context: number, texture: number, face: number, level: number, internalformat: number,
    width: number, height: number, format: number, type: number, pixels: Uint8Array | null): number;
  /** Replace a region of an image from tight-row `pixels`. */
  textureSubImage(context: number, texture: number, face: number, level: number, x: number, y: number,
    width: number, height: number, format: number, type: number, pixels: Uint8Array): number;
  /** Specify an image from the bound surface's color buffer. */
  textureCopy(context: number, texture: number, face: number, level: number, internalformat: number,
    x: number, y: number, width: number, height: number): number;
  /** Replace a region of an image from the bound surface's color buffer. */
  textureCopySub(context: number, texture: number, face: number, level: number, xoffset: number, yoffset: number,
    x: number, y: number, width: number, height: number): number;
  /** Set MIN_FILTER, MAG_FILTER, WRAP_S or WRAP_T to a legal value. */
  textureParam(context: number, texture: number, pname: number, value: number): number;
  generateMipmap(context: number, texture: number): number;
  /** Create buffer `buffer` in the context with an empty store. */
  createBuffer(context: number, buffer: number): number;
  destroyBuffer(context: number, buffer: number): void;
  /** Replace a buffer's store with `size` bytes of `data`, or zero-filled
   * for null, and `usage` (STREAM_DRAW, STATIC_DRAW or DYNAMIC_DRAW). */
  bufferData(context: number, buffer: number, size: number, usage: number, data: Uint8Array | null): number;
  /** Replace the bytes at `offset` of a buffer's store with `data`. */
  bufferSubData(context: number, buffer: number, offset: number, data: Uint8Array): number;
  /** The renderer itself is gone (for WebGL, the context was lost). */
  isLost(): boolean;
  /** Component `index` of the renderer's `getParameter(pname)`, or NaN.
   * The executor compares these with the limits the guest driver reports. */
  getParameter(pname: number, index: number): number;
}

// Errno values come from the generated ABI, as the executor's do.
export const { ENODEV, EIO, EEXIST, ENOENT, EINVAL, EFAULT, ENOMEM } = ERRNO;
