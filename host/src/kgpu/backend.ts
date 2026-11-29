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
  /** Clear the bound target's buffers in `mask` under the context's state:
   * the bound framebuffer object, else the bound surface. A refusal (a
   * framebuffer object WebGL 2 finds incomplete) answers a negative errno. */
  clear(context: number, mask: number): number;
  /** Read `w`x`h` RGBA8 pixels of the context's bound target into `out`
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
  /** Specify an image from the bound target's color buffer. */
  textureCopy(context: number, texture: number, face: number, level: number, internalformat: number,
    x: number, y: number, width: number, height: number): number;
  /** Replace a region of an image from the bound target's color buffer.
   * The executor calls it only when no component changes size, which
   * WebGL 2 copies as one. */
  textureCopySub(context: number, texture: number, face: number, level: number, xoffset: number, yoffset: number,
    x: number, y: number, width: number, height: number): number;
  /** Replace a region of an RGB or RGBA image from the bound target's color
   * buffer whose component sizes differ from the image's, by a blit into
   * the image (no scissor, mask or dither applies). -ENOTSUP: the image
   * cannot be a blit target and nothing was written; the executor then
   * copies through its own memory (`readPixels`, `textureSubImage`). */
  textureBlitSub(context: number, texture: number, face: number, level: number, xoffset: number, yoffset: number,
    x: number, y: number, width: number, height: number): number;
  /** Set MIN_FILTER, MAG_FILTER, WRAP_S or WRAP_T to a legal value. */
  textureParam(context: number, texture: number, pname: number, value: number): number;
  generateMipmap(context: number, texture: number): number;
  /** Create buffer `buffer`'s `twin` (0: other data, 1: element data;
   * crates/gpu-executor `Twin`, Ruling S15) in the context with an empty
   * store, fixing its WebGL 2 buffer type. An element twin is bound with a
   * vertex array object of the backend's own, so no context's vertex array
   * state changes. The executor decides which twins exist and when. */
  createBuffer(context: number, buffer: number, twin: number): number;
  destroyBuffer(context: number, buffer: number, twin: number): void;
  /** Replace a twin's store with `size` bytes of `data`, or zero-filled for
   * null, and `usage` (STREAM_DRAW, STATIC_DRAW or DYNAMIC_DRAW). */
  bufferData(context: number, buffer: number, twin: number, size: number, usage: number, data: Uint8Array | null): number;
  /** Replace the bytes at `offset` of a twin's store with `data`. */
  bufferSubData(context: number, buffer: number, twin: number, offset: number, data: Uint8Array): number;
  /** Fill the twin opposite `from` with `size` bytes read from `from`'s
   * store (`getBufferSubData`, since WebGL 2 copies nothing between the
   * two types) and `usage`. */
  seedBuffer(context: number, buffer: number, from: number, size: number, usage: number): number;
  /** Fill `out` with the store bytes at `offset` of a twin (the executor
   * checked the region lies inside the store). The worker writes `out`
   * across the guest's destination afterwards. */
  readBuffer(context: number, buffer: number, twin: number, offset: number, out: Uint8Array): number;
  /** Compile `vertex` and `fragment` (GLSL ES 3.00) and link them as
   * program `program` of the context, binding each attribute's
   * [location, name] before the link and resolving each uniform's
   * [location, name] once afterwards (an inactive name resolves to
   * nothing). A refusal returns a negative errno after writing the info
   * log and both sources to the console, for the developer: the guest
   * learns only that its context faulted. */
  createProgram(context: number, program: number, vertex: string, fragment: string,
    attributes: [number, string][], uniforms: [number, string][]): number;
  /** Release a program the context holds and does not use. */
  destroyProgram(context: number, program: number): void;
  /** Make `program` the one the context's draws run; 0: none. */
  useProgram(context: number, program: number): void;
  /** Set `count` elements of one uniform of `program` from the guest
   * driver's `location`, of GL type `type` (kgpu_stream::uni::TYPES), to
   * `values`: 32-bit words, floats' bits for float and matrix types
   * (matrices column-major), integers otherwise. The executor checked the
   * program is live and its table names every location of the run. A
   * location WebGL resolved to nothing (inactive) is ignored; the program
   * GL held is installed again afterwards. Answers 0, or a negative errno
   * if WebGL refused the call, so no error is left pending for another
   * context's call in the GL context all of them share. */
  uniform(context: number, program: number, location: number, type: number, count: number, values: Uint32Array): number;
  /** Make generic attribute `index`'s array in the context's vertex array
   * object read buffer `buffer`'s other-data twin: `size` components of
   * `type`, `normalized` 0 or 1, every `stride` bytes from `offset`. The
   * executor checked the layout against WebGL 2's rules. */
  attribPointer(context: number, index: number, buffer: number, size: number, type: number, normalized: number,
    stride: number, offset: number): number;
  /** Enable (1) or disable (0) one array of the context's vertex array object. */
  attribEnable(context: number, index: number, enabled: number): void;
  /** Set one generic attribute's current value for the context's draws. */
  attribCurrent(context: number, index: number, x: number, y: number, z: number, w: number): void;
  /** Create renderbuffer `renderbuffer` in the context with no storage. */
  createRenderbuffer(context: number, renderbuffer: number): number;
  /** Release one renderbuffer; the executor detached it from every
   * framebuffer object first. */
  destroyRenderbuffer(context: number, renderbuffer: number): void;
  /** Give a renderbuffer `width`x`height` storage of `internalformat`:
   * RGBA4, RGB5_A1, RGB565, DEPTH_COMPONENT16, STENCIL_INDEX8, RGB8 or RGBA8. */
  renderbufferStorage(context: number, renderbuffer: number, internalformat: number, width: number, height: number): number;
  /** Create framebuffer object `framebuffer` with nothing attached. */
  createFramebuffer(context: number, framebuffer: number): number;
  /** Release one framebuffer object; if it is bound, the bound surface is
   * the target again. */
  destroyFramebuffer(context: number, framebuffer: number): void;
  /** Attach renderbuffer `name` (`kind` RENDERBUFFER 0x8d41), texture `name`
   * at `target` level 0 (`kind` TEXTURE 0x1702), or nothing (`kind` 0) to
   * `attachment` (COLOR_ATTACHMENT0, DEPTH_ATTACHMENT or STENCIL_ATTACHMENT)
   * of a framebuffer object. */
  framebufferAttach(context: number, framebuffer: number, attachment: number, kind: number, name: number,
    target: number, level: number): number;
  /** Make a framebuffer object the target of clears, reads and copies; 0
   * makes the bound surface the target again. */
  bindFramebuffer(context: number, framebuffer: number): void;
  /** The renderer itself is gone (for WebGL, the context was lost). */
  isLost(): boolean;
  /** Component `index` of the renderer's `getParameter(pname)`, or NaN.
   * The executor compares these with the limits the guest driver reports. */
  getParameter(pname: number, index: number): number;
}

// Errno values come from the generated ABI, as the executor's do.
export const { ENODEV, EIO, EEXIST, ENOENT, EINVAL, EFAULT, ENOMEM, EPROTO } = ERRNO;
/** The executor's ENOTSUP, which Linux and the generated ABI spell
 * EOPNOTSUPP (95). */
export const ENOTSUP = ERRNO.EOPNOTSUPP;
