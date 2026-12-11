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
 * They report only what fails without asking the GPU (a missing object, an
 * allocation that returned null): WebGL's own refusals stay pending as GL
 * error flags, which the executor drains once per context run through
 * `getError` (ruling G4), so no call pays a synchronous round trip to ask.
 */
import { ERRNO } from "../generated/abi.ts";

export interface KgpuBackend {
  /** Accept a context, which holds no surface yet. */
  createContext(context: number): number;
  /** Release a context and every surface it still holds. */
  destroyContext(context: number): void;
  /** Allocate a `width`x`height` RGBA8 surface (RGB8 if `rgb`, stream
   * version 18) named `surface` (nonzero, unique within its context) in
   * the context, with `depthBits` of depth and `stencilBits` of stencil
   * buffer: 0/0, 24/0 or 24/8. */
  createSurface(context: number, surface: number, width: number, height: number, depthBits: number, stencilBits: number,
    rgb: boolean): number;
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
  /** Clear one buffer of the bound target under the context's clear
   * state, as glClearBuffer: COLOR 0x1800 draw buffer `drawbuffer` with
   * `value`'s words as floats (`kind` 0), ints (1) or unsigned ints (2);
   * DEPTH 0x1801 to `depth`; STENCIL 0x1802 to `stencil`; or
   * DEPTH_STENCIL 0x84f9 to both (stream version 24). */
  clearBuffer(context: number, buffer: number, drawbuffer: number, kind: number, value: number[], depth: number,
    stencil: number): number;
  /** Copy rectangle `src` (x0, y0, x1, y1) of framebuffer object `read`'s
   * read buffer, depth or stencil onto rectangle `dst` of framebuffer
   * object `draw`'s draw buffers, depth or stencil, under the context's
   * scissor alone (glBlitFramebuffer, stream version 24). Framebuffer 0 is
   * the bound surface. The executor checked the record, the names and the
   * mask and filter; the guest driver decided every other rule. `resolve`
   * is the record's `BlitResolve`: width, height and the color, depth and
   * stencil formats, all 0 for a direct blit. Otherwise `read` is
   * multisampled and `src` and `dst` mirror each other: `src` is resolved,
   * unscissored, into single-sampled images of those formats and that size
   * over the same rectangle, and that copy blitted onto `dst`. */
  blitFramebuffer(context: number, read: number, draw: number, src: number[], dst: number[], mask: number,
    filter: number, resolve: number[]): number;
  /** Make the attachments of framebuffer object `framebuffer` (0: the bound
   * surface) that `attachments` names undefined in a rectangle
   * (glInvalidateSubFramebuffer, stream version 24): bit i names
   * COLOR_ATTACHMENT0, DEPTH_ATTACHMENT, STENCIL_ATTACHMENT, then
   * COLOR_ATTACHMENT1 to 3. */
  invalidateFramebuffer(context: number, framebuffer: number, attachments: number, x: number, y: number, w: number,
    h: number): number;
  /** Read `w`x`h` pixels of the context's bound target into `out`, rows
   * bottom to top as GL reads them: RGBA bytes (`type` UNSIGNED_BYTE
   * 0x1401, the default; `w*h*4` bytes) from a fixed-point color buffer,
   * or RGBA floats (FLOAT 0x1406; `w*h*16` bytes) from a floating-point
   * one (stream version 21); or, from stream version 24, RGBA_INTEGER
   * ints (INT 0x1404) or unsigned ints (UNSIGNED_INT 0x1405) from an
   * integer one, or packed RGBA words (UNSIGNED_INT_2_10_10_10_REV
   * 0x8368; `w*h*4` bytes) from an RGB10_A2 one. */
  readPixels(context: number, x: number, y: number, w: number, h: number, out: Uint8Array, type?: number): number;
  /** Create texture `texture` of `target` (TEXTURE_2D 0x0de1,
   * TEXTURE_CUBE_MAP 0x8513, TEXTURE_3D 0x806f or TEXTURE_2D_ARRAY 0x8c1a)
   * in the context, with no images and GL's initial parameters. */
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
  /** Specify image `level` of a 3D or 2D array texture (`target` is its
   * target), `depth` images or layers of `width`x`height`, from `pixels`:
   * every image in turn, each in tight rows bottom row first, or with
   * unspecified contents for null. The executor has checked every
   * argument against ES 3.0 and WebGL 2. */
  texImage3D(context: number, texture: number, target: number, level: number, internalformat: number,
    width: number, height: number, depth: number, format: number, type: number, pixels: Uint8Array | null): number;
  /** Replace a region of a 3D or 2D array image from `pixels`, laid out
   * as `texImage3D`'s. */
  texSubImage3D(context: number, texture: number, target: number, level: number, x: number, y: number, z: number,
    width: number, height: number, depth: number, format: number, type: number, pixels: Uint8Array): number;
  /** Write `depth` and `stencil` (one value each per texel, rows bottom
   * first) into the `width` x `height` rectangle at (`x`, `y`) of image
   * `level` of `target` (a 2D target, a cube face, or a 2D array target,
   * whose layer `layer` it is) of a DEPTH32F_STENCIL8 texture, as an
   * upload of FLOAT_32_UNSIGNED_INT_24_8_REV texels would. WebGL 2 takes
   * no such data, so the backend draws them (`depthStencilByDraw`). The
   * executor split the texels, clamped each depth to [0, 1] and checked the
   * region (`depth_stencil.rs`). -ENOTSUP if the image cannot be attached;
   * nothing is written then. */
  depthStencilSubImage(context: number, texture: number, target: number, level: number, x: number, y: number,
    layer: number, width: number, height: number, depth: Float32Array, stencil: Uint8Array): number;
  /** Replace a region of layer `zoffset` of a 3D or 2D array image from the
   * bound target's color buffer. The executor calls it only when no
   * component changes size and no row reverses, which WebGL 2 copies as
   * one. */
  textureCopySub3D(context: number, texture: number, target: number, level: number, xoffset: number,
    yoffset: number, zoffset: number, x: number, y: number, width: number, height: number): number;
  /** Replace a region of any image (`target` a 2D image, a cube face, or a
   * 3D or 2D array target) from the other-data twin of `buffer`, starting
   * `offset` bytes into its store, laid out with the given row length,
   * image height and alignment (OpenGL ES 3.0's unpack state; 0 means the
   * region's own width or height). The executor has made the twin and
   * checked that the bytes lie inside its store. */
  textureSubImageFromBuffer(context: number, texture: number, target: number, level: number, x: number, y: number,
    z: number, width: number, height: number, depth: number, format: number, type: number, buffer: number,
    offset: number, rowLength: number, imageHeight: number, alignment: number): number;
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
    x: number, y: number, width: number, height: number, flipY: boolean): number;
  /** Set an integer or enum texture parameter (the executor's
   * `tex::PARAMS`, WRAP_R, or OpenGL ES 3.0's BASE_LEVEL, MAX_LEVEL,
   * COMPARE_MODE and COMPARE_FUNC) to a legal value. */
  textureParam(context: number, texture: number, pname: number, value: number): number;
  /** Set a floating-point texture parameter (MIN_LOD or MAX_LOD). */
  textureParamF(context: number, texture: number, pname: number, value: number): number;
  /** Give texture `texture` of `target` (its own target) `levels` levels
   * of sized `internalformat` at once, level 0 `width`x`height` (and
   * `depth` images or layers for a 3D or 2D array texture; 1 otherwise),
   * and make it immutable: WebGL 2's texStorage2D or texStorage3D. The
   * executor has checked the record against ES 3.0.6 §3.8.4. */
  texStorage(context: number, texture: number, target: number, levels: number, internalformat: number,
    width: number, height: number, depth: number): number;
  generateMipmap(context: number, texture: number): number;
  /** Create buffer `buffer`'s `twin` (0: other data, 1: element data;
   * crates/gpu-executor `Twin`, Ruling S15) in the context with an empty
   * store, fixing its WebGL 2 buffer type. An element twin is bound with a
   * vertex array object of the backend's own, so no context's vertex array
   * state changes. The executor decides which twins exist and when. */
  createBuffer(context: number, buffer: number, twin: number): number;
  destroyBuffer(context: number, buffer: number, twin: number): void;
  /** Replace a twin's store with `size` bytes of `data`, or zero-filled for
   * null, and `usage` (one of ES 3.0's nine, which WebGL 2 shares). */
  bufferData(context: number, buffer: number, twin: number, size: number, usage: number, data: Uint8Array | null): number;
  /** Replace the bytes at `offset` of a twin's store with `data`. */
  bufferSubData(context: number, buffer: number, twin: number, offset: number, data: Uint8Array): number;
  /** Fill the twin opposite `from` with `size` bytes read from `from`'s
   * store (`getBufferSubData`, since WebGL 2 copies nothing between the
   * two types) and `usage`: a twin just made, or one whose store `from`'s
   * has overtaken (`readPixelsToBuffer`). */
  seedBuffer(context: number, buffer: number, from: number, size: number, usage: number): number;
  /** Fill `out` with the store bytes at `offset` of a twin (the executor
   * checked the region lies inside the store). The worker writes `out`
   * across the guest's destination afterwards. */
  readBuffer(context: number, buffer: number, twin: number, offset: number, out: Uint8Array): number;
  /** Copy `size` bytes at `readOffset` of buffer `read`'s `twin` to
   * `writeOffset` of buffer `write`'s (`copyBufferSubData`, stream version
   * 24). Both twins exist and are of one type; the executor checked the
   * regions. */
  copyBuffer(context: number, twin: number, read: number, write: number, readOffset: number, writeOffset: number,
    size: number): number;
  /** Read `w`x`h` pixels of the bound target at (`x`, `y`) as `readPixels`
   * does (`type` UNSIGNED_BYTE or FLOAT), in tight rows, into buffer
   * `buffer`'s other-data twin at `offset` (`readPixels` with the twin bound
   * to PIXEL_PACK_BUFFER, stream version 24). The executor made the twin
   * and checked the rows lie inside its store. */
  readPixelsToBuffer(context: number, x: number, y: number, w: number, h: number, type: number, buffer: number,
    offset: number): number;
  /** Compile `vertex` and `fragment` (GLSL ES 3.00) and link them as
   * program `program` of the context, binding each attribute's
   * [location, name] before the link and resolving each uniform's
   * [location, name] once afterwards (an inactive name resolves to
   * nothing). A refusal returns a negative errno after writing the info
   * log and both sources to the console, for the developer: the guest
   * learns only that its context faulted. `varyings`, when given and not
   * empty, are the vertex outputs the program captures in transform
   * feedback, by emitted name in capture order, in buffer `mode`
   * (INTERLEAVED_ATTRIBS or SEPARATE_ATTRIBS), which WebGL 2 must be given
   * before the link; the executor checked both. `blocks`, when given, are
   * the program's uniform blocks by emitted name in the guest driver's
   * block order: block i reads uniform buffer binding point i
   * (`uniformBlockBinding`), and a name WebGL finds no active block for is
   * a refusal. */
  createProgram(context: number, program: number, vertex: string, fragment: string,
    attributes: [number, string][], uniforms: [number, string][], varyings?: string[], mode?: number,
    blocks?: string[]): number;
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
  /** Make uniform buffer binding point `index` read `size` bytes at
   * `offset` of buffer `buffer`'s other-data twin for the context's next
   * draw (`bindBufferRange`); buffer 0: bind nothing there. The executor
   * checked the range and unbinds every point after the draw, so no
   * uniform buffer stays bound where transform feedback could need it.
   * Answers 0, or `-ENOENT` for an unknown context or buffer. */
  uniformBuffer(context: number, index: number, buffer: number, offset: number, size: number): number;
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
  /** Set the context's draw-time state for its later draws
   * (kgpu_stream::DrawState, checked by the executor; the blend factors are
   * already ones WebGL 2 takes). */
  drawState(context: number, state: KgpuDrawState): void;
  /** Make texture unit `unit` sample the context's texture `texture` of
   * `target` (TEXTURE_2D or TEXTURE_CUBE_MAP) in its later draws; 0: a 1x1
   * (0, 0, 0, 1) texture of that target, which an incomplete texture
   * samples as (GLES 2.0.25 §3.8.2). */
  textureBind(context: number, unit: number, target: number, texture: number): void;
  /** Make texture unit `unit` sample a 1x1 texture of `target` of sampler
   * kind `kind` (kgpu_stream::uni::SampleKind: 1 int, 2 uint, 3 shadow) in
   * the context's later draws, as an incomplete texture samples for such a
   * sampler: (0, 0, 0, 1), or 0 for a shadow sampler (ES 3.0.6 §3.9.2.1).
   * WebGL 2 draws a sampler only from a texture of its own kind. The
   * executor chose the kind; the backend only binds it. */
  textureBindBlack(context: number, unit: number, target: number, kind: number): void;
  /** Create sampler object `sampler` in the context with the initial
   * parameters (ES 3.0.6 Table 6.10): WebGL 2's createSampler. The
   * executor has checked the name is nonzero and free. */
  createSampler(context: number, sampler: number): number;
  /** Delete a sampler; a unit that sampled with it samples with its
   * texture's own parameters again. */
  destroySampler(context: number, sampler: number): void;
  /** Set an integer or enum parameter of a sampler (one a sampler object
   * has: the filters, wraps and depth comparison) to a legal value. */
  samplerParam(context: number, sampler: number, pname: number, value: number): number;
  /** Set a floating-point parameter of a sampler (MIN_LOD or MAX_LOD). */
  samplerParamF(context: number, sampler: number, pname: number, value: number): number;
  /** Make texture unit `unit` sample with the context's sampler `sampler`
   * in its later draws, whatever texture it holds; 0: with the texture's
   * own parameters (ES 3.0.6 §3.8.2). The guest driver chose, unit by
   * unit; the backend only binds what it is told. */
  samplerBind(context: number, unit: number, sampler: number): void;
  /** Draw `count` vertices from `first` as `mode` primitives with the
   * context's program, vertex arrays, current values, textures and state
   * into its bound target, applying whatever of that another context's
   * work changed in the GL context they share. A refusal answers a
   * negative errno after writing what WebGL refused to the console. */
  draw(context: number, mode: number, first: number, count: number): number;
  /** As `draw`, of `count` indices of `type` at `offset` of buffer
   * `buffer`'s element twin, which the executor made. */
  drawIndexed(context: number, mode: number, count: number, type: number, buffer: number, offset: number): number;
  /** As `attribPointer`, of integer components the context's draws read
   * as integers (`vertexAttribIPointer`, stream version 24): `type` is a
   * byte, short or int type, signed or unsigned. */
  attribIPointer(context: number, index: number, buffer: number, size: number, type: number, stride: number,
    offset: number): number;
  /** Set one generic attribute's current value to four integers, signed,
   * or unsigned if `unsigned` is 1; `x` to `w` are the 32-bit words'
   * bits as unsigned numbers. */
  attribCurrentI(context: number, index: number, unsigned: number, x: number, y: number, z: number, w: number): void;
  /** Make one array of the context's vertex array object advance once
   * every `divisor` instances (0: once a vertex). */
  attribDivisor(context: number, index: number, divisor: number): void;
  /** As `draw`, `instances` times (`drawArraysInstanced`). */
  drawInstanced(context: number, mode: number, first: number, count: number, instances: number): number;
  /** As `drawIndexed`, `instances` times (`drawElementsInstanced`). */
  drawIndexedInstanced(context: number, mode: number, count: number, type: number, buffer: number, offset: number,
    instances: number): number;
  /** Make transform feedback binding point `index` write `size` bytes at
   * `offset` of buffer `buffer`'s other-data twin (`bindBufferRange`), or
   * with buffer 0 unbind it (`bindBufferBase` of null). The executor binds
   * a draw's points just before `feedbackDraw` and unbinds them after. */
  feedbackRange(context: number, index: number, buffer: number, offset: number, size: number): number;
  /** As `drawInstanced`, capturing the program's transform feedback
   * varyings into the bound points in primitive mode `mode`, under
   * `RASTERIZER_DISCARD` if `discard` is 1: the draw's state is applied,
   * the backend's own scratch buffer bindings are released (WebGL 2 refuses
   * a capture into a buffer bound elsewhere), and the capture begins and
   * ends around the one draw. */
  feedbackDraw(context: number, mode: number, first: number, count: number, instances: number,
    discard: number): number;
  /** Make one array of the context's vertex array object read no buffer
   * and disable it. */
  attribDetach(context: number, index: number): void;
  /** Begin one segment of an occlusion query (stream version 24): a new
   * platform query, named `segment` (unique among the context's live
   * segments), active for `target` (ANY_SAMPLES_PASSED or its
   * _CONSERVATIVE form) until `queryEnd`. The executor begins one only
   * around a context's own draws, never with another of `target` active. */
  queryBegin(context: number, segment: number, target: number): number;
  /** End the active segment of `target`. */
  queryEnd(context: number, target: number): void;
  /** An ended segment's answer: 0 while the platform has none yet (WebGL 2
   * gives one only between tasks, WebGL 2.0 §5.14.12), 1 if no sample
   * passed, 2 if any did, or a negative errno only if the renderer is
   * lost. A segment the backend does not hold is a worker defect and
   * throws. */
  queryResult(context: number, segment: number): number;
  /** Release an ended segment. */
  queryDelete(context: number, segment: number): void;
  /** Create renderbuffer `renderbuffer` in the context with no storage. */
  createRenderbuffer(context: number, renderbuffer: number): number;
  /** Release one renderbuffer; the executor detached it from every
   * framebuffer object first. */
  destroyRenderbuffer(context: number, renderbuffer: number): void;
  /** Give a renderbuffer `width`x`height` storage of `internalformat`:
   * RGBA4, RGB5_A1, RGB565, DEPTH_COMPONENT16, STENCIL_INDEX8, RGB8 or RGBA8. */
  renderbufferStorage(context: number, renderbuffer: number, internalformat: number, width: number, height: number): number;
  /** `renderbufferStorage` with `samples` (1 to 4) samples (stream version
   * 24): a format that is not integer, which the executor checked. */
  renderbufferStorageMultisample(context: number, renderbuffer: number, samples: number, internalformat: number,
    width: number, height: number): number;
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
  /** Attach layer `layer` of level `level` of 3D or 2D-array texture
   * `name`, or nothing (`name` 0), to `attachment` of a framebuffer object
   * (stream version 24). */
  framebufferAttachLayer(context: number, framebuffer: number, attachment: number, name: number, level: number,
    layer: number): number;
  /** Set a framebuffer object's draw buffers (bit i of `draw` draws color
   * attachment i, the rest NONE) and read buffer (`read` a color
   * attachment, or NONE 0) (stream version 24). */
  framebufferBuffers(context: number, framebuffer: number, draw: number, read: number): number;
  /** Make a framebuffer object the target of clears, reads and copies; 0
   * makes the bound surface the target again. */
  bindFramebuffer(context: number, framebuffer: number): void;
  /** The renderer itself is gone (for WebGL, the context was lost). */
  isLost(): boolean;
  /** Component `index` of the renderer's `getParameter(pname)`, or NaN.
   * The executor compares these with the limits the guest driver reports. */
  getParameter(pname: number, index: number): number;
  /** Enable the renderer's WebGL 2 extension `name` (`getExtension`) and
   * answer whether it has it. The executor asks for each of
   * `kgpu_stream::REQUIRED_EXTENSIONS` before a context's first work. */
  extension(name: string): boolean;
  /** A fence after every command issued so far (WebGL 2 `fenceSync`): a
   * positive id, or a negative errno. The executor fences each pump's
   * batch and retires it when the fence signals (protocol 2). */
  fenceInsert(): number;
  /** 1 signaled, 0 pending, or a negative errno only if the renderer is
   * lost: the executor faults every context on one. A fence id the
   * backend never made is a worker defect and throws. WebGL 2 updates a
   * sync's status only between tasks (WebGL 2.0 §5.15). */
  fenceStatus(fence: number): number;
  fenceDelete(fence: number): void;
  /** One pending GL error flag (`getError`), 0 for none. The executor
   * (crates/gpu-executor `drain_errors`) reads flags until 0, at most 16,
   * once per context run and after each call it branches on, and decides
   * what they mean. */
  getError(): number;
  /** Bind nothing (null) at every binding point the backend caches, and
   * make the cache say so (review C1). The executor calls it at the end of
   * every context run, so a bind WebGL refuses in the next run leaves that
   * run's own object or nothing bound, never another context's, and after
   * a failed check the next call binds everything again. */
  releaseBindings(): void;
  /** A context run failed its check (`run_checked(0)`): forget any
   * cached state a refused call may have left naming what GL never took,
   * so it is all applied again (Task 3 review M5). */
  forgetState(): void;
  /** Give kgpu BO `bo` device storage (slice 5 ruling G9): an RGB8
   * texture when `rgbOnly`, else RGBA8, `width` x `height`, zeroed, with
   * texel row 0 the image's top row. 0, or a negative errno. The executor
   * calls it in a device run, so a refusal faults the device. */
  boCreate(bo: number, width: number, height: number, rgbOnly: boolean): number;
  /** Free BO `bo`'s storage, and the window depth and stencil storage it
   * anchors. */
  boDestroy(bo: number): void;
  /** Make `surface` of `context` a window surface (stream version 17): a
   * framebuffer with no color buffer until `surfaceColor`, and the
   * device's depth and stencil storage for (`anchor`, the bits,
   * `samples`), of the anchor's size, made at first use and shared by
   * every surface with that key. With `samples` above 0 (stream version
   * 24) that storage is multisampled and holds the window's color too
   * (RGB8 when `rgbOnly`, else RGBA8), which `surfaceResolve` resolves
   * into the frame. */
  surfaceBo(context: number, surface: number, anchor: number, width: number, height: number, rgbOnly: boolean,
    depthBits: number, stencilBits: number, samples: number): number;
  /** The window surface's color buffer becomes BO `bo`'s texture, or
   * nothing for `bo` = `SURFACE_COLOR_NONE` (stream version 18: after a
   * swap, the window holds no BO the display shows). A multisampled
   * window draws into its samples, and the BO is what it resolves into
   * and what reads and copies of it read. */
  surfaceColor(context: number, surface: number, bo: number): number;
  /** Resolve multisampled window surface `surface`'s color samples into
   * its frame BO (stream version 24): the whole window, rectangle for
   * rectangle, under no scissor or mask. */
  surfaceResolve(context: number, surface: number): number;
  /** Zero BO `bo` (zero on fault, ruling G4): every channel, with every
   * write mask on and no scissor, restoring what GL held after. */
  zeroBo(bo: number): number;
  /** Texture `texture` (2D) of `context` becomes a sibling of BO `bo`:
   * it samples the BO's texture through a sampler object of its own, which
   * holds the texture's parameters. Re-specifying or destroying it ends
   * the relation (the texture gets fresh storage). */
  textureFromBo(context: number, texture: number, bo: number): number;
  /** Renderbuffer `renderbuffer` of `context` becomes a sibling of `bo`:
   * attaching it attaches the BO's texture. */
  renderbufferFromBo(context: number, renderbuffer: number, bo: number): number;
  /** EGLImages of GL objects (stream version 19; the executor's
   * `images.rs` decides every rule). `context`'s object `object` (a
   * texture's image of `face` and `level` for `kind` 1, a renderbuffer for
   * `kind` 2) becomes the storage of device image `key`, described by
   * `width`, `height`, `format` and `type` (a renderbuffer format with
   * type 0). A color renderbuffer's storage moves into a new texture of the
   * same format, its pixels copied, and the renderbuffer becomes a sibling
   * of that texture. The storage lives while the image, the source or any
   * sibling holds it. */
  imageCreate(context: number, key: number, kind: number, object: number, face: number, level: number,
    width: number, height: number, format: number, type: number): number;
  /** Device image `key` lets go of its storage; the source and siblings
   * keep theirs. */
  imageDestroy(key: number): void;
  /** Texture `texture` (2D) of `context` becomes a sibling of image `key`
   * (a 2D level 0, or a moved renderbuffer): it shares the image's texture
   * through a sampler of its own, as a BO's sibling does. */
  textureFromImage(context: number, texture: number, key: number): number;
  /** Renderbuffer `renderbuffer` of `context` becomes a sibling of image
   * `key`: attaching it attaches the image's storage. */
  renderbufferFromImage(context: number, renderbuffer: number, key: number): number;
  /** Image source `texture` of `context` gets fresh storage with its
   * parameters; the old storage stays with the image, and the
   * `textureKeep`s that follow (in the same run) copy from it. */
  textureOrphan(context: number, texture: number): number;
  /** Copy image (`face`, `level`), `width` x `height` of `format`/`type`,
   * into the storage `textureOrphan` just gave `texture`, from its old one,
   * giving it `internalFormat` (the executor spells all three as WebGL 2
   * takes them, as for `textureImage`; stream version 23). */
  textureKeep(context: number, texture: number, face: number, level: number, width: number, height: number,
    internalFormat: number, format: number, type: number): number;
  /** The presenter (slice 5 Task 8b; the executor's `presenter.rs` decides
   * every argument). Upload a CPU scanout's `width` x `height` pixels in
   * tight rows (`pixels`, the type WebGL 2 needs for `type`) as the plane
   * texture, of `internalFormat`, `format` and `type`. */
  scanoutUpload(pixels: ArrayBufferView, internalFormat: number, format: number, type: number, width: number,
    height: number): number;
  /** Upload a CPU cursor: `width` x `height` premultiplied ARGB8888
   * pixels (bytes B, G, R, A), tight rows. */
  cursorUpload(pixels: Uint8Array, width: number, height: number): number;
  /** The gamma LUT, 768 `drm_color_lut` values (red, green, blue), or
   * null for none. */
  gammaUpload(lut: Uint16Array | null): number;
  /** Draw one frame into the display and take it for the sink: 1 if a
   * frame was taken (`takeFrame`), 0 if this backend has nothing to show
   * on, or a negative errno. */
  present(frame: KgpuPresent): number;
  /** The frame the last present took, once: its bitmap (null over the
   * null backend) and size. */
  takeFrame(): KgpuFrame | null;
}

/** One present (`crate::backend::Present`): `source` 0 black, 1 a kgpu BO
 * (`sourceArg` names it), 2 the uploaded CPU plane (`sourceArg` is its
 * shader variant, `crate::scanout::shader`); `cursor` 0 none, 1 the
 * uploaded CPU cursor, 2 a kgpu BO (`cursorBo`). Rectangles are x, y, w,
 * h; `viewport` is in display pixels from the top left. */
export interface KgpuPresent {
  source: number;
  sourceArg: number;
  src: [number, number, number, number];
  mode: [number, number];
  cursor: number;
  cursorBo: number;
  cursorRect: [number, number, number, number];
  gamma: boolean;
  display: [number, number];
  viewport: [number, number, number, number];
}

/** A frame a present took: its bitmap and display size, and where the
 * mode lies in it, as the present (Rust) decided: the CRTC's `mode` (0 x
 * 0 with no mode) shown in `viewport` (x, y, w, h in display pixels from
 * the top left). The page maps pointer input through these (Rust GPU
 * slice 6 Task 4), never re-deriving the letterbox. */
export interface KgpuFrame {
  bitmap: ImageBitmap | null;
  width: number;
  height: number;
  mode: [number, number];
  viewport: [number, number, number, number];
}

/** kgpu_stream::DrawState, field by field (stencil ops are [func, fail,
 * depth fail, depth pass] per face, front first). */
export interface KgpuDrawState {
  flags: number;
  blendEquation: [number, number];
  blendFunc: [number, number, number, number];
  blendColor: [number, number, number, number];
  depthFunc: number;
  depthRange: [number, number];
  stencilRef: number;
  stencilValueMask: number;
  stencilWritemask: number;
  stencilOps: [[number, number, number, number], [number, number, number, number]];
  cullFace: number;
  frontFace: number;
  polygonOffset: [number, number];
  sampleCoverageValue: number;
  lineWidth: number;
}

/** kgpu_stream::draw's FLAG_* bits. */
export const DRAW_FLAGS = {
  BLEND: 1 << 0, DEPTH_TEST: 1 << 1, STENCIL_TEST: 1 << 2, CULL_FACE: 1 << 3, POLYGON_OFFSET_FILL: 1 << 4,
  SAMPLE_ALPHA_TO_COVERAGE: 1 << 5, SAMPLE_COVERAGE: 1 << 6, SAMPLE_COVERAGE_INVERT: 1 << 7,
} as const;

/** A DrawState's 31 wire words (crates/kgpu-stream `DrawState::to_words`). */
export function decodeDrawState(w: Uint32Array): KgpuDrawState {
  const f = new Float32Array(w.buffer, w.byteOffset, w.length);
  return {
    flags: w[0]!, blendEquation: [w[1]!, w[2]!], blendFunc: [w[3]!, w[4]!, w[5]!, w[6]!],
    blendColor: [f[7]!, f[8]!, f[9]!, f[10]!], depthFunc: w[11]!, depthRange: [f[12]!, f[13]!],
    stencilRef: w[14]! | 0, stencilValueMask: w[15]!, stencilWritemask: w[16]!,
    stencilOps: [[w[17]!, w[18]!, w[19]!, w[20]!], [w[21]!, w[22]!, w[23]!, w[24]!]],
    cullFace: w[25]!, frontFace: w[26]!, polygonOffset: [f[27]!, f[28]!], sampleCoverageValue: f[29]!,
    lineWidth: f[30]!,
  };
}

/** `decodeDrawState`'s inverse: the 31 wire words of `d`, written into
 * `w` from word `at`, each float as its exact float32 bits. `f` is a
 * float view of `w`'s words; a caller on a per-draw path passes one it
 * keeps, so nothing is allocated. */
export function encodeDrawState(d: KgpuDrawState, w: Uint32Array, at = 0,
  f = new Float32Array(w.buffer, w.byteOffset, w.length)): void {
  w[at] = d.flags;
  w[at + 1] = d.blendEquation[0]; w[at + 2] = d.blendEquation[1];
  for (let i = 0; i < 4; i++) w[at + 3 + i] = d.blendFunc[i]!;
  for (let i = 0; i < 4; i++) f[at + 7 + i] = d.blendColor[i]!;
  w[at + 11] = d.depthFunc;
  f[at + 12] = d.depthRange[0]; f[at + 13] = d.depthRange[1];
  w[at + 14] = d.stencilRef; w[at + 15] = d.stencilValueMask; w[at + 16] = d.stencilWritemask;
  for (let face = 0; face < 2; face++) {
    for (let i = 0; i < 4; i++) w[at + 17 + face * 4 + i] = d.stencilOps[face]![i]!;
  }
  w[at + 25] = d.cullFace; w[at + 26] = d.frontFace;
  f[at + 27] = d.polygonOffset[0]; f[at + 28] = d.polygonOffset[1];
  f[at + 29] = d.sampleCoverageValue; f[at + 30] = d.lineWidth;
}

/** GLES 2.0's initial draw-time state, as a new kgpu context has it. */
export const INITIAL_DRAW_STATE: KgpuDrawState = {
  flags: 0, blendEquation: [0x8006, 0x8006], blendFunc: [1, 0, 1, 0], blendColor: [0, 0, 0, 0],
  depthFunc: 0x0201, depthRange: [0, 1], stencilRef: 0, stencilValueMask: 0xffffffff, stencilWritemask: 0xffffffff,
  stencilOps: [[0x0207, 0x1e00, 0x1e00, 0x1e00], [0x0207, 0x1e00, 0x1e00, 0x1e00]], cullFace: 0x0405,
  frontFace: 0x0901, polygonOffset: [0, 0], sampleCoverageValue: 1, lineWidth: 1,
};

// Errno values come from the generated ABI, as the executor's do.
export const { ENODEV, EIO, EEXIST, ENOENT, EINVAL, EFAULT, ENOMEM, EPROTO } = ERRNO;
/** The executor's ENOTSUP, which Linux and the generated ABI spell
 * EOPNOTSUPP (95). */
export const ENOTSUP = ERRNO.EOPNOTSUPP;
/** `surfaceColor`'s detach (kgpu_stream::SURFACE_COLOR_NONE, stream
 * version 18). */
export const SURFACE_COLOR_NONE = 0xffff_ffff;
