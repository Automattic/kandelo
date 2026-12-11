/**
 * The kgpu backend over WebGL 2, for a GPU worker.
 *
 * Ownership: one GPU worker owns one WebGL 2 context (from an
 * `OffscreenCanvas(1, 1)` in browsers, or an embedder's factory on Node) and
 * this backend owns every GL object in it. Each kgpu surface, keyed by
 * `(context, surface)`, is a framebuffer object with an RGBA8 renderbuffer
 * of its size and, for the depth configs, a DEPTH_COMPONENT24 or
 * DEPTH24_STENCIL8 renderbuffer; binding a surface makes it the target of
 * that context's clears and reads. Each kgpu texture, keyed by `(context,
 * texture)`, is a WebGL texture of its target; uploads arrive in tight rows
 * and are made with UNPACK_ALIGNMENT 1, except an upload from a buffer,
 * made with the record's own layout for that call. Each kgpu renderbuffer and
 * framebuffer object is a WebGL one; with a framebuffer object bound it is
 * the target of the context's clears, reads and copies, and otherwise the
 * bound surface is. The 1x1 canvas is never drawn to. A copy between
 * component sizes into an RGB or RGBA image is a blit into that image,
 * attached to one scratch framebuffer for the call (`textureBlitSub`).
 *
 * Each kgpu buffer has up to two WebGL buffers, its twins (Ruling S15): WebGL
 * 2 fixes a buffer's type at its first bind ("Buffer Object Binding") and
 * copies nothing between element and other data, while a GLES 2.0 buffer may
 * hold both. The executor decides which twins exist and when one is seeded
 * from the other; here an other-data twin is bound only to COPY_WRITE_BUFFER,
 * ARRAY_BUFFER, COPY_READ_BUFFER and, for one read or upload,
 * PIXEL_PACK_BUFFER or PIXEL_UNPACK_BUFFER, and
 * an element twin to ELEMENT_ARRAY_BUFFER with this backend's upload vertex
 * array object bound, since that binding is vertex array state, and to
 * COPY_READ_BUFFER. A copy goes between twins of one type. Each kgpu
 * context has one vertex array object, which holds its arrays.
 *
 * Each kgpu program, keyed by `(context, program)`, is a WebGL program the
 * guest driver emitted as GLSL ES 3.00: compiled, bound to its attribute
 * locations and linked at creation, with each uniform the driver names
 * resolved once by its driver location; an upload sets the uniform at one of
 * those locations with the WebGL call of its type, installing the program for
 * the call. A refusal is a guest driver defect;
 * its info log and sources go to the console, since the guest sees only a
 * faulted context.
 *
 * WHY per-context state is kept here: all kgpu contexts share one GL
 * context, whose clear values, viewport, scissor, write masks, dither and
 * framebuffer binding are global, so each kgpu context's values are
 * recorded and applied whenever that context's work runs. Generic attribute
 * current values and the program in use are such GL state too: each context's are kept here, set
 * as they arrive, and must be set again before that context's draws. Nothing a guest
 * can observe is decided here; the executor (crates/gpu-executor) validated
 * every call before making it, including that a surface is bound before a
 * clear or read, and it compares `getParameter` with the limits the guest
 * driver reports.
 *
 * Error checks (slice 5 ruling G4): no call here asks WebGL whether it
 * refused. Each kgpu context's refusals stay pending as GL error flags,
 * which the executor drains once per context run (`getError`), before any
 * other context's work, and after the calls it branches on. A refused bind
 * would leave `held` naming a binding GL never made, so the executor also
 * releases every binding at the end of each run (`releaseBindings`):
 * a refusal can then leave only the run's own object, or nothing, bound.
 * `checkEachCall` (debugging) reads `getError` after every call instead
 * and keeps each flag for the executor's next drain, so only the
 * diagnostic's precision changes.
 *
 * A `webglcontextlost` event makes `isLost()` true for good and calls
 * `onLost` once. The GPU worker treats that as the death of its renderer:
 * it reports itself failed, so the kernel worker terminates it and resets
 * the device (every context lost, no renderer until a restart) instead of
 * leaving a device that claims a renderer it no longer has.
 */
import {
  DRAW_FLAGS, EEXIST, EINVAL, EIO, ENOENT, ENOMEM, ENOTSUP, EPROTO, INITIAL_DRAW_STATE, type KgpuBackend,
  SURFACE_COLOR_NONE,
  type KgpuDrawState, encodeDrawState,
  type KgpuFrame,
} from "./backend.ts";

// WebGL 2 enumerants (the WebGL 2 specification's values), named here so the
// backend does not depend on the context object exposing them.
const GL = {
  UNIFORM_BUFFER: 0x8a11,
  INVALID_INDEX: 0xffffffff,
  RGBA4: 0x8056,
  RGB5_A1: 0x8057,
  RGB565: 0x8d62,
  TEXTURE_BASE_LEVEL: 0x813c,
  TEXTURE_MAX_LEVEL: 0x813d,
  TEXTURE_MAX_LOD: 0x813b,
  FRAMEBUFFER: 0x8d40,
  READ_FRAMEBUFFER: 0x8ca8,
  DRAW_FRAMEBUFFER: 0x8ca9,
  DRAW_FRAMEBUFFER_BINDING: 0x8ca6,
  READ_FRAMEBUFFER_BINDING: 0x8caa,
  COLOR_BUFFER_BIT: 0x4000,
  NEAREST: 0x2600,
  RENDERBUFFER: 0x8d41,
  RGBA8: 0x8058,
  RGB8: 0x8051,
  RGB: 0x1907,
  LINEAR: 0x2601,
  COLOR_ATTACHMENT0: 0x8ce0,
  NONE: 0,
  /** glClearBuffer's buffers (ES 3.0.6 §4.2.3). */
  COLOR: 0x1800,
  DEPTH: 0x1801,
  STENCIL: 0x1802,
  DEPTH_STENCIL: 0x84f9,
  FRAMEBUFFER_COMPLETE: 0x8cd5,
  RGBA: 0x1908,
  UNSIGNED_BYTE: 0x1401,
  SCISSOR_TEST: 0x0c11,
  DITHER: 0x0bd0,
  FRONT: 0x0404,
  BACK: 0x0405,
  DEPTH_COMPONENT24: 0x81a6,
  DEPTH24_STENCIL8: 0x88f0,
  DEPTH_ATTACHMENT: 0x8d00,
  DEPTH_STENCIL_ATTACHMENT: 0x821a,
  STENCIL_ATTACHMENT: 0x8d20,
  PACK_ALIGNMENT: 0x0d05,
  UNPACK_ALIGNMENT: 0x0cf5,
  TEXTURE_2D: 0x0de1,
  TEXTURE_CUBE_MAP: 0x8513,
  TEXTURE_3D: 0x806f,
  TEXTURE_2D_ARRAY: 0x8c1a,
  UNPACK_ROW_LENGTH: 0x0cf2,
  UNPACK_IMAGE_HEIGHT: 0x806e,
  PIXEL_UNPACK_BUFFER: 0x88ec,
  UNSIGNED_SHORT_5_6_5: 0x8363,
  UNSIGNED_SHORT_4_4_4_4: 0x8033,
  UNSIGNED_SHORT_5_5_5_1: 0x8034,
  /** WebGL 2's HALF_FLOAT, as the executor lowers HALF_FLOAT_OES. */
  HALF_FLOAT: 0x140b,
  FLOAT: 0x1406,
  /** OpenGL ES 3.0's other pixel types (ES 3.0.6 Table 3.4). */
  BYTE: 0x1400,
  SHORT: 0x1402,
  INT: 0x1404,
  UNSIGNED_INT: 0x1405,
  UNSIGNED_INT_2_10_10_10_REV: 0x8368,
  UNSIGNED_INT_24_8: 0x84fa,
  UNSIGNED_INT_10F_11F_11F_REV: 0x8c3b,
  UNSIGNED_INT_5_9_9_9_REV: 0x8c3e,
  COPY_WRITE_BUFFER: 0x8f37,
  COPY_READ_BUFFER: 0x8f36,
  PIXEL_PACK_BUFFER: 0x88eb,
  ARRAY_BUFFER: 0x8892,
  TRANSFORM_FEEDBACK_BUFFER: 0x8c8e,
  RASTERIZER_DISCARD: 0x8c89,
  ELEMENT_ARRAY_BUFFER: 0x8893,
  TEXTURE: 0x1702,
  NO_ERROR: 0,
  INVALID_OPERATION: 0x0502,
  VERTEX_SHADER: 0x8b31,
  FRAGMENT_SHADER: 0x8b30,
  COMPILE_STATUS: 0x8b81,
  LINK_STATUS: 0x8b82,
  TEXTURE0: 0x84c0,
  BLEND: 0x0be2,
  DEPTH_TEST: 0x0b71,
  STENCIL_TEST: 0x0b90,
  CULL_FACE: 0x0b44,
  POLYGON_OFFSET_FILL: 0x8037,
  SAMPLE_ALPHA_TO_COVERAGE: 0x809e,
  SAMPLE_COVERAGE: 0x80a0,
  FRONT_AND_BACK: 0x0408,
  TEXTURE_MIN_FILTER: 0x2801,
  TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
  SYNC_GPU_COMMANDS_COMPLETE: 0x9117,
  SYNC_STATUS: 0x9114,
  SIGNALED: 0x9119,
  QUERY_RESULT: 0x8866,
  QUERY_RESULT_AVAILABLE: 0x8867,
  RGBA8UI: 0x8d7c,
  RGBA8I: 0x8d8e,
  DEPTH_COMPONENT: 0x1902,
  DEPTH_COMPONENT16: 0x81a5,
  TEXTURE_COMPARE_MODE: 0x884c,
  TEXTURE_COMPARE_FUNC: 0x884d,
  COMPARE_REF_TO_TEXTURE: 0x884e,
  NEVER: 0x0200,
  RGBA_INTEGER: 0x8d99,
  RED_INTEGER: 0x8d94,
  R16UI: 0x8234,
  // Red, red-green, half-float and luminance formats (EGLImage storage
  // moves and kept copies, stream version 23).
  RED: 0x1903,
  RG: 0x8227,
  R8: 0x8229,
  RG8: 0x822b,
  R16F: 0x822d,
  RG16F: 0x822f,
  RGBA16F: 0x881a,
  ALPHA: 0x1906,
  LUMINANCE: 0x1909,
  LUMINANCE_ALPHA: 0x190a,
  UNSIGNED_SHORT: 0x1403,
  TEXTURE_MAG_FILTER: 0x2800,
  TEXTURE_WRAP_S: 0x2802,
  TEXTURE_WRAP_T: 0x2803,
  CLAMP_TO_EDGE: 0x812f,
  TRIANGLES: 0x0004,
  R32F: 0x822e,
  R8UI: 0x8232,
  ALWAYS: 0x0207,
  KEEP: 0x1e00,
  REPLACE: 0x1e01,
} as const;

/** `ImageCreate`'s kinds (`kgpu_stream::img`). */
const IMAGE_TEXTURE = 1;

/** The texture a color renderbuffer format's storage moves into (stream
 * version 19): its internal format, format and type in WebGL 2's
 * spelling, as `kgpu_stream::img::texture_pair` and
 * `tex::internal_format` give them. Red, red-green and half-float ones are
 * sized (stream version 23), so the texture keeps the renderbuffer's
 * format exactly and one blit copies it. Depth and stencil formats have
 * none. */
const RENDERBUFFER_TEXTURES = new Map<number, [number, number, number]>([
  [GL.RGBA8, [GL.RGBA, GL.RGBA, GL.UNSIGNED_BYTE]],
  [GL.RGB8, [GL.RGB, GL.RGB, GL.UNSIGNED_BYTE]],
  [GL.RGBA4, [GL.RGBA, GL.RGBA, GL.UNSIGNED_SHORT_4_4_4_4]],
  [GL.RGB5_A1, [GL.RGBA, GL.RGBA, GL.UNSIGNED_SHORT_5_5_5_1]],
  [GL.RGB565, [GL.RGB, GL.RGB, GL.UNSIGNED_SHORT_5_6_5]],
  [GL.R8, [GL.R8, GL.RED, GL.UNSIGNED_BYTE]],
  [GL.RG8, [GL.RG8, GL.RG, GL.UNSIGNED_BYTE]],
  [GL.R16F, [GL.R16F, GL.RED, GL.HALF_FLOAT]],
  [GL.RG16F, [GL.RG16F, GL.RG, GL.HALF_FLOAT]],
  [GL.RGBA16F, [GL.RGBA16F, GL.RGBA, GL.HALF_FLOAT]],
]);

/** The level copy's program (`keepByDraw`): a full-screen triangle that
 * writes texel (x, y) of a 2D texture's base level, or of a cube face's
 * (ES 3.0.6 Table 3.21 inverted at texel centers), into an RGBA8 target. */
const LEVEL_COPY_VERTEX = `#version 300 es
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
`;
const LEVEL_COPY_FRAGMENT = `#version 300 es
precision highp float;
uniform highp sampler2D uFlat;
uniform highp samplerCube uCube;
uniform int uFace;
uniform vec2 uSize;
out vec4 color;
void main() {
  if (uFace < 0) {
    color = texelFetch(uFlat, ivec2(gl_FragCoord.xy), 0);
    return;
  }
  vec2 st = gl_FragCoord.xy / uSize * 2.0 - 1.0;
  vec3 d;
  if (uFace == 0) d = vec3(1.0, -st.y, -st.x);
  else if (uFace == 1) d = vec3(-1.0, -st.y, st.x);
  else if (uFace == 2) d = vec3(st.x, 1.0, st.y);
  else if (uFace == 3) d = vec3(st.x, -1.0, -st.y);
  else if (uFace == 4) d = vec3(st.x, -st.y, 1.0);
  else d = vec3(-st.x, -st.y, -1.0);
  color = texture(uCube, d);
}
`;

/** The depth-stencil upload's fragment shader (`depthStencilByDraw`),
 * drawn with the level copy's full-screen triangle over the viewport of
 * the rectangle: each fragment reads its texel, at its window position
 * less `uOrigin`, of the R32F depths and the R8UI stencil indices. It
 * writes the depth as its own; with `uBit` 0 to 7 it is also discarded
 * where that bit of the stencil index is clear, so a stencil REPLACE of
 * 0xFF through the bit's writemask sets exactly the bits that are set. */
const DEPTH_STENCIL_FRAGMENT = `#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D uDepth;
uniform highp usampler2D uStencil;
uniform ivec2 uOrigin;
uniform int uBit;
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy) - uOrigin;
  gl_FragDepth = texelFetch(uDepth, p, 0).r;
  if (uBit >= 0 && (texelFetch(uStencil, p, 0).r & (1u << uint(uBit))) == 0u) discard;
}
`;

/** The attachment points an invalidation's mask names, bit by bit: the
 * executor's attachment table order (`fb::ATTACHMENTS`). */
const INVALIDATE_POINTS = [0x8ce0, 0x8d00, 0x8d20, 0x8ce1, 0x8ce2, 0x8ce3];

/** The subset of `WebGL2RenderingContext` the backend uses. */
export interface KgpuGl {
  createFramebuffer(): unknown;
  createRenderbuffer(): unknown;
  deleteFramebuffer(framebuffer: unknown): void;
  deleteRenderbuffer(renderbuffer: unknown): void;
  bindFramebuffer(target: number, framebuffer: unknown): void;
  bindRenderbuffer(target: number, renderbuffer: unknown): void;
  renderbufferStorage(target: number, format: number, width: number, height: number): void;
  renderbufferStorageMultisample(target: number, samples: number, format: number, width: number, height: number): void;
  invalidateSubFramebuffer(target: number, attachments: number[], x: number, y: number, width: number,
    height: number): void;
  framebufferRenderbuffer(target: number, attachment: number, renderbufferTarget: number, renderbuffer: unknown): void;
  framebufferTexture2D(target: number, attachment: number, textarget: number, texture: unknown, level: number): void;
  framebufferTextureLayer(target: number, attachment: number, texture: unknown, level: number, layer: number): void;
  drawBuffers(buffers: number[]): void;
  readBuffer(source: number): void;
  clearBufferfv(buffer: number, drawbuffer: number, values: Float32Array): void;
  clearBufferiv(buffer: number, drawbuffer: number, values: Int32Array): void;
  clearBufferuiv(buffer: number, drawbuffer: number, values: Uint32Array): void;
  clearBufferfi(buffer: number, drawbuffer: number, depth: number, stencil: number): void;
  checkFramebufferStatus(target: number): number;
  blitFramebuffer(srcX0: number, srcY0: number, srcX1: number, srcY1: number, dstX0: number, dstY0: number,
    dstX1: number, dstY1: number, mask: number, filter: number): void;
  viewport(x: number, y: number, w: number, h: number): void;
  enable(capability: number): void;
  disable(capability: number): void;
  scissor(x: number, y: number, w: number, h: number): void;
  colorMask(r: boolean, g: boolean, b: boolean, a: boolean): void;
  depthMask(flag: boolean): void;
  stencilMaskSeparate(face: number, mask: number): void;
  pixelStorei(name: number, value: number): void;
  clearColor(r: number, g: number, b: number, a: number): void;
  clearDepth(depth: number): void;
  clearStencil(stencil: number): void;
  clear(mask: number): void;
  getParameter(name: number): unknown;
  getExtension(name: string): unknown;
  /** `out` is client memory, or with a buffer bound to PIXEL_PACK_BUFFER an
   * offset into it. */
  readPixels(x: number, y: number, w: number, h: number, format: number, type: number,
    out: ArrayBufferView | number): void;
  getError(): number;
  isContextLost(): boolean;
  fenceSync(condition: number, flags: number): unknown;
  flush(): void;
  getSyncParameter(sync: unknown, pname: number): unknown;
  deleteSync(sync: unknown): void;
  createQuery(): unknown;
  deleteQuery(query: unknown): void;
  beginQuery(target: number, query: unknown): void;
  endQuery(target: number): void;
  getQueryParameter(query: unknown, pname: number): unknown;
  createTexture(): unknown;
  deleteTexture(texture: unknown): void;
  bindTexture(target: number, texture: unknown): void;
  activeTexture(texture: number): void;
  texImage2D(target: number, level: number, internalformat: number, width: number, height: number, border: number,
    format: number, type: number, pixels: ArrayBufferView | null): void;
  /** `pixels` is client memory, or with a buffer bound to
   * PIXEL_UNPACK_BUFFER an offset into it. */
  texSubImage2D(target: number, level: number, x: number, y: number, width: number, height: number,
    format: number, type: number, pixels: ArrayBufferView | number): void;
  texImage3D(target: number, level: number, internalformat: number, width: number, height: number, depth: number,
    border: number, format: number, type: number, pixels: ArrayBufferView | null): void;
  /** `pixels` as `texSubImage2D`'s. */
  texSubImage3D(target: number, level: number, x: number, y: number, z: number, width: number, height: number,
    depth: number, format: number, type: number, pixels: ArrayBufferView | number): void;
  copyTexSubImage3D(target: number, level: number, xoffset: number, yoffset: number, zoffset: number, x: number,
    y: number, width: number, height: number): void;
  copyTexImage2D(target: number, level: number, internalformat: number, x: number, y: number, width: number,
    height: number, border: number): void;
  copyTexSubImage2D(target: number, level: number, xoffset: number, yoffset: number, x: number, y: number,
    width: number, height: number): void;
  texParameteri(target: number, pname: number, value: number): void;
  texParameterf(target: number, pname: number, value: number): void;
  texStorage2D(target: number, levels: number, internalformat: number, width: number, height: number): void;
  texStorage3D(target: number, levels: number, internalformat: number, width: number, height: number,
    depth: number): void;
  generateMipmap(target: number): void;
  createBuffer(): unknown;
  deleteBuffer(buffer: unknown): void;
  bindBuffer(target: number, buffer: unknown): void;
  bufferData(target: number, sizeOrData: number | ArrayBufferView, usage: number): void;
  bufferSubData(target: number, offset: number, data: ArrayBufferView): void;
  getBufferSubData(target: number, srcByteOffset: number, dst: ArrayBufferView): void;
  copyBufferSubData(readTarget: number, writeTarget: number, readOffset: number, writeOffset: number, size: number): void;
  createVertexArray(): unknown;
  deleteVertexArray(vertexArray: unknown): void;
  bindVertexArray(vertexArray: unknown): void;
  vertexAttribPointer(index: number, size: number, type: number, normalized: boolean, stride: number, offset: number): void;
  enableVertexAttribArray(index: number): void;
  disableVertexAttribArray(index: number): void;
  vertexAttrib4f(index: number, x: number, y: number, z: number, w: number): void;
  vertexAttribIPointer(index: number, size: number, type: number, stride: number, offset: number): void;
  vertexAttribI4i(index: number, x: number, y: number, z: number, w: number): void;
  vertexAttribI4ui(index: number, x: number, y: number, z: number, w: number): void;
  vertexAttribDivisor(index: number, divisor: number): void;
  createShader(type: number): unknown;
  shaderSource(shader: unknown, source: string): void;
  compileShader(shader: unknown): void;
  getShaderParameter(shader: unknown, pname: number): unknown;
  getShaderInfoLog(shader: unknown): string | null;
  deleteShader(shader: unknown): void;
  createProgram(): unknown;
  attachShader(program: unknown, shader: unknown): void;
  detachShader(program: unknown, shader: unknown): void;
  bindAttribLocation(program: unknown, index: number, name: string): void;
  transformFeedbackVaryings(program: unknown, varyings: string[], bufferMode: number): void;
  linkProgram(program: unknown): void;
  getProgramParameter(program: unknown, pname: number): unknown;
  getProgramInfoLog(program: unknown): string | null;
  deleteProgram(program: unknown): void;
  getUniformLocation(program: unknown, name: string): unknown;
  getUniformBlockIndex(program: unknown, name: string): number;
  uniformBlockBinding(program: unknown, index: number, binding: number): void;
  bindBufferBase(target: number, index: number, buffer: unknown): void;
  bindBufferRange(target: number, index: number, buffer: unknown, offset: number, size: number): void;
  useProgram(program: unknown): void;
  uniform1fv(location: unknown, data: Float32Array): void;
  uniform2fv(location: unknown, data: Float32Array): void;
  uniform3fv(location: unknown, data: Float32Array): void;
  uniform4fv(location: unknown, data: Float32Array): void;
  uniform1iv(location: unknown, data: Int32Array): void;
  uniform2iv(location: unknown, data: Int32Array): void;
  uniform3iv(location: unknown, data: Int32Array): void;
  uniform4iv(location: unknown, data: Int32Array): void;
  uniformMatrix2fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix3fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix4fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniform1uiv(location: unknown, data: Uint32Array): void;
  uniform2uiv(location: unknown, data: Uint32Array): void;
  uniform3uiv(location: unknown, data: Uint32Array): void;
  uniform4uiv(location: unknown, data: Uint32Array): void;
  uniformMatrix2x3fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix3x2fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix2x4fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix4x2fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix3x4fv(location: unknown, transpose: boolean, data: Float32Array): void;
  uniformMatrix4x3fv(location: unknown, transpose: boolean, data: Float32Array): void;
  blendEquationSeparate(rgb: number, alpha: number): void;
  blendFuncSeparate(srcRgb: number, dstRgb: number, srcAlpha: number, dstAlpha: number): void;
  blendColor(r: number, g: number, b: number, a: number): void;
  depthFunc(func: number): void;
  depthRange(near: number, far: number): void;
  stencilFuncSeparate(face: number, func: number, ref: number, mask: number): void;
  stencilOpSeparate(face: number, fail: number, zfail: number, zpass: number): void;
  stencilMask(mask: number): void;
  cullFace(mode: number): void;
  frontFace(mode: number): void;
  polygonOffset(factor: number, units: number): void;
  sampleCoverage(value: number, invert: boolean): void;
  lineWidth(width: number): void;
  drawArrays(mode: number, first: number, count: number): void;
  drawElements(mode: number, count: number, type: number, offset: number): void;
  drawArraysInstanced(mode: number, first: number, count: number, instances: number): void;
  bindBufferBase(target: number, index: number, buffer: unknown): void;
  bindBufferRange(target: number, index: number, buffer: unknown, offset: number, size: number): void;
  beginTransformFeedback(primitiveMode: number): void;
  endTransformFeedback(): void;
  drawElementsInstanced(mode: number, count: number, type: number, offset: number, instances: number): void;
  createSampler(): unknown;
  deleteSampler(sampler: unknown): void;
  bindSampler(unit: number, sampler: unknown): void;
  samplerParameteri(sampler: unknown, pname: number, value: number): void;
  samplerParameterf(sampler: unknown, pname: number, value: number): void;
}

type UniformCall =
  | "uniform1fv" | "uniform2fv" | "uniform3fv" | "uniform4fv"
  | "uniform1iv" | "uniform2iv" | "uniform3iv" | "uniform4iv"
  | "uniform1uiv" | "uniform2uiv" | "uniform3uiv" | "uniform4uiv"
  | "uniformMatrix2fv" | "uniformMatrix3fv" | "uniformMatrix4fv"
  | "uniformMatrix2x3fv" | "uniformMatrix3x2fv" | "uniformMatrix2x4fv"
  | "uniformMatrix4x2fv" | "uniformMatrix3x4fv" | "uniformMatrix4x3fv";

/** Each uniform type the stream carries (kgpu_stream::uni::TYPES): the
 * WebGL 2 call that sets it, and the kind of its values' words ("f"
 * floats, "i" integers, "u" unsigned integers, "m" a matrix's floats,
 * column by column). */
const UNIFORM_CALLS: Record<number, ["f" | "i" | "u" | "m", UniformCall]> = {
  0x1406: ["f", "uniform1fv"], 0x8b50: ["f", "uniform2fv"], 0x8b51: ["f", "uniform3fv"], 0x8b52: ["f", "uniform4fv"],
  0x1404: ["i", "uniform1iv"], 0x8b53: ["i", "uniform2iv"], 0x8b54: ["i", "uniform3iv"], 0x8b55: ["i", "uniform4iv"],
  // Booleans and samplers take the integer calls in WebGL 2 as in GLES.
  0x8b56: ["i", "uniform1iv"], 0x8b57: ["i", "uniform2iv"], 0x8b58: ["i", "uniform3iv"], 0x8b59: ["i", "uniform4iv"],
  0x8b5a: ["m", "uniformMatrix2fv"], 0x8b5b: ["m", "uniformMatrix3fv"], 0x8b5c: ["m", "uniformMatrix4fv"],
  0x8b5e: ["i", "uniform1iv"], 0x8b60: ["i", "uniform1iv"],
  // OpenGL ES 3.0's (stream version 24).
  0x1405: ["u", "uniform1uiv"], 0x8dc6: ["u", "uniform2uiv"],
  0x8dc7: ["u", "uniform3uiv"], 0x8dc8: ["u", "uniform4uiv"],
  0x8b65: ["m", "uniformMatrix2x3fv"], 0x8b66: ["m", "uniformMatrix2x4fv"], 0x8b67: ["m", "uniformMatrix3x2fv"],
  0x8b68: ["m", "uniformMatrix3x4fv"], 0x8b69: ["m", "uniformMatrix4x2fv"], 0x8b6a: ["m", "uniformMatrix4x3fv"],
  // Its samplers: sampler3D, the shadow samplers, sampler2DArray, and the
  // integer and unsigned integer samplers of each target.
  0x8b5f: ["i", "uniform1iv"], 0x8b62: ["i", "uniform1iv"], 0x8dc1: ["i", "uniform1iv"],
  0x8dc4: ["i", "uniform1iv"], 0x8dc5: ["i", "uniform1iv"],
  0x8dca: ["i", "uniform1iv"], 0x8dcb: ["i", "uniform1iv"], 0x8dcc: ["i", "uniform1iv"], 0x8dcf: ["i", "uniform1iv"],
  0x8dd2: ["i", "uniform1iv"], 0x8dd3: ["i", "uniform1iv"], 0x8dd4: ["i", "uniform1iv"], 0x8dd7: ["i", "uniform1iv"],
};
/** The texture targets a unit binds, in the order of `held.textures`'s
 * keys. */
const TEXTURE_TARGETS: readonly number[] = [GL.TEXTURE_2D, GL.TEXTURE_CUBE_MAP, GL.TEXTURE_3D, GL.TEXTURE_2D_ARRAY];

/** A kgpu buffer's twins, by the executor's `Twin` index: other data, then
 * element data. */
type Twins = [unknown, unknown];
const OTHER = 0, ELEMENT = 1;
/** GL_MAX_VERTEX_ATTRIBS as the guest driver reports it. */
const ATTRIBS = 16;
/** How a current value was set, which picks the call that sets it again:
 * vertexAttrib4f, vertexAttribI4i or vertexAttribI4ui. WebGL 2 refuses a
 * draw whose current value's kind differs from the shader input's; the
 * guest driver skips such draws, so the kind only needs carrying. */
const FLOAT_VALUE = 0, INT_VALUE = 1, UINT_VALUE = 2;
/** `held.currentKind` for a value not known to be what GL holds. */
const UNKNOWN_VALUE = 0xff;
/** GL's initial current value, (0, 0, 0, 1) as float words. */
function initialCurrent(): { current: Uint32Array; currentKind: Uint8Array } {
  const current = new Uint32Array(ATTRIBS * 4);
  for (let i = 3; i < current.length; i += 4) current[i] = 0x3f800000;
  return { current, currentKind: new Uint8Array(ATTRIBS).fill(FLOAT_VALUE) };
}
/** The error flags one executor check drains (crates/gpu-executor
 * `MAX_ERROR_FLAGS`); a 17th faults the device. */
const MAX_CHECK_FLAGS = 16;

/** A texture parameter's value as the executor set it, and whether by the
 * float call (`textureParamF`), which sets it again. */
interface ParamValue { value: number; float: boolean }

/** The parameters WebGL 2 keeps in the texture object alone (WebGL 2.0
 * §3.7.15: a sampler object has no level range). A sibling's own texture
 * object is let go when it becomes one, and the guest driver refuses a
 * level range on a sibling, so its sampler takes the rest. */
const TEXTURE_OBJECT_PARAMS: readonly number[] = [GL.TEXTURE_BASE_LEVEL, GL.TEXTURE_MAX_LEVEL];

interface Texture {
  texture: unknown;
  target: number;
  /** The parameters the executor set, so a sibling's sampler, or the fresh
   * texture an orphaned sibling gets, starts with them. */
  params: Map<number, ParamValue>;
  /** An EGLImage sibling (stream version 17): `texture` is then the BO's
   * shared storage, sampled through `sampler`, which holds this texture's
   * own parameters (ruling G9). */
  sibling: { bo: number; sampler: unknown } | null;
  /** The texture object is shared storage of an EGLImage of a GL object
   * (stream version 19): this texture is the image's source, or (with
   * `sibling` set, `bo` 0) a sibling of it. Releasing it lets go of one
   * reference instead of deleting the object. */
  shared: Shared | null;
}

/** A WebGL object that EGLImages of GL objects share (stream version 19,
 * the executor's `images.rs`): held by each image, its source and every
 * sibling, and deleted when the last lets go. */
interface Shared {
  object: unknown;
  kind: "texture" | "renderbuffer";
  refs: number;
}

/** What an image's storage is: `shared`'s image of `face` and `level` for a
 * texture, or the whole renderbuffer. */
interface ImageStorage {
  shared: Shared;
  face: number;
  level: number;
}

interface Surface {
  framebuffer: unknown;
  renderbuffer: unknown;
  /** The depth or depth-stencil renderbuffer, if the config has one. */
  depthStencil: unknown;
  /** A window surface's anchor BO and current color BO (stream version
   * 17): its color is the BO's texture, its depth and stencil the device's
   * storage for the anchor, neither owned by the surface. A multisampled
   * window (stream version 24) draws into the device's color samples for
   * the anchor instead, and `resolved` is its framebuffer of the BO's
   * texture alone, which a resolve writes and reads and copies read. */
  window: { anchor: number; color: number | null; width: number; height: number; resolved: unknown } | null;
}

/** A kgpu program: its WebGL program, and each uniform the guest driver
 * names by its location, resolved once at creation (null: inactive). */
interface Program {
  program: unknown;
  uniforms: Map<number, unknown>;
}

/** A kgpu framebuffer object's WebGL framebuffer. */
interface FramebufferObject {
  framebuffer: unknown;
}

/** One kgpu context's GL state, as `kgpu_stream::StateBlock` documents a new
 * context's: GL's initial values, with the viewport and scissor box empty
 * until the guest driver sets them from the first surface it binds. */
interface Context {
  surfaces: Map<number, Surface>;
  textures: Map<number, Texture>;
  /** Each kgpu buffer's twins. */
  buffers: Map<number, Twins>;
  /** The context's vertex array object. */
  vertexArray: unknown;
  /** Each generic attribute's current value, four 32-bit words per
   * index, of the kind in `currentKind` (FLOAT_VALUE, INT_VALUE,
   * UINT_VALUE). */
  current: Uint32Array;
  currentKind: Uint8Array;
  /** Each kgpu renderbuffer's WebGL renderbuffer, or null while it is an
   * EGLImage sibling, whose storage is elsewhere (Task 12 review M4): its
   * own object is let go then, and made again when it is re-specified. */
  renderbuffers: Map<number, unknown>;
  /** The renderbuffers that are EGLImage siblings, with their BO or GL-object
   * image: attaching one attaches that storage. */
  renderbufferSiblings: Map<number, number | ImageStorage>;
  /** The renderbuffers whose own object is an image's source storage
   * (depth and stencil ones; a color one moves into a texture). */
  renderbufferShared: Map<number, Shared>;
  framebuffers: Map<number, FramebufferObject>;
  programs: Map<number, Program>;
  /** The program the context's draws run, 0 for none: GL state that all
   * kgpu contexts share, so it is kept per context and applied before the
   * context's draws. */
  program: number;
  bound: Surface | null;
  /** The bound framebuffer object, which then is the target instead of
   * `bound`. */
  boundFramebuffer: FramebufferObject | null;
  viewport: [number, number, number, number];
  clearColor: [number, number, number, number];
  scissor: [number, number, number, number];
  scissorTest: boolean;
  dither: boolean;
  colorMask: [boolean, boolean, boolean, boolean];
  depthMask: boolean;
  /** Front, back. */
  stencilMask: [number, number];
  clearDepth: number;
  clearStencil: number;
  /** The draw-time state its draws apply. */
  draw: KgpuDrawState;
  /** What each texture unit its draws sample holds: a texture name of a
   * target, or 0 for the black texture of that target and sampler kind
   * `black` (0 float, else `textureBindBlack`'s kind). */
  units: Map<number, { target: number; texture: number; black: number }>;
  /** Its sampler objects (stream version 24) by kgpu name. */
  samplers: Map<number, unknown>;
  /** The sampler each unit samples with, where the guest driver bound
   * one; a unit not here samples with its texture's own parameters. */
  unitSamplers: Map<number, number>;
  /** The arrays its vertex array object has enabled, by bit. */
  enabled: number;
  /** Its occlusion query segments' WebGL queries, by the executor's
   * segment name. */
  queries: Map<number, unknown>;
}

function newContext(vertexArray: unknown): Context {
  return {
    surfaces: new Map(), textures: new Map(), buffers: new Map(), vertexArray, ...initialCurrent(),
    renderbuffers: new Map(), renderbufferSiblings: new Map(), renderbufferShared: new Map(), framebuffers: new Map(), programs: new Map(), program: 0,
    bound: null, boundFramebuffer: null, viewport: [0, 0, 0, 0], clearColor: [0, 0, 0, 0],
    scissor: [0, 0, 0, 0], scissorTest: false, dither: true, colorMask: [true, true, true, true],
    depthMask: true, stencilMask: [0xffffffff, 0xffffffff], clearDepth: 1, clearStencil: 0,
    draw: INITIAL_DRAW_STATE, units: new Map(), samplers: new Map(), unitSamplers: new Map(), enabled: 0,
    queries: new Map(),
  };
}

/** The depth renderbuffer format and attachment of each config's bits. */
function depthStencilFormat(depthBits: number, stencilBits: number): [number, number] | null | undefined {
  if (depthBits === 0 && stencilBits === 0) return null;
  if (depthBits === 24 && stencilBits === 0) return [GL.DEPTH_COMPONENT24, GL.DEPTH_ATTACHMENT];
  if (depthBits === 24 && stencilBits === 8) return [GL.DEPTH24_STENCIL8, GL.DEPTH_STENCIL_ATTACHMENT];
  return undefined;
}

/** What a WebGL 2 factory returns: the context, and the canvas whose
 * `webglcontextlost` event reports its loss (if it has one). */
export interface KgpuWebgl2Context {
  gl: KgpuGl;
  canvas: EventTarget | null;
}

/** The browser's renderer: a WebGL 2 context on a 1x1 OffscreenCanvas, or
 * null when this realm cannot create one. */
export function createOffscreenWebgl2(): KgpuWebgl2Context | null {
  if (typeof OffscreenCanvas !== "function") return null;
  const canvas = new OffscreenCanvas(1, 1);
  const gl = canvas.getContext("webgl2", {
    alpha: true, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: false,
  }) as unknown as KgpuGl | null;
  return gl ? { gl, canvas } : null;
}

export interface Webgl2BackendOptions {
  /** `GpuWorkerInit.checkEachCall`. */
  checkEachCall?: boolean;
  /** A display machine's worker (`GpuWorkerInit.display`): the present
   * program starts compiling at once, not at the first frame. */
  display?: boolean;
}

export function createWebgl2Backend({ gl, canvas }: KgpuWebgl2Context, onLost?: () => void,
  options: Webgl2BackendOptions = {}): KgpuBackend {
  const contexts = new Map<number, Context>();
  let lost = false;
  /** The framebuffer a blit draws into: one per GL context, holding the
   * destination image only for the length of a `textureBlitSub`. */
  let blitTarget: unknown = null;
  /** The framebuffer a blit copies its read framebuffer into first
   * (`blitFramebuffer`'s resolve), holding its single-sampled images only
   * for the length of that call. */
  let resolveTarget: unknown = null;
  /** The vertex array object bound while an element twin is bound or
   * filled, so no context's vertex array state changes. */
  let uploadVertexArray: unknown = null;
  canvas?.addEventListener("webglcontextlost", (event) => {
    // Without preventDefault the browser never offers a restore; slice 1
    // does not restore either, but the loss must stay observable.
    event.preventDefault();
    if (lost) return;
    lost = true;
    // The event can fire inside a GL call the executor made, so the owner
    // only records it here and acts once that call has returned.
    onLost?.();
  });
  const isLost = () => lost || gl.isContextLost();
  /** The framebuffer GL holds whenever no kgpu target is bound: an object
   * with no attachments, so incomplete (Task 8b, the Task 3 concern).
   * WHY not null: null is the default framebuffer, which the presenter
   * draws each frame into, and all kgpu contexts share it. A bind WebGL
   * refuses leaves the previous binding, so if that were null a refused
   * guest bind would let the run draw into, or read back, the display.
   * With this bound instead, any clear, draw, read or copy the run makes
   * after a refused bind fails with INVALID_FRAMEBUFFER_OPERATION, which
   * the run's check reports, and touches nothing. Only `present` binds
   * null, and binds this again before it returns.
   *
   * The sentinel stays incomplete only while nothing attaches to it, and
   * stays bound only while `held` matches GL (Task 8b review I1). So a
   * refused framebuffer bind binds the sentinel and records it
   * (`bindFramebuffer`), an attach after a refused bind is skipped,
   * deleting any framebuffer binds the sentinel again, and a failed check
   * replaces the sentinel (`forgetState`), so no attachment a refused
   * call made can reach another context's run. */
  let sentinel = gl.createFramebuffer();
  gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
  /** The executor's fences: id -> WebGLSync. */
  const fences = new Map<number, unknown>();
  /** Each kgpu BO's storage (slice 5 ruling G9), by kernel BO id: a
   * texture of the one WebGL 2 context, which no context's table holds,
   * and its size. */
  const bos = new Map<number, { texture: unknown; width: number; height: number }>();
  /** Window depth and stencil storage (stream version 17), keyed
   * `anchor:depthBits:stencilBits:samples`: one per window, beside
   * whichever frame BO is its color, freed with its anchor. A
   * multisampled window's (stream version 24) holds its color samples
   * too, which every frame BO is resolved from. */
  const windowStorage = new Map<string, { color: unknown; depthStencil: unknown }>();
  /** The framebuffer `zeroBo` clears a BO through. */
  let zeroTarget: unknown = null;
  /** EGLImages of GL objects by the executor's device key (stream version
   * 19), and the old storage of the source `textureOrphan` last gave fresh
   * storage, which the `textureKeep`s after it copy from until the run
   * ends (`releaseBindings`). */
  const images = new Map<number, ImageStorage>();
  /** The old storage `textureOrphan` gave a source up, which the run's
   * `textureKeep` calls copy from: its target, and the parameters its
   * texture object holds. */
  let pendingOrphan: { shared: Shared; target: number; params: Map<number, ParamValue> } | null = null;
  /** The framebuffers an image's pixels are copied through. */
  let copyRead: unknown = null;
  let copyDraw: unknown = null;
  /** The program that copies a level WebGL 2 cannot attach (luminance and
   * alpha) through an RGBA8 texture, and that texture. */
  let levelCopy: { program: unknown; vertexArray: unknown; sampler: unknown; uniforms: Map<string, unknown> } | null =
    null;
  /** The program that draws FLOAT_32_UNSIGNED_INT_24_8_REV texels into a
   * depth-stencil image (`depthStencilByDraw`), and the framebuffer the
   * image is attached to for the draw. */
  let depthStencilDraw: { program: unknown; vertexArray: unknown; uniforms: Map<string, unknown> } | null = null;
  let depthStencilTarget: unknown = null;
  let nextFence = 1;
  /** What the one GL context holds now, for the bindings and the program
   * GL keeps context-wide. Every kgpu context shares the GL context, so a
   * binding one context's call made is still in place when another's runs:
   * each call binds what it needs through these helpers, which compare and
   * restore against what GL actually holds, never against what a kgpu
   * context last asked for. Deleting an object GL holds unbinds it, as
   * WebGL 2 does for the current context (ES 3.0.6 §2.10.1, §3.8.14,
   * §4.4.1); an element buffer binding is vertex array object state, kept
   * per vertex array object. */
  const held = {
    program: null as unknown,
    vertexArray: null as unknown,
    drawFramebuffer: sentinel as unknown,
    readFramebuffer: sentinel as unknown,
    renderbuffer: null as unknown,
    buffers: new Map<number, unknown>(),
    /** Each vertex array object's ELEMENT_ARRAY_BUFFER binding. */
    elements: new Map<unknown, unknown>(),
    activeUnit: 0,
    /** Each unit's bindings, keyed `unit * 4` plus the target's index in
     * `TEXTURE_TARGETS`. */
    textures: new Map<number, unknown>(),
    /** Each unit's sampler object (the guest's or a sibling's), where one is
     * bound. */
    samplers: new Map<number, unknown>(),
    /** The uniform buffer binding points a buffer is bound at, which the
     * executor unbinds after each draw (`uniformBuffer`). */
    uniformPoints: new Set<number>(),
    /** The fixed-function state the last draw applied, as its exact words
     * (`fixedWords`); null once a clear or blit has changed part of it. */
    fixed: null as Uint32Array | null,
    /** Each generic attribute's current value as GL holds it, words and
     * kind as `Context` keeps them. The kind is UNKNOWN_VALUE where a draw
     * read the attribute's array: the value is then set again before it is
     * next read, whatever the platform keeps. */
    ...initialCurrent(),
  };
  const useProgram = (program: unknown) => {
    if (held.program === program) return;
    gl.useProgram(program);
    held.program = program;
  };
  const bindVertexArray = (vertexArray: unknown) => {
    if (held.vertexArray === vertexArray) return;
    gl.bindVertexArray(vertexArray);
    held.vertexArray = vertexArray;
  };
  /** Bind `framebuffer` at `target`, and answer whether GL holds it.
   * WebGL refuses a bind (INVALID_OPERATION, left for the run's check)
   * and keeps the previous binding, which could be the run's other
   * framebuffer, so `held` would name a binding GL never made and later
   * calls would skip their bind and reach that one (Task 8b review I1).
   * A refused bind therefore binds the sentinel and records it. The
   * binding is read back from GL to tell: WebGL answers a framebuffer
   * binding from its own state, with no renderer round trip, and binds
   * happen only when the target changes. */
  const bindFramebuffer = (target: number, framebuffer: unknown): boolean => {
    const draw = target !== GL.READ_FRAMEBUFFER, read = target !== GL.DRAW_FRAMEBUFFER;
    if ((!draw || held.drawFramebuffer === framebuffer) && (!read || held.readFramebuffer === framebuffer)) return true;
    gl.bindFramebuffer(target, framebuffer);
    const bound = framebuffer === sentinel
      || ((!draw || gl.getParameter(GL.DRAW_FRAMEBUFFER_BINDING) === framebuffer)
        && (!read || gl.getParameter(GL.READ_FRAMEBUFFER_BINDING) === framebuffer));
    const now = bound ? framebuffer : sentinel;
    if (!bound) gl.bindFramebuffer(target, sentinel);
    if (draw) held.drawFramebuffer = now;
    if (read) held.readFramebuffer = now;
    return bound;
  };
  const bindRenderbuffer = (renderbuffer: unknown) => {
    if (held.renderbuffer === renderbuffer) return;
    gl.bindRenderbuffer(GL.RENDERBUFFER, renderbuffer);
    held.renderbuffer = renderbuffer;
  };
  /** Bind `buffer` at `target`; an element binding goes to the vertex array
   * object GL holds now. */
  const bindBuffer = (target: number, buffer: unknown) => {
    if (target === GL.ELEMENT_ARRAY_BUFFER) {
      if (held.elements.get(held.vertexArray) === buffer) return;
      gl.bindBuffer(target, buffer);
      held.elements.set(held.vertexArray, buffer);
      return;
    }
    if (held.buffers.get(target) === buffer) return;
    gl.bindBuffer(target, buffer);
    held.buffers.set(target, buffer);
  };
  const activeTexture = (unit: number) => {
    if (held.activeUnit === unit) return;
    gl.activeTexture(GL.TEXTURE0 + unit);
    held.activeUnit = unit;
  };
  /** Bind `texture` to `target` of the active unit. */
  const bindTextureObject = (target: number, texture: unknown) => {
    const key = held.activeUnit * 4 + TEXTURE_TARGETS.indexOf(target);
    if (held.textures.get(key) === texture) return;
    gl.bindTexture(target, texture);
    held.textures.set(key, texture);
  };
  /** Views of one value's four words, to pass them to GL as their kind. */
  const words = new Uint32Array(4), floats = new Float32Array(words.buffer), ints = new Int32Array(words.buffer);
  /** Make GL's current value `index` the value of `kind` at `at` of
   * `values`, unless it already holds those bits as that kind. */
  const vertexAttrib = (index: number, kind: number, values: Uint32Array, at: number) => {
    const c = held.current, i = index * 4;
    if (held.currentKind[index] === kind && c[i] === values[at] && c[i + 1] === values[at + 1]
      && c[i + 2] === values[at + 2] && c[i + 3] === values[at + 3]) return;
    words.set(values.subarray(at, at + 4));
    if (kind === INT_VALUE) gl.vertexAttribI4i(index, ints[0]!, ints[1]!, ints[2]!, ints[3]!);
    else if (kind === UINT_VALUE) gl.vertexAttribI4ui(index, words[0]!, words[1]!, words[2]!, words[3]!);
    else gl.vertexAttrib4f(index, floats[0]!, floats[1]!, floats[2]!, floats[3]!);
    c.set(words, i);
    held.currentKind[index] = kind;
  };
  /** What deleting each kind of object unbinds from what GL holds. */
  const deleteBuffer = (buffer: unknown) => {
    gl.deleteBuffer(buffer);
    for (const [target, b] of held.buffers) if (b === buffer) held.buffers.delete(target);
    if (held.elements.get(held.vertexArray) === buffer) held.elements.delete(held.vertexArray);
  };
  const deleteTexture = (texture: unknown) => {
    gl.deleteTexture(texture);
    for (const [key, t] of held.textures) if (t === texture) held.textures.delete(key);
  };
  const deleteFramebuffer = (framebuffer: unknown) => {
    // Deleting a bound framebuffer binds the default one (ES 3.0.6
    // §4.4.1): bind the sentinel again instead. Always, not only where
    // `held` names it: GL may hold a framebuffer `held` does not name
    // (Task 8b review I1), and one bind per deletion costs little.
    gl.deleteFramebuffer(framebuffer);
    gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
    held.drawFramebuffer = held.readFramebuffer = sentinel;
  };
  /** Deleting a sampler unbinds it from every unit (ES 3.0.6 §3.8.2). */
  const deleteSampler = (sampler: unknown) => {
    gl.deleteSampler(sampler);
    for (const [unit, s] of held.samplers) if (s === sampler) held.samplers.delete(unit);
  };
  const deleteRenderbuffer = (renderbuffer: unknown) => {
    gl.deleteRenderbuffer(renderbuffer);
    if (held.renderbuffer === renderbuffer) held.renderbuffer = null;
  };
  const deleteVertexArray = (vertexArray: unknown) => {
    gl.deleteVertexArray(vertexArray);
    held.elements.delete(vertexArray);
    if (held.vertexArray === vertexArray) held.vertexArray = null;
  };
  const release = (surface: Surface) => {
    deleteFramebuffer(surface.framebuffer);
    // A window surface's buffers belong to the device (its BO and the
    // anchor's storage), not to it.
    if (surface.window) {
      if (surface.window.resolved) deleteFramebuffer(surface.window.resolved);
      return;
    }
    deleteRenderbuffer(surface.renderbuffer);
    if (surface.depthStencil) deleteRenderbuffer(surface.depthStencil);
  };
  const bindSampler = (unit: number, sampler: unknown) => {
    if ((held.samplers.get(unit) ?? null) === sampler) return;
    gl.bindSampler(unit, sampler);
    held.samplers.set(unit, sampler);
  };
  /** Set `params` on the texture object bound to `target`. */
  const applyTextureParams = (target: number, params: Map<number, ParamValue>) => {
    for (const [pname, { value, float }] of params) {
      if (float) gl.texParameterf(target, pname, value);
      else gl.texParameteri(target, pname, value);
    }
  };
  /** Set on `sampler` those of `params` a sampler object holds. */
  const applySamplerParams = (sampler: unknown, params: Map<number, ParamValue>) => {
    for (const [pname, { value, float }] of params) {
      if (TEXTURE_OBJECT_PARAMS.includes(pname)) continue;
      if (float) gl.samplerParameterf(sampler, pname, value);
      else gl.samplerParameteri(sampler, pname, value);
    }
  };
  /** Release what a kgpu texture owns: its own WebGL texture, or, for a
   * sibling, only its sampler (the BO's storage is the device's). */
  const releaseTexture = (texture: Texture) => {
    const boSibling = texture.sibling !== null && texture.shared === null;
    if (texture.sibling) {
      for (const [unit, s] of held.samplers) if (s === texture.sibling.sampler) { gl.bindSampler(unit, null); held.samplers.delete(unit); }
      gl.deleteSampler(texture.sibling.sampler);
      texture.sibling = null;
    }
    if (texture.shared) {
      unref(texture.shared);
      texture.shared = null;
    } else if (!boSibling) {
      deleteTexture(texture.texture);
    }
  };
  /** One holder of shared image storage lets go; the last deletes it. */
  const unref = (shared: Shared) => {
    shared.refs -= 1;
    if (shared.refs > 0) return;
    if (shared.kind === "texture") deleteTexture(shared.object);
    else deleteRenderbuffer(shared.object);
  };
  /** Release what a kgpu renderbuffer holds: its sibling relation, and its
   * own object, shared or not. */
  const releaseRenderbuffer = (state: Context, name: number) => {
    const sibling = state.renderbufferSiblings.get(name);
    if (typeof sibling === "object") unref(sibling.shared);
    state.renderbufferSiblings.delete(name);
    const shared = state.renderbufferShared.get(name);
    state.renderbufferShared.delete(name);
    if (shared) unref(shared);
    else if (state.renderbuffers.get(name)) deleteRenderbuffer(state.renderbuffers.get(name));
  };
  /** A renderbuffer whose storage is now an EGLImage's or a BO's lets go
   * of its own WebGL renderbuffer, which nothing uses any more: the
   * executor attaches the sibling's storage again wherever the
   * renderbuffer was attached (Task 12 review M4). An image source's own
   * object is shared, so it drops its reference instead. */
  const dropOwnStorage = (state: Context, name: number) => {
    const shared = state.renderbufferShared.get(name);
    state.renderbufferShared.delete(name);
    if (shared) unref(shared);
    else if (state.renderbuffers.get(name)) deleteRenderbuffer(state.renderbuffers.get(name));
    state.renderbuffers.set(name, null);
  };
  /** A framebuffer holding `image` at its color point for reading or
   * drawing (`target`), or false after a refused bind. */
  const attachImage = (target: number, framebuffer: unknown, image: ImageStorage): boolean => {
    if (!bindFramebuffer(target, framebuffer)) return false;
    if (image.shared.kind === "texture") {
      gl.framebufferTexture2D(target, GL.COLOR_ATTACHMENT0, image.face, image.shared.object, image.level);
    } else {
      gl.framebufferRenderbuffer(target, GL.COLOR_ATTACHMENT0, GL.RENDERBUFFER, image.shared.object);
    }
    return true;
  };
  const detachCopyTargets = () => {
    for (const [target, framebuffer] of [[GL.READ_FRAMEBUFFER, copyRead], [GL.DRAW_FRAMEBUFFER, copyDraw]] as const) {
      if (held[target === GL.READ_FRAMEBUFFER ? "readFramebuffer" : "drawFramebuffer"] === framebuffer) {
        gl.framebufferTexture2D(target, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, null, 0);
        gl.framebufferRenderbuffer(target, GL.COLOR_ATTACHMENT0, GL.RENDERBUFFER, null);
      }
    }
    bindFramebuffer(GL.FRAMEBUFFER, sentinel);
  };
  /** Copy image (`face`, `level`) of the texture `from` (of `target`) into
   * the same image of `to`, for a luminance or alpha format WebGL 2 cannot
   * attach: draw it into an RGBA8 texture, then copy that into `to` (a
   * copy of RGBA8 into LUMINANCE, ALPHA or LUMINANCE_ALPHA keeps red and
   * alpha, which the draw took exactly from the 8-bit texels). The draw
   * owns the GL context for its length, as the presenter does: what `held`
   * names is released first, and everything is unbound after. */
  const keepByDraw = (from: unknown, target: number, params: Map<number, ParamValue>, face: number, level: number,
    width: number, height: number, to: Texture): number => {
    if (!levelCopy) {
      const vertex = gl.createShader(GL.VERTEX_SHADER), fragment = gl.createShader(GL.FRAGMENT_SHADER);
      const program = gl.createProgram();
      const vertexArray = gl.createVertexArray();
      const sampler = gl.createSampler();
      if (!vertex || !fragment || !program || !vertexArray || !sampler) return -ENOMEM;
      for (const [shader, source] of [[vertex, LEVEL_COPY_VERTEX], [fragment, LEVEL_COPY_FRAGMENT]] as const) {
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
      }
      gl.linkProgram(program);
      gl.deleteShader(vertex);
      gl.deleteShader(fragment);
      if (!gl.getProgramParameter(program, GL.LINK_STATUS)) {
        console.error(`kgpu: the level copy program did not link: ${gl.getProgramInfoLog(program)}`);
        return -EIO;
      }
      for (const [pname, value] of [[GL.TEXTURE_MIN_FILTER, GL.NEAREST], [GL.TEXTURE_MAG_FILTER, GL.NEAREST],
        [GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE], [GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE]]) {
        gl.samplerParameteri(sampler, pname, value);
      }
      const uniforms = new Map<string, unknown>();
      for (const name of ["uFlat", "uCube", "uFace", "uSize"]) uniforms.set(name, gl.getUniformLocation(program, name));
      levelCopy = { program, vertexArray, sampler, uniforms };
    }
    const scratch = gl.createTexture();
    copyDraw ??= gl.createFramebuffer();
    if (!scratch || !copyDraw) {
      if (scratch) gl.deleteTexture(scratch);
      return -ENOMEM;
    }
    unbindAll();
    held.fixed = null;
    gl.bindTexture(GL.TEXTURE_2D, scratch);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, width, height, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
    gl.bindTexture(GL.TEXTURE_2D, null);
    gl.bindFramebuffer(GL.FRAMEBUFFER, copyDraw);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, scratch, 0);
    gl.viewport(0, 0, width, height);
    for (const cap of [GL.SCISSOR_TEST, GL.BLEND, GL.DEPTH_TEST, GL.STENCIL_TEST, GL.CULL_FACE, GL.DITHER,
      GL.SAMPLE_ALPHA_TO_COVERAGE, GL.SAMPLE_COVERAGE, GL.POLYGON_OFFSET_FILL]) gl.disable(cap);
    gl.colorMask(true, true, true, true);
    gl.useProgram(levelCopy.program);
    gl.bindVertexArray(levelCopy.vertexArray);
    // The 2D sampler on unit 0 and the cube one on unit 1, so the two
    // types never share a unit. Only `level` is sampled: the base and
    // maximum levels are set to it for the draw, and afterwards to what
    // the texture object held, which siblings still sampling the old
    // storage read. The sampler goes through `bindSampler`, so `held`
    // names what GL holds.
    const unit = target === GL.TEXTURE_CUBE_MAP ? 1 : 0;
    gl.activeTexture(GL.TEXTURE0 + unit);
    gl.bindTexture(target, from);
    bindSampler(unit, levelCopy.sampler);
    gl.texParameteri(target, GL.TEXTURE_BASE_LEVEL, level);
    gl.texParameteri(target, GL.TEXTURE_MAX_LEVEL, level);
    gl.uniform1iv(levelCopy.uniforms.get("uFlat"), Int32Array.of(0));
    gl.uniform1iv(levelCopy.uniforms.get("uCube"), Int32Array.of(1));
    const faceIndex = target === GL.TEXTURE_CUBE_MAP ? face - GL.TEXTURE_CUBE_MAP_POSITIVE_X : -1;
    gl.uniform1iv(levelCopy.uniforms.get("uFace"), Int32Array.of(faceIndex));
    gl.uniform2fv(levelCopy.uniforms.get("uSize"), Float32Array.of(width, height));
    gl.drawArrays(GL.TRIANGLES, 0, 3);
    gl.texParameteri(target, GL.TEXTURE_BASE_LEVEL, params.get(GL.TEXTURE_BASE_LEVEL)?.value ?? 0);
    gl.texParameteri(target, GL.TEXTURE_MAX_LEVEL, params.get(GL.TEXTURE_MAX_LEVEL)?.value ?? 1000);
    bindSampler(unit, null);
    gl.bindTexture(target, null);
    gl.activeTexture(GL.TEXTURE0);
    // The scratch framebuffer is the read framebuffer of the copy.
    gl.bindTexture(to.target, to.texture);
    gl.copyTexSubImage2D(face, level, 0, 0, 0, 0, width, height);
    gl.bindTexture(to.target, null);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, null, 0);
    gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
    gl.useProgram(null);
    gl.bindVertexArray(null);
    gl.deleteTexture(scratch);
    return 0;
  };
  /** Write `depth` and `stencil` into the `width` x `height` rectangle at
   * (`x`, `y`) of image (`face`, `level`), or layer `layer` of a 2D array
   * image `level`, of the DEPTH32F_STENCIL8 texture `own`, as an upload of
   * FLOAT_32_UNSIGNED_INT_24_8_REV texels would: WebGL 2 takes no data of
   * that type (WebGL 2.0, "Differences Between WebGL and OpenGL ES 3.0"),
   * so the texels are drawn. The depths and stencil indices go into R32F
   * and R8UI scratch textures; the image is attached as the depth and
   * stencil of a framebuffer of its own, with its texture's base and
   * maximum levels set to `level` for the draw, since WebGL 2 attaches a
   * level past the base of a texture that is not mipmap complete as an
   * incomplete attachment (ES 3.0.6 §4.4.4.1); then one draw writes each
   * depth through the depth test with ALWAYS, and after a clear of the
   * rectangle's stencil to 0, one draw per bit sets the bits that are set.
   * The scissor box is the rectangle. The draw owns the GL context for its
   * length, as `keepByDraw`'s does: what `held` names is released first,
   * everything is unbound after, and the fixed-function state is left for
   * the next draw or clear to apply again (`held.fixed`). -ENOTSUP, with
   * nothing written, if the image cannot be attached. */
  const depthStencilByDraw = (own: Texture, face: number, level: number, x: number, y: number, layer: number,
    width: number, height: number, depth: Float32Array, stencil: Uint8Array): number => {
    if (!depthStencilDraw) {
      const vertex = gl.createShader(GL.VERTEX_SHADER), fragment = gl.createShader(GL.FRAGMENT_SHADER);
      const program = gl.createProgram();
      const vertexArray = gl.createVertexArray();
      if (!vertex || !fragment || !program || !vertexArray) return -ENOMEM;
      for (const [shader, source] of [[vertex, LEVEL_COPY_VERTEX], [fragment, DEPTH_STENCIL_FRAGMENT]] as const) {
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
      }
      gl.linkProgram(program);
      gl.deleteShader(vertex);
      gl.deleteShader(fragment);
      if (!gl.getProgramParameter(program, GL.LINK_STATUS)) {
        console.error(`kgpu: the depth-stencil upload program did not link: ${gl.getProgramInfoLog(program)}`);
        return -EIO;
      }
      const uniforms = new Map<string, unknown>();
      for (const name of ["uDepth", "uStencil", "uOrigin", "uBit"]) {
        uniforms.set(name, gl.getUniformLocation(program, name));
      }
      depthStencilDraw = { program, vertexArray, uniforms };
    }
    const depthTexture = gl.createTexture(), stencilTexture = gl.createTexture();
    depthStencilTarget ??= gl.createFramebuffer();
    if (!depthTexture || !stencilTexture || !depthStencilTarget) {
      if (depthTexture) gl.deleteTexture(depthTexture);
      if (stencilTexture) gl.deleteTexture(stencilTexture);
      return -ENOMEM;
    }
    unbindAll();
    held.fixed = null;
    const levelRange = (base: number, max: number) => {
      gl.bindTexture(own.target, own.texture);
      gl.texParameteri(own.target, GL.TEXTURE_BASE_LEVEL, base);
      gl.texParameteri(own.target, GL.TEXTURE_MAX_LEVEL, max);
      gl.bindTexture(own.target, null);
    };
    levelRange(level, level);
    // The depths on unit 0 and the stencil indices on unit 1, read with
    // texelFetch, which needs no filter but a complete texture: NEAREST,
    // as R32F and integer textures are complete only without filtering.
    gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
    for (const [unit, texture, internalformat, format, type, pixels] of [
      [0, depthTexture, GL.R32F, GL.RED, GL.FLOAT, depth],
      [1, stencilTexture, GL.R8UI, GL.RED_INTEGER, GL.UNSIGNED_BYTE, stencil],
    ] as const) {
      gl.activeTexture(GL.TEXTURE0 + unit);
      gl.bindTexture(GL.TEXTURE_2D, texture);
      gl.texImage2D(GL.TEXTURE_2D, 0, internalformat, width, height, 0, format, type, pixels);
      gl.texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST);
      gl.texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.NEAREST);
    }
    gl.bindFramebuffer(GL.FRAMEBUFFER, depthStencilTarget);
    if (own.target === GL.TEXTURE_2D_ARRAY) {
      gl.framebufferTextureLayer(GL.FRAMEBUFFER, GL.DEPTH_STENCIL_ATTACHMENT, own.texture, level, layer);
    } else {
      gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_STENCIL_ATTACHMENT, face, own.texture, level);
    }
    let result = -ENOTSUP;
    if (gl.checkFramebufferStatus(GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE) {
      const uniforms = depthStencilDraw.uniforms;
      gl.viewport(x, y, width, height);
      gl.enable(GL.SCISSOR_TEST);
      gl.scissor(x, y, width, height);
      for (const cap of [GL.BLEND, GL.CULL_FACE, GL.DITHER, GL.SAMPLE_ALPHA_TO_COVERAGE, GL.SAMPLE_COVERAGE,
        GL.POLYGON_OFFSET_FILL, GL.STENCIL_TEST]) gl.disable(cap);
      gl.colorMask(false, false, false, false);
      gl.useProgram(depthStencilDraw.program);
      gl.bindVertexArray(depthStencilDraw.vertexArray);
      gl.uniform1iv(uniforms.get("uDepth"), Int32Array.of(0));
      gl.uniform1iv(uniforms.get("uStencil"), Int32Array.of(1));
      gl.uniform2iv(uniforms.get("uOrigin"), Int32Array.of(x, y));
      // Depth: written only with the depth test on.
      gl.enable(GL.DEPTH_TEST);
      gl.depthFunc(GL.ALWAYS);
      gl.depthMask(true);
      gl.uniform1iv(uniforms.get("uBit"), Int32Array.of(-1));
      gl.drawArrays(GL.TRIANGLES, 0, 3);
      // Stencil: cleared, then each bit plane through its writemask.
      gl.disable(GL.DEPTH_TEST);
      gl.depthMask(false);
      gl.stencilMask(0xff);
      gl.clearBufferiv(GL.STENCIL, 0, Int32Array.of(0));
      gl.enable(GL.STENCIL_TEST);
      gl.stencilFuncSeparate(GL.FRONT_AND_BACK, GL.ALWAYS, 0xff, 0xff);
      gl.stencilOpSeparate(GL.FRONT_AND_BACK, GL.KEEP, GL.KEEP, GL.REPLACE);
      for (let bit = 0; bit < 8; bit++) {
        gl.stencilMask(1 << bit);
        gl.uniform1iv(uniforms.get("uBit"), Int32Array.of(bit));
        gl.drawArrays(GL.TRIANGLES, 0, 3);
      }
      result = 0;
    }
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_STENCIL_ATTACHMENT, GL.TEXTURE_2D, null, 0);
    gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
    gl.useProgram(null);
    gl.bindVertexArray(null);
    gl.bindTexture(GL.TEXTURE_2D, null);
    gl.activeTexture(GL.TEXTURE0);
    gl.bindTexture(GL.TEXTURE_2D, null);
    // The level range the texture object held, which `textureParam` set.
    levelRange(own.params.get(GL.TEXTURE_BASE_LEVEL)?.value ?? 0, own.params.get(GL.TEXTURE_MAX_LEVEL)?.value ?? 1000);
    gl.deleteTexture(depthTexture);
    gl.deleteTexture(stencilTexture);
    return result;
  };
  /** Copy `width` x `height` pixels of `from` into `to`, both color images
   * WebGL 2 can attach, with a blit: no fragment operation but the
   * scissor test applies, which is turned off (each context's draws and
   * clears apply theirs again). */
  const blitImage = (from: ImageStorage, to: ImageStorage, width: number, height: number): number => {
    copyRead ??= gl.createFramebuffer();
    copyDraw ??= gl.createFramebuffer();
    if (!copyRead || !copyDraw) return -ENOMEM;
    if (attachImage(GL.READ_FRAMEBUFFER, copyRead, from) && attachImage(GL.DRAW_FRAMEBUFFER, copyDraw, to)) {
      held.fixed = null;
      gl.disable(GL.SCISSOR_TEST);
      gl.blitFramebuffer(0, 0, width, height, 0, 0, width, height, GL.COLOR_BUFFER_BIT, GL.NEAREST);
    }
    detachCopyTargets();
    return 0;
  };
  /** End a sibling relation (orphaning, OES_EGL_image): the texture gets
   * fresh storage of its own with the parameters it had. false if WebGL
   * gives no texture. */
  const orphan = (texture: Texture): boolean => {
    if (!texture.sibling) return true;
    releaseTexture(texture);
    const fresh = gl.createTexture();
    if (!fresh) return false;
    texture.texture = fresh;
    bindTextureObject(texture.target, fresh);
    applyTextureParams(texture.target, texture.params);
    return true;
  };
  /** Give kgpu renderbuffer `name` storage of `samples` samples (0: single
   * sampled). */
  const storeRenderbuffer = (context: number, name: number, samples: number, internalformat: number, width: number,
    height: number): number => {
    const state = contexts.get(context);
    let renderbuffer = state?.renderbuffers.get(name);
    if (!state || renderbuffer === undefined) return -ENOENT;
    // Re-specifying a sibling orphans it: it has its own storage again,
    // in a fresh object, since a sibling let go of its own.
    const sibling = state.renderbufferSiblings.get(name);
    if (typeof sibling === "object") unref(sibling.shared);
    state.renderbufferSiblings.delete(name);
    // An image's source keeps its storage for the image; the
    // renderbuffer gets a fresh object (OES_EGL_image's orphaning).
    const shared = state.renderbufferShared.get(name);
    if (shared || renderbuffer === null) {
      const fresh = gl.createRenderbuffer();
      if (!fresh) return -ENOMEM;
      state.renderbufferShared.delete(name);
      if (shared) unref(shared);
      state.renderbuffers.set(name, fresh);
      renderbuffer = fresh;
    }
    bindRenderbuffer(renderbuffer);
    if (samples > 0) gl.renderbufferStorageMultisample(GL.RENDERBUFFER, samples, internalformat, width, height);
    else gl.renderbufferStorage(GL.RENDERBUFFER, internalformat, width, height);
    return 0;
  };
  /** Bind the context's target for GL work: its bound framebuffer object,
   * else its bound surface's framebuffer. */
  const target = (context: number): Context | null => {
    const state = contexts.get(context);
    const framebuffer = state?.boundFramebuffer?.framebuffer ?? state?.bound?.framebuffer;
    if (!state || !framebuffer) return null;
    bindFramebuffer(GL.FRAMEBUFFER, framebuffer);
    return state;
  };
  /** Bind the context's target for a read or copy of its color: as
   * `target`, but a multisampled window's resolved frame in place of its
   * samples, which WebGL 2 never reads or copies from. The guest driver
   * resolves the samples into the frame first (EGL 1.5 §3.4). */
  const readTarget = (context: number): Context | null => {
    const state = contexts.get(context);
    const resolved = state?.boundFramebuffer ? null : state?.bound?.window?.resolved;
    if (!state || !resolved) return target(context);
    bindFramebuffer(GL.FRAMEBUFFER, resolved);
    return state;
  };
  /** Bind the context's target for a clear, under the state every clear
   * obeys: the scissor, the write masks and dither, but not the viewport.
   * Every one of the context's values is applied. */
  const clearTarget = (context: number): Context | null => {
    const state = target(context);
    if (!state) return null;
    held.fixed = null;
    (state.scissorTest ? gl.enable : gl.disable).call(gl, GL.SCISSOR_TEST);
    gl.scissor(...state.scissor);
    (state.dither ? gl.enable : gl.disable).call(gl, GL.DITHER);
    gl.colorMask(...state.colorMask);
    gl.depthMask(state.depthMask);
    gl.stencilMaskSeparate(GL.FRONT, state.stencilMask[0]);
    gl.stencilMaskSeparate(GL.BACK, state.stencilMask[1]);
    gl.viewport(...state.viewport);
    return state;
  };
  /** Bind the context's texture `name` to its target for GL work. */
  const bindTexture = (context: number, name: number): Texture | null => {
    const texture = contexts.get(context)?.textures.get(name);
    if (!texture) return null;
    bindTextureObject(texture.target, texture.texture);
    return texture;
  };
  /** Set one of a kgpu texture's parameters: on its own sampler for a
   * sibling (never on the BO's or image's shared texture object, which
   * other holders sample too), else on its texture object, with the call
   * `param.float` names. */
  const setTextureParam = (context: number, name: number, pname: number, param: ParamValue): number => {
    const own = contexts.get(context)?.textures.get(name);
    if (!own) return -ENOENT;
    own.params.set(pname, param);
    if (own.sibling) {
      if (param.float) gl.samplerParameterf(own.sibling.sampler, pname, param.value);
      else gl.samplerParameteri(own.sibling.sampler, pname, param.value);
      return 0;
    }
    const texture = bindTexture(context, name);
    if (!texture) return -ENOENT;
    if (param.float) gl.texParameterf(texture.target, pname, param.value);
    else gl.texParameteri(texture.target, pname, param.value);
    return 0;
  };
  /** The upload's bytes as the array view WebGL 2 takes for `type` (WebGL
   * 2.0 texImage2D's table): it refuses any other view. The executor has
   * checked the type, and that no FLOAT_32_UNSIGNED_INT_24_8_REV data
   * reaches here, which no view carries. */
  const typed = (pixels: Uint8Array, type: number): ArrayBufferView => {
    // The shell hands each upload in a buffer of its own, at offset 0, so
    // every element size is aligned.
    const view = <T>(make: new (b: ArrayBufferLike, o: number, n: number) => T, size: number): T =>
      new make(pixels.buffer, pixels.byteOffset, pixels.byteLength / size);
    switch (type) {
      case GL.BYTE: return view(Int8Array, 1);
      case GL.SHORT: return view(Int16Array, 2);
      case GL.UNSIGNED_SHORT: case GL.UNSIGNED_SHORT_5_6_5: case GL.UNSIGNED_SHORT_4_4_4_4:
      case GL.UNSIGNED_SHORT_5_5_5_1: case GL.HALF_FLOAT:
        return view(Uint16Array, 2);
      case GL.INT: return view(Int32Array, 4);
      case GL.UNSIGNED_INT: case GL.UNSIGNED_INT_2_10_10_10_REV: case GL.UNSIGNED_INT_10F_11F_11F_REV:
      case GL.UNSIGNED_INT_5_9_9_9_REV: case GL.UNSIGNED_INT_24_8:
        return view(Uint32Array, 4);
      case GL.FLOAT: return view(Float32Array, 4);
      default: return pixels;
    }
  };
  /** Bind the upload vertex array object, creating it the first time;
   * false if it cannot be created. */
  const bindUploadVertexArray = (): boolean => {
    uploadVertexArray ??= gl.createVertexArray();
    if (!uploadVertexArray) return false;
    bindVertexArray(uploadVertexArray);
    return true;
  };
  /** Bind twin `twin` of the context's buffer `name` for a store or a
   * first bind, and return the target, or a negative errno: -ENOENT if it
   * has no such twin, -ENOMEM if the upload vertex array object cannot be
   * created. */
  const bindTwin = (context: number, name: number, twin: number): number => {
    const buffer = contexts.get(context)?.buffers.get(name)?.[twin];
    if (!buffer) return -ENOENT;
    if (twin === OTHER) {
      bindBuffer(GL.COPY_WRITE_BUFFER, buffer);
      return GL.COPY_WRITE_BUFFER;
    }
    if (!bindUploadVertexArray()) return -ENOMEM;
    bindBuffer(GL.ELEMENT_ARRAY_BUFFER, buffer);
    return GL.ELEMENT_ARRAY_BUFFER;
  };
  /** The 1x1 textures a unit samples in place of an incomplete texture,
   * one per target and sampler kind (kgpu_stream::uni::SampleKind), shared
   * by every context: (0, 0, 0, 1) of normalized, signed or unsigned
   * integer components, or a depth of 0 compared with NEVER, which a
   * shadow sampler reads as 0. The executor chose which. */
  const BLACK_IMAGES: Record<number, [internalformat: number, format: number, type: number, pixel: ArrayBufferView]> = {
    0: [GL.RGBA, GL.RGBA, GL.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 255])],
    1: [GL.RGBA8I, GL.RGBA_INTEGER, GL.BYTE, new Int8Array([0, 0, 0, 1])],
    2: [GL.RGBA8UI, GL.RGBA_INTEGER, GL.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 1])],
    3: [GL.DEPTH_COMPONENT16, GL.DEPTH_COMPONENT, GL.UNSIGNED_SHORT, new Uint16Array([0])],
  };
  const black = new Map<string, unknown>();
  const blackTexture = (target: number, kind: number): unknown => {
    const key = `${target}:${kind}`;
    let texture = black.get(key);
    if (texture) return texture;
    const image = BLACK_IMAGES[kind];
    if (!image) return null;
    texture = gl.createTexture();
    if (!texture) return null;
    bindTextureObject(target, texture);
    gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
    const [internalformat, format, type, pixel] = image;
    if (target === GL.TEXTURE_3D || target === GL.TEXTURE_2D_ARRAY) {
      gl.texImage3D(target, 0, internalformat, 1, 1, 1, 0, format, type, pixel);
    } else {
      const faces = target === GL.TEXTURE_CUBE_MAP
        ? [0, 1, 2, 3, 4, 5].map(i => GL.TEXTURE_CUBE_MAP_POSITIVE_X + i)
        : [target];
      for (const face of faces) gl.texImage2D(face, 0, internalformat, 1, 1, 0, format, type, pixel);
    }
    // Integer and depth images are complete only with NEAREST filters
    // (ES 3.0.6 §3.8.13).
    gl.texParameteri(target, GL.TEXTURE_MIN_FILTER, GL.NEAREST);
    gl.texParameteri(target, GL.TEXTURE_MAG_FILTER, GL.NEAREST);
    if (format === GL.DEPTH_COMPONENT) {
      gl.texParameteri(target, GL.TEXTURE_COMPARE_MODE, GL.COMPARE_REF_TO_TEXTURE);
      gl.texParameteri(target, GL.TEXTURE_COMPARE_FUNC, GL.NEVER);
    }
    black.set(key, texture);
    return texture;
  };
  /** The fixed-function state a draw of `state` applies, as words: the
   * viewport, scissor box, scissor test, dither, color and depth masks,
   * then the draw state's 31 wire words (`encodeDrawState`). One scratch
   * array, reused per draw. */
  const fixedScratch = new Uint32Array(14 + 31);
  const fixedScratchFloats = new Float32Array(fixedScratch.buffer);
  const fixedWords = (state: Context): Uint32Array => {
    const w = fixedScratch;
    state.viewport.forEach((v, i) => { w[i] = v; });
    state.scissor.forEach((v, i) => { w[4 + i] = v; });
    w[8] = +state.scissorTest; w[9] = +state.dither;
    state.colorMask.forEach((v, i) => { w[10 + i] = +v; });
    w[13] = +state.depthMask;
    encodeDrawState(state.draw, w, 14, fixedScratchFloats);
    return w;
  };
  /** Whether `key` differs from the fixed-function words GL holds. */
  const fixedChanged = (key: Uint32Array): boolean => {
    if (!held.fixed) return true;
    for (let i = 0; i < key.length; i++) if (held.fixed[i] !== key[i]) return true;
    return false;
  };
  /** Apply everything a draw of `context` reads to the GL context, which
   * other contexts' work shares (each binding through `held`): the target,
   * the clear-time and draw-time state, the program, the vertex array
   * object, the current values and the sampled units. Null without a
   * target. */
  const prepareDraw = (context: number): Context | null => {
    const state = target(context);
    if (!state) return null;
    const d = state.draw;
    // Compared word by word, floats by their bits: a key that printed the
    // values (JSON) would map NaN and the infinities to one string.
    const key = fixedWords(state);
    if (fixedChanged(key)) {
      gl.viewport(...state.viewport);
      (state.scissorTest ? gl.enable : gl.disable).call(gl, GL.SCISSOR_TEST);
      gl.scissor(...state.scissor);
      (state.dither ? gl.enable : gl.disable).call(gl, GL.DITHER);
      gl.colorMask(...state.colorMask);
      gl.depthMask(state.depthMask);
      const cap = (on: boolean, capability: number) => (on ? gl.enable : gl.disable).call(gl, capability);
      cap((d.flags & DRAW_FLAGS.BLEND) !== 0, GL.BLEND);
      cap((d.flags & DRAW_FLAGS.DEPTH_TEST) !== 0, GL.DEPTH_TEST);
      cap((d.flags & DRAW_FLAGS.STENCIL_TEST) !== 0, GL.STENCIL_TEST);
      cap((d.flags & DRAW_FLAGS.CULL_FACE) !== 0, GL.CULL_FACE);
      cap((d.flags & DRAW_FLAGS.POLYGON_OFFSET_FILL) !== 0, GL.POLYGON_OFFSET_FILL);
      cap((d.flags & DRAW_FLAGS.SAMPLE_ALPHA_TO_COVERAGE) !== 0, GL.SAMPLE_ALPHA_TO_COVERAGE);
      cap((d.flags & DRAW_FLAGS.SAMPLE_COVERAGE) !== 0, GL.SAMPLE_COVERAGE);
      gl.blendEquationSeparate(...d.blendEquation);
      gl.blendFuncSeparate(...d.blendFunc);
      gl.blendColor(...d.blendColor);
      gl.depthFunc(d.depthFunc);
      gl.depthRange(...d.depthRange);
      for (const [face, ops] of [[GL.FRONT, d.stencilOps[0]], [GL.BACK, d.stencilOps[1]]] as const) {
        gl.stencilFuncSeparate(face, ops[0], d.stencilRef, d.stencilValueMask);
        gl.stencilOpSeparate(face, ops[1], ops[2], ops[3]);
      }
      // A draw writes stencil through its own writemask, one for both
      // faces as WebGL requires; a clear applies the clear-time masks.
      gl.stencilMask(d.stencilWritemask);
      gl.cullFace(d.cullFace);
      gl.frontFace(d.frontFace);
      gl.polygonOffset(...d.polygonOffset);
      gl.sampleCoverage(d.sampleCoverageValue, (d.flags & DRAW_FLAGS.SAMPLE_COVERAGE_INVERT) !== 0);
      gl.lineWidth(d.lineWidth);
      if (held.fixed) held.fixed.set(key);
      else held.fixed = key.slice();
    }
    useProgram(state.programs.get(state.program)?.program ?? null);
    bindVertexArray(state.vertexArray);
    for (let i = 0; i < ATTRIBS; i++) vertexAttrib(i, state.currentKind[i]!, state.current, i * 4);
    for (const [unit, { target: unitTarget, texture, black: kind }] of state.units) {
      activeTexture(unit);
      const bound = texture === 0 ? undefined : state.textures.get(texture);
      bindTextureObject(unitTarget, texture === 0 ? blackTexture(unitTarget, kind) : bound?.texture ?? null);
      // The guest driver chose the unit's sampling parameters: a sampler
      // object of its own, or the texture's. A texture keeps its own on its
      // texture object, so no sampler is bound for it, except a sibling,
      // whose texture object is shared storage: its own are on its
      // sampler. Every unit binds, since another context's draw may have
      // left a sampler on it.
      const guest = state.unitSamplers.get(unit);
      bindSampler(unit, guest === undefined ? bound?.sibling?.sampler ?? null : state.samplers.get(guest) ?? null);
    }
    return state;
  };
  /** After a draw: the current values of the arrays it read are treated
   * as unknown, so they are set again before they are next read. A
   * refusal stays pending for the executor's run check. */
  const drawn = (state: Context): number => {
    for (let i = 0; i < ATTRIBS; i++) if (state.enabled & (1 << i)) held.currentKind[i] = UNKNOWN_VALUE;
    return 0;
  };
  /** GL error flags `checkEachCall` read after a call, oldest first, which
   * `getError` answers before asking GL again. */
  // --- The presenter (slice 5 Task 8b) ---------------------------------
  //
  // One frame: the primary plane, the cursor and the gamma LUT composed by
  // one fragment shader into the default framebuffer, the display, every
  // pixel of it, then taken with `transferToImageBitmap` in the same call,
  // so nothing a frame drew survives into the next (a new drawing buffer
  // replaces the taken one) and nothing else ever draws there (the
  // sentinel above). The executor decided every argument: what is shown,
  // the unpack variant, the viewport. The shader holds the conversions to
  // `host/src/dri/scanout-format.ts`, `kms-gamma.ts` and `cursor-plane.ts`
  // bit for bit, in integer arithmetic.
  const PRESENT_VERTEX = `#version 300 es
void main() {
  vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}`;
  const PRESENT_FRAGMENT = `#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;
precision highp sampler2D;
uniform usampler2D uPlaneU;
uniform sampler2D uPlaneF;
uniform usampler2D uCursorU;
uniform sampler2D uCursorF;
uniform usampler2D uLut;
// 0 black, else crate::scanout::shader (1 BGRX8 ... 8 a kgpu BO).
uniform int uSource;
uniform ivec4 uSrc;
uniform ivec2 uMode;
uniform ivec4 uViewport;
uniform int uDisplayHeight;
uniform int uCursor;
uniform ivec4 uCursorRect;
uniform int uGamma;
out vec4 fragColor;
uint reduce10(uint v) { return (v * 510u + 1023u) / 2046u; }
// A half float's bits to 8 bits, in integers (crates/gpu-executor
// scanout.rs reduce_half_bits, Task 8b review M5): no NaN or Inf has to
// survive a float texture or isnan, which GLSL ES 3.00 lets be false.
uint reduceHalf(uint h) {
  uint e = (h >> 10u) & 31u, m = h & 1023u;
  if ((h & 0x8000u) != 0u || (e == 31u && m != 0u)) return 0u;
  if (e >= 15u) return 255u;
  uint k = e == 0u ? 24u : 25u - e;
  return ((e == 0u ? m : (m | 1024u)) * 510u + (1u << k)) >> (k + 1u);
}
uint unorm8(float x) { return uint(floor(x * 255.0 + 0.5)); }
uvec3 plane(ivec2 t) {
  if (uSource == 1) { uvec4 b = texelFetch(uPlaneU, t, 0); return uvec3(b.b, b.g, b.r); }
  if (uSource == 2) { return texelFetch(uPlaneU, t, 0).rgb; }
  if (uSource == 3) {
    uint w = texelFetch(uPlaneU, t, 0).r;
    uint r = w >> 11u, g = (w >> 5u) & 63u, b = w & 31u;
    return uvec3((r << 3u) | (r >> 2u), (g << 2u) | (g >> 4u), (b << 3u) | (b >> 2u));
  }
  if (uSource == 4) { vec4 f = texelFetch(uPlaneF, t, 0); return uvec3(unorm8(f.r), unorm8(f.g), 0u); }
  if (uSource == 5 || uSource == 6) {
    uint w = texelFetch(uPlaneU, t, 0).r;
    uint low = reduce10(w & 1023u), mid = reduce10((w >> 10u) & 1023u), high = reduce10((w >> 20u) & 1023u);
    return uSource == 5 ? uvec3(high, mid, low) : uvec3(low, mid, high);
  }
  if (uSource == 7) { uvec4 h = texelFetch(uPlaneU, t, 0); return uvec3(reduceHalf(h.r), reduceHalf(h.g), reduceHalf(h.b)); }
  vec4 f = texelFetch(uPlaneF, t, 0);
  return uvec3(unorm8(f.r), unorm8(f.g), unorm8(f.b));
}
uint lut(uint v, int channel) { return min(255u, (texelFetch(uLut, ivec2(int(v), channel), 0).r + 128u) >> 8u); }
void main() {
  int x = int(gl_FragCoord.x), y = uDisplayHeight - 1 - int(gl_FragCoord.y);
  if (x < uViewport.x || y < uViewport.y || x >= uViewport.x + uViewport.z || y >= uViewport.y + uViewport.w) {
    fragColor = vec4(0.0, 0.0, 0.0, 1.0);
    return;
  }
  // Display pixel -> mode pixel -> plane texel, each nearest.
  int mx = ((x - uViewport.x) * uMode.x * 2 + uMode.x) / (uViewport.z * 2);
  int my = ((y - uViewport.y) * uMode.y * 2 + uMode.y) / (uViewport.w * 2);
  uvec3 c = uvec3(0u);
  if (uSource != 0) {
    c = plane(ivec2(uSrc.x + (mx * uSrc.z * 2 + uSrc.z) / (uMode.x * 2), uSrc.y + (my * uSrc.w * 2 + uSrc.w) / (uMode.y * 2)));
  }
  if (uCursor != 0) {
    ivec2 p = ivec2(mx, my) - uCursorRect.xy;
    if (p.x >= 0 && p.y >= 0 && p.x < uCursorRect.z && p.y < uCursorRect.w) {
      uvec4 s;
      if (uCursor == 1) { uvec4 b = texelFetch(uCursorU, p, 0); s = uvec4(b.b, b.g, b.r, b.a); }
      else { vec4 f = texelFetch(uCursorF, p, 0); s = uvec4(unorm8(f.r), unorm8(f.g), unorm8(f.b), unorm8(f.a)); }
      // round(src + dst * (255 - a) / 255), premultiplied source-over.
      c = min(uvec3(255u), (2u * (s.rgb * 255u + c * (255u - s.a)) + 255u) / 510u);
    }
  }
  if (uGamma != 0) c = uvec3(lut(c.r, 0), lut(c.g, 1), lut(c.b, 2));
  fragColor = vec4(vec3(c) / 255.0, 1.0);
}`;
  interface Presenter {
    program: unknown;
    vertexArray: unknown;
    sampler: unknown;
    uniforms: Map<string, unknown>;
    /** Units 0-4: plane (integer), plane (float), cursor (integer),
     * cursor (float), LUT. Each holds a 1x1 texture of its kind until a
     * real one is uploaded, so every sampler the shader declares is
     * complete. */
    plane: unknown;
    planeKind: "u" | "f";
    /** The plane texture's storage (`internal:width:height`), so a plane
     * of the same shape is re-specified in place each vblank. */
    planeShape: string;
    cursor: unknown;
    cursorShape: string;
    lut: unknown;
    dummyU: unknown;
    dummyF: unknown;
  }
  let presenter: Presenter | null = null;
  let taken: KgpuFrame | null = null;
  let warnedNoCanvas = false;
  const presentCanvas = canvas as unknown as {
    width: number; height: number; transferToImageBitmap?: () => ImageBitmap;
  } | null;
  const ownTexture = (internalFormat: number, format: number, type: number, width: number, height: number,
    pixels: ArrayBufferView | null): unknown => {
    const texture = gl.createTexture();
    if (!texture) return null;
    gl.bindTexture(GL.TEXTURE_2D, texture);
    gl.texImage2D(GL.TEXTURE_2D, 0, internalFormat, width, height, 0, format, type, pixels);
    gl.bindTexture(GL.TEXTURE_2D, null);
    return texture;
  };
  /** The present program's compile and link, issued without asking for
   * their status, so the driver can finish them in the background before
   * the first frame asks (WHY: a first frame that compiles stalled the
   * GPU worker's vblanks by about 400 ms in Chromium). */
  let compiling: { vertex: unknown; fragment: unknown; program: unknown } | null = null;
  const beginPresenterCompile = () => {
    if (compiling) return compiling;
    const vertex = gl.createShader(GL.VERTEX_SHADER), fragment = gl.createShader(GL.FRAGMENT_SHADER);
    const program = gl.createProgram();
    if (!vertex || !fragment || !program) return null;
    for (const [shader, source] of [[vertex, PRESENT_VERTEX], [fragment, PRESENT_FRAGMENT]] as const) {
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    compiling = { vertex, fragment, program };
    return compiling;
  };
  const ensurePresenter = (): Presenter | number => {
    if (presenter) return presenter;
    const begun = beginPresenterCompile();
    if (!begun) return -ENOMEM;
    const { vertex, fragment, program } = begun;
    for (const shader of [vertex, fragment]) {
      if (!gl.getShaderParameter(shader, GL.COMPILE_STATUS)) {
        console.error(`kgpu: the present shader did not compile: ${gl.getShaderInfoLog(shader)}`);
        return -EIO;
      }
    }
    gl.deleteShader(vertex);
    gl.deleteShader(fragment);
    if (!gl.getProgramParameter(program, GL.LINK_STATUS)) {
      console.error(`kgpu: the present program did not link: ${gl.getProgramInfoLog(program)}`);
      return -EIO;
    }
    const uniforms = new Map<string, unknown>();
    for (const name of ["uPlaneU", "uPlaneF", "uCursorU", "uCursorF", "uLut", "uSource", "uSrc", "uMode",
      "uViewport", "uDisplayHeight", "uCursor", "uCursorRect", "uGamma"]) {
      uniforms.set(name, gl.getUniformLocation(program, name));
    }
    const sampler = gl.createSampler();
    const vertexArray = gl.createVertexArray();
    const dummyU = ownTexture(GL.RGBA8UI, GL.RGBA_INTEGER, GL.UNSIGNED_BYTE, 1, 1, new Uint8Array(4));
    const dummyF = ownTexture(GL.RGBA8, GL.RGBA, GL.UNSIGNED_BYTE, 1, 1, new Uint8Array(4));
    if (!sampler || !vertexArray || !dummyU || !dummyF) return -ENOMEM;
    for (const [pname, value] of [[GL.TEXTURE_MIN_FILTER, GL.NEAREST], [GL.TEXTURE_MAG_FILTER, GL.NEAREST],
      [GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE], [GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE]]) {
      gl.samplerParameteri(sampler, pname, value);
    }
    presenter = { program, vertexArray, sampler, uniforms, plane: dummyU, planeKind: "u", planeShape: "", cursor: dummyU,
      cursorShape: "", lut: dummyU, dummyU, dummyF };
    return presenter;
  };
  /** Replace one of the presenter's own textures (never a context's). */
  const replace = (old: unknown, next: unknown, p: Presenter) => {
    if (old !== p.dummyU && old !== p.dummyF && old !== next) gl.deleteTexture(old);
    return next;
  };
  if (options.display === true && !isLost()) beginPresenterCompile();
  /** Unbind everything `held` names (review C1). */
  const unbindAll = () => {
    // Each point is unbound only where `held` names an object: binding
    // null is never refused, so `held` is null only where GL holds
    // nothing, and an object it names may be one a refused bind never
    // made (review C1).
    if (held.program !== null) gl.useProgram(null);
    // An element binding is vertex array object state. The shared upload
    // object's is unbound with it bound (Task 3 review I1): left bound,
    // a later context's refused element bind would let its store land
    // in this context's buffer. The default object's is unbound with it.
    if (uploadVertexArray && (held.elements.get(uploadVertexArray) ?? null) !== null) {
      gl.bindVertexArray(uploadVertexArray);
      gl.bindBuffer(GL.ELEMENT_ARRAY_BUFFER, null);
      gl.bindVertexArray(null);
    } else if (held.vertexArray !== null) {
      gl.bindVertexArray(null);
    }
    if ((held.elements.get(null) ?? null) !== null) gl.bindBuffer(GL.ELEMENT_ARRAY_BUFFER, null);
    // Binding nothing at an indexed point also binds nothing at the
    // generic UNIFORM_BUFFER target.
    for (const point of held.uniformPoints) gl.bindBufferBase(GL.UNIFORM_BUFFER, point, null);
    if (held.uniformPoints.size > 0) held.buffers.set(GL.UNIFORM_BUFFER, null);
    held.uniformPoints.clear();
    for (const [bufferTarget, buffer] of held.buffers) if (buffer !== null) gl.bindBuffer(bufferTarget, null);
    let units = false;
    for (const [key, texture] of held.textures) {
      if (texture === null) continue;
      gl.activeTexture(GL.TEXTURE0 + (key >> 2));
      gl.bindTexture(TEXTURE_TARGETS[key & 3]!, null);
      units = true;
    }
    if (units || held.activeUnit !== 0) gl.activeTexture(GL.TEXTURE0);
    for (const [unit, sampler] of held.samplers) if (sampler !== null) gl.bindSampler(unit, null);
    held.samplers.clear();
    if (held.drawFramebuffer !== sentinel || held.readFramebuffer !== sentinel) gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
    if (held.renderbuffer !== null) gl.bindRenderbuffer(GL.RENDERBUFFER, null);
    held.program = held.vertexArray = held.renderbuffer = null;
    held.drawFramebuffer = held.readFramebuffer = sentinel;
    held.elements.delete(null);
    if (uploadVertexArray) held.elements.delete(uploadVertexArray);
    held.buffers.clear();
    held.textures.clear();
    held.activeUnit = 0;
  };
  const flags: number[] = [];
  const backend: KgpuBackend = {
    getError() {
      return flags.length > 0 ? flags.shift()! : gl.getError();
    },
    releaseBindings() {
      unbindAll();
      // A run's orphaned source storage is copied from only within the run.
      if (pendingOrphan) unref(pendingOrphan.shared);
      pendingOrphan = null;
    },
    forgetState() {
      // After a failed check (Task 3 review M5): a refused fixed-function
      // call or current-value set leaves the cache naming state GL never
      // took, so the next draw applies all of it again.
      held.fixed = null;
      held.currentKind.fill(UNKNOWN_VALUE);
      // A fresh sentinel (Task 8b review I1): whatever a refused call of
      // the run attached to the old one goes with it, so the sentinel the
      // next run meets is incomplete. The new one is bound before the old
      // is deleted, so GL never holds the default framebuffer.
      const fresh = gl.createFramebuffer();
      if (fresh) {
        gl.bindFramebuffer(GL.FRAMEBUFFER, fresh);
        gl.deleteFramebuffer(sentinel);
        sentinel = fresh;
      } else {
        // No new object (a lost renderer): bind the old one again, which
        // a lost context makes inert anyway.
        gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
      }
      held.drawFramebuffer = held.readFramebuffer = sentinel;
    },
    createContext(context) {
      if (contexts.has(context)) return -EEXIST;
      if (isLost()) return -EIO;
      const vertexArray = gl.createVertexArray();
      if (!vertexArray) return -ENOMEM;
      contexts.set(context, newContext(vertexArray));
      return 0;
    },
    destroyContext(context) {
      const state = contexts.get(context);
      if (!state) return;
      contexts.delete(context);
      for (const surface of state.surfaces.values()) release(surface);
      for (const texture of state.textures.values()) releaseTexture(texture);
      // Each element twin is detached from the upload vertex array object
      // by deleting it with that bound; the context's own vertex array
      // object goes with it.
      if (uploadVertexArray) bindVertexArray(uploadVertexArray);
      for (const twins of state.buffers.values()) for (const buffer of twins) if (buffer) deleteBuffer(buffer);
      deleteVertexArray(state.vertexArray);
      for (const fbo of state.framebuffers.values()) deleteFramebuffer(fbo.framebuffer);
      for (const name of state.renderbuffers.keys()) releaseRenderbuffer(state, name);
      for (const sampler of state.samplers.values()) deleteSampler(sampler);
      // The executor ended and deleted every segment first; any left is
      // released all the same.
      if (!isLost()) for (const query of state.queries.values()) gl.deleteQuery(query);
      for (const { program } of state.programs.values()) {
        // A program GL holds stays installed until another is; none is.
        if (held.program === program) useProgram(null);
        gl.deleteProgram(program);
      }
    },
    createSurface(context, name, width, height, depthBits, stencilBits, rgb) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.surfaces.has(name)) return -EEXIST;
      const depth = depthStencilFormat(depthBits, stencilBits);
      if (depth === undefined) return -EINVAL;
      if (isLost()) return -EIO;
      const framebuffer = gl.createFramebuffer();
      const renderbuffer = gl.createRenderbuffer();
      const depthStencil = depth ? gl.createRenderbuffer() : null;
      const surface: Surface = { framebuffer, renderbuffer, depthStencil, window: null };
      if (!framebuffer || !renderbuffer || (depth && !depthStencil)) {
        release(surface);
        return -ENOMEM;
      }
      bindRenderbuffer(renderbuffer);
      // An RGB8 config's pbuffer (stream version 18) reads alpha 1.
      gl.renderbufferStorage(GL.RENDERBUFFER, rgb ? GL.RGB8 : GL.RGBA8, width, height);
      bindFramebuffer(GL.FRAMEBUFFER, framebuffer);
      gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.RENDERBUFFER, renderbuffer);
      if (depth) {
        bindRenderbuffer(depthStencil);
        gl.renderbufferStorage(GL.RENDERBUFFER, depth[0], width, height);
        gl.framebufferRenderbuffer(GL.FRAMEBUFFER, depth[1], GL.RENDERBUFFER, depthStencil);
      }
      // Incomplete is a status WebGL answers, not an error flag: the
      // surface is refused here (EIO). Errors stay for the run check.
      const complete = gl.checkFramebufferStatus(GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE;
      if (!complete) {
        release(surface);
        return -EIO;
      }
      state.surfaces.set(name, surface);
      return 0;
    },
    destroySurface(context, name) {
      const state = contexts.get(context);
      const surface = state?.surfaces.get(name);
      if (!state || !surface) return;
      state.surfaces.delete(name);
      if (state.bound === surface) state.bound = null;
      release(surface);
    },
    bindSurface(context, name) {
      const state = contexts.get(context);
      if (state) state.bound = name === 0 ? null : state.surfaces.get(name) ?? null;
    },
    viewport(context, x, y, w, h) {
      const state = contexts.get(context);
      if (state) state.viewport = [x, y, w, h];
    },
    clearColor(context, r, g, b, a) {
      const state = contexts.get(context);
      if (state) state.clearColor = [r, g, b, a];
    },
    scissor(context, x, y, w, h) {
      const state = contexts.get(context);
      if (state) state.scissor = [x, y, w, h];
    },
    setEnabled(context, cap, on) {
      const state = contexts.get(context);
      if (!state) return;
      if (cap === GL.SCISSOR_TEST) state.scissorTest = on !== 0;
      else if (cap === GL.DITHER) state.dither = on !== 0;
    },
    colorMask(context, r, g, b, a) {
      const state = contexts.get(context);
      if (state) state.colorMask = [r !== 0, g !== 0, b !== 0, a !== 0];
    },
    depthMask(context, on) {
      const state = contexts.get(context);
      if (state) state.depthMask = on !== 0;
    },
    stencilMask(context, front, back) {
      const state = contexts.get(context);
      if (state) state.stencilMask = [front >>> 0, back >>> 0];
    },
    clearDepth(context, depth) {
      const state = contexts.get(context);
      if (state) state.clearDepth = depth;
    },
    clearStencil(context, stencil) {
      const state = contexts.get(context);
      if (state) state.clearStencil = stencil;
    },
    clear(context, mask) {
      const state = clearTarget(context);
      if (!state) return -ENOENT;
      gl.clearColor(...state.clearColor);
      gl.clearDepth(state.clearDepth);
      gl.clearStencil(state.clearStencil);
      gl.clear(mask);
      // A surface was checked complete when it was made; a framebuffer
      // object is complete because the guest driver said so, and a WebGL 2
      // that disagrees refuses the clear, which the run check reports.
      return 0;
    },
    clearBuffer(context, buffer, drawbuffer, kind, value, depth, stencil) {
      if (!clearTarget(context)) return -ENOENT;
      // The executor checked the record: one call per buffer, the value
      // words taken as the type the guest named.
      const words = new Uint32Array(value);
      if (buffer === GL.COLOR && kind === 0) gl.clearBufferfv(GL.COLOR, drawbuffer, new Float32Array(words.buffer));
      else if (buffer === GL.COLOR && kind === 1) gl.clearBufferiv(GL.COLOR, drawbuffer, new Int32Array(words.buffer));
      else if (buffer === GL.COLOR) gl.clearBufferuiv(GL.COLOR, drawbuffer, words);
      else if (buffer === GL.DEPTH) gl.clearBufferfv(GL.DEPTH, 0, new Float32Array([depth, 0, 0, 0]));
      else if (buffer === GL.STENCIL) gl.clearBufferiv(GL.STENCIL, 0, new Int32Array([stencil, 0, 0, 0]));
      else gl.clearBufferfi(GL.DEPTH_STENCIL, 0, depth, stencil);
      return 0;
    },
    blitFramebuffer(context, read, draw, src, dst, mask, filter, resolve) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      const of = (name: number) => name === 0 ? state.bound?.framebuffer : state.framebuffers.get(name)?.framebuffer;
      const from = of(read), to = of(draw);
      if (!from || !to) return -ENOENT;
      // Of the fragment operations only the scissor test affects a blit
      // (ES 3.0.6 §4.3.3): the context's own, which its later draws and
      // clears apply again too.
      held.fixed = null;
      const blit = () => {
        (state.scissorTest ? gl.enable : gl.disable).call(gl, GL.SCISSOR_TEST);
        gl.scissor(...state.scissor);
        gl.blitFramebuffer(src[0]!, src[1]!, src[2]!, src[3]!, dst[0]!, dst[1]!, dst[2]!, dst[3]!, mask, filter);
      };
      // A refused bind leaves the sentinel at that target, so the blit
      // fails with INVALID_FRAMEBUFFER_OPERATION, which the run's check
      // reports, and touches nothing.
      const [width, height, color, depth, stencil] = resolve;
      if (!width) {
        bindFramebuffer(GL.READ_FRAMEBUFFER, from);
        bindFramebuffer(GL.DRAW_FRAMEBUFFER, to);
        blit();
        return 0;
      }
      // WebGL 2 resolves a multisampled read only rectangle for rectangle,
      // and these mirror each other (a window is stored top row first);
      // nor does it blit within one image. Copy the read framebuffer's
      // first `width` by `height` into single-sampled images of the read
      // buffers' formats, unscissored, then blit that copy onto `dst`.
      if (isLost()) return -EIO;
      resolveTarget ??= gl.createFramebuffer();
      if (!resolveTarget) return -ENOMEM;
      if (!bindFramebuffer(GL.DRAW_FRAMEBUFFER, resolveTarget)) return 0;
      // One depth-stencil image holds both when the executor names one
      // format for both points.
      const points: [number, number][] = [];
      if (color) points.push([GL.COLOR_ATTACHMENT0, color]);
      if (depth && depth === stencil) points.push([GL.DEPTH_STENCIL_ATTACHMENT, depth]);
      else {
        if (depth) points.push([GL.DEPTH_ATTACHMENT, depth]);
        if (stencil) points.push([GL.STENCIL_ATTACHMENT, stencil]);
      }
      const images: unknown[] = [];
      for (const [attachment, format] of points) {
        const image = gl.createRenderbuffer();
        if (!image) break;
        images.push(image);
        bindRenderbuffer(image);
        gl.renderbufferStorage(GL.RENDERBUFFER, format, width, height);
        gl.framebufferRenderbuffer(GL.DRAW_FRAMEBUFFER, attachment, GL.RENDERBUFFER, image);
      }
      const result = images.length === points.length ? 0 : -ENOMEM;
      if (result === 0) {
        // The draw buffers of a new framebuffer are COLOR_ATTACHMENT0, and
        // the read buffer too: the scratch images are written, then read.
        bindFramebuffer(GL.READ_FRAMEBUFFER, from);
        gl.disable(GL.SCISSOR_TEST);
        gl.blitFramebuffer(0, 0, width, height, 0, 0, width, height, mask, GL.NEAREST);
        bindFramebuffer(GL.READ_FRAMEBUFFER, resolveTarget);
        bindFramebuffer(GL.DRAW_FRAMEBUFFER, to);
        blit();
      }
      // Detached before deletion: WebGL detaches a deleted renderbuffer
      // only from the bound framebuffer.
      if (bindFramebuffer(GL.DRAW_FRAMEBUFFER, resolveTarget)) {
        for (const [attachment] of points) {
          gl.framebufferRenderbuffer(GL.DRAW_FRAMEBUFFER, attachment, GL.RENDERBUFFER, null);
        }
      }
      for (const image of images) deleteRenderbuffer(image);
      bindFramebuffer(GL.FRAMEBUFFER, sentinel);
      return result;
    },
    invalidateFramebuffer(context, framebuffer, attachments, x, y, w, h) {
      const state = contexts.get(context);
      const target = framebuffer === 0 ? state?.bound?.framebuffer : state?.framebuffers.get(framebuffer)?.framebuffer;
      if (!state || !target) return -ENOENT;
      if (!bindFramebuffer(GL.FRAMEBUFFER, target)) return 0;
      // A surface is a framebuffer object of WebGL's too, so its color,
      // depth and stencil are attachment points like any object's.
      const points = INVALIDATE_POINTS.filter((_, i) => attachments & (1 << i));
      gl.invalidateSubFramebuffer(GL.FRAMEBUFFER, points, x, y, w, h);
      return 0;
    },
    readPixels(context, x, y, w, h, out, type = GL.UNSIGNED_BYTE) {
      if (!readTarget(context)) return -ENOENT;
      gl.pixelStorei(GL.PACK_ALIGNMENT, 4);
      // A floating-point color buffer reads as RGBA floats (WebGL 2 with
      // EXT_color_buffer_float), into the same fresh buffer seen as floats.
      // OpenGL ES 3.0's other pairs (stream version 24): RGBA_INTEGER INT
      // or UNSIGNED_INT from an integer buffer, and RGBA
      // UNSIGNED_INT_2_10_10_10_REV from an RGB10_A2 one. WebGL takes each
      // only into a view of its own element type.
      if (type === GL.FLOAT) {
        gl.readPixels(x, y, w, h, GL.RGBA, GL.FLOAT, new Float32Array(out.buffer, out.byteOffset, out.byteLength >> 2));
      } else if (type === GL.INT) {
        gl.readPixels(x, y, w, h, GL.RGBA_INTEGER, GL.INT, new Int32Array(out.buffer, out.byteOffset, out.byteLength >> 2));
      } else if (type === GL.UNSIGNED_INT || type === GL.UNSIGNED_INT_2_10_10_10_REV) {
        gl.readPixels(x, y, w, h, type === GL.UNSIGNED_INT ? GL.RGBA_INTEGER : GL.RGBA, type,
          new Uint32Array(out.buffer, out.byteOffset, out.byteLength >> 2));
      } else {
        gl.readPixels(x, y, w, h, GL.RGBA, GL.UNSIGNED_BYTE, out);
      }
      // The executor checks the run before it uses the read.
      return 0;
    },
    createTexture(context, name, target) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.textures.has(name)) return -EEXIST;
      if (!TEXTURE_TARGETS.includes(target)) return -EINVAL;
      if (isLost()) return -EIO;
      const texture = gl.createTexture();
      if (!texture) return -ENOMEM;
      state.textures.set(name, { texture, target, params: new Map(), sibling: null, shared: null });
      return 0;
    },
    destroyTexture(context, name) {
      const state = contexts.get(context);
      const texture = state?.textures.get(name);
      if (!state || !texture) return;
      state.textures.delete(name);
      releaseTexture(texture);
      // Its units sample float black, which the guest driver knows.
      for (const binding of state.units.values()) {
        if (binding.texture === name) [binding.texture, binding.black] = [0, 0];
      }
    },
    textureImage(context, name, face, level, internalformat, width, height, format, type, pixels) {
      const own = contexts.get(context)?.textures.get(name);
      if (own && !orphan(own)) return -ENOMEM;
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.texImage2D(face, level, internalformat, width, height, 0, format, type, pixels && typed(pixels, type));
      return 0;
    },
    textureSubImage(context, name, face, level, x, y, width, height, format, type, pixels) {
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.texSubImage2D(face, level, x, y, width, height, format, type, typed(pixels, type));
      return 0;
    },
    texImage3D(context, name, textarget, level, internalformat, width, height, depth, format, type, pixels) {
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.texImage3D(textarget, level, internalformat, width, height, depth, 0, format, type,
        pixels && typed(pixels, type));
      return 0;
    },
    texSubImage3D(context, name, textarget, level, x, y, z, width, height, depth, format, type, pixels) {
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.texSubImage3D(textarget, level, x, y, z, width, height, depth, format, type, typed(pixels, type));
      return 0;
    },
    depthStencilSubImage(context, name, textarget, level, x, y, layer, width, height, depth, stencil) {
      const own = contexts.get(context)?.textures.get(name);
      if (!own) return -ENOENT;
      // A depth-stencil image is never an EGLImage sibling, whose level
      // range is not its own.
      if (own.sibling || depth.length !== width * height || stencil.length !== width * height) return -EINVAL;
      if (isLost()) return -EIO;
      return depthStencilByDraw(own, textarget, level, x, y, layer, width, height, depth, stencil);
    },
    textureCopySub3D(context, name, textarget, level, xoffset, yoffset, zoffset, x, y, width, height) {
      const texture = bindTexture(context, name);
      if (!texture || !readTarget(context)) return -ENOENT;
      gl.copyTexSubImage3D(textarget, level, xoffset, yoffset, zoffset, x, y, width, height);
      return 0;
    },
    textureSubImageFromBuffer(context, name, textarget, level, x, y, z, width, height, depth, format, type, buffer,
      offset, rowLength, imageHeight, alignment) {
      const unpack = contexts.get(context)?.buffers.get(buffer)?.[OTHER];
      if (!unpack) return -ENOENT;
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      bindBuffer(GL.PIXEL_UNPACK_BUFFER, unpack);
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, alignment);
      gl.pixelStorei(GL.UNPACK_ROW_LENGTH, rowLength);
      gl.pixelStorei(GL.UNPACK_IMAGE_HEIGHT, imageHeight);
      if (textarget === GL.TEXTURE_3D || textarget === GL.TEXTURE_2D_ARRAY) {
        gl.texSubImage3D(textarget, level, x, y, z, width, height, depth, format, type, offset);
      } else {
        gl.texSubImage2D(textarget, level, x, y, width, height, format, type, offset);
      }
      // With an unpack buffer bound WebGL refuses every upload from
      // memory, and every other upload here is tight rows: both are
      // restored at once.
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.pixelStorei(GL.UNPACK_ROW_LENGTH, 0);
      gl.pixelStorei(GL.UNPACK_IMAGE_HEIGHT, 0);
      bindBuffer(GL.PIXEL_UNPACK_BUFFER, null);
      return 0;
    },
    textureCopy(context, name, face, level, internalformat, x, y, width, height) {
      const own = contexts.get(context)?.textures.get(name);
      if (own && !orphan(own)) return -ENOMEM;
      const texture = bindTexture(context, name);
      if (!texture || !readTarget(context)) return -ENOENT;
      gl.copyTexImage2D(face, level, internalformat, x, y, width, height, 0);
      return 0;
    },
    textureCopySub(context, name, face, level, xoffset, yoffset, x, y, width, height) {
      const texture = bindTexture(context, name);
      if (!texture || !readTarget(context)) return -ENOENT;
      gl.copyTexSubImage2D(face, level, xoffset, yoffset, x, y, width, height);
      return 0;
    },
    textureBlitSub(context, name, face, level, xoffset, yoffset, x, y, width, height, flipY) {
      const texture = contexts.get(context)?.textures.get(name);
      if (!texture || !readTarget(context)) return -ENOENT;
      blitTarget ??= gl.createFramebuffer();
      if (!blitTarget) return -ENOMEM;
      if (!bindFramebuffer(GL.DRAW_FRAMEBUFFER, blitTarget)) return 0;
      gl.framebufferTexture2D(GL.DRAW_FRAMEBUFFER, GL.COLOR_ATTACHMENT0, face, texture.texture, level);
      let result: number;
      if (gl.checkFramebufferStatus(GL.DRAW_FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE) {
        // Of the fragment operations only the scissor test affects a blit
        // (ES 3.0.6 §4.3.3), and a copy obeys none; clears apply each
        // context's own scissor again.
        held.fixed = null;
        gl.disable(GL.SCISSOR_TEST);
        // A flipped copy (a window surface's source, stored top row
        // first; ruling G9) lands with its rows reversed: destination y
        // runs from the top of the rectangle down.
        const [dy0, dy1] = flipY ? [yoffset + height, yoffset] : [yoffset, yoffset + height];
        gl.blitFramebuffer(x, y, x + width, y + height, xoffset, dy0, xoffset + width, dy1,
          GL.COLOR_BUFFER_BIT, GL.NEAREST);
        result = 0;
      } else {
        // An image WebGL 2 cannot attach here (a level past its texture's
        // mipmap range, say) is copied by the executor another way. The
        // executor checks the run before it decides.
        result = -ENOTSUP;
      }
      gl.framebufferTexture2D(GL.DRAW_FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, null, 0);
      bindFramebuffer(GL.FRAMEBUFFER, sentinel);
      return result;
    },
    textureParam(context, name, pname, value) {
      return setTextureParam(context, name, pname, { value, float: false });
    },
    textureParamF(context, name, pname, value) {
      return setTextureParam(context, name, pname, { value, float: true });
    },
    texStorage(context, name, textarget, levels, internalformat, width, height, depth) {
      const own = contexts.get(context)?.textures.get(name);
      if (own && !orphan(own)) return -ENOMEM;
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      if (textarget === GL.TEXTURE_3D || textarget === GL.TEXTURE_2D_ARRAY) {
        gl.texStorage3D(textarget, levels, internalformat, width, height, depth);
      } else {
        gl.texStorage2D(textarget, levels, internalformat, width, height);
      }
      return 0;
    },
    generateMipmap(context, name) {
      const texture = bindTexture(context, name);
      if (!texture) return -ENOENT;
      gl.generateMipmap(texture.target);
      return 0;
    },
    createBuffer(context, name, twin) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      const twins = state.buffers.get(name) ?? [null, null];
      if (twins[twin]) return -EEXIST;
      if (twin !== OTHER && twin !== ELEMENT) return -EINVAL;
      if (isLost()) return -EIO;
      const buffer = gl.createBuffer();
      if (!buffer) return -ENOMEM;
      twins[twin] = buffer;
      state.buffers.set(name, twins);
      // The first bind fixes the WebGL buffer type.
      const bound = bindTwin(context, name, twin);
      if (bound < 0) return bound;
      return 0;
    },
    destroyBuffer(context, name, twin) {
      const state = contexts.get(context);
      const twins = state?.buffers.get(name);
      if (!state || !twins?.[twin]) return;
      // Deleting a buffer detaches it from the bound vertex array object
      // only (ES 3.0.6 §2.10.1, which WebGL 2 follows), so the VAO that may
      // hold this twin is bound first: the context's, whose arrays read the
      // other-data twin, or the upload VAO, which holds an element twin's
      // binding. A VAO left holding a deleted twin would keep it alive.
      if (twin === OTHER) bindVertexArray(state.vertexArray);
      else {
        // An indexed draw binds the element twin into the context's own
        // vertex array object, so it is detached there first; deleting it
        // under the upload vertex array object detaches it from that one.
        if (held.elements.get(state.vertexArray) === twins[twin]) {
          bindVertexArray(state.vertexArray);
          bindBuffer(GL.ELEMENT_ARRAY_BUFFER, null);
        }
        if (uploadVertexArray) bindVertexArray(uploadVertexArray);
      }
      deleteBuffer(twins[twin]);
      twins[twin] = null;
      if (!twins[OTHER] && !twins[ELEMENT]) state.buffers.delete(name);
    },
    bufferData(context, name, twin, size, usage, data) {
      const target = bindTwin(context, name, twin);
      if (target < 0) return target;
      // Without data WebGL 2 zero-fills the store.
      gl.bufferData(target, data ?? size, usage);
      return 0;
    },
    bufferSubData(context, name, twin, offset, data) {
      const target = bindTwin(context, name, twin);
      if (target < 0) return target;
      gl.bufferSubData(target, offset, data);
      return 0;
    },
    seedBuffer(context, name, from, size, usage) {
      const twins = contexts.get(context)?.buffers.get(name);
      if (!twins?.[from] || !twins[1 - from]) return -ENOENT;
      // Both types may be bound for reading at COPY_READ_BUFFER. The read
      // waits for the GPU's earlier writes, in this worker only: the guest
      // does not wait.
      bindBuffer(GL.COPY_READ_BUFFER, twins[from]);
      const bytes = new Uint8Array(size);
      gl.getBufferSubData(GL.COPY_READ_BUFFER, 0, bytes);
      const target = bindTwin(context, name, 1 - from);
      if (target < 0) return target;
      gl.bufferData(target, bytes, usage);
      return 0;
    },
    readBuffer(context, name, twin, offset, out) {
      const buffer = contexts.get(context)?.buffers.get(name)?.[twin];
      if (!buffer) return -ENOENT;
      // Either type may be read at COPY_READ_BUFFER. The read waits for
      // the GPU's earlier writes to it, in this worker; the guest waits
      // for the submission.
      bindBuffer(GL.COPY_READ_BUFFER, buffer);
      gl.getBufferSubData(GL.COPY_READ_BUFFER, offset, out);
      return 0;
    },
    copyBuffer(context, twin, read, write, readOffset, writeOffset, size) {
      const buffers = contexts.get(context)?.buffers;
      const source = buffers?.get(read)?.[twin];
      if (!source || !buffers?.get(write)?.[twin]) return -ENOENT;
      // The executor names twins of one type: WebGL 2 refuses a copy
      // between element and other data. Either type is read at
      // COPY_READ_BUFFER; the destination is bound as its writes are.
      bindBuffer(GL.COPY_READ_BUFFER, source);
      const target = bindTwin(context, write, twin);
      if (target < 0) return target;
      gl.copyBufferSubData(GL.COPY_READ_BUFFER, target, readOffset, writeOffset, size);
      return 0;
    },
    readPixelsToBuffer(context, x, y, w, h, type, name, offset) {
      if (!readTarget(context)) return -ENOENT;
      const buffer = contexts.get(context)?.buffers.get(name)?.[OTHER];
      if (!buffer) return -ENOENT;
      // RGBA rows are whole words, so the default alignment packs them
      // tight, as the executor placed them.
      gl.pixelStorei(GL.PACK_ALIGNMENT, 4);
      bindBuffer(GL.PIXEL_PACK_BUFFER, buffer);
      // The executor checked `type` against the stream version: each is
      // read in the format GL pairs it with (ES 3.0.6 §4.3.2).
      const format = type === GL.INT || type === GL.UNSIGNED_INT ? GL.RGBA_INTEGER : GL.RGBA;
      gl.readPixels(x, y, w, h, format, type, offset);
      // With a pack buffer bound WebGL refuses every read into memory
      // (`readPixels` above), so it is unbound at once.
      bindBuffer(GL.PIXEL_PACK_BUFFER, null);
      return 0;
    },
    createProgram(context, name, vertex, fragment, attributes, uniforms, varyings = [], mode = 0, blocks = []) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.programs.has(name)) return -EEXIST;
      if (isLost()) return -EIO;
      const program = gl.createProgram();
      const shaders = [[GL.VERTEX_SHADER, vertex], [GL.FRAGMENT_SHADER, fragment]] as const;
      const made: unknown[] = shaders.map(([type]) => gl.createShader(type));
      const release = () => {
        for (const shader of made) if (shader) gl.deleteShader(shader);
        if (program) gl.deleteProgram(program);
      };
      // Why the console: the guest learns of a refusal only as a faulted
      // context (EPROTO), so the platform's reason is written where the
      // developer of the guest driver finds it. Every refusal comes here,
      // with the stage it happened at.
      const refuse = (what: string, log: string | null) => {
        // Once the renderer is lost every compile and link fails, with an
        // empty log: that is the loss, which the GPU worker reports, not
        // WebGL refusing what the driver emitted.
        if (isLost()) {
          release();
          return -EIO;
        }
        console.error(`kgpu: WebGL refused context ${context}'s program ${name} (${what}): ${log ?? ""}
`
          + `--- vertex ---
${vertex}
--- fragment ---
${fragment}`);
        release();
        return -EPROTO;
      };
      if (!program || made.some(shader => !shader)) {
        return refuse("create", "createProgram or createShader returned null");
      }
      for (let i = 0; i < 2; i++) {
        gl.shaderSource(made[i], shaders[i]![1]);
        gl.compileShader(made[i]);
        if (!gl.getShaderParameter(made[i], GL.COMPILE_STATUS)) {
          return refuse(`${i === 0 ? "vertex" : "fragment"} compile`, gl.getShaderInfoLog(made[i]));
        }
        gl.attachShader(program, made[i]);
      }
      for (const [location, attribute] of attributes) gl.bindAttribLocation(program, location, attribute);
      // Transform feedback's varyings are program state the link reads
      // (OpenGL ES 3.0.6 §2.15.2), so they are set first.
      if (varyings.length > 0) gl.transformFeedbackVaryings(program, varyings, mode);
      gl.linkProgram(program);
      if (!gl.getProgramParameter(program, GL.LINK_STATUS)) return refuse("link", gl.getProgramInfoLog(program));
      // The linked program keeps its executable; the shader objects are
      // not needed again.
      for (let i = 0; i < made.length; i++) {
        gl.detachShader(program, made[i]);
        gl.deleteShader(made[i]);
        made[i] = null;
      }
      const resolved = new Map<number, unknown>();
      // A refusal here stays for the executor's check, which follows
      // program creation at once (ruling G4).
      for (const [location, uniform] of uniforms) resolved.set(location, gl.getUniformLocation(program, uniform));
      // Block i reads binding point i, where the executor binds the range
      // the guest driver chose for it before each draw: the platform's own
      // block indices need not follow the driver's.
      for (let i = 0; i < blocks.length; i++) {
        const index = gl.getUniformBlockIndex(program, blocks[i]!);
        if (index === GL.INVALID_INDEX) return refuse("uniform blocks", `no active uniform block ${blocks[i]}`);
        gl.uniformBlockBinding(program, index, i);
      }
      state.programs.set(name, { program, uniforms: resolved });
      return 0;
    },
    destroyProgram(context, name) {
      const state = contexts.get(context);
      const program = state?.programs.get(name);
      if (!state || !program) return;
      state.programs.delete(name);
      // The executor never destroys the program its context uses, but GL
      // may still hold it for a call of another context's: install none.
      if (held.program === program.program) useProgram(null);
      gl.deleteProgram(program.program);
    },
    useProgram(context, name) {
      const state = contexts.get(context);
      if (!state) return;
      // GL's program is installed per call (`useProgram`); this is the
      // context's, which its draws install.
      state.program = name;
    },
    uniform(context, name, location, type, _count, values) {
      const state = contexts.get(context);
      const program = state?.programs.get(name);
      const call = UNIFORM_CALLS[type];
      if (!state || !program || !call) return -ENOENT;
      // Null: WebGL found the uniform inactive (unreached from main), so
      // setting it has no effect; the guest driver keeps its value.
      const where = program.uniforms.get(location);
      if (!where) return 0;
      // WebGL sets the uniforms of the program in use, which is GL state
      // all contexts share: install this one for the call, then whatever
      // GL held before it (each context's draws install their own).
      const installed = held.program;
      useProgram(program.program);
      const [kind, method] = call;
      // The record's words, read as the call's element type.
      const { buffer, byteOffset, length } = values;
      if (kind === "m") {
        (gl[method] as (l: unknown, t: boolean, d: Float32Array) => void)
          .call(gl, where, false, new Float32Array(buffer, byteOffset, length));
      } else if (kind === "f") {
        (gl[method] as (l: unknown, d: Float32Array) => void).call(gl, where, new Float32Array(buffer, byteOffset, length));
      } else if (kind === "u") {
        (gl[method] as (l: unknown, d: Uint32Array) => void).call(gl, where, new Uint32Array(buffer, byteOffset, length));
      } else {
        (gl[method] as (l: unknown, d: Int32Array) => void).call(gl, where, new Int32Array(buffer, byteOffset, length));
      }
      useProgram(installed);
      // A refusal stays pending for the run check, which comes before any
      // other context's call (ruling G4).
      return 0;
    },
    uniformBuffer(context, index, name, offset, size) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (name === 0) {
        if (!held.uniformPoints.delete(index)) return 0;
        gl.bindBufferBase(GL.UNIFORM_BUFFER, index, null);
        held.buffers.set(GL.UNIFORM_BUFFER, null);
        return 0;
      }
      const buffer = state.buffers.get(name)?.[OTHER];
      if (!buffer) return -ENOENT;
      gl.bindBufferRange(GL.UNIFORM_BUFFER, index, buffer, offset, size);
      // The range bind binds the generic target too.
      held.buffers.set(GL.UNIFORM_BUFFER, buffer);
      held.uniformPoints.add(index);
      return 0;
    },
    attribPointer(context, index, name, size, type, normalized, stride, offset) {
      const state = contexts.get(context);
      const buffer = state?.buffers.get(name)?.[OTHER];
      if (!state || !buffer) return -ENOENT;
      bindVertexArray(state.vertexArray);
      bindBuffer(GL.ARRAY_BUFFER, buffer);
      gl.vertexAttribPointer(index, size, type, normalized !== 0, stride, offset);
      return 0;
    },
    attribEnable(context, index, enabled) {
      const state = contexts.get(context);
      if (!state) return;
      bindVertexArray(state.vertexArray);
      state.enabled = enabled !== 0 ? state.enabled | (1 << index) : state.enabled & ~(1 << index);
      if (enabled !== 0) gl.enableVertexAttribArray(index);
      else gl.disableVertexAttribArray(index);
    },
    attribCurrent(context, index, x, y, z, w) {
      const state = contexts.get(context);
      if (!state || index >= ATTRIBS) return;
      floats.set([x, y, z, w]);
      state.current.set(words, index * 4);
      state.currentKind[index] = FLOAT_VALUE;
      vertexAttrib(index, FLOAT_VALUE, state.current, index * 4);
    },
    attribIPointer(context, index, name, size, type, stride, offset) {
      const state = contexts.get(context);
      const buffer = state?.buffers.get(name)?.[OTHER];
      if (!state || !buffer) return -ENOENT;
      bindVertexArray(state.vertexArray);
      bindBuffer(GL.ARRAY_BUFFER, buffer);
      gl.vertexAttribIPointer(index, size, type, stride, offset);
      return 0;
    },
    attribCurrentI(context, index, unsigned, x, y, z, w) {
      const state = contexts.get(context);
      if (!state || index >= ATTRIBS) return;
      state.current.set([x, y, z, w], index * 4);
      state.currentKind[index] = unsigned !== 0 ? UINT_VALUE : INT_VALUE;
      vertexAttrib(index, state.currentKind[index]!, state.current, index * 4);
    },
    attribDivisor(context, index, divisor) {
      const state = contexts.get(context);
      if (!state) return;
      bindVertexArray(state.vertexArray);
      gl.vertexAttribDivisor(index, divisor);
    },
    drawState(context, drawState) {
      const state = contexts.get(context);
      if (state) state.draw = drawState;
    },
    textureBind(context, unit, target, texture) {
      contexts.get(context)?.units.set(unit, { target, texture, black: 0 });
    },
    textureBindBlack(context, unit, target, kind) {
      contexts.get(context)?.units.set(unit, { target, texture: 0, black: kind });
    },
    createSampler(context, name) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.samplers.has(name)) return -EEXIST;
      if (isLost()) return -EIO;
      const sampler = gl.createSampler();
      if (!sampler) return -ENOMEM;
      state.samplers.set(name, sampler);
      return 0;
    },
    destroySampler(context, name) {
      const state = contexts.get(context);
      const sampler = state?.samplers.get(name);
      if (!state || sampler === undefined) return;
      state.samplers.delete(name);
      for (const [unit, s] of state.unitSamplers) if (s === name) state.unitSamplers.delete(unit);
      deleteSampler(sampler);
    },
    samplerParam(context, name, pname, value) {
      const sampler = contexts.get(context)?.samplers.get(name);
      if (sampler === undefined) return -ENOENT;
      gl.samplerParameteri(sampler, pname, value);
      return 0;
    },
    samplerParamF(context, name, pname, value) {
      const sampler = contexts.get(context)?.samplers.get(name);
      if (sampler === undefined) return -ENOENT;
      gl.samplerParameterf(sampler, pname, value);
      return 0;
    },
    samplerBind(context, unit, name) {
      const state = contexts.get(context);
      if (!state) return;
      if (name === 0) state.unitSamplers.delete(unit);
      else state.unitSamplers.set(unit, name);
    },
    draw(context, mode, first, count) {
      const state = prepareDraw(context);
      if (!state) return -ENOENT;
      gl.drawArrays(mode, first, count);
      return drawn(state);
    },
    drawIndexed(context, mode, count, type, name, offset) {
      const state = contexts.get(context);
      const element = state?.buffers.get(name)?.[ELEMENT];
      if (!element || !prepareDraw(context)) return -ENOENT;
      // The element binding is vertex array object state: the context's
      // own holds its indices (never the upload one).
      bindBuffer(GL.ELEMENT_ARRAY_BUFFER, element);
      gl.drawElements(mode, count, type, offset);
      return drawn(state!);
    },
    drawInstanced(context, mode, first, count, instances) {
      const state = prepareDraw(context);
      if (!state) return -ENOENT;
      gl.drawArraysInstanced(mode, first, count, instances);
      return drawn(state);
    },
    feedbackRange(context, index, name, offset, size) {
      // Unbinding names no buffer and is never refused.
      if (name === 0) {
        gl.bindBufferBase(GL.TRANSFORM_FEEDBACK_BUFFER, index, null);
        return 0;
      }
      const buffer = contexts.get(context)?.buffers.get(name)?.[OTHER];
      if (!buffer) return -ENOENT;
      // Also binds the generic TRANSFORM_FEEDBACK_BUFFER point, which the
      // unbind clears again; `held` never names it.
      gl.bindBufferRange(GL.TRANSFORM_FEEDBACK_BUFFER, index, buffer, offset, size);
      return 0;
    },
    feedbackDraw(context, mode, first, count, instances, discard) {
      // The program and arrays go in first: WebGL 2 refuses a program
      // change while a capture is active.
      const state = prepareDraw(context);
      if (!state) return -ENOENT;
      // WebGL 2 refuses a capture into a buffer bound at any other point;
      // these are scratch bindings of earlier calls, which each call makes
      // again as it needs them.
      for (const [bufferTarget, buffer] of held.buffers) {
        if (buffer !== null) bindBuffer(bufferTarget, null);
      }
      if (discard !== 0) gl.enable(GL.RASTERIZER_DISCARD);
      gl.beginTransformFeedback(mode);
      gl.drawArraysInstanced(mode, first, count, instances);
      gl.endTransformFeedback();
      if (discard !== 0) gl.disable(GL.RASTERIZER_DISCARD);
      return drawn(state);
    },
    attribDetach(context, index) {
      const state = contexts.get(context);
      if (!state) return;
      bindVertexArray(state.vertexArray);
      // WebGL 2 takes a null array buffer for an offset of 0.
      bindBuffer(GL.ARRAY_BUFFER, null);
      gl.vertexAttribPointer(index, 4, GL.FLOAT, false, 0, 0);
      gl.disableVertexAttribArray(index);
      state.enabled &= ~(1 << index);
    },
    drawIndexedInstanced(context, mode, count, type, name, offset, instances) {
      const state = contexts.get(context);
      const element = state?.buffers.get(name)?.[ELEMENT];
      if (!element || !prepareDraw(context)) return -ENOENT;
      bindBuffer(GL.ELEMENT_ARRAY_BUFFER, element);
      gl.drawElementsInstanced(mode, count, type, offset, instances);
      return drawn(state!);
    },
    createRenderbuffer(context, name) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.renderbuffers.has(name)) return -EEXIST;
      if (isLost()) return -EIO;
      const renderbuffer = gl.createRenderbuffer();
      if (!renderbuffer) return -ENOMEM;
      state.renderbuffers.set(name, renderbuffer);
      return 0;
    },
    destroyRenderbuffer(context, name) {
      const state = contexts.get(context);
      if (!state?.renderbuffers.has(name)) return;
      // The executor detached it from every framebuffer object first.
      releaseRenderbuffer(state, name);
      state.renderbuffers.delete(name);
    },
    renderbufferStorage(context, name, internalformat, width, height) {
      return storeRenderbuffer(context, name, 0, internalformat, width, height);
    },
    renderbufferStorageMultisample(context, name, samples, internalformat, width, height) {
      return storeRenderbuffer(context, name, samples, internalformat, width, height);
    },
    createFramebuffer(context, name) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.framebuffers.has(name)) return -EEXIST;
      if (isLost()) return -EIO;
      const framebuffer = gl.createFramebuffer();
      if (!framebuffer) return -ENOMEM;
      state.framebuffers.set(name, { framebuffer });
      return 0;
    },
    destroyFramebuffer(context, name) {
      const state = contexts.get(context);
      const fbo = state?.framebuffers.get(name);
      if (!state || !fbo) return;
      state.framebuffers.delete(name);
      if (state.boundFramebuffer === fbo) state.boundFramebuffer = null;
      deleteFramebuffer(fbo.framebuffer);
    },
    framebufferAttach(context, name, attachment, kind, object, attachTarget, level) {
      const state = contexts.get(context);
      const fbo = state?.framebuffers.get(name);
      if (!state || !fbo) return -ENOENT;
      // A refused bind leaves the sentinel bound: attaching then would make
      // it complete (Task 8b review I1). The bind's error faults the run.
      if (!bindFramebuffer(GL.FRAMEBUFFER, fbo.framebuffer)) return 0;
      const siblingBo = kind === GL.RENDERBUFFER ? state.renderbufferSiblings.get(object) : undefined;
      if (typeof siblingBo === "object") {
        // A sibling of a GL-object image attaches the image's storage: a
        // texture's level or cube face, or a renderbuffer (stream version
        // 19). Bound above, so never the sentinel (review I1).
        if (siblingBo.shared.kind === "texture") {
          gl.framebufferTexture2D(GL.FRAMEBUFFER, attachment, siblingBo.face, siblingBo.shared.object, siblingBo.level);
        } else {
          gl.framebufferRenderbuffer(GL.FRAMEBUFFER, attachment, GL.RENDERBUFFER, siblingBo.shared.object);
        }
      } else if (siblingBo !== undefined) {
        // A renderbuffer sibling is the BO's texture, attached as one.
        const storage = bos.get(siblingBo);
        if (!storage) return -ENOENT;
        gl.framebufferTexture2D(GL.FRAMEBUFFER, attachment, GL.TEXTURE_2D, storage.texture, 0);
      } else if (kind === GL.RENDERBUFFER) {
        const renderbuffer = state.renderbuffers.get(object);
        if (!renderbuffer) return -ENOENT;
        gl.framebufferRenderbuffer(GL.FRAMEBUFFER, attachment, GL.RENDERBUFFER, renderbuffer);
      } else if (kind === GL.TEXTURE) {
        const texture = state.textures.get(object);
        if (!texture) return -ENOENT;
        gl.framebufferTexture2D(GL.FRAMEBUFFER, attachment, attachTarget, texture.texture, level);
      } else {
        // Detaching with a null renderbuffer detaches whatever is attached.
        gl.framebufferRenderbuffer(GL.FRAMEBUFFER, attachment, GL.RENDERBUFFER, null);
      }
      return 0;
    },
    framebufferAttachLayer(context, name, attachment, object, level, layer) {
      const state = contexts.get(context);
      const fbo = state?.framebuffers.get(name);
      if (!state || !fbo) return -ENOENT;
      // As `framebufferAttach`: a refused bind faults the run.
      if (!bindFramebuffer(GL.FRAMEBUFFER, fbo.framebuffer)) return 0;
      // A null texture detaches whatever is attached.
      const texture = object === 0 ? null : state.textures.get(object);
      if (texture === undefined) return -ENOENT;
      gl.framebufferTextureLayer(GL.FRAMEBUFFER, attachment, texture?.texture ?? null, level, layer);
      return 0;
    },
    framebufferBuffers(context, name, draw, read) {
      const fbo = contexts.get(context)?.framebuffers.get(name);
      if (!fbo) return -ENOENT;
      if (!bindFramebuffer(GL.FRAMEBUFFER, fbo.framebuffer)) return 0;
      // Draw buffer i is COLOR_ATTACHMENTi or NONE (ES 3.0.6 §4.2.1); the
      // list ends at the last one drawn, which WebGL takes as the rest NONE.
      const buffers: number[] = [];
      for (let i = 0; draw >> i; i++) buffers.push(draw & (1 << i) ? GL.COLOR_ATTACHMENT0 + i : GL.NONE);
      gl.drawBuffers(buffers.length ? buffers : [GL.NONE]);
      gl.readBuffer(read);
      return 0;
    },
    bindFramebuffer(context, name) {
      const state = contexts.get(context);
      if (state) state.boundFramebuffer = name === 0 ? null : state.framebuffers.get(name) ?? null;
    },
    isLost,
    // One WebGL sync per executor fence, by id. A lost context makes no
    // sync (fenceSync answers null) and reports none signaled.
    fenceInsert() {
      if (isLost()) return -EIO;
      const sync = gl.fenceSync(GL.SYNC_GPU_COMMANDS_COMPLETE, 0);
      if (sync === null || sync === undefined) return -EIO;
      // ES 3.0.6 §5.2.2: a fence the GL has not flushed need never signal,
      // and nothing else flushes a worker's OffscreenCanvas context (no
      // frame is ever presented from it). Firefox 155 never signals one.
      gl.flush();
      const id = nextFence++;
      if (nextFence > 0x7fff_ffff) nextFence = 1;
      fences.set(id, sync);
      return id;
    },
    fenceStatus(fence) {
      const sync = fences.get(fence);
      // The executor reads a negative status as a lost renderer, which
      // faults every context without a reset. A fence this backend never
      // made, or already deleted, is a shell or executor defect: throw,
      // so the worker fails and the device is reset.
      if (sync === undefined) throw new Error(`unknown kgpu fence ${fence}: a GPU worker defect`);
      const status = gl.getSyncParameter(sync, GL.SYNC_STATUS);
      if (isLost()) return -EIO;
      return status === GL.SIGNALED ? 1 : 0;
    },
    queryBegin(context, segment, target) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.queries.has(segment)) throw new Error(`kgpu query segment ${segment} exists: a GPU worker defect`);
      if (isLost()) return -EIO;
      const query = gl.createQuery();
      if (!query) return -ENOMEM;
      // A refusal (a target WebGL 2 lacks) surfaces at the run's check.
      gl.beginQuery(target, query);
      state.queries.set(segment, query);
      return 0;
    },
    queryEnd(_context, target) {
      if (!isLost()) gl.endQuery(target);
    },
    queryResult(context, segment) {
      const query = contexts.get(context)?.queries.get(segment);
      if (query === undefined) throw new Error(`unknown kgpu query segment ${segment}: a GPU worker defect`);
      if (isLost()) return -EIO;
      if (gl.getQueryParameter(query, GL.QUERY_RESULT_AVAILABLE) !== true) return isLost() ? -EIO : 0;
      // ANY_SAMPLES_PASSED answers 1 or 0 (ES 3.0.6 §4.1.6), as a GLuint
      // or, in WebGL 2, a boolean-like number.
      return gl.getQueryParameter(query, GL.QUERY_RESULT) ? 2 : 1;
    },
    queryDelete(context, segment) {
      const state = contexts.get(context);
      const query = state?.queries.get(segment);
      if (query === undefined) return;
      state!.queries.delete(segment);
      if (!isLost()) gl.deleteQuery(query);
    },
    fenceDelete(fence) {
      const sync = fences.get(fence);
      if (sync === undefined) return;
      fences.delete(fence);
      if (!isLost()) gl.deleteSync(sync);
    },
    boCreate(bo, width, height, rgbOnly) {
      // The kernel never reuses a BO id and the executor refuses a second
      // create, so an existing entry is an executor defect.
      if (bos.has(bo)) throw new Error(`kgpu BO ${bo} already has storage: a GPU worker defect`);
      if (isLost()) return -EIO;
      const texture = gl.createTexture();
      if (!texture) return -ENOMEM;
      bindTextureObject(GL.TEXTURE_2D, texture);
      // A null source gives zeroed storage (WebGL 2.0 §5.14.8). An
      // OUT_OF_MEMORY refusal surfaces at the device run's check.
      gl.texImage2D(GL.TEXTURE_2D, 0, rgbOnly ? GL.RGB8 : GL.RGBA8, width, height, 0, rgbOnly ? GL.RGB : GL.RGBA,
        GL.UNSIGNED_BYTE, null);
      gl.texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR);
      // Device storage is never left bound for a context run to reach.
      bindTextureObject(GL.TEXTURE_2D, null);
      bos.set(bo, { texture, width, height });
      return 0;
    },
    boDestroy(bo) {
      const storage = bos.get(bo);
      if (storage === undefined) return;
      bos.delete(bo);
      for (const [key, window] of windowStorage) {
        if (key.startsWith(`${bo}:`)) {
          windowStorage.delete(key);
          if (isLost()) continue;
          if (window.color) deleteRenderbuffer(window.color);
          if (window.depthStencil) deleteRenderbuffer(window.depthStencil);
        }
      }
      if (!isLost()) deleteTexture(storage.texture);
    },
    surfaceBo(context, name, anchor, width, height, rgbOnly, depthBits, stencilBits, samples) {
      const state = contexts.get(context);
      if (!state) return -ENOENT;
      if (state.surfaces.has(name)) return -EEXIST;
      const depth = depthStencilFormat(depthBits, stencilBits);
      if (depth === undefined) return -EINVAL;
      if (isLost()) return -EIO;
      /** Renderbuffer storage of `format`, of the window's samples. */
      const image = (format: number): unknown => {
        const renderbuffer = gl.createRenderbuffer();
        if (!renderbuffer) return null;
        bindRenderbuffer(renderbuffer);
        if (samples > 0) gl.renderbufferStorageMultisample(GL.RENDERBUFFER, samples, format, width, height);
        else gl.renderbufferStorage(GL.RENDERBUFFER, format, width, height);
        return renderbuffer;
      };
      const key = `${anchor}:${depthBits}:${stencilBits}:${samples}`;
      let storage = windowStorage.get(key) ?? null;
      if (!storage && (depth || samples > 0)) {
        // The samples' color format is the frame BO's, which WebGL 2
        // resolves into only from the same format.
        const color = samples > 0 ? image(rgbOnly ? GL.RGB8 : GL.RGBA8) : null;
        if (samples > 0 && !color) return -ENOMEM;
        const depthStencil = depth ? image(depth[0]) : null;
        if (depth && !depthStencil) {
          if (color) deleteRenderbuffer(color);
          return -ENOMEM;
        }
        storage = { color, depthStencil };
        windowStorage.set(key, storage);
      }
      const framebuffer = gl.createFramebuffer();
      if (!framebuffer) return -ENOMEM;
      const resolved = samples > 0 ? gl.createFramebuffer() : null;
      if (samples > 0 && !resolved) {
        deleteFramebuffer(framebuffer);
        return -ENOMEM;
      }
      if (storage && bindFramebuffer(GL.FRAMEBUFFER, framebuffer)) {
        if (storage.color) gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.RENDERBUFFER, storage.color);
        if (depth) gl.framebufferRenderbuffer(GL.FRAMEBUFFER, depth[1], GL.RENDERBUFFER, storage.depthStencil);
      }
      state.surfaces.set(name, {
        framebuffer, renderbuffer: null, depthStencil: storage?.depthStencil ?? null,
        window: { anchor, color: null, width, height, resolved },
      });
      return 0;
    },
    surfaceColor(context, name, bo) {
      const surface = contexts.get(context)?.surfaces.get(name);
      // SURFACE_COLOR_NONE (stream version 18): detach the frame a swap
      // handed over, so the window's framebuffer holds no BO the display
      // shows (ruling F19).
      const detach = bo === SURFACE_COLOR_NONE;
      const storage = detach ? undefined : bos.get(bo);
      if (!surface?.window || (!detach && !storage)) return -ENOENT;
      // Never attach to the sentinel after a refused bind (review I1).
      // Rendering goes straight into the frame's BO, with no
      // copy, unless the window is multisampled: then it is what the
      // samples resolve into.
      if (!bindFramebuffer(GL.FRAMEBUFFER, surface.window.resolved ?? surface.framebuffer)) return 0;
      gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, storage?.texture ?? null, 0);
      surface.window.color = detach ? null : bo;
      return 0;
    },
    surfaceResolve(context, name) {
      const surface = contexts.get(context)?.surfaces.get(name);
      const window = surface?.window;
      // The executor refuses a resolve but of a multisampled window with
      // a frame.
      if (!surface || !window?.resolved || window.color === null) return -ENOENT;
      if (isLost()) return -EIO;
      // A refused bind leaves the sentinel, so the blit fails with
      // INVALID_FRAMEBUFFER_OPERATION, which the run's check reports.
      bindFramebuffer(GL.READ_FRAMEBUFFER, surface.framebuffer);
      bindFramebuffer(GL.DRAW_FRAMEBUFFER, window.resolved);
      // A blit obeys only the scissor of the fragment operations (ES
      // 3.0.6 §4.3.3), and the resolve is of the whole window; the
      // context's draws and clears apply its own scissor again.
      held.fixed = null;
      gl.disable(GL.SCISSOR_TEST);
      gl.blitFramebuffer(0, 0, window.width, window.height, 0, 0, window.width, window.height, GL.COLOR_BUFFER_BIT,
        GL.NEAREST);
      bindFramebuffer(GL.FRAMEBUFFER, sentinel);
      return 0;
    },
    zeroBo(bo) {
      const storage = bos.get(bo);
      if (!storage) return -ENOENT;
      if (isLost()) return -EIO;
      zeroTarget ??= gl.createFramebuffer();
      if (!zeroTarget) return -ENOMEM;
      if (!bindFramebuffer(GL.DRAW_FRAMEBUFFER, zeroTarget)) return 0;
      gl.framebufferTexture2D(GL.DRAW_FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, storage.texture, 0);
      // Every channel, whatever any context's masks and scissor are; each
      // context's draws and clears apply their own again.
      held.fixed = null;
      gl.disable(GL.SCISSOR_TEST);
      gl.colorMask(true, true, true, true);
      gl.clearColor(0, 0, 0, 0);
      gl.clear(GL.COLOR_BUFFER_BIT);
      gl.framebufferTexture2D(GL.DRAW_FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, null, 0);
      bindFramebuffer(GL.FRAMEBUFFER, sentinel);
      return 0;
    },
    textureFromBo(context, name, bo) {
      const texture = contexts.get(context)?.textures.get(name);
      const storage = bos.get(bo);
      if (!texture || !storage) return -ENOENT;
      if (isLost()) return -EIO;
      const sampler = gl.createSampler();
      if (!sampler) return -ENOMEM;
      // Its parameters so far carry over: they are the texture object's
      // state, which OES_EGL_image keeps.
      applySamplerParams(sampler, texture.params);
      releaseTexture(texture);
      texture.texture = storage.texture;
      texture.sibling = { bo, sampler };
      return 0;
    },
    renderbufferFromBo(context, name, bo) {
      const state = contexts.get(context);
      if (!state?.renderbuffers.has(name) || !bos.has(bo)) return -ENOENT;
      const sibling = state.renderbufferSiblings.get(name);
      if (typeof sibling === "object") unref(sibling.shared);
      state.renderbufferSiblings.set(name, bo);
      dropOwnStorage(state, name);
      return 0;
    },
    imageCreate(context, key, kind, object, face, level, width, height, format, type) {
      const state = contexts.get(context);
      if (!state || images.has(key)) return -ENOENT;
      if (isLost()) return -EIO;
      if (kind === IMAGE_TEXTURE) {
        const texture = state.textures.get(object);
        if (!texture) return -ENOENT;
        texture.shared ??= { object: texture.texture, kind: "texture", refs: 1 };
        texture.shared.refs += 1;
        images.set(key, { shared: texture.shared, face, level });
        return 0;
      }
      // A sibling (no object of its own) is never a source: the executor
      // refuses it.
      const renderbuffer = state.renderbuffers.get(object);
      if (!renderbuffer) return -ENOENT;
      const moved = RENDERBUFFER_TEXTURES.get(format);
      if (!moved) {
        // Depth or stencil: the renderbuffer's own object is the storage.
        let shared = state.renderbufferShared.get(object);
        if (!shared) {
          shared = { object: renderbuffer, kind: "renderbuffer", refs: 1 };
          state.renderbufferShared.set(object, shared);
        }
        shared.refs += 1;
        images.set(key, { shared, face: 0, level: 0 });
        return 0;
      }
      // A color renderbuffer moves into a texture of the same format, so
      // texture siblings can share it (WebGL 2 cannot sample a
      // renderbuffer); its pixels are copied, as EGL_IMAGE_PRESERVED asks,
      // and the renderbuffer becomes the texture's sibling.
      const texture = gl.createTexture();
      if (!texture) return -ENOMEM;
      bindTextureObject(GL.TEXTURE_2D, texture);
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.texImage2D(GL.TEXTURE_2D, 0, moved[0], width, height, 0, moved[1], moved[2], null);
      gl.texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.NEAREST);
      const shared: Shared = { object: texture, kind: "texture", refs: 2 };
      const storage = { shared, face: GL.TEXTURE_2D, level: 0 };
      const copied = blitImage({ shared: { object: renderbuffer, kind: "renderbuffer", refs: 1 }, face: 0, level: 0 },
        storage, width, height);
      if (copied < 0) {
        deleteTexture(texture);
        return copied;
      }
      images.set(key, storage);
      const sibling = state.renderbufferSiblings.get(object);
      if (typeof sibling === "object") unref(sibling.shared);
      state.renderbufferSiblings.set(object, storage);
      // The pixels are in the texture now: the original object goes.
      dropOwnStorage(state, object);
      return 0;
    },
    imageDestroy(key) {
      const image = images.get(key);
      if (!image) return;
      images.delete(key);
      unref(image.shared);
    },
    textureFromImage(context, name, key) {
      const texture = contexts.get(context)?.textures.get(name);
      const image = images.get(key);
      if (!texture || !image || image.shared.kind !== "texture") return -ENOENT;
      if (isLost()) return -EIO;
      const sampler = gl.createSampler();
      if (!sampler) return -ENOMEM;
      // Its parameters so far carry over, as for a BO's sibling (G9).
      applySamplerParams(sampler, texture.params);
      // The sibling's texture is the image's level 0 alone; the shared
      // texture may have other levels (the source's mipmaps). A level of
      // detail clamped to 0 keeps a mipmapping filter on level 0 (Task 12
      // review M2). ES would find such a sibling mipmap incomplete and
      // sample (0, 0, 0, 1) unless the image is 1x1; WebGL 2 has no
      // per-sampler base or maximum level to make it so, so a sibling of a
      // source with a complete mipmap chain samples level 0 instead
      // (Known gaps). Over a source with level 0 alone, WebGL finds the
      // texture incomplete just as ES does.
      gl.samplerParameterf(sampler, GL.TEXTURE_MAX_LOD, 0);
      releaseTexture(texture);
      image.shared.refs += 1;
      texture.texture = image.shared.object;
      texture.shared = image.shared;
      texture.sibling = { bo: 0, sampler };
      return 0;
    },
    renderbufferFromImage(context, name, key) {
      const state = contexts.get(context);
      const image = images.get(key);
      if (!state?.renderbuffers.has(name) || !image) return -ENOENT;
      const sibling = state.renderbufferSiblings.get(name);
      if (typeof sibling === "object") unref(sibling.shared);
      image.shared.refs += 1;
      state.renderbufferSiblings.set(name, image);
      dropOwnStorage(state, name);
      return 0;
    },
    textureOrphan(context, name) {
      const texture = contexts.get(context)?.textures.get(name);
      if (!texture?.shared || texture.sibling) return -ENOENT;
      if (isLost()) return -EIO;
      const fresh = gl.createTexture();
      if (!fresh) return -ENOMEM;
      if (pendingOrphan) unref(pendingOrphan.shared);
      // The texture's reference passes to the pending copy source, whose
      // object keeps the parameters it had.
      pendingOrphan = { shared: texture.shared, target: texture.target, params: new Map(texture.params) };
      texture.shared = null;
      texture.texture = fresh;
      bindTextureObject(texture.target, fresh);
      applyTextureParams(texture.target, texture.params);
      return 0;
    },
    textureKeep(context, name, face, level, width, height, internalFormat, format, type) {
      const texture = contexts.get(context)?.textures.get(name);
      if (!texture || !pendingOrphan) return -ENOENT;
      if (isLost()) return -EIO;
      bindTextureObject(texture.target, texture.texture);
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      gl.texImage2D(face, level, internalFormat, width, height, 0, format, type, null);
      const to = { shared: { object: texture.texture, kind: "texture" as const, refs: 1 }, face, level };
      // Luminance and alpha bytes are not color-renderable, so they go
      // through a draw. Every other image the executor keeps is: RGB and
      // RGBA of every byte or packed type, R8 and RG8, and the half-float
      // RGBA16F, R16F and RG16F (`EXT_color_buffer_float`, which the
      // executor requires). One blit copies each, float to float.
      if (format === GL.LUMINANCE || format === GL.ALPHA || format === GL.LUMINANCE_ALPHA) {
        return keepByDraw(pendingOrphan.shared.object, pendingOrphan.target, pendingOrphan.params, face, level, width,
          height, texture);
      }
      return blitImage({ shared: pendingOrphan.shared, face, level }, to, width, height);
    },
    scanoutUpload(pixels, internalFormat, format, type, width, height) {
      if (isLost()) return -EIO;
      const p = ensurePresenter();
      if (typeof p === "number") return p;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      const shape = `${internalFormat}:${width}:${height}`;
      if (shape === p.planeShape) {
        gl.bindTexture(GL.TEXTURE_2D, p.plane);
        gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, width, height, format, type, pixels);
        gl.bindTexture(GL.TEXTURE_2D, null);
        return 0;
      }
      const texture = ownTexture(internalFormat, format, type, width, height, pixels);
      if (!texture) return -ENOMEM;
      p.plane = replace(p.plane, texture, p);
      p.planeShape = shape;
      p.planeKind = format === GL.RED_INTEGER || format === GL.RGBA_INTEGER ? "u" : "f";
      return 0;
    },
    cursorUpload(pixels, width, height) {
      if (isLost()) return -EIO;
      const p = ensurePresenter();
      if (typeof p === "number") return p;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      const shape = `${width}:${height}`;
      if (shape === p.cursorShape) {
        gl.bindTexture(GL.TEXTURE_2D, p.cursor);
        gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, width, height, GL.RGBA_INTEGER, GL.UNSIGNED_BYTE, pixels);
        gl.bindTexture(GL.TEXTURE_2D, null);
        return 0;
      }
      const texture = ownTexture(GL.RGBA8UI, GL.RGBA_INTEGER, GL.UNSIGNED_BYTE, width, height, pixels);
      if (!texture) return -ENOMEM;
      p.cursor = replace(p.cursor, texture, p);
      p.cursorShape = shape;
      return 0;
    },
    gammaUpload(lut) {
      if (isLost()) return -EIO;
      const p = ensurePresenter();
      if (typeof p === "number") return p;
      if (lut === null) {
        p.lut = replace(p.lut, p.dummyU, p);
        return 0;
      }
      if (lut.length !== 768) return -EINVAL;
      gl.pixelStorei(GL.UNPACK_ALIGNMENT, 1);
      const texture = ownTexture(GL.R16UI, GL.RED_INTEGER, GL.UNSIGNED_SHORT, 256, 3, lut);
      if (!texture) return -ENOMEM;
      p.lut = replace(p.lut, texture, p);
      return 0;
    },
    present(frame) {
      if (isLost()) return -EIO;
      if (!presentCanvas || typeof presentCanvas.transferToImageBitmap !== "function") {
        // A renderer with nothing to show on (a Node embedder's test
        // double): no frame, said once.
        if (!warnedNoCanvas) console.error("kgpu: the renderer has no canvas to present on");
        warnedNoCanvas = true;
        return 0;
      }
      const p = ensurePresenter();
      if (typeof p === "number") return p;
      const kgpuTexture = (bo: number) => bos.get(bo)?.texture;
      const plane = frame.source === 1 ? kgpuTexture(frame.sourceArg) : p.plane;
      const cursor = frame.cursor === 2 ? kgpuTexture(frame.cursorBo) : p.cursor;
      if (plane === undefined || cursor === undefined) return -ENOENT;
      const [width, height] = frame.display;
      if (presentCanvas.width !== width) presentCanvas.width = width;
      if (presentCanvas.height !== height) presentCanvas.height = height;
      // A clean slate: no context's binding survives into the frame, and
      // the frame's bindings are released after it.
      backend.releaseBindings();
      held.fixed = null;
      gl.bindFramebuffer(GL.FRAMEBUFFER, null);
      gl.viewport(0, 0, width, height);
      for (const cap of [GL.SCISSOR_TEST, GL.BLEND, GL.DEPTH_TEST, GL.STENCIL_TEST, GL.CULL_FACE, GL.DITHER,
        GL.SAMPLE_ALPHA_TO_COVERAGE, GL.SAMPLE_COVERAGE, GL.POLYGON_OFFSET_FILL]) gl.disable(cap);
      gl.colorMask(true, true, true, true);
      gl.useProgram(p.program);
      gl.bindVertexArray(p.vertexArray);
      const units: [string, unknown][] = [
        ["uPlaneU", frame.source !== 1 && p.planeKind === "u" ? plane : p.dummyU],
        ["uPlaneF", frame.source === 1 || p.planeKind === "f" ? plane : p.dummyF],
        ["uCursorU", frame.cursor === 1 ? cursor : p.dummyU],
        ["uCursorF", frame.cursor === 2 ? cursor : p.dummyF],
        ["uLut", frame.gamma ? p.lut : p.dummyU],
      ];
      units.forEach(([name, texture], unit) => {
        gl.activeTexture(GL.TEXTURE0 + unit);
        gl.bindTexture(GL.TEXTURE_2D, texture);
        gl.bindSampler(unit, p.sampler);
        gl.uniform1iv(p.uniforms.get(name), Int32Array.of(unit));
      });
      const source = frame.source === 0 ? 0 : frame.source === 1 ? 8 : frame.sourceArg;
      gl.uniform1iv(p.uniforms.get("uSource"), Int32Array.of(source));
      gl.uniform4iv(p.uniforms.get("uSrc"), Int32Array.from(frame.src));
      gl.uniform2iv(p.uniforms.get("uMode"), Int32Array.from(frame.mode.map(v => Math.max(v, 1))));
      gl.uniform4iv(p.uniforms.get("uViewport"), Int32Array.from(frame.viewport));
      gl.uniform1iv(p.uniforms.get("uDisplayHeight"), Int32Array.of(height));
      gl.uniform1iv(p.uniforms.get("uCursor"), Int32Array.of(frame.cursor));
      gl.uniform4iv(p.uniforms.get("uCursorRect"), Int32Array.from(frame.cursorRect));
      gl.uniform1iv(p.uniforms.get("uGamma"), Int32Array.of(frame.gamma ? 1 : 0));
      gl.drawArrays(GL.TRIANGLES, 0, 3);
      // Taken in the same call: the default framebuffer starts the next
      // frame as a fresh drawing buffer, and holds nothing in between.
      taken = { bitmap: presentCanvas.transferToImageBitmap(), width, height, mode: frame.mode, viewport: frame.viewport };
      for (let unit = 4; unit >= 0; unit--) {
        gl.activeTexture(GL.TEXTURE0 + unit);
        gl.bindTexture(GL.TEXTURE_2D, null);
        gl.bindSampler(unit, null);
      }
      gl.useProgram(null);
      gl.bindVertexArray(null);
      gl.bindFramebuffer(GL.FRAMEBUFFER, sentinel);
      return 1;
    },
    takeFrame() {
      const frame = taken;
      taken = null;
      return frame;
    },
    extension(name) {
      return gl.getExtension(name) !== null;
    },
    getParameter(pname, index) {
      const value = gl.getParameter(pname);
      if (typeof value === "number" || typeof value === "boolean") return index === 0 ? Number(value) : NaN;
      if (ArrayBuffer.isView(value) && !(value instanceof DataView)) {
        const component = (value as unknown as ArrayLike<number | bigint>)[index];
        return component === undefined ? NaN : Number(component);
      }
      return NaN;
    },
  };
  if (options.checkEachCall) {
    // Every call that can leave a GL error flag reads it at once. A flag is
    // kept for the executor's next drain, and a status-returning call
    // answers -EPROTO, so the executor checks the run there and its
    // diagnostic names this call (crates/gpu-executor `fail`).
    const exempt = new Set(["getError", "releaseBindings", "forgetState", "isLost", "getParameter", "fenceStatus", "fenceDelete",
      "takeFrame"]);
    const calls = backend as unknown as Record<string, (...args: unknown[]) => unknown>;
    for (const name of Object.keys(calls)) {
      if (exempt.has(name)) continue;
      const call = calls[name]!;
      calls[name] = (...args: unknown[]) => {
        const result = call(...args);
        // Drained as the executor drains (crates/gpu-executor
        // `drain_errors`): until NO_ERROR, and past its 16 flags only far
        // enough for its 17th read to find one, which faults the device
        // (Task 3 review M4). No flag is left in GL for the next owner.
        //
        // GL keeps each error flag at most once until it is read, so a flag
        // already queued is not queued again: seventeen refused calls of
        // one run leave one INVALID_OPERATION, as in normal mode, and fault
        // their context rather than the device (Task 4 review M3). Only a
        // renderer still answering errors after 17 reads in one drain is
        // the broken device normal mode would find: the queue is then
        // filled to 17 so the executor's drain sees the same.
        let raised = false, reads = 0;
        for (let flag; reads <= MAX_CHECK_FLAGS && (flag = gl.getError()) !== GL.NO_ERROR; reads++) {
          if (!flags.includes(flag)) flags.push(flag);
          raised = true;
        }
        if (reads > MAX_CHECK_FLAGS) {
          while (flags.length <= MAX_CHECK_FLAGS) flags.push(GL.INVALID_OPERATION);
        }
        return raised && result === 0 ? -EPROTO : result;
      };
    }
  }
  return backend;
}
