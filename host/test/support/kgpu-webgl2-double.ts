// A WebGL 2 test double for the kgpu GPU worker (Ruling R7), loaded by the
// worker the way an embedder's WebGL 2 factory is: the module exports
// `createWebGL2Context()`.
//
// WHY a model rather than a call log: the kgpu tests assert pixels a guest
// reads back, so the double must hold real storage per renderbuffer (RGBA8
// color, 24-bit depth, 8-bit stencil) and implement what the kgpu WebGL 2
// backend uses -- framebuffer/renderbuffer objects, the clear values, the
// scissor test and box, the color, depth and stencil write masks, clear and
// readPixels -- with WebGL's conversion of a clear color to unsigned
// normalized bytes, and the getParameter limits the executor checks. It
// also models textures: objects with a target, each face and level's
// image (size, format, type and bytes, as WebGL 2 stores the ES 2 unsized
// formats), the four sampling parameters, UNPACK_ALIGNMENT, copies from the
// bound framebuffer and generateMipmap's level sizes. Framebuffer objects
// take renderbuffers of the ES 2 formats (stored as RGBA8 quantized to the
// format's bits, or depth and stencil values) and texture images at level 0,
// with WebGL 2's completeness: renderable formats, equal sizes, and depth
// and stencil as different images unsupported. It keeps WebGL 2's separate
// read and draw framebuffer bindings, refuses a sub-copy between component
// sizes as ES 3.0.6 §3.8.5 makes WebGL 2 do (an ES 2 image's type checks
// use its sized effective format, whose sizes must equal the source's), and
// blits color, depth and stencil, unscaled (mirrored or not), between
// framebuffers, refusing a multisampled read's blit unless its rectangles
// and color formats are the same, as WebGL 2 does. Firefox 155, Chromium 153
// and WebKit accept such copies; the double is strict so the driver never
// relies on that. And it models buffers:
// stores, usages, sub-data bounds and WebGL 2's buffer type (WebGL 2.0
// §5.1): the first bind of an undefined-type buffer fixes it, to element
// data at ELEMENT_ARRAY_BUFFER and to other data at any other target,
// COPY_READ_BUFFER and COPY_WRITE_BUFFER included; an element buffer may
// still bind to the copy targets, and an other-data buffer never to
// ELEMENT_ARRAY_BUFFER. getBufferSubData reads a bound store within its
// size. copyBufferSubData copies between the stores bound at two targets
// within their sizes, never between element and other data nor between
// overlapping ranges of one buffer. With a buffer bound to
// PIXEL_PACK_BUFFER, readPixels takes an offset into it and writes tight
// rows there (out-of-range pixels untouched), and a read into memory is
// refused. Vertex array objects hold the ELEMENT_ARRAY_BUFFER binding and
// sixteen arrays, as ES 3.0 makes them (a default one when none is bound);
// vertexAttribPointer takes the ARRAY_BUFFER binding with WebGL's rules
// (WebGL 1.0 "Fixed point support", "Vertex Attribute Data Stride", "Buffer
// Offset and Stride Requirements", and a nonzero offset needing a buffer);
// generic attribute current values are context state, each a float, int or
// uint value as it was set (getVertexAttrib answers that kind's array).
// Integer arrays (vertexAttribIPointer) take WebGL 2's integer types under
// the same rules, and an array with a divisor advances once every that
// many instances: an instanced draw's range checks cover the
// ceil(instances / divisor) elements such an array reads (ES 3.0.6
// §2.9.3), and a draw of no instances reads none. And it models
// shaders and programs, judged by glslang rather than accepted blindly: a
// stage compiles only as GLSL ES 3.00 that glslangValidator accepts, with
// WebGL's identifier rules on top (no webgl_/_webgl_ names, none past 1024
// characters); a program links only if glslangValidator links its two
// stages; getUniformLocation answers for the uniforms glslang's reflection
// finds active, and null for the rest, as WebGL does for inactive names;
// the uniform* calls follow WebGL's rules for the reflected types and
// record each element's value (`DoubleProgram.values`). Uniform blocks
// are glslang's reflected blocks, in its order, with its data sizes:
// getUniformBlockIndex answers for them, uniformBlockBinding sets each
// one's binding point (initially 0), bindBufferBase and bindBufferRange
// bind an other-data buffer at one of 24 UNIFORM_BUFFER points (a range at
// a 256-byte offset alignment, never empty), and a draw needs a buffer at
// every block's point whose bound range, or whole store, holds the
// block's data size (ES 3.0.6 §2.12.7, which WebGL 2 makes an
// INVALID_OPERATION at the draw).
// The guest driver's GLSL ES 3.00 emitter is the code under test here, so a
// double that accepted any source would prove nothing. Known gaps, where
// glslang accepts what ANGLE's WebGL validation refuses and only a browser
// judges: structures nested more than 4 levels deep, WebGL's rules on the
// operands of the sequence (,) and selection (?:) operators, and a
// fragment input that no vertex output feeds.
// Transform feedback is modeled for the default object as WebGL 2 runs it
// over ANGLE: bindBufferBase/Range bind other-data buffers at the four
// points (and the generic binding), begin and end bracket the capture,
// useProgram and rebinding a point are refused while it runs, and a draw
// is refused in another mode, indexed, past a point's room, or with a
// buffer it writes bound anywhere else (a generic target, any array of
// the bound vertex array object, its element binding, a uniform buffer
// point, another point). A
// capture writes each captured varying the vertex shader copies from a
// vec4 FLOAT input, traced through plain copies (`captureSource`); any
// other varying throws, as does capturing gl_Position itself while the
// shader changes it after the copy. RASTERIZER_DISCARD skips rasterizing.
// Occlusion queries follow ES 3.0.6 §2.14 for both ANY_SAMPLES_PASSED
// targets: one active query per target, a query bound to its first
// target, and a result available from the task after its end (as a sync
// signals, `?fences=hold<ms>` included). A query passes if a draw it spans
// rasterized a pixel; a draw it spans that the double cannot rasterize
// throws, since its answer would be a guess.
// Anything else throws, so a backend that starts using more of WebGL fails
// loudly here instead of passing against a no-op. Browsers verify the real
// thing.
//
// Node's native TypeScript stripping loads this file in the GPU worker, so
// it uses only erasable syntax.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  KGPU_BUFFER_HEADER_SIZE, KGPU_COMPLETION_SIZE, KGPU_EXTENT_SIZE, KGPU_RECORD_FIELDS, KGPU_SUBMISSION_BO_CREATE, KGPU_SUBMISSION_DISPLAY,
  KGPU_SUBMISSION_HEADER_SIZE,
} from '../../src/generated/abi.ts';

const READ_FRAMEBUFFER = 0x8ca8, DRAW_FRAMEBUFFER = 0x8ca9, NEAREST = 0x2600, LINEAR = 0x2601;
const FRAMEBUFFER = 0x8d40, RENDERBUFFER = 0x8d41, RGBA8 = 0x8058, COLOR_ATTACHMENT0 = 0x8ce0;
const DEPTH_COMPONENT24 = 0x81a6, DEPTH24_STENCIL8 = 0x88f0, DEPTH_ATTACHMENT = 0x8d00, DEPTH_STENCIL_ATTACHMENT = 0x821a;
const STENCIL_ATTACHMENT = 0x8d20, RGBA4 = 0x8056, RGB5_A1 = 0x8057, RGB565 = 0x8d62, RGB8 = 0x8051;
const DEPTH_COMPONENT16 = 0x81a5, STENCIL_INDEX8 = 0x8d48;
const FRAMEBUFFER_COMPLETE = 0x8cd5, FRAMEBUFFER_INCOMPLETE_ATTACHMENT = 0x8cd6;
const FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT = 0x8cd7, FRAMEBUFFER_INCOMPLETE_DIMENSIONS = 0x8cd9;
const FRAMEBUFFER_UNSUPPORTED = 0x8cdd, INVALID_FRAMEBUFFER_OPERATION = 0x0506;
/** Each color renderbuffer format's RGBA bits (0: the format has none). */
const COLOR_BITS: Record<number, number[]> = {
  [RGBA8]: [8, 8, 8, 8], [RGB8]: [8, 8, 8, 0], [RGBA4]: [4, 4, 4, 4], [RGB5_A1]: [5, 5, 5, 1], [RGB565]: [5, 6, 5, 0],
};
const RGBA = 0x1908, UNSIGNED_BYTE = 0x1401;
const COLOR_BUFFER_BIT = 0x4000, DEPTH_BUFFER_BIT = 0x100, STENCIL_BUFFER_BIT = 0x400;
const SCISSOR_TEST = 0x0c11, DITHER = 0x0bd0, FRONT = 0x0404, BACK = 0x0405;
const NO_ERROR = 0, INVALID_ENUM = 0x0500, INVALID_OPERATION = 0x0502, INVALID_VALUE = 0x0501;
const TEXTURE_2D = 0x0de1, TEXTURE_CUBE_MAP = 0x8513, CUBE_POSITIVE_X = 0x8515, CUBE_NEGATIVE_Z = 0x851a;
const UNPACK_ALIGNMENT = 0x0cf5, PACK_ALIGNMENT = 0x0d05;
/** OpenGL ES 3.0's volume targets and unpack layout (ES 3.0.6 §3.7.1,
 * §3.8.3). */
const TEXTURE_3D = 0x806f, TEXTURE_2D_ARRAY = 0x8c1a;
const UNPACK_ROW_LENGTH = 0x0cf2, UNPACK_IMAGE_HEIGHT = 0x806e, PIXEL_UNPACK_BUFFER = 0x88ec;
const ALPHA = 0x1906, RGB = 0x1907, LUMINANCE = 0x1909, LUMINANCE_ALPHA = 0x190a;
const US_565 = 0x8363, US_4444 = 0x8033, US_5551 = 0x8034;
/** WebGL 2's HALF_FLOAT, sized RGBA16F, and FLOAT (readPixels of a
 * floating-point color buffer). Half-float images and RGBA16F
 * renderbuffers are floating point: WebGL 2 renders to them only once
 * EXT_color_buffer_float is enabled (`getExtension`), reads them only as
 * RGBA/FLOAT, and neither clamps a clear nor converts their values. */
const HALF_FLOAT = 0x140b, RGBA16F = 0x881a, FLOAT = 0x1406;
/** WebGL 2's sized RGBA8UI. WebGL 2 clears a color buffer of unsigned
 * integers only with clearBufferuiv, reads it only as
 * RGBA_INTEGER/UNSIGNED_INT, and blits it only to another integer buffer. */
const RGBA8UI = 0x8d7c;
const ARRAY_BUFFER = 0x8892, ELEMENT_ARRAY_BUFFER = 0x8893, COPY_READ_BUFFER = 0x8f36, COPY_WRITE_BUFFER = 0x8f37;
const PIXEL_PACK_BUFFER = 0x88eb;
const TRANSFORM_FEEDBACK_BUFFER = 0x8c8e, RASTERIZER_DISCARD = 0x8c89;
/** ES 3.0.6 §2.10.2's nine usages, which WebGL 2 shares. */
const USAGES = [0x88e0, 0x88e4, 0x88e8, 0x88e1, 0x88e2, 0x88e5, 0x88e6, 0x88e9, 0x88ea];
/** WebGL's vertexAttribPointer types that GLES 2.0 has: type -> bytes. */
const ATTRIB_TYPE_SIZES: Record<number, number> = { 0x1400: 1, 0x1401: 1, 0x1402: 2, 0x1403: 2, 0x1406: 4 };
/** WebGL 2's vertexAttribIPointer types: type -> bytes. */
const ATTRIB_I_TYPE_SIZES: Record<number, number> = { 0x1400: 1, 0x1401: 1, 0x1402: 2, 0x1403: 2, 0x1404: 4, 0x1405: 4 };
/** Bytes per component of an array's type, integer or not. */
const attribUnit = (a: DoubleAttrib): number => (a.integer ? ATTRIB_I_TYPE_SIZES : ATTRIB_TYPE_SIZES)[a.type]!;
/** How a current value was set: vertexAttrib4f, vertexAttribI4i or vertexAttribI4ui. */
type ValueKind = 'float' | 'int' | 'uint';
const MAX_VERTEX_ATTRIBS = 16, CURRENT_VERTEX_ATTRIB = 0x8626;
/** ES 2.0 Table 3.4, which WebGL 2 accepts as unsized formats: format/type
 * -> bytes per pixel. */
const PIXEL_FORMATS: Record<string, number> = {
  [`${RGBA}/${UNSIGNED_BYTE}`]: 4, [`${RGB}/${UNSIGNED_BYTE}`]: 3, [`${RGBA}/${US_4444}`]: 2,
  [`${RGBA}/${US_5551}`]: 2, [`${RGB}/${US_565}`]: 2, [`${LUMINANCE_ALPHA}/${UNSIGNED_BYTE}`]: 2,
  [`${LUMINANCE}/${UNSIGNED_BYTE}`]: 1, [`${ALPHA}/${UNSIGNED_BYTE}`]: 1,
  // RGBA half floats, which WebGL 2 takes only sized, as RGBA16F (ES
  // 3.0.6 Table 3.2 has no unsized half-float row; `texImage2D`).
  [`${RGBA}/${HALF_FLOAT}`]: 8,
};
/** The sized internal formats the kgpu presenter keeps its own textures
 * in (crates/gpu-executor/src/webgl/present.rs `own_texture`: a CPU scanout plane,
 * the cursor, the gamma table; crates/gpu-executor `scanout::Upload`),
 * each with its one (format, type) pair, bytes per pixel and the typed
 * array WebGL 2 takes for that type. They are stored, never sampled or
 * rendered here: the double has no presenter (Node has nothing to show
 * on), so it only accepts the uploads as WebGL 2 does. */
const PRESENTER_FORMATS: Record<number, [format: number, type: number, bpp: number]> = {
  0x8d7c: [0x8d99, UNSIGNED_BYTE, 4], // RGBA8UI, RGBA_INTEGER
  0x8d76: [0x8d99, 0x1403, 8], // RGBA16UI, RGBA_INTEGER, UNSIGNED_SHORT
  0x8234: [0x8d94, 0x1403, 2], // R16UI, RED_INTEGER, UNSIGNED_SHORT
  0x8236: [0x8d94, 0x1405, 4], // R32UI, RED_INTEGER, UNSIGNED_INT
  0x8229: [0x1903, UNSIGNED_BYTE, 1], // R8, RED
  0x822b: [0x8227, UNSIGNED_BYTE, 2], // RG8, RG
};
/** Bytes per pixel of an upload's (format, type), unsized or presenter. */
function uploadPixelSize(format: number, type: number): number | undefined {
  return PIXEL_FORMATS[`${format}/${type}`]
    ?? Object.values(PRESENTER_FORMATS).find(([f, t]) => f === format && t === type)?.[2];
}
/** ES 3.0.6 Table 3.2, which WebGL 2 takes as it is: each sized internal
 * format's (format, type) rows and their bytes per pixel. WebGL 2's own
 * rule, kept here apart from crates/kgpu-stream's copy so the double
 * checks the executor against a second reading of the table. */
const R = 0x1903, RG_ = 0x8227, RI = 0x8d94, RGI = 0x8228, RGBI = 0x8d98, RGBAI = 0x8d99, D = 0x1902, DS = 0x84f9;
const B = 0x1400, US = 0x1403, S = 0x1402, UI = 0x1405, I = 0x1404, FL = FLOAT, HF = HALF_FLOAT;
const UI_2101010 = 0x8368, UI_10F11F11F = 0x8c3b, UI_5999 = 0x8c3e, UI_248 = 0x84fa;
/** FLOAT_32_UNSIGNED_INT_24_8_REV: no array view carries it, so WebGL 2
 * takes no data of it. */
const F32_UI248 = 0x8dad;
export const SIZED_PAIRS: readonly (readonly [internalformat: number, format: number, type: number, bpp: number])[] = [
  [0x8058, RGBA, UNSIGNED_BYTE, 4], [0x8057, RGBA, UNSIGNED_BYTE, 4], [0x8056, RGBA, UNSIGNED_BYTE, 4],
  [0x8c43, RGBA, UNSIGNED_BYTE, 4], [0x8f97, RGBA, B, 4], [0x8056, RGBA, US_4444, 2], [0x8057, RGBA, US_5551, 2],
  [0x8059, RGBA, UI_2101010, 4], [0x8057, RGBA, UI_2101010, 4], [0x881a, RGBA, HF, 8], [0x8814, RGBA, FL, 16],
  [0x881a, RGBA, FL, 16],
  [0x8d7c, RGBAI, UNSIGNED_BYTE, 4], [0x8d8e, RGBAI, B, 4], [0x8d76, RGBAI, US, 8], [0x8d88, RGBAI, S, 8],
  [0x8d70, RGBAI, UI, 16], [0x8d82, RGBAI, I, 16], [0x906f, RGBAI, UI_2101010, 4],
  [0x8051, RGB, UNSIGNED_BYTE, 3], [0x8d62, RGB, UNSIGNED_BYTE, 3], [0x8c41, RGB, UNSIGNED_BYTE, 3],
  [0x8f96, RGB, B, 3], [0x8d62, RGB, US_565, 2], [0x8c3a, RGB, UI_10F11F11F, 4], [0x8c3d, RGB, UI_5999, 4],
  [0x881b, RGB, HF, 6], [0x8c3a, RGB, HF, 6], [0x8c3d, RGB, HF, 6], [0x8815, RGB, FL, 12], [0x881b, RGB, FL, 12],
  [0x8c3a, RGB, FL, 12], [0x8c3d, RGB, FL, 12],
  [0x8d7d, RGBI, UNSIGNED_BYTE, 3], [0x8d8f, RGBI, B, 3], [0x8d77, RGBI, US, 6], [0x8d89, RGBI, S, 6],
  [0x8d71, RGBI, UI, 12], [0x8d83, RGBI, I, 12],
  [0x822b, RG_, UNSIGNED_BYTE, 2], [0x8f95, RG_, B, 2], [0x822f, RG_, HF, 4], [0x8230, RG_, FL, 8],
  [0x822f, RG_, FL, 8],
  [0x8238, RGI, UNSIGNED_BYTE, 2], [0x8237, RGI, B, 2], [0x823a, RGI, US, 4], [0x8239, RGI, S, 4],
  [0x823c, RGI, UI, 8], [0x823b, RGI, I, 8],
  [0x8229, R, UNSIGNED_BYTE, 1], [0x8f94, R, B, 1], [0x822d, R, HF, 2], [0x822e, R, FL, 4], [0x822d, R, FL, 4],
  [0x8232, RI, UNSIGNED_BYTE, 1], [0x8231, RI, B, 1], [0x8234, RI, US, 2], [0x8233, RI, S, 2],
  [0x8236, RI, UI, 4], [0x8235, RI, I, 4],
  [0x81a5, D, US, 2], [0x81a6, D, UI, 4], [0x81a5, D, UI, 4], [0x8cac, D, FL, 4],
  [0x88f0, DS, UI_248, 4], [0x8cad, DS, F32_UI248, 8],
];
/** The depth or the stencil of each pixel of a buffer. */
interface PixelValues { get(i: number): number; set(i: number, value: number): void }
/** The depth or the stencil of each texel of a depth or depth-stencil
 * image of unsigned normalized depth, read from and written into its
 * texels: the nearest of its 16 bits (UNSIGNED_SHORT) or 24 bits
 * (UNSIGNED_INT of DEPTH_COMPONENT24, and UNSIGNED_INT_24_8). The double
 * models no blit of floating-point depth. */
function depthTexels(image: DoubleImage, kind: 'depth' | 'stencil'): PixelValues | null {
  if (image.format !== D && image.format !== DS) return null;
  const view = new DataView(image.data.buffer, image.data.byteOffset);
  if (kind === 'stencil') {
    // Little-endian: the low byte of the word that holds the stencil.
    return image.format === DS ? { get: i => view.getUint8(i * 4), set: (i, value) => view.setUint8(i * 4, value) } : null;
  }
  const clamp = (value: number) => Math.min(1, Math.max(0, value));
  if (image.type === US) {
    return {
      get: i => Math.fround(view.getUint16(i * 2, true) / 0xffff),
      set: (i, value) => view.setUint16(i * 2, Math.round(clamp(value) * 0xffff), true),
    };
  }
  return {
    get: i => Math.fround((view.getUint32(i * 4, true) >>> 8) / 0xffffff),
    set: (i, value) => {
      const bits = Math.round(clamp(value) * 0xffffff);
      const low = image.type === UI_248 ? view.getUint8(i * 4) : bits >>> 16;
      view.setUint32(i * 4, ((bits << 8) | low) >>> 0, true);
    },
  };
}
/** The bytes per pixel of Table 3.2 row (internalformat, format, type). */
const sizedPair = (internalformat: number, format: number, type: number): number | undefined =>
  SIZED_PAIRS.find(([i, f, t]) => i === internalformat && f === format && t === type)?.[3];
/** Whether `pixels` is the typed array WebGL 2 takes for `type` (WebGL 2.0
 * texImage2D's table). */
function typedFor(pixels: ArrayBufferView, type: number): boolean {
  switch (type) {
    case UNSIGNED_BYTE: return pixels instanceof Uint8Array || pixels instanceof Uint8ClampedArray;
    case B: return pixels instanceof Int8Array;
    case S: return pixels instanceof Int16Array;
    case I: return pixels instanceof Int32Array;
    case FL: return pixels instanceof Float32Array;
    case UI: case UI_2101010: case UI_10F11F11F: case UI_5999: case UI_248: return pixels instanceof Uint32Array;
    case F32_UI248: return false;
    default: return pixels instanceof Uint16Array;
  }
}
/** Sampler level-of-detail clamps (ES 3.0 Table 3.24), floats. */
const TEXTURE_MIN_LOD = 0x813a, TEXTURE_MAX_LOD = 0x813b;
const PARAM_VALUES: Record<number, number[]> = {
  0x2801: [0x2600, 0x2601, 0x2700, 0x2701, 0x2702, 0x2703], // MIN_FILTER
  0x2800: [0x2600, 0x2601], // MAG_FILTER
  0x2802: [0x2901, 0x812f, 0x8370], // WRAP_S
  0x2803: [0x2901, 0x812f, 0x8370], // WRAP_T
  0x8072: [0x2901, 0x812f, 0x8370], // WRAP_R
  0x884c: [0, 0x884e], // COMPARE_MODE: NONE, COMPARE_REF_TO_TEXTURE
  0x884d: [0x0200, 0x0201, 0x0202, 0x0203, 0x0204, 0x0205, 0x0206, 0x0207], // COMPARE_FUNC
};
const TEXTURE_COMPARE_MODE = 0x884c;
const TEXTURE_BASE_LEVEL = 0x813c, TEXTURE_MAX_LEVEL = 0x813d;

/** One texture image: its size, format, type and bytes in tight rows. */
export interface DoubleImage {
  width: number; height: number; format: number; type: number; data: Uint8Array;
  /** A 3D or 2D array image's images or layers, each `width`x`height` in
   * turn in `data`. */
  depth?: number;
  /** The sized internal format it was specified with (RGBA16F), if any. */
  sized?: number;
}
/** A texture: its target once bound, `${face}:${level}` images, params. */
export interface DoubleTexture {
  target: number; images: Map<string, DoubleImage>; params: Map<number, number>; deleted: boolean;
  /** Its levels once texStorage2D or texStorage3D made it immutable. */
  immutableLevels?: number;
}

/** A sampler object (WebGL 2.0 §3.7.15): its parameters, which replace
 * the bound texture's while it is bound to that unit. */
export interface DoubleSampler { params: Map<number, number>; deleted: boolean }

/** A buffer: its store, its usage, and its WebGL buffer type once its
 * first bind has fixed it (WebGL 2.0 §5.1). */
export interface DoubleBuffer { data: Uint8Array; usage: number; type: 'element' | 'other' | null; deleted: boolean }

/** One generic attribute array of a vertex array object. */
export interface DoubleAttrib {
  enabled: boolean; buffer: DoubleBuffer | null; size: number; type: number; normalized: boolean; stride: number; offset: number;
  /** Set by vertexAttribIPointer, cleared by vertexAttribPointer. */
  integer: boolean;
  divisor: number;
}
/** A vertex array object: its ELEMENT_ARRAY_BUFFER binding and arrays. */
export interface DoubleShader { type: number; source: string; compiled: boolean; log: string; deleted: boolean }
export interface DoubleProgram {
  shaders: DoubleShader[];
  bindings: Map<string, number>;
  linked: boolean;
  log: string;
  /** Each active uniform glslang reflects, by name, with its array size
   * and GL type. */
  uniforms: Map<string, number>;
  types: Map<string, number>;
  /** Each uniform element's value as the uniform* calls set it, by
   * `name` or `name[i]`; unset ones are zero, as at a link. */
  values: Map<string, number[]>;
  /** The last successful link's stage sources (`rasterize` reads them). */
  executable?: { vertex: string; fragment: string };
  /** transformFeedbackVaryings' names and buffer mode for the next link. */
  feedback: { varyings: string[]; mode: number };
  /** What the last successful link captures. */
  captured: { varyings: string[]; mode: number };
  /** Each active uniform block glslang reflects, in its index order, with
   * its data size and binding point. */
  blocks: { name: string; size: number; binding: number }[];
  deleted: boolean;
}
/** A location: the program, the reflected uniform it names, and the
 * array element. */
export interface DoubleUniformLocation { program: DoubleProgram; name: string; base: string; index: number }
const VERTEX_SHADER = 0x8b31, FRAGMENT_SHADER = 0x8b30, COMPILE_STATUS = 0x8b81, LINK_STATUS = 0x8b82;
const SHADER_TYPE = 0x8b4f;
// Transform feedback's buffer modes, and WebGL 2's minimum (and every
// engine's) count of separate buffers.
const INTERLEAVED_ATTRIBS = 0x8c8c, SEPARATE_ATTRIBS = 0x8c8d, MAX_SEPARATE_ATTRIBS = 4;
// Uniform buffers: WebGL 2's minimum binding count, and the alignment of
// the engines the guest driver's REQUIRED_LIMITS_ES3 admits at its most.
const UNIFORM_BUFFER = 0x8a11, MAX_UNIFORM_BUFFER_BINDINGS = 24, UNIFORM_BUFFER_OFFSET_ALIGNMENT = 256;
const INVALID_INDEX = 0xffffffff;
const STAGE: Record<number, string> = { [VERTEX_SHADER]: 'vert', [FRAGMENT_SHADER]: 'frag' };

/** Runs glslangValidator on `files` in a scratch directory: whether it
 * accepted them, and what it printed. */
function glslang(args: string[], files: [string, string][]): [boolean, string] {
  const dir = mkdtempSync(join(tmpdir(), 'kgpu-glsl-'));
  try {
    for (const [name, text] of files) writeFileSync(join(dir, name), text);
    try {
      return [true, execFileSync('glslangValidator', [...args, ...files.map(([name]) => name)], { cwd: dir, encoding: 'utf8' })];
    } catch (error) {
      const e = error as { status?: number; stdout?: string; stderr?: string; code?: string };
      if (e.code === 'ENOENT') throw new Error('kgpu WebGL 2 double needs glslangValidator (flake.nix) to judge GLSL');
      return [false, `${e.stdout ?? ''}${e.stderr ?? ''}`];
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Why WebGL 2 refuses `source` before compiling it, or null: GLSL ES 3.00
 * only (this double's choice: the driver emits nothing else), and WebGL's
 * identifier rules (WebGL 1.0 "Reserved Identifiers", WebGL 2.0 "Maximum
 * GLSL Token Size"). */
function webglRefusal(source: string): string | null {
  if (!/^#version 300 es\s*\n/.test(source)) return 'the source does not begin with #version 300 es';
  for (const word of source.match(/[A-Za-z_][A-Za-z0-9_]*/g) ?? []) {
    if (/^_?webgl_/.test(word)) return `identifier ${word} is reserved by WebGL`;
    // GLSL ES 3.00 §3.8 reserves `__` names without an error; ANGLE's
    // WebGL validation refuses them, so the driver must not emit one.
    if (word.includes('__')) return `identifier ${word} contains __, which WebGL refuses`;
    if (word.length > 1024) return 'an identifier is longer than 1024 characters';
  }
  return null;
}

/** WebGL 2's uniform* calls: kind ('f' float, 'i' int, 'u' unsigned,
 * 'm' matrix), components per element, and a matrix call's one type. */
const UNIFORM_FUNCTIONS: [string, 'f' | 'i' | 'u' | 'm', number, number?][] = [
  ['uniform1fv', 'f', 1], ['uniform2fv', 'f', 2], ['uniform3fv', 'f', 3], ['uniform4fv', 'f', 4],
  ['uniform1iv', 'i', 1], ['uniform2iv', 'i', 2], ['uniform3iv', 'i', 3], ['uniform4iv', 'i', 4],
  ['uniform1uiv', 'u', 1], ['uniform2uiv', 'u', 2], ['uniform3uiv', 'u', 3], ['uniform4uiv', 'u', 4],
  ['uniformMatrix2fv', 'm', 4, 0x8b5a], ['uniformMatrix3fv', 'm', 9, 0x8b5b], ['uniformMatrix4fv', 'm', 16, 0x8b5c],
  ['uniformMatrix2x3fv', 'm', 6, 0x8b65], ['uniformMatrix2x4fv', 'm', 8, 0x8b66],
  ['uniformMatrix3x2fv', 'm', 6, 0x8b67], ['uniformMatrix3x4fv', 'm', 12, 0x8b68],
  ['uniformMatrix4x2fv', 'm', 8, 0x8b69], ['uniformMatrix4x3fv', 'm', 12, 0x8b6a],
];
/** GL uniform type -> [class, components]. */
const UNIFORM_TYPES: Record<number, ['f' | 'i' | 'u' | 'b' | 'm' | 's', number]> = {
  0x1406: ['f', 1], 0x8b50: ['f', 2], 0x8b51: ['f', 3], 0x8b52: ['f', 4],
  0x1404: ['i', 1], 0x8b53: ['i', 2], 0x8b54: ['i', 3], 0x8b55: ['i', 4],
  0x1405: ['u', 1], 0x8dc6: ['u', 2], 0x8dc7: ['u', 3], 0x8dc8: ['u', 4],
  0x8b56: ['b', 1], 0x8b57: ['b', 2], 0x8b58: ['b', 3], 0x8b59: ['b', 4],
  0x8b5a: ['m', 4], 0x8b5b: ['m', 9], 0x8b5c: ['m', 16], 0x8b5e: ['s', 1], 0x8b60: ['s', 1],
  0x8b65: ['m', 6], 0x8b66: ['m', 8], 0x8b67: ['m', 6], 0x8b68: ['m', 12], 0x8b69: ['m', 8], 0x8b6a: ['m', 12],
  0x8b5f: ['s', 1], 0x8b62: ['s', 1], 0x8dc1: ['s', 1], 0x8dc4: ['s', 1], 0x8dc5: ['s', 1],
  0x8dca: ['s', 1], 0x8dcb: ['s', 1], 0x8dcc: ['s', 1], 0x8dcf: ['s', 1],
  0x8dd2: ['s', 1], 0x8dd3: ['s', 1], 0x8dd4: ['s', 1], 0x8dd7: ['s', 1],
};
/** Each sampler type (ES 3.0.6 Table 2.10): the target its unit binds and
 * what it reads ('f' floats, 'i' and 'u' integers, 's' a comparison). */
const SAMPLER_TYPES: Record<number, [target: number, kind: 'f' | 'i' | 'u' | 's']> = {
  0x8b5e: [0x0de1, 'f'], 0x8b60: [0x8513, 'f'], 0x8b5f: [0x806f, 'f'], 0x8dc1: [0x8c1a, 'f'],
  0x8b62: [0x0de1, 's'], 0x8dc5: [0x8513, 's'], 0x8dc4: [0x8c1a, 's'],
  0x8dca: [0x0de1, 'i'], 0x8dcb: [0x806f, 'i'], 0x8dcc: [0x8513, 'i'], 0x8dcf: [0x8c1a, 'i'],
  0x8dd2: [0x0de1, 'u'], 0x8dd3: [0x806f, 'u'], 0x8dd4: [0x8513, 'u'], 0x8dd7: [0x8c1a, 'u'],
};
/** What a sampler reads from `texture` as WebGL 2 judges a draw
 * ("A sampler type must match the internal texture format"): integers
 * from an integer format, by its type's signedness; a comparison from a
 * depth format whose comparison mode is not NONE; floats from any other,
 * normalized integers included. Read from the base image's format and
 * type, as every specification path stores them. */
function sampledKind(texture: DoubleTexture): 'f' | 'i' | 'u' | 's' {
  const base = [...texture.images.entries()].find(([key]) => key.endsWith(':0'))?.[1];
  if (!base) return 'f';
  if ([0x8d94, 0x8228, 0x8d98, 0x8d99].includes(base.format)) return [0x1400, 0x1402, 0x1404].includes(base.type) ? 'i' : 'u';
  if ((base.format === 0x1902 || base.format === 0x84f9) && (texture.params.get(TEXTURE_COMPARE_MODE) ?? 0) !== 0) return 's';
  return 'f';
}
const MAX_COMBINED_TEXTURE_IMAGE_UNITS = 32;

/** A draw the double accepted: its call, the program, and whether it
 * rasterized (`rasterize` documents which draws do). */
export interface DoubleDraw {
  mode: number; first: number; count: number; type: number | null; offset: number;
  /** 1 for drawArrays and drawElements. */
  instances: number;
  program: DoubleProgram; rasterized: boolean;
  /** The texture each of the program's samplers read, by sampler name
   * (null: none bound to its unit and target). */
  textures: Map<string, DoubleTexture | null>;
  /** The sampler object bound to each of the program's samplers' units,
   * by sampler name (null: the texture's own parameters apply). */
  samplers: Map<string, DoubleSampler | null>;
}
const ALWAYS = 0x0207, BLEND = 0x0be2, CULL_FACE = 0x0b44, DEPTH_TEST = 0x0b71, STENCIL_TEST = 0x0b90;
const DRAW_CAPS = [BLEND, CULL_FACE, DEPTH_TEST, STENCIL_TEST, 0x8037, 0x809e, 0x80a0];
const CONSTANT_COLOR = [0x8001, 0x8002], CONSTANT_ALPHA = [0x8003, 0x8004];
const INDEX_SIZES: Record<number, number> = { 0x1401: 1, 0x1403: 2, 0x1405: 4 };

export interface DoubleVertexArray { element: DoubleBuffer | null; attribs: DoubleAttrib[]; deleted: boolean }
const newVertexArray = (): DoubleVertexArray => ({
  element: null, deleted: false,
  attribs: Array.from({ length: MAX_VERTEX_ATTRIBS }, () =>
    ({ enabled: false, buffer: null, size: 4, type: 0x1406, normalized: false, stride: 0, offset: 0, integer: false, divisor: 0 })),
});

/** A renderbuffer: RGBA8 `pixels` (quantized to the format's bits), or
 * `depth` and `stencil` values as its format has them, once it has storage. */
export interface DoubleRenderbuffer {
  width: number; height: number; format: number;
  pixels: Uint8Array | null; depth: Float32Array | null; stencil: Uint8Array | null; deleted: boolean;
  /** RGBA16F: four float components a pixel, kept as halves round. */
  floats?: Float32Array | null;
  /** RGBA8UI: four unsigned integer components a pixel, of 8 bits. */
  integers?: Uint8Array | null;
  /** RENDERBUFFER_SAMPLES: 0 for single-sampled storage. */
  samples?: number;
}
type Renderbuffer = DoubleRenderbuffer;
/** A texture image attached: `level` of `face`, or `layer` of that level
 * of a 3D or 2D array texture, whose `face` is its target. */
interface TextureImageRef { texture: DoubleTexture; face: number; level: number; layer?: number }
type Attached = Renderbuffer | TextureImageRef;
/** `drawn` and `read`: whether glDrawBuffers left color attachment 0
 * drawn, and glReadBuffer read (the double models one color attachment). */
interface Framebuffer {
  color: Attached | null; depth: Attached | null; stencil: Attached | null; deleted: boolean; drawn?: boolean; read?: boolean;
}
const isImageRef = (a: Attached | null): a is TextureImageRef => !!a && 'texture' in a;
/** Whether two attachments are one image. */
const sameImage = (a: Attached | null, b: Attached | null): boolean =>
  a === b || (isImageRef(a) && isImageRef(b) && a.texture === b.texture && a.face === b.face && a.level === b.level
    && a.layer === b.layer);

/** `v` (a byte) as a component of `bits` bits reads back (Table 4.4's round
 * to nearest both ways); a component the format lacks reads as 1.0 (alpha)
 * or is not there. */
function quantize(v: number, bits: number): number {
  if (bits === 0 || bits >= 8) return bits === 0 ? 255 : v;
  const max = (1 << bits) - 1;
  return Math.round(Math.round(v * max / 255) * 255 / max);
}

/** The packed fields of a 16-bit type, most significant first. */
const PACKED_FIELDS: Record<number, number[]> = { [US_565]: [5, 6, 5], [US_4444]: [4, 4, 4, 4], [US_5551]: [5, 5, 5, 1] };

/** The components `format` stores, from RGBA (luminance from red). */
function components(rgba: number[], format: number): number[] {
  if (format === RGBA) return rgba;
  if (format === RGB) return rgba.slice(0, 3);
  if (format === LUMINANCE) return [rgba[0]!];
  if (format === LUMINANCE_ALPHA) return [rgba[0]!, rgba[3]!];
  return [rgba[3]!];
}
/** RGBA from the components `format` stores, as a texture samples them. */
function expand(c: number[], format: number, one: number): number[] {
  if (format === RGBA) return c.slice(0, 4);
  if (format === RGB) return [c[0]!, c[1]!, c[2]!, one];
  if (format === LUMINANCE) return [c[0]!, c[0]!, c[0]!, one];
  if (format === LUMINANCE_ALPHA) return [c[0]!, c[0]!, c[0]!, c[1]!];
  return [0, 0, 0, c[0]!];
}
/** One RGBA float pixel as half-float bytes of an image of `format`. */
function packHalf(rgba: number[], format: number): Uint8Array {
  const c = components(rgba, format), out = new Uint8Array(c.length * 2), view = new DataView(out.buffer);
  c.forEach((v, i) => view.setFloat16(i * 2, v, true));
  return out;
}
/** An image's half-float bytes as an RGBA float pixel. */
function unpackHalf(bytes: Uint8Array, format: number): number[] {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return expand(Array.from({ length: bytes.byteLength / 2 }, (_, i) => view.getFloat16(i * 2, true)), format, 1);
}

/** One RGBA8 pixel as `format`/`type` bytes of an image. */
function packPixel(rgba: number[], format: number, type: number): number[] {
  const fields = PACKED_FIELDS[type];
  if (!fields) {
    if (format === RGBA) return rgba;
    if (format === RGB) return rgba.slice(0, 3);
    if (format === LUMINANCE) return [rgba[0]!];
    if (format === LUMINANCE_ALPHA) return [rgba[0]!, rgba[3]!];
    return [rgba[3]!];
  }
  let packed = 0, shift = 16;
  fields.forEach((bits, i) => { shift -= bits; packed |= Math.round(rgba[i]! * ((1 << bits) - 1) / 255) << shift; });
  return [packed & 0xff, packed >> 8];
}

/** One `format`/`type` pixel of an image as RGBA8 (as WebGL reads it). */
function unpackPixel(bytes: Uint8Array, format: number, type: number): number[] {
  const fields = PACKED_FIELDS[type];
  if (fields) {
    const packed = bytes[0]! | (bytes[1]! << 8);
    let shift = 16;
    const out = fields.map(bits => { shift -= bits; const max = (1 << bits) - 1; return Math.round(((packed >> shift) & max) * 255 / max); });
    return out.length === 3 ? [...out, 255] : out;
  }
  if (format === RGBA) return Array.from(bytes.subarray(0, 4));
  if (format === RGB) return [...bytes.subarray(0, 3), 255];
  if (format === LUMINANCE) return [bytes[0]!, bytes[0]!, bytes[0]!, 255];
  if (format === LUMINANCE_ALPHA) return [bytes[0]!, bytes[0]!, bytes[0]!, bytes[1]!];
  if (format === R) return [bytes[0]!, 0, 0, 255];
  if (format === RG_) return [bytes[0]!, bytes[1]!, 0, 255];
  return [0, 0, 0, bytes[0]!];
}

/** The texture formats WebGL 2 renders color to (ES 3.0's color-renderable
 * effective formats of the ES 2 pairs). */
/** The red, green, blue and alpha bits of each ES 2 pair's sized effective
 * format (ES 3.0.6 Table 3.12; luminance matches red, §3.8.5): what a copy
 * into an image compares, and a color buffer's bits as a copy source. */
const COPY_BITS: Record<string, number[]> = {
  [`${RGBA}/${UNSIGNED_BYTE}`]: [8, 8, 8, 8], [`${RGB}/${UNSIGNED_BYTE}`]: [8, 8, 8, 0],
  [`${RGBA}/${US_4444}`]: [4, 4, 4, 4], [`${RGBA}/${US_5551}`]: [5, 5, 5, 1], [`${RGB}/${US_565}`]: [5, 6, 5, 0],
  [`${LUMINANCE_ALPHA}/${UNSIGNED_BYTE}`]: [8, 0, 0, 8], [`${LUMINANCE}/${UNSIGNED_BYTE}`]: [8, 0, 0, 0],
  [`${ALPHA}/${UNSIGNED_BYTE}`]: [0, 0, 0, 8],
};

/** The components of an image of each integer format that WebGL 2
 * renders to. */
const INTEGER_COMPONENTS: Readonly<Record<number, number>> = { [RI]: 1, [RGI]: 2, [RGBAI]: 4 };
const RGB10_A2 = 0x8059;

const RENDERABLE_TEXTURE = new Set([`${RGBA}/${UNSIGNED_BYTE}`, `${RGB}/${UNSIGNED_BYTE}`, `${RGBA}/${US_4444}`,
  `${RGBA}/${US_5551}`, `${RGB}/${US_565}`, `${R}/${UNSIGNED_BYTE}`, `${RG_}/${UNSIGNED_BYTE}`]);

const params = new URL(import.meta.url).searchParams;
// `?lose=first-clear` on this module's URL loses the context during its
// first clear, the way a browser can lose one mid-frame.
const loseOnFirstClear = params.get('lose') === 'first-clear';
// `?fences=hold<ms>` keeps each sync unsignaled for <ms> after fenceSync;
// otherwise a sync signals at the next task, the earliest WebGL 2 allows
// (WebGL 2.0 §5.15: status changes only between tasks). Either way it
// signals only once a flush has followed it: ES 3.0.6 §5.2.2 lets an
// unflushed fence never signal, and Firefox 155 never signals one.
const fenceHoldMs = Number(/^hold(\d+)$/.exec(params.get('fences') ?? '')?.[1] ?? 0);
// `?trace=<name>` posts each texImage2D and texSubImage2D call, as its
// size, format, type and first pixel's bytes, each texture and
// renderbuffer creation and deletion (by object number), each
// multisampled renderbuffer's storage (samples, format and size) and each
// blit (its mask), so a test sees a window drawn with samples and resolved,
// each clear and draw (by the object drawn into), and the GPU worker's
// records and completions (below), each with the double's clock (`at`), on the
// BroadcastChannel <name>. The double runs in the GPU worker's realm, which a test cannot
// reach otherwise; Node's BroadcastChannel crosses worker threads. It is
// how host/test/kgpu-desktop.test.ts sees wlroots' uploads of a client's
// wl_shm buffer.
const TRACED_OBJECTS = new Set(['createTexture', 'deleteTexture', 'createRenderbuffer', 'deleteRenderbuffer']);
const uploadTrace = params.get('trace') ? new BroadcastChannel(params.get('trace')!) : null;
/** One trace event, stamped with the wall clock (ms since the epoch, as
 * the test's Date.now()), so a test can order events against its own
 * actions though the channel delivers them later (Task 2 review M3). */
const tracePost = (event: Record<string, unknown>): void =>
  uploadTrace!.postMessage({ ...event, at: performance.timeOrigin + performance.now() });
// Each traced object's number, in creation order, and the texture last
// bound, which the upload that follows names: a test can then tell whose
// storage an object that outlives its owner is.
const traceIds = new WeakMap<object, number>();
let traceNext = 0, tracedBound: number | null = null;
function traceId(object: unknown): number | null {
  if (object === null || typeof object !== 'object') return null;
  let id = traceIds.get(object);
  if (id === undefined) traceIds.set(object, id = ++traceNext);
  return id;
}
// With `?trace=`, the GPU worker's input and output are traced too: each
// whole record the worker takes from the kernel (kind, context, seqno, and
// each buffer's access and BO; a BoCreate's BO and size), and each
// completion it hands back (kind, context, seqno), through the shell's
// factory observer (`observeKgpuRecord`, `observeKgpuCompletion` in
// gpu-worker.ts). The Rust executor still decodes every record; this only
// reports what crossed. It is how host/test/kgpu-desktop.test.ts sees
// which BOs Sway's submissions name, with what access, and whether a
// client's submission reached the GPU worker while Sway's read was still
// outstanding (ruling F19).
const F = KGPU_RECORD_FIELDS;
export function observeKgpuRecord(record: Uint8Array): void {
  if (!uploadTrace) return;
  const view = new DataView(record.buffer, record.byteOffset, record.byteLength);
  const kind = view.getUint32(F.submission.kind, true);
  const buffers: [number, number][] = [];
  let at = KGPU_SUBMISSION_HEADER_SIZE + view.getUint32(F.submission.streamExtentCount, true) * KGPU_EXTENT_SIZE;
  for (let i = 0, n = view.getUint32(F.submission.bufferCount, true); i < n; i++) {
    buffers.push([view.getUint32(at + F.buffer.access, true), view.getUint32(at + F.buffer.bo, true)]);
    at += KGPU_BUFFER_HEADER_SIZE + view.getUint32(at + F.buffer.extentCount, true) * KGPU_EXTENT_SIZE;
  }
  // BoCreatePayload: bo, width, height, fourcc.
  const bo = kind === KGPU_SUBMISSION_BO_CREATE
    ? [view.getUint32(at, true), view.getUint32(at + 4, true), view.getUint32(at + 8, true)] : undefined;
  // A display record's op (crates/shared DisplayOp): its first four words,
  // which are op, crtc, then for a scanout its source kind (1 kgpu, 2 CPU)
  // and buffer index, and for a cursor its buffer index (u32::MAX hidden).
  const display = kind === KGPU_SUBMISSION_DISPLAY && record.byteLength >= at + 16
    ? [0, 1, 2, 3].map(i => view.getUint32(at + 4 * i, true)) : undefined;
  tracePost({ call: 'record', kind, context: view.getUint32(F.submission.context, true),
    seqno: Number(view.getBigUint64(F.submission.seqno, true)), buffers, ...(bo ? { bo } : {}),
    ...(display ? { display } : {}) });
}
export function observeKgpuCompletion(completion: Uint8Array): void {
  if (!uploadTrace || completion.byteLength !== KGPU_COMPLETION_SIZE) return;
  const view = new DataView(completion.buffer, completion.byteOffset, completion.byteLength);
  tracePost({ call: 'completion', kind: view.getUint32(F.completion.kind, true),
    context: view.getUint32(F.completion.context, true), seqno: Number(view.getBigUint64(F.completion.seqno, true)) });
}
function traceUpload(call: string, args: unknown[]): void {
  // texImage2D(target, level, internalformat, w, h, border, format, type, pixels);
  // texSubImage2D(target, level, x, y, w, h, format, type, pixels).
  const [width, height, format, type, pixels] = call === 'texImage2D'
    ? [args[3], args[4], args[6], args[7], args[8]] : [args[4], args[5], args[6], args[7], args[8]];
  const view = pixels as ArrayBufferView | null;
  const first = view ? [...new Uint8Array(view.buffer, view.byteOffset, Math.min(4, view.byteLength))] : [];
  tracePost({ call, width, height, format, type, first, texture: tracedBound });
}
// `?readbacks=delay<ms>` holds every readback the GPU worker posts on its
// session port (ruling G5) for <ms>, so its completion reaches the kernel
// worker's ring well before its bytes do. The double is loaded in the GPU
// worker's realm, so this wraps that realm's MessagePort, the transport
// itself, and changes nothing in the shell.
const readbackDelayMs = Number(/^delay(\d+)$/.exec(params.get('readbacks') ?? '')?.[1] ?? 0);
if (readbackDelayMs > 0 && typeof MessagePort === 'function') {
  const post = MessagePort.prototype.postMessage as (this: MessagePort, ...args: unknown[]) => void;
  MessagePort.prototype.postMessage = function (this: MessagePort, ...args: unknown[]) {
    if ((args[0] as { type?: unknown } | null)?.type !== 'readback') return post.apply(this, args);
    setTimeout(() => post.apply(this, args), readbackDelayMs);
  } as MessagePort['postMessage'];
}
const SYNC_GPU_COMMANDS_COMPLETE = 0x9117, SYNC_STATUS = 0x9114, SIGNALED = 0x9119, UNSIGNALED = 0x9118;
const ANY_SAMPLES_PASSED = 0x8c2f, ANY_SAMPLES_PASSED_CONSERVATIVE = 0x8d6a, QUERY_RESULT = 0x8866,
  QUERY_RESULT_AVAILABLE = 0x8867;
/** An occlusion query object: its target once begun, whether a sample
 * passed while it was active, and whether its result is available (from
 * the task after its end, as WebGL 2.0 §5.14.12 allows no sooner). */
interface DoubleQuery { target: number | null; passed: boolean; available: boolean; deleted: boolean }
// The renderer's limits, at or above the guest driver's (Firefox 155 on an
// Apple GPU reports these points); `?limits=low` gives WebGL 2's minimum
// texture size instead, below what the driver reports.
const LIMITS: Record<number, number | number[]> = {
  0x0d50: 4, // SUBPIXEL_BITS
  0x0d33: params.get('limits') === 'low' ? 2048 : 8192, // MAX_TEXTURE_SIZE
  0x851c: 8192, // MAX_CUBE_MAP_TEXTURE_SIZE
  0x84e8: 8192, // MAX_RENDERBUFFER_SIZE
  0x0d3a: [16384, 16384], // MAX_VIEWPORT_DIMS
  0x846d: [1, 64], // ALIASED_POINT_SIZE_RANGE
  0x846e: [1, 1], // ALIASED_LINE_WIDTH_RANGE
  0x8869: 16, // MAX_VERTEX_ATTRIBS
  0x8dfb: 1024, // MAX_VERTEX_UNIFORM_VECTORS
  0x8dfc: 30, // MAX_VARYING_VECTORS
  0x8b4d: 32, // MAX_COMBINED_TEXTURE_IMAGE_UNITS
  0x8b4c: 16, // MAX_VERTEX_TEXTURE_IMAGE_UNITS
  0x8872: 16, // MAX_TEXTURE_IMAGE_UNITS
  0x8dfd: 1024, // MAX_FRAGMENT_UNIFORM_VECTORS
  0x8c8a: 64, // MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS
  0x8c8b: 4, // MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS
  0x8c80: 4, // MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS
  // WebGL 2's own limits for these, which the driver requires.
  0x8a2f: 24, // MAX_UNIFORM_BUFFER_BINDINGS
  0x8a2b: 12, // MAX_VERTEX_UNIFORM_BLOCKS
  0x8a2d: 12, // MAX_FRAGMENT_UNIFORM_BLOCKS
  0x8a2e: 24, // MAX_COMBINED_UNIFORM_BLOCKS
  0x8a30: 16384, // MAX_UNIFORM_BLOCK_SIZE
  // ES 3.0.6 Table 6.32's sums over the blocks and vectors above.
  0x8a31: (12 * 16384) / 4 + 4 * 1024, // MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS
  0x8a33: (12 * 16384) / 4 + 4 * 1024, // MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS
  0x8a34: 256, // UNIFORM_BUFFER_OFFSET_ALIGNMENT
  0x8824: 4, // MAX_DRAW_BUFFERS
  0x8cdf: 4, // MAX_COLOR_ATTACHMENTS
  0x8d57: 4, // MAX_SAMPLES
  0x84fd: 16, // MAX_TEXTURE_LOD_BIAS
};

export function createWebGL2Context(): { gl: unknown; canvas: EventTarget } {
  const canvas = new EventTarget();
  let clears = 0;
  /** Live syncs; a sync is signaled once its timer has run and a flush
   * has followed it. */
  const syncs = new Set<{ signaled: boolean; flushed: boolean; due: boolean }>();
  // FRAMEBUFFER binds both; READ_FRAMEBUFFER and DRAW_FRAMEBUFFER one each.
  let readFramebuffer: Framebuffer | null = null;
  let drawFramebuffer: Framebuffer | null = null;
  /** The framebuffer a framebuffer target names. */
  const boundTo = (target: number): Framebuffer | null | undefined =>
    target === READ_FRAMEBUFFER ? readFramebuffer : target === FRAMEBUFFER || target === DRAW_FRAMEBUFFER ? drawFramebuffer : undefined;
  let renderbuffer: Renderbuffer | null = null;
  let clear: [number, number, number, number] = [0, 0, 0, 0];
  let clearDepth = 1, clearStencil = 0;
  let scissorTest = false, dither = true;
  let scissor: [number, number, number, number] = [0, 0, 0, 0];
  let colorMask = [true, true, true, true];
  let depthMask = true;
  let depthFunc = 0x0201;
  const stencilKeeps = { [FRONT]: true, [BACK]: true } as Record<number, boolean>;
  let depthRange = [0, 1];
  const stencilMask = { [FRONT]: 0xffffffff, [BACK]: 0xffffffff } as Record<number, number>;
  let error = NO_ERROR;
  let lost = false;
  /** EXT_color_buffer_float, once `getExtension` enabled it. */
  let colorBufferFloat = false;
  let viewportBox: [number, number, number, number] = [0, 0, 0, 0];
  /** The draw-time capabilities enabled (`DRAW_CAPS`). */
  const caps = new Set<number>();
  /** The draw-time state the draw rules read, front face first. */
  const stencilFunc = { [FRONT]: [ALWAYS, 0, 0xffffffff], [BACK]: [ALWAYS, 0, 0xffffffff] } as Record<number, number[]>;
  /** Every draw the double accepted, with what it read. */
  const draws: DoubleDraw[] = [];
  /** The default transform feedback object's points, and its capture:
   * the begin mode, the program and the bytes written at each point. */
  const feedbackPoints: ({ buffer: DoubleBuffer; offset: number; size: number } | null)[] =
    Array.from({ length: MAX_SEPARATE_ATTRIBS }, () => null);
  let feedback: { mode: number; program: DoubleProgram; written: number[] } | null = null;
  let rasterizerDiscard = false;
  /** The active occlusion query of each target, and every sample the
   * double has rasterized (each covered pixel passes: `rasterize` runs no
   * depth or stencil test). */
  const activeQueries = new Map<number, DoubleQuery>();
  let samplesPassed = 0;
  const bindPoint = (target: number, index: number, buffer: DoubleBuffer | null, offset: number, size: number) => {
    if (target !== TRANSFORM_FEEDBACK_BUFFER) throw new Error('kgpu WebGL 2 double binds only feedback points');
    if (index < 0 || index >= MAX_SEPARATE_ATTRIBS || offset < 0) return fail(INVALID_VALUE);
    if (offset % 4 !== 0 || size % 4 !== 0) return fail(INVALID_VALUE);
    if (feedback) return fail(INVALID_OPERATION);
    if (buffer?.deleted || buffer?.type === 'element') return fail(INVALID_OPERATION);
    if (buffer) buffer.type = 'other';
    feedbackPoints[index] = buffer ? { buffer, offset, size } : null;
    bufferBindings.set(TRANSFORM_FEEDBACK_BUFFER, buffer);
  };
  let currentProgram: DoubleProgram | null = null;
  let unpackAlignment = 4, unpackRowLength = 0, unpackImageHeight = 0;
  /** Each unit's bindings, keyed `unit * 0x10000 + target`. */
  const textureBindings = new Map<number, DoubleTexture | null>();
  const samplerBindings = new Map<number, DoubleSampler | null>();
  let activeUnit = 0;
  const unitKey = (target: number) => activeUnit * 0x10000 + target;
  const bufferBindings = new Map<number, DoubleBuffer | null>();
  /** Each UNIFORM_BUFFER binding point's buffer and range (size -1: the
   * whole store, as bindBufferBase binds it). */
  const uniformBuffers: ({ buffer: DoubleBuffer; offset: number; size: number } | null)[] = [];
  const defaultVertexArray = newVertexArray();
  let vertexArray = defaultVertexArray;
  /** Every buffer created, in creation order. */
  const createdBuffers: DoubleBuffer[] = [];
  /** Every vertex array object created, in creation order. */
  const vertexArrays: DoubleVertexArray[] = [];
  const current = Array.from({ length: MAX_VERTEX_ATTRIBS }, () => [0, 0, 0, 1]);
  const currentKind: ValueKind[] = Array.from({ length: MAX_VERTEX_ATTRIBS }, () => 'float');
  /** The buffer bound to `target`: ELEMENT_ARRAY_BUFFER's is the bound
   * vertex array object's. */
  const boundBuffer = (target: number) =>
    (target === ELEMENT_ARRAY_BUFFER ? vertexArray.element : bufferBindings.get(target)) ?? null;
  /** The texture a face or texture target addresses, and its key's face. */
  const boundFor = (target: number): [DoubleTexture | null, number] => {
    if (target === TEXTURE_2D) return [textureBindings.get(unitKey(TEXTURE_2D)) ?? null, target];
    if (target >= CUBE_POSITIVE_X && target <= CUBE_NEGATIVE_Z) return [textureBindings.get(unitKey(TEXTURE_CUBE_MAP)) ?? null, target];
    return [null, 0];
  };
  const fail = (code: number) => { if (error === NO_ERROR) error = code; };
  // WebGL 2's uniform* rules (WebGL 2.0 §5.14.10 over ES 3.0 §2.12.6): a
  // null location does nothing; the location's program must be in use;
  // the call must match the uniform's type and size (booleans take the
  // float and int calls, samplers the one-component int call); the data
  // must be a whole, nonzero number of elements, more than one only for
  // an array; sampler units must be below the combined limit. Elements
  // past the array's end are ignored.
  const uniformCalls = () => Object.fromEntries(UNIFORM_FUNCTIONS.map(([fn, kind, n, matrix]) => [fn,
    (location: DoubleUniformLocation | null, ...rest: unknown[]) => {
      if (kind === 'm' && rest.shift() !== false) throw new Error('kgpu WebGL 2 double models only untransposed matrices');
      const [values, from = 0, length = 0] = rest as [Float32Array | Int32Array | Uint32Array, number?, number?];
      const data = values.subarray(from, length ? from + length : undefined);
      if (location === null) return;
      const { program, base, index } = location;
      if (program !== currentProgram) return fail(INVALID_OPERATION);
      const type = program.types.get(base) ?? program.types.get(`${base}[0]`);
      const [cls, components] = UNIFORM_TYPES[type ?? 0] ?? ['?', 0];
      const matches = kind === 'f' ? (cls === 'f' || cls === 'b') && components === n
        : kind === 'i' ? ((cls === 'i' || cls === 'b') && components === n) || (cls === 's' && n === 1)
        : kind === 'u' ? (cls === 'u' || cls === 'b') && components === n
        : type === matrix;
      if (!matches) return fail(INVALID_OPERATION);
      if (data.length === 0 || data.length % n !== 0) return fail(INVALID_VALUE);
      const elements = data.length / n;
      if (index < 0 && elements > 1) return fail(INVALID_OPERATION);
      if (cls === 's' && Array.from(data).some(u => u < 0 || u >= MAX_COMBINED_TEXTURE_IMAGE_UNITS)) {
        return fail(INVALID_VALUE);
      }
      const size = program.uniforms.get(base) ?? program.uniforms.get(`${base}[0]`) ?? 1;
      for (let e = 0; e < elements; e++) {
        if (index < 0) program.values.set(base, Array.from(data));
        else if (index + e < size) program.values.set(`${base}[${index + e}]`, Array.from(data.subarray(e * n, (e + 1) * n)));
      }
    }]));
  const unorm = (value: number) => Math.round(Math.min(1, Math.max(0, value)) * 255);
  const gl = {
    createFramebuffer: (): Framebuffer => ({ color: null, depth: null, stencil: null, deleted: false }),
    createRenderbuffer: (): Renderbuffer =>
      ({ width: 0, height: 0, format: 0, pixels: null, depth: null, stencil: null, deleted: false }),
    deleteFramebuffer(fb: Framebuffer | null) {
      if (fb) fb.deleted = true;
      if (readFramebuffer === fb) readFramebuffer = null;
      if (drawFramebuffer === fb) drawFramebuffer = null;
    },
    deleteRenderbuffer(rb: Renderbuffer | null) {
      if (rb) { rb.deleted = true; rb.pixels = rb.depth = rb.stencil = null; }
      if (renderbuffer === rb) renderbuffer = null;
    },
    bindFramebuffer(target: number, fb: Framebuffer | null) {
      if (boundTo(target) === undefined || fb?.deleted) return fail(INVALID_OPERATION);
      if (target !== DRAW_FRAMEBUFFER) readFramebuffer = fb;
      if (target !== READ_FRAMEBUFFER) drawFramebuffer = fb;
    },
    bindRenderbuffer(target: number, rb: Renderbuffer | null) {
      if (target !== RENDERBUFFER || rb?.deleted) return fail(INVALID_OPERATION);
      renderbuffer = rb;
    },
    renderbufferStorage(target: number, format: number, width: number, height: number) {
      if (target !== RENDERBUFFER || !renderbuffer) return fail(INVALID_OPERATION);
      const formats = [RGBA8, RGB8, RGBA4, RGB5_A1, RGB565, DEPTH_COMPONENT24, DEPTH24_STENCIL8, DEPTH_COMPONENT16, STENCIL_INDEX8,
        RGBA16F, RGBA8UI];
      if (!formats.includes(format)) return fail(INVALID_ENUM);
      if (width < 0 || height < 0) return fail(INVALID_VALUE);
      renderbuffer.width = width; renderbuffer.height = height; renderbuffer.format = format; renderbuffer.samples = 0;
      renderbuffer.pixels = renderbuffer.depth = renderbuffer.stencil = renderbuffer.floats = renderbuffer.integers = null;
      if (format === RGBA16F) renderbuffer.floats = new Float32Array(width * height * 4);
      if (format === RGBA8UI) renderbuffer.integers = new Uint8Array(width * height * 4);
      if (COLOR_BITS[format]) renderbuffer.pixels = new Uint8Array(width * height * 4);
      if ([DEPTH_COMPONENT24, DEPTH24_STENCIL8, DEPTH_COMPONENT16].includes(format)) renderbuffer.depth = new Float32Array(width * height);
      if (format === DEPTH24_STENCIL8 || format === STENCIL_INDEX8) renderbuffer.stencil = new Uint8Array(width * height);
    },
    /** Multisampled storage as WebGL 2 checks it: 1 to MAX_SAMPLES samples
     * of a format the double stores; the double keeps one value per
     * pixel, as a resolved image holds. */
    renderbufferStorageMultisample(target: number, samples: number, format: number, width: number, height: number) {
      if (samples < 0 || samples > 4) return fail(INVALID_OPERATION);
      gl.renderbufferStorage(target, format, width, height);
      if (renderbuffer) renderbuffer.samples = samples;
    },
    /** Invalidation changes nothing the double holds: contents it makes
     * undefined may keep their values. */
    invalidateSubFramebuffer(target: number, _attachments: number[], _x: number, _y: number, width: number,
      height: number) {
      if (!boundTo(target)) return fail(INVALID_OPERATION);
      if (width < 0 || height < 0) return fail(INVALID_VALUE);
    },
    framebufferRenderbuffer(target: number, attachment: number, rbTarget: number, rb: Renderbuffer | null) {
      const fb = boundTo(target);
      if (!fb || rbTarget !== RENDERBUFFER) return fail(INVALID_OPERATION);
      if (rb?.deleted) return fail(INVALID_OPERATION);
      gl.attachTo(fb, attachment, rb);
    },
    framebufferTexture2D(target: number, attachment: number, textarget: number, texture: DoubleTexture | null, level: number) {
      const fb = boundTo(target);
      if (!fb) return fail(INVALID_OPERATION);
      if (texture?.deleted) return fail(INVALID_OPERATION);
      if (texture) {
        const cube = textarget >= CUBE_POSITIVE_X && textarget <= CUBE_NEGATIVE_Z;
        if (texture.target !== (cube ? TEXTURE_CUBE_MAP : textarget === TEXTURE_2D ? TEXTURE_2D : -1)) return fail(INVALID_OPERATION);
        // WebGL 2 attaches any level; GLES 2.0 programs attach level 0, and
        // the backend's blits attach the level they write.
        if (level < 0 || level > 13) return fail(INVALID_VALUE);
      }
      gl.attachTo(fb, attachment, texture ? { texture, face: textarget, level } : null);
    },
    framebufferTextureLayer(target: number, attachment: number, texture: DoubleTexture | null, level: number, layer: number) {
      const fb = boundTo(target);
      if (!fb || texture?.deleted) return fail(INVALID_OPERATION);
      if (texture && texture.target !== TEXTURE_3D && texture.target !== TEXTURE_2D_ARRAY) return fail(INVALID_OPERATION);
      if (level < 0 || level > 13 || layer < 0) return fail(INVALID_VALUE);
      gl.attachTo(fb, attachment, texture ? { texture, face: texture.target, level, layer } : null);
    },
    attachTo(fb: Framebuffer, attachment: number, image: Attached | null) {
      if (attachment === COLOR_ATTACHMENT0) fb.color = image;
      else if (attachment === DEPTH_ATTACHMENT) fb.depth = image;
      else if (attachment === STENCIL_ATTACHMENT) fb.stencil = image;
      else if (attachment === DEPTH_STENCIL_ATTACHMENT) fb.depth = fb.stencil = image;
      else fail(INVALID_ENUM);
    },
    /** An attached image's size, and whether it holds what `point` needs. */
    imageOf(a: Attached, point: 'color' | 'depth' | 'stencil'): { width: number; height: number; ok: boolean } {
      if (isImageRef(a)) {
        const image = a.texture.images.get(`${a.face}:${a.level}`);
        if (!image || a.texture.deleted) return { width: 0, height: 0, ok: false };
        // A half-float image renders only sized (RGBA16F) and only with
        // EXT_color_buffer_float, as an image of R32F, RG32F or RGBA32F
        // does. An image of integers of red, of red and green or of all
        // four renders, and one of RGB10_A2.
        const renderable = RENDERABLE_TEXTURE.has(`${image.format}/${image.type}`)
          || (image.type === HALF_FLOAT && image.sized === RGBA16F && colorBufferFloat)
          || (image.type === FLOAT && [0x822e, 0x8230, 0x8814].includes(image.sized!) && colorBufferFloat)
          || INTEGER_COMPONENTS[image.format] !== undefined
          || (image.type === UI_2101010 && image.sized === RGB10_A2);
        // A depth texture (DEPTH_COMPONENT) holds depth, a depth-stencil
        // one (DEPTH_STENCIL) depth and stencil, as WebGL 2 attaches them.
        const ok = point === 'color' ? renderable
          : point === 'depth' ? image.format === D || image.format === DS
          : image.format === DS;
        return { width: image.width, height: image.height, ok };
      }
      const ok = point === 'color' ? !!a.pixels || (!!a.floats && colorBufferFloat) || !!a.integers
        : point === 'depth' ? !!a.depth : !!a.stencil;
      return { width: a.width, height: a.height, ok: ok && !a.deleted };
    },
    checkFramebufferStatus(target: number): number {
      const framebuffer = boundTo(target);
      if (!framebuffer) return FRAMEBUFFER_COMPLETE; // the default framebuffer
      const points = (['color', 'depth', 'stencil'] as const).filter(p => framebuffer[p]);
      if (points.length === 0) return FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
      const images = points.map(p => gl.imageOf(framebuffer[p]!, p));
      if (images.some(i => !i.ok || i.width === 0 || i.height === 0)) return FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
      if (images.some(i => i.width !== images[0]!.width || i.height !== images[0]!.height)) return FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
      // WebGL 2: depth and stencil attachments must be the same image.
      if (framebuffer.depth && framebuffer.stencil && !sameImage(framebuffer.depth, framebuffer.stencil)) return FRAMEBUFFER_UNSUPPORTED;
      return FRAMEBUFFER_COMPLETE;
    },
    /** A framebuffer's color buffer (the read framebuffer's by default),
     * read and written as RGBA8, as floats, as integers (`integer`, and
     * `signed` for those of a signed type), or as the four fields of a
     * word of RGB10_A2 (`packed`). */
    colorTarget(fb: Framebuffer | null = readFramebuffer): { width: number; height: number; float?: boolean; integer?: boolean; signed?: boolean; packed?: boolean; get(x: number, y: number): number[]; set(x: number, y: number, rgba: number[], mask: boolean[]): void } | null {
      const color = fb?.color;
      if (!color) return null;
      const integers = (width: number, height: number, bytes: Uint8Array) => ({
        width, height, integer: true,
        get: (x: number, y: number) => Array.from(bytes.subarray((y * width + x) * 4, (y * width + x) * 4 + 4)),
        set(x: number, y: number, rgba: number[], mask: boolean[]) {
          for (let c = 0; c < 4; c++) if (mask[c]) bytes[(y * width + x) * 4 + c] = rgba[c]!;
        },
      });
      if (isImageRef(color)) {
        const image = color.texture.images.get(`${color.face}:${color.level}`);
        if (!image) return null;
        const layer = color.layer ?? 0, plane = image.data.length / (image.depth ?? 1);
        if (layer >= (image.depth ?? 1)) return null;
        const texels = image.data.subarray(layer * plane, (layer + 1) * plane);
        const components = INTEGER_COMPONENTS[image.format];
        if (components !== undefined || image.type === UI_2101010) {
          // Integers: the components that the format has, of the type of
          // the image, and (0, 0, 1) for the others. A word of 10, 10, 10
          // and 2 bits holds four, the first in its lowest bits.
          const word = image.type === UI_2101010, signed = [B, S, I].includes(image.type);
          const unit = word || image.type === I || image.type === UI ? 4 : image.type === S || image.type === US ? 2 : 1;
          const count = word ? 1 : components!;
          const view = new DataView(texels.buffer, texels.byteOffset, texels.byteLength);
          const at = (x: number, y: number, c: number) => ((y * image.width + x) * count + c) * unit;
          const read = (o: number) => (unit === 1 ? (signed ? view.getInt8(o) : view.getUint8(o))
            : unit === 2 ? (signed ? view.getInt16(o, true) : view.getUint16(o, true))
            : signed ? view.getInt32(o, true) : view.getUint32(o, true));
          const write = (o: number, value: number) => (unit === 1 ? view.setUint8(o, value)
            : unit === 2 ? view.setUint16(o, value, true) : view.setUint32(o, value, true));
          const fields = (w: number) => [w & 1023, (w >>> 10) & 1023, (w >>> 20) & 1023, w >>> 30];
          const get = (x: number, y: number) => (word ? fields(read(at(x, y, 0)))
            : [0, 0, 0, 1].map((unset, c) => (c < count ? read(at(x, y, c)) : unset)));
          return {
            width: image.width, height: image.height, integer: components !== undefined, signed, packed: components === undefined, get,
            set(x, y, rgba, mask) {
              const [r, g, b, a] = get(x, y).map((old, c) => (mask[c] ? rgba[c]! : old)) as [number, number, number, number];
              if (word) return write(at(x, y, 0), (r | g << 10 | b << 20 | a << 30) >>> 0);
              [r, g, b, a].slice(0, count).forEach((value, c) => write(at(x, y, c), value));
            },
          };
        }
        if (image.type === FLOAT) {
          // 32-bit floats: the components that the format has, and
          // (0, 0, 1) for the others.
          const count = texels.length / (image.width * image.height) / 4;
          const floats = new DataView(texels.buffer, texels.byteOffset, texels.byteLength);
          const at = (x: number, y: number, c: number) => ((y * image.width + x) * count + c) * 4;
          return {
            width: image.width, height: image.height, float: true,
            get: (x, y) => [0, 0, 0, 1].map((unset, c) => (c < count ? floats.getFloat32(at(x, y, c), true) : unset)),
            set(x, y, rgba, mask) {
              for (let c = 0; c < count; c++) if (mask[c]) floats.setFloat32(at(x, y, c), rgba[c]!, true);
            },
          };
        }
        const bpp = uploadPixelSize(image.format, image.type)!;
        if (image.type === HALF_FLOAT) {
          // Floating point: values in and out, as floats.
          const at = (x: number, y: number) => (y * image.width + x) * bpp;
          const get = (x: number, y: number) => unpackHalf(texels.subarray(at(x, y), at(x, y) + bpp), image.format);
          return {
            width: image.width, height: image.height, float: true, get,
            set(x, y, rgba, mask) {
              const old = get(x, y);
              texels.set(packHalf(old.map((v, c) => (mask[c] ? rgba[c]! : v)), image.format), at(x, y));
            },
          };
        }
        const at = (x: number, y: number) => (y * image.width + x) * bpp;
        const get = (x: number, y: number) => unpackPixel(texels.subarray(at(x, y), at(x, y) + bpp), image.format, image.type);
        return {
          width: image.width, height: image.height, get,
          set(x, y, rgba, mask) {
            const old = get(x, y);
            texels.set(packPixel(old.map((v, c) => (mask[c] ? rgba[c]! : v)), image.format, image.type), at(x, y));
          },
        };
      }
      const rb = color, bits = COLOR_BITS[rb.format];
      if (rb.integers) return integers(rb.width, rb.height, rb.integers);
      if (rb.floats) {
        const floats = rb.floats, at = (x: number, y: number) => (y * rb.width + x) * 4;
        return {
          width: rb.width, height: rb.height, float: true,
          get: (x, y) => Array.from(floats.subarray(at(x, y), at(x, y) + 4)),
          set(x, y, rgba, mask) {
            for (let c = 0; c < 4; c++) if (mask[c]) floats[at(x, y) + c] = Math.f16round(rgba[c]!);
          },
        };
      }
      if (!rb.pixels || !bits) return null;
      return {
        width: rb.width, height: rb.height,
        get: (x, y) => Array.from(rb.pixels!.subarray((y * rb.width + x) * 4, (y * rb.width + x) * 4 + 4)),
        set(x, y, rgba, mask) {
          for (let c = 0; c < 4; c++) if (mask[c]) rb.pixels![(y * rb.width + x) * 4 + c] = quantize(rgba[c]!, bits[c]!);
        },
      };
    },
    /** The depth or stencil values of `a`, if it has them: those of a
     * renderbuffer, or the texels of a depth or depth-stencil image. */
    values(a: Attached | null, kind: 'depth' | 'stencil'): PixelValues | null {
      if (!a) return null;
      if (isImageRef(a)) {
        const image = a.texture.images.get(`${a.face}:${a.level}`);
        return image ? depthTexels(image, kind) : null;
      }
      const values = a[kind];
      return values && { get: i => values[i]!, set: (i, value) => { values[i] = value; } };
    },
    // The 1x1 default framebuffer is not modelled: the backend must render
    // into its own framebuffers. Clears ignore the viewport.
    viewport(x: number, y: number, w: number, h: number) {
      if (w < 0 || h < 0) return fail(INVALID_VALUE);
      viewportBox = [x, y, w, h];
    },
    enable(capability: number) { gl.setCapability(capability, true); },
    disable(capability: number) { gl.setCapability(capability, false); },
    setCapability(capability: number, on: boolean) {
      if (capability === SCISSOR_TEST) scissorTest = on;
      else if (capability === DITHER) dither = on;
      else if (capability === RASTERIZER_DISCARD) rasterizerDiscard = on;
      else if (DRAW_CAPS.includes(capability)) { if (on) caps.add(capability); else caps.delete(capability); }
      else fail(INVALID_ENUM);
    },
    scissor(x: number, y: number, w: number, h: number) {
      if (w < 0 || h < 0) return fail(INVALID_VALUE);
      scissor = [x, y, w, h];
    },
    colorMask(r: boolean, g: boolean, b: boolean, a: boolean) { colorMask = [r, g, b, a]; },
    depthMask(flag: boolean) { depthMask = flag; },
    stencilMaskSeparate(face: number, mask: number) {
      if (face !== FRONT && face !== BACK) return fail(INVALID_ENUM);
      stencilMask[face] = mask >>> 0;
    },
    pixelStorei(name: number, value: number) {
      if (name === UNPACK_ALIGNMENT) unpackAlignment = value;
      else if (name === UNPACK_ROW_LENGTH) unpackRowLength = value;
      else if (name === UNPACK_IMAGE_HEIGHT) unpackImageHeight = value;
      else if (name !== PACK_ALIGNMENT) fail(INVALID_ENUM);
    },
    createBuffer: (): DoubleBuffer => {
      const buffer: DoubleBuffer = { data: new Uint8Array(0), usage: 0x88e4, type: null, deleted: false };
      createdBuffers.push(buffer);
      return buffer;
    },
    deleteBuffer(buffer: DoubleBuffer | null) {
      if (!buffer) return;
      buffer.deleted = true;
      for (const [target, bound] of bufferBindings) if (bound === buffer) bufferBindings.set(target, null);
      uniformBuffers.forEach((b, i) => { if (b?.buffer === buffer) uniformBuffers[i] = null; });
      // ES 3.0: a deleted buffer is detached from the bound vertex array
      // object only.
      if (vertexArray.element === buffer) vertexArray.element = null;
      for (const a of vertexArray.attribs) if (a.buffer === buffer) a.buffer = null;
      feedbackPoints.forEach((p, i) => { if (p?.buffer === buffer) feedbackPoints[i] = null; });
    },
    beginTransformFeedback(mode: number) {
      if (mode !== 0 && mode !== 1 && mode !== 4) return fail(INVALID_ENUM);
      const program = currentProgram;
      if (feedback || !program || program.captured.varyings.length === 0) return fail(INVALID_OPERATION);
      const points = program.captured.mode === SEPARATE_ATTRIBS ? program.captured.varyings.length : 1;
      if (feedbackPoints.slice(0, points).some(p => !p)) return fail(INVALID_OPERATION);
      feedback = { mode, program, written: feedbackPoints.map(() => 0) };
    },
    endTransformFeedback() {
      if (!feedback) return fail(INVALID_OPERATION);
      feedback = null;
    },
    /** The input location captured varying `name` copies, through plain
     * copies (`a = b;`) in the vertex shader. */
    captureSource(program: DoubleProgram, name: string): number {
      const vs = program.executable?.vertex ?? '';
      if (name === 'gl_Position' && /\bgl_Position\.\w+ \*=/.test(vs)) {
        throw new Error('kgpu WebGL 2 double: gl_Position is captured after the shader changed it');
      }
      let at = name;
      for (let hop = 0; hop < 8; hop++) {
        const input = vs.match(new RegExp(`layout\\(location=(\\d+)\\) in highp vec4 ${at};`));
        if (input) return Number(input[1]);
        const copy = vs.match(new RegExp(`[(\\s]${at} = (\\w+)\\)?;`));
        if (!copy) break;
        at = copy[1]!;
      }
      throw new Error(`kgpu WebGL 2 double captures only vec4 copies of inputs, not ${name}`);
    },
    /** A draw's capture (`draw` checked the mode): ANGLE's refusals, then
     * each captured vertex's varyings, whole primitives only, written at
     * its point after what the capture wrote before. False if refused. */
    capture(program: DoubleProgram, mode: number, first: number, count: number, instances: number): boolean {
      const { varyings, mode: bufferMode } = program.captured;
      const separate = bufferMode === SEPARATE_ATTRIBS;
      const used = feedbackPoints.slice(0, separate ? varyings.length : 1);
      const isOther = (b: DoubleBuffer) =>
        [...bufferBindings].some(([t, x]) => x === b && t !== TRANSFORM_FEEDBACK_BUFFER)
        || vertexArray.element === b || vertexArray.attribs.some(a => a.buffer === b)
        || uniformBuffers.some(u => u?.buffer === b);
      if (used.some((p, i) => !p || isOther(p.buffer) || used.findIndex(q => q?.buffer === p.buffer) !== i)) {
        fail(INVALID_OPERATION);
        return false;
      }
      const per = mode === 0 ? 1 : mode === 1 ? 2 : 3;
      const vertices = (count - count % per) * instances;
      const stride = separate ? 16 : 16 * varyings.length;
      const room = used.map((p, i) => (p!.size || p!.buffer.data.length - p!.offset) - feedback!.written[i]!);
      if (room.some(r => r < vertices * stride)) {
        fail(INVALID_OPERATION);
        return false;
      }
      const sources = varyings.map(name => gl.captureSource(program, name));
      for (let instance = 0; instance < instances; instance++) {
        for (let v = 0; v < count - count % per; v++) {
          varyings.forEach((_, j) => {
            const point = separate ? j : 0, p = used[point]!;
            const a = vertexArray.attribs[sources[j]!]!;
            const value = a.enabled ? [0, 1, 2, 3].map(c => {
              if (a.type !== FLOAT || a.integer) throw new Error('kgpu WebGL 2 double captures only FLOAT arrays');
              const vertex = a.divisor === 0 ? first + v : Math.floor(instance / a.divisor);
              const at = a.offset + vertex * (a.stride || a.size * 4) + c * 4;
              const view = new DataView(a.buffer!.data.buffer, a.buffer!.data.byteOffset);
              return c < a.size ? view.getFloat32(at, true) : c === 3 ? 1 : 0;
            }) : current[sources[j]!]!.slice();
            const out = new DataView(p.buffer.data.buffer, p.buffer.data.byteOffset);
            value.forEach((x, c) => out.setFloat32(p.offset + feedback!.written[point]! + c * 4, x, true));
            feedback!.written[point]! += 16;
          });
        }
      }
      return true;
    },
    bindBuffer(target: number, buffer: DoubleBuffer | null) {
      const targets = [ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER, COPY_READ_BUFFER, COPY_WRITE_BUFFER, PIXEL_PACK_BUFFER,
        PIXEL_UNPACK_BUFFER, UNIFORM_BUFFER];
      if (!targets.includes(target)) {
        return fail(INVALID_ENUM);
      }
      if (buffer?.deleted) return fail(INVALID_OPERATION);
      if (buffer) {
        // WebGL 2.0 §5.1: an element buffer binds to ELEMENT_ARRAY_BUFFER
        // and the copy targets only; an other-data buffer anywhere but
        // ELEMENT_ARRAY_BUFFER; an undefined-type buffer takes its type
        // from this bind, the copy targets giving other data.
        const copy = target === COPY_READ_BUFFER || target === COPY_WRITE_BUFFER;
        if (target === ELEMENT_ARRAY_BUFFER) {
          if (buffer.type === 'other') return fail(INVALID_OPERATION);
          buffer.type = 'element';
        } else if (buffer.type === 'element') {
          if (!copy) return fail(INVALID_OPERATION);
        } else {
          buffer.type = 'other';
        }
      }
      if (target === ELEMENT_ARRAY_BUFFER) vertexArray.element = buffer;
      else bufferBindings.set(target, buffer);
    },
    bufferData(target: number, sizeOrData: number | ArrayBufferView, usage: number) {
      const buffer = boundBuffer(target);
      if (!buffer) return fail(INVALID_OPERATION);
      if (!USAGES.includes(usage)) return fail(INVALID_ENUM);
      if (typeof sizeOrData === 'number') {
        if (sizeOrData < 0) return fail(INVALID_VALUE);
        buffer.data = new Uint8Array(sizeOrData);
      } else {
        buffer.data = new Uint8Array(sizeOrData.buffer, sizeOrData.byteOffset, sizeOrData.byteLength).slice();
      }
      buffer.usage = usage;
    },
    bufferSubData(target: number, offset: number, data: ArrayBufferView) {
      const buffer = boundBuffer(target);
      if (!buffer) return fail(INVALID_OPERATION);
      if (offset < 0 || offset + data.byteLength > buffer.data.byteLength) return fail(INVALID_VALUE);
      buffer.data.set(new Uint8Array(data.buffer, data.byteOffset, data.byteLength), offset);
    },
    getBufferSubData(target: number, srcByteOffset: number, dst: ArrayBufferView) {
      const buffer = boundBuffer(target);
      if (!buffer) return fail(INVALID_OPERATION);
      if (srcByteOffset < 0 || srcByteOffset + dst.byteLength > buffer.data.byteLength) return fail(INVALID_VALUE);
      new Uint8Array(dst.buffer, dst.byteOffset, dst.byteLength)
        .set(buffer.data.subarray(srcByteOffset, srcByteOffset + dst.byteLength));
    },
    copyBufferSubData(readTarget: number, writeTarget: number, readOffset: number, writeOffset: number, size: number) {
      const read = boundBuffer(readTarget), write = boundBuffer(writeTarget);
      if (!read || !write) return fail(INVALID_OPERATION);
      // WebGL 2.0 §5.1: no copy between element and other data.
      if ((read.type === 'element') !== (write.type === 'element')) return fail(INVALID_OPERATION);
      if (readOffset < 0 || writeOffset < 0 || size < 0) return fail(INVALID_VALUE);
      if (readOffset + size > read.data.length || writeOffset + size > write.data.length) return fail(INVALID_VALUE);
      if (read === write && readOffset < writeOffset + size && writeOffset < readOffset + size) return fail(INVALID_VALUE);
      write.data.set(read.data.slice(readOffset, readOffset + size), writeOffset);
    },
    createVertexArray: (): DoubleVertexArray => {
      const vao = newVertexArray();
      vertexArrays.push(vao);
      return vao;
    },
    deleteVertexArray(vao: DoubleVertexArray | null) {
      if (!vao) return;
      vao.deleted = true;
      if (vertexArray === vao) vertexArray = defaultVertexArray;
    },
    bindVertexArray(vao: DoubleVertexArray | null) {
      if (vao?.deleted) return fail(INVALID_OPERATION);
      vertexArray = vao ?? defaultVertexArray;
    },
    vertexAttribPointer(index: number, size: number, type: number, normalized: boolean, stride: number, offset: number) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS || size < 1 || size > 4) return fail(INVALID_VALUE);
      const unit = ATTRIB_TYPE_SIZES[type];
      if (unit === undefined) return fail(INVALID_ENUM);
      if (stride < 0 || stride > 255 || offset < 0) return fail(INVALID_VALUE);
      if (stride % unit !== 0 || offset % unit !== 0) return fail(INVALID_OPERATION);
      const buffer = bufferBindings.get(ARRAY_BUFFER) ?? null;
      if (!buffer && offset !== 0) return fail(INVALID_OPERATION);
      vertexArray.attribs[index] = { ...vertexArray.attribs[index]!, buffer, size, type, normalized, stride, offset, integer: false };
    },
    vertexAttribIPointer(index: number, size: number, type: number, stride: number, offset: number) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS || size < 1 || size > 4) return fail(INVALID_VALUE);
      const unit = ATTRIB_I_TYPE_SIZES[type];
      if (unit === undefined) return fail(INVALID_ENUM);
      if (stride < 0 || stride > 255 || offset < 0) return fail(INVALID_VALUE);
      if (stride % unit !== 0 || offset % unit !== 0) return fail(INVALID_OPERATION);
      const buffer = bufferBindings.get(ARRAY_BUFFER) ?? null;
      if (!buffer && offset !== 0) return fail(INVALID_OPERATION);
      vertexArray.attribs[index] = {
        ...vertexArray.attribs[index]!, buffer, size, type, normalized: false, stride, offset, integer: true,
      };
    },
    vertexAttribDivisor(index: number, divisor: number) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) return fail(INVALID_VALUE);
      vertexArray.attribs[index]!.divisor = divisor >>> 0;
    },
    enableVertexAttribArray(index: number) { gl.setAttribEnabled(index, true); },
    disableVertexAttribArray(index: number) { gl.setAttribEnabled(index, false); },
    setAttribEnabled(index: number, on: boolean) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) return fail(INVALID_VALUE);
      vertexArray.attribs[index]!.enabled = on;
    },
    vertexAttrib4f(index: number, x: number, y: number, z: number, w: number) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) return fail(INVALID_VALUE);
      current[index] = [x, y, z, w];
      currentKind[index] = 'float';
    },
    vertexAttribI4i(index: number, x: number, y: number, z: number, w: number) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) return fail(INVALID_VALUE);
      current[index] = [x | 0, y | 0, z | 0, w | 0];
      currentKind[index] = 'int';
    },
    vertexAttribI4ui(index: number, x: number, y: number, z: number, w: number) {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) return fail(INVALID_VALUE);
      current[index] = [x >>> 0, y >>> 0, z >>> 0, w >>> 0];
      currentKind[index] = 'uint';
    },
    /** WebGL 2 answers a current value as the kind it was set as. */
    getVertexAttrib(index: number, pname: number): Float32Array | Int32Array | Uint32Array | null {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) { fail(INVALID_VALUE); return null; }
      if (pname !== CURRENT_VERTEX_ATTRIB) throw new Error('kgpu WebGL 2 double models only CURRENT_VERTEX_ATTRIB');
      const kind = currentKind[index]!;
      const view = kind === 'int' ? Int32Array : kind === 'uint' ? Uint32Array : Float32Array;
      return view.from(current[index]!);
    },
    createTexture: (): DoubleTexture => ({ target: 0, images: new Map(), params: new Map(), deleted: false }),
    deleteTexture(texture: DoubleTexture | null) {
      if (!texture) return;
      texture.deleted = true;
      for (const [target, bound] of textureBindings) if (bound === texture) textureBindings.set(target, null);
    },
    bindTexture(target: number, texture: DoubleTexture | null) {
      if (![TEXTURE_2D, TEXTURE_CUBE_MAP, TEXTURE_3D, TEXTURE_2D_ARRAY].includes(target)) return fail(INVALID_ENUM);
      if (texture?.deleted || (texture && texture.target !== 0 && texture.target !== target)) return fail(INVALID_OPERATION);
      if (texture && texture.target === 0) {
        texture.target = target;
        texture.params.set(0x2801, 0x2702).set(0x2800, 0x2601).set(0x2802, 0x2901).set(0x2803, 0x2901);
      }
      textureBindings.set(unitKey(target), texture);
    },
    activeTexture(texture: number) {
      const unit = texture - 0x84c0;
      if (!(unit >= 0 && unit < MAX_COMBINED_TEXTURE_IMAGE_UNITS)) return fail(INVALID_ENUM);
      activeUnit = unit;
    },
    texImage2D(target: number, level: number, internalformat: number, width: number, height: number, border: number,
      format: number, type: number, pixels: ArrayBufferView | null) {
      const [texture, face] = boundFor(target);
      if (!texture) return fail(face === 0 ? INVALID_ENUM : INVALID_OPERATION);
      if (texture.immutableLevels !== undefined) return fail(INVALID_OPERATION);
      const presenter = PRESENTER_FORMATS[internalformat];
      let bpp = presenter ? (presenter[0] === format && presenter[1] === type ? presenter[2] : undefined)
        : PIXEL_FORMATS[`${format}/${type}`];
      // An unsized format, or RGBA8/RGB8 with its unsized format (kgpu BO
      // storage, slice 5 ruling G9), as WebGL 2 accepts them, or one of
      // the presenter's sized formats with its own pair, or RGBA16F with
      // RGBA/HALF_FLOAT (ES 3.0.6 Table 3.2).
      const half16 = internalformat === RGBA16F && format === RGBA && type === HALF_FLOAT;
      const sized = internalformat === 0x8058 ? 0x1908 : internalformat === 0x8051 ? 0x1907
        : presenter || half16 ? format : internalformat;
      // Any other Table 3.2 row is an image of that sized format.
      const es3 = bpp === undefined || sized !== format || (type === HALF_FLOAT && !half16)
        ? sizedPair(internalformat, format, type) : undefined;
      if (es3 !== undefined) bpp = es3;
      else if (bpp === undefined || sized !== format) return fail(INVALID_OPERATION);
      else if (type === HALF_FLOAT && !half16) return fail(INVALID_OPERATION);
      if (width < 0 || height < 0 || border !== 0) return fail(INVALID_VALUE);
      if (pixels && !typedFor(pixels, type)) return fail(INVALID_OPERATION);
      const data = new Uint8Array(width * height * bpp!);
      if (pixels && !gl.unpack(pixels, width, height, bpp!, data)) return fail(INVALID_OPERATION);
      const own = half16 ? RGBA16F : es3 !== undefined ? internalformat : undefined;
      texture.images.set(`${face}:${level}`, { width, height, format, type, data, ...(own ? { sized: own } : {}) });
    },
    /** Reads `pixels` as GL does under the unpack state (ES 3.0.6
     * §3.7.1: alignment, row length and image height) into tight `out`, or
     * from the bound unpack buffer at offset `pixels`. WebGL 2 refuses an
     * upload from memory while an unpack buffer is bound. */
    unpack(pixels: ArrayBufferView | number, width: number, height: number, bpp: number, out: Uint8Array,
      depth = 1): boolean {
      const unpackBuffer = bufferBindings.get(PIXEL_UNPACK_BUFFER) ?? null;
      let bytes: Uint8Array;
      if (typeof pixels === 'number') {
        if (!unpackBuffer || pixels < 0) return false;
        bytes = unpackBuffer.data.subarray(pixels);
      } else {
        if (unpackBuffer) return false;
        bytes = new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength);
      }
      const row = width * bpp;
      const stride = Math.ceil((unpackRowLength || width) * bpp / unpackAlignment) * unpackAlignment;
      const imageStride = stride * (unpackImageHeight || height);
      if (height > 0 && depth > 0 && bytes.byteLength < imageStride * (depth - 1) + stride * (height - 1) + row) {
        return false;
      }
      for (let z = 0; z < depth; z++) for (let r = 0; r < height; r++) {
        const at = z * imageStride + r * stride;
        out.set(bytes.subarray(at, at + row), (z * height + r) * row);
      }
      return true;
    },
    /** The 3D or 2D array texture bound to `target`, with its image's
     * pixel size: only Table 3.2's sized rows, and Table 3.3's unsized
     * RGBA and RGB with UNSIGNED_BYTE, which the double models. */
    volume(target: number): DoubleTexture | null {
      if (target !== TEXTURE_3D && target !== TEXTURE_2D_ARRAY) { fail(INVALID_ENUM); return null; }
      const texture = textureBindings.get(unitKey(target)) ?? null;
      if (!texture) fail(INVALID_OPERATION);
      return texture;
    },
    texImage3D(target: number, level: number, internalformat: number, width: number, height: number, depth: number,
      border: number, format: number, type: number, pixels: ArrayBufferView | null) {
      const texture = gl.volume(target);
      if (!texture) return;
      if (texture.immutableLevels !== undefined) return fail(INVALID_OPERATION);
      const unsized = (internalformat === RGBA || internalformat === RGB) && internalformat === format
        && type === UNSIGNED_BYTE;
      const bpp = unsized ? PIXEL_FORMATS[`${format}/${type}`] : sizedPair(internalformat, format, type);
      if (bpp === undefined) return fail(INVALID_OPERATION);
      if (width < 0 || height < 0 || depth < 0 || border !== 0) return fail(INVALID_VALUE);
      if (pixels && !typedFor(pixels, type)) return fail(INVALID_OPERATION);
      const data = new Uint8Array(width * height * depth * bpp);
      if (pixels && !gl.unpack(pixels, width, height, bpp, data, depth)) return fail(INVALID_OPERATION);
      texture.images.set(`${target}:${level}`, { width, height, depth, format, type, data,
        ...(unsized ? {} : { sized: internalformat }) });
    },
    texSubImage3D(target: number, level: number, x: number, y: number, z: number, width: number, height: number,
      depth: number, format: number, type: number, pixels: ArrayBufferView | number) {
      const texture = gl.volume(target);
      const image = texture?.images.get(`${target}:${level}`);
      if (!texture) return;
      if (!image) return fail(INVALID_OPERATION);
      if (format !== image.format || type !== image.type) {
        throw new Error('kgpu WebGL 2 double models no sub-image of another pair');
      }
      const bpp = image.data.length / (image.width * image.height * image.depth!);
      if (x < 0 || y < 0 || z < 0 || x + width > image.width || y + height > image.height
        || z + depth > image.depth!) return fail(INVALID_VALUE);
      if (typeof pixels !== 'number' && !typedFor(pixels, type)) return fail(INVALID_OPERATION);
      const tight = new Uint8Array(width * height * depth * bpp);
      if (!gl.unpack(pixels, width, height, bpp, tight, depth)) return fail(INVALID_OPERATION);
      for (let d = 0; d < depth; d++) for (let r = 0; r < height; r++) {
        const from = (d * height + r) * width * bpp;
        image.data.set(tight.subarray(from, from + width * bpp),
          (((z + d) * image.height + y + r) * image.width + x) * bpp);
      }
    },
    copyTexSubImage3D(target: number, level: number, xoffset: number, yoffset: number, zoffset: number, x: number,
      y: number, width: number, height: number) {
      const texture = gl.volume(target);
      const image = texture?.images.get(`${target}:${level}`);
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      if (!texture) return;
      if (gl.readMultisampled()) return fail(INVALID_OPERATION);
      if (!image || !gl.colorTarget() || gl.colorTarget()!.float) return fail(INVALID_OPERATION);
      const want = COPY_BITS[`${image.format}/${image.type}`];
      if (!want) throw new Error('kgpu WebGL 2 double models copies into unsized RGB and RGBA layers only');
      const have = gl.sourceBits();
      if (want.some((bits, c) => bits !== 0 && bits !== have[c])) return fail(INVALID_OPERATION);
      if (xoffset < 0 || yoffset < 0 || zoffset < 0 || xoffset + width > image.width || yoffset + height > image.height
        || zoffset >= image.depth!) return fail(INVALID_VALUE);
      const bpp = PIXEL_FORMATS[`${image.format}/${image.type}`]!;
      for (let r = 0; r < height; r++) for (let c = 0; c < width; c++) {
        image.data.set(packPixel(gl.sourcePixel(x + c, y + r), image.format, image.type),
          ((zoffset * image.height + yoffset + r) * image.width + xoffset + c) * bpp);
      }
    },
    texSubImage2D(target: number, level: number, x: number, y: number, width: number, height: number,
      format: number, type: number, pixels: ArrayBufferView | number) {
      const [texture, face] = boundFor(target);
      const image = texture?.images.get(`${face}:${level}`);
      if (!texture || !image) return fail(INVALID_OPERATION);
      if (type === F32_UI248) return fail(INVALID_ENUM);
      // A sized image takes any row of its format (Table 3.2); the double
      // holds its texels in the specifying pair, so it models only that.
      const row = image.sized !== undefined ? sizedPair(image.sized, format, type) : undefined;
      if (row !== undefined && (format !== image.format || type !== image.type)) {
        throw new Error('kgpu WebGL 2 double models no sub-image of another pair');
      }
      const bpp = row ?? uploadPixelSize(format, type);
      // WebGL 2 takes the image's own format and type.
      if (bpp === undefined || format !== image.format || type !== image.type) return fail(INVALID_OPERATION);
      if (x < 0 || y < 0 || x + width > image.width || y + height > image.height) return fail(INVALID_VALUE);
      if (typeof pixels !== 'number' && !typedFor(pixels, type)) return fail(INVALID_OPERATION);
      const tight = new Uint8Array(width * height * bpp);
      if (!gl.unpack(pixels, width, height, bpp, tight)) return fail(INVALID_OPERATION);
      for (let r = 0; r < height; r++) {
        image.data.set(tight.subarray(r * width * bpp, (r + 1) * width * bpp), ((y + r) * image.width + x) * bpp);
      }
    },
    /** The bound framebuffer's color pixel at (x, y), or zeros outside. */
    sourcePixel(x: number, y: number): number[] {
      const color = gl.colorTarget();
      if (!color || x < 0 || y < 0 || x >= color.width || y >= color.height) return [0, 0, 0, 0];
      return color.get(x, y);
    },
    /** The type WebGL 2 gives an image copied as unsized `format` from the
     * bound color buffer (ES 3.0's effective internal format). */
    copyType(format: number): number {
      const color = readFramebuffer?.color;
      let type = UNSIGNED_BYTE;
      if (isImageRef(color ?? null)) {
        const ref = color as TextureImageRef;
        type = ref.texture.images.get(`${ref.face}:${ref.level}`)?.type ?? UNSIGNED_BYTE;
      } else if (color) {
        type = { [RGBA4]: US_4444, [RGB5_A1]: US_5551, [RGB565]: US_565 }[(color as Renderbuffer).format] ?? UNSIGNED_BYTE;
      }
      if (format === RGB) return type === UNSIGNED_BYTE ? UNSIGNED_BYTE : US_565;
      return format === RGBA ? type : UNSIGNED_BYTE;
    },
    copyTexImage2D(target: number, level: number, internalformat: number, x: number, y: number, width: number,
      height: number, border: number) {
      const [texture, face] = boundFor(target);
      if (texture?.immutableLevels !== undefined) return fail(INVALID_OPERATION);
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      const type = gl.copyType(internalformat);
      const bpp = PIXEL_FORMATS[`${internalformat}/${type}`];
      if (!texture || bpp === undefined || !gl.colorTarget() || gl.readMultisampled()) return fail(INVALID_OPERATION);
      // ES 3.0.6 §3.8.5: a fixed-point destination from a floating-point
      // source (and the reverse) is refused.
      if (gl.colorTarget()!.float) return fail(INVALID_OPERATION);
      if (gl.readsImage(texture, face, level)) return fail(INVALID_OPERATION); // WebGL 2 refuses the feedback loop.
      if (width < 0 || height < 0 || border !== 0) return fail(INVALID_VALUE);
      const data = new Uint8Array(width * height * bpp);
      for (let r = 0; r < height; r++) for (let c = 0; c < width; c++) {
        data.set(packPixel(gl.sourcePixel(x + c, y + r), internalformat, type), (r * width + c) * bpp);
      }
      texture.images.set(`${face}:${level}`, { width, height, format: internalformat, type, data });
    },
    copyTexSubImage2D(target: number, level: number, xoffset: number, yoffset: number, x: number, y: number,
      width: number, height: number) {
      const [texture, face] = boundFor(target);
      const image = texture?.images.get(`${face}:${level}`);
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      if (!texture || !image || !gl.colorTarget() || gl.readMultisampled()) return fail(INVALID_OPERATION);
      if (!!gl.colorTarget()!.float !== (image.type === HALF_FLOAT)) return fail(INVALID_OPERATION);
      if (image.type === HALF_FLOAT) throw new Error('kgpu WebGL 2 double models no half-float copy');
      if (gl.readsImage(texture, face, level)) return fail(INVALID_OPERATION); // WebGL 2 refuses the feedback loop.
      // ES 3.0.6 §3.8.5: a copy may not change the size of any component
      // the image's sized effective format has.
      const want = COPY_BITS[`${image.format}/${image.type}`]!, have = gl.sourceBits();
      if (want.some((bits, c) => bits !== 0 && bits !== have[c])) return fail(INVALID_OPERATION);
      if (xoffset < 0 || yoffset < 0 || xoffset + width > image.width || yoffset + height > image.height) return fail(INVALID_VALUE);
      const bpp = PIXEL_FORMATS[`${image.format}/${image.type}`]!;
      for (let r = 0; r < height; r++) for (let c = 0; c < width; c++) {
        image.data.set(packPixel(gl.sourcePixel(x + c, y + r), image.format, image.type), ((yoffset + r) * image.width + xoffset + c) * bpp);
      }
    },
    /** The read framebuffer is multisampled, which WebGL 2 never reads
     * or copies from (ES 3.0.6 §4.3.2 and §3.8.5: every WebGL framebuffer
     * is an object). */
    readMultisampled(): boolean {
      return [readFramebuffer?.color, readFramebuffer?.depth, readFramebuffer?.stencil]
        .some(a => !!a && !isImageRef(a) && (a.samples ?? 0) > 0);
    },
    /** The read framebuffer's color buffer is `texture`'s image at `face`
     * and `level`: a copy into that image reads itself, which WebGL 2
     * refuses as a feedback loop. Another level or face of the same
     * texture is a different image. */
    readsImage(texture: DoubleTexture, face: number, level: number): boolean {
      const color = readFramebuffer?.color ?? null;
      return isImageRef(color) && color.texture === texture && color.face === face && color.level === level;
    },
    /** The read color buffer's red, green, blue and alpha bits. */
    sourceBits(): number[] {
      const color = readFramebuffer?.color;
      if (!color) return [0, 0, 0, 0];
      if (isImageRef(color)) {
        const image = color.texture.images.get(`${color.face}:${color.level}`)!;
        return COPY_BITS[`${image.format}/${image.type}`]!;
      }
      return COLOR_BITS[color.format] ?? [0, 0, 0, 0];
    },
    /** An unscaled blit (all the backend makes), mirrored or not, of
     * color, depth and stencil, through the scissor test only: masks and
     * dither do not apply (ES 3.0.6 §4.3.3). WebGL 2's multisample rules
     * hold: no multisampled draw framebuffer, and a multisampled read only
     * rectangle for rectangle into the same color format. */
    blitFramebuffer(sx0: number, sy0: number, sx1: number, sy1: number, dx0: number, dy0: number, dx1: number,
      dy1: number, mask: number, filter: number) {
      const buffers = COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT;
      if (Math.abs(sx1 - sx0) !== Math.abs(dx1 - dx0) || Math.abs(sy1 - sy0) !== Math.abs(dy1 - dy0)) {
        throw new Error('kgpu WebGL 2 double models only unscaled blits');
      }
      if (mask & ~buffers) return fail(INVALID_VALUE);
      if (filter !== NEAREST && (filter !== LINEAR || mask !== COLOR_BUFFER_BIT)) return fail(INVALID_OPERATION);
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE
        || gl.checkFramebufferStatus(DRAW_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      const samples = (fb: Framebuffer | null) =>
        Math.max(0, ...[fb?.color, fb?.depth, fb?.stencil].map(a => (a && !isImageRef(a) ? a.samples ?? 0 : 0)));
      const format = (a: Attached | null | undefined) =>
        (isImageRef(a ?? null) ? (a as TextureImageRef).texture.images.get(`${(a as TextureImageRef).face}:${(a as TextureImageRef).level}`)?.sized
          : a?.format) ?? -1;
      // A texture image's sized format, for the multisample rule: kgpu BO
      // storage is RGB8 or RGBA8 given with its unsized pair.
      const colorFormat = (a: Attached | null | undefined) => {
        if (!isImageRef(a ?? null)) return format(a);
        const ref = a as TextureImageRef;
        const image = ref.texture.images.get(`${ref.face}:${ref.level}`);
        if (image?.sized !== undefined) return image.sized;
        return image?.type !== UNSIGNED_BYTE ? -1 : image.format === RGBA ? RGBA8 : image.format === RGB ? RGB8 : -1;
      };
      if (samples(drawFramebuffer) > 0) return fail(INVALID_OPERATION);
      if (samples(readFramebuffer) > 0 && (sx0 !== dx0 || sy0 !== dy0 || sx1 !== dx1 || sy1 !== dy1
        || (mask & COLOR_BUFFER_BIT && colorFormat(readFramebuffer?.color) !== colorFormat(drawFramebuffer?.color)))) {
        return fail(INVALID_OPERATION);
      }
      // Depth and stencil blit only between buffers of one format.
      for (const [bit, point] of [[DEPTH_BUFFER_BIT, 'depth'], [STENCIL_BUFFER_BIT, 'stencil']] as const) {
        const a = readFramebuffer?.[point], b = drawFramebuffer?.[point];
        if (mask & bit && a && b && format(a) !== format(b)) return fail(INVALID_OPERATION);
      }
      const src = mask & COLOR_BUFFER_BIT ? gl.colorTarget(readFramebuffer) : null;
      const dst = mask & COLOR_BUFFER_BIT ? gl.colorTarget(drawFramebuffer) : null;
      // ES 3.0.6 §4.3.3 refuses only integer to non-integer blits: fixed
      // and floating point blit to each other (half-float review I1).
      if (src && dst && !!src.integer !== !!dst.integer) return fail(INVALID_OPERATION);
      const a = readFramebuffer?.color ?? null, b = drawFramebuffer?.color ?? null;
      if (src && dst && sameImage(a, b)) return fail(INVALID_OPERATION);
      const values = (point: 'depth' | 'stencil', bit: number) => {
        const from = gl.values(readFramebuffer?.[point] ?? null, point);
        const to = gl.values(drawFramebuffer?.[point] ?? null, point);
        return mask & bit && from && to ? { from, to } : null;
      };
      const depth = values('depth', DEPTH_BUFFER_BIT), stencil = values('stencil', STENCIL_BUFFER_BIT);
      const read = gl.imageOf((readFramebuffer!.color ?? readFramebuffer!.depth ?? readFramebuffer!.stencil)!, 'color');
      const draw = gl.imageOf((drawFramebuffer!.color ?? drawFramebuffer!.depth ?? drawFramebuffer!.stencil)!, 'color');
      // The source pixel whose center a destination pixel's center maps
      // to, along one axis; the scale is 1 or -1.
      const source = (d: number, s0: number, s1: number, d0: number, d1: number) =>
        Math.floor(s0 + (d + 0.5 - d0) * ((s1 - s0) / (d1 - d0)));
      for (let y = Math.max(0, Math.min(dy0, dy1)); y < Math.min(draw.height, Math.max(dy0, dy1)); y++) {
        for (let x = Math.max(0, Math.min(dx0, dx1)); x < Math.min(draw.width, Math.max(dx0, dx1)); x++) {
          const outside = x < scissor[0] || y < scissor[1] || x >= scissor[0] + scissor[2] || y >= scissor[1] + scissor[3];
          if (scissorTest && outside) continue;
          const sx = source(x, sx0, sx1, dx0, dx1), sy = source(y, sy0, sy1, dy0, dy1);
          if (sx < 0 || sy < 0 || sx >= read.width || sy >= read.height) continue;
          if (src && dst) {
            // Fixed-point targets hold bytes and floating-point ones
            // floats: a blit between them converts (normalized, clamped
            // into bytes).
            const texel = src.get(sx, sy);
            const value = !!src.float === !!dst.float ? texel : src.float
              ? texel.map(v => Math.round(Math.min(Math.max(v, 0), 1) * 255)) : texel.map(v => v / 255);
            dst.set(x, y, value, [true, true, true, true]);
          }
          for (const v of [depth, stencil]) if (v) v.to.set(y * draw.width + x, v.from.get(sy * read.width + sx));
        }
      }
    },
    createSampler: (): DoubleSampler => ({ params: new Map(), deleted: false }),
    deleteSampler(sampler: DoubleSampler | null) {
      if (!sampler) return;
      sampler.deleted = true;
      for (const [unit, bound] of samplerBindings) if (bound === sampler) samplerBindings.set(unit, null);
    },
    bindSampler(unit: number, sampler: DoubleSampler | null) {
      if (!(unit >= 0 && unit < MAX_COMBINED_TEXTURE_IMAGE_UNITS)) return fail(INVALID_VALUE);
      if (sampler?.deleted) return fail(INVALID_OPERATION);
      samplerBindings.set(unit, sampler);
    },
    samplerParameteri(sampler: DoubleSampler | null, pname: number, value: number) {
      if (!sampler || sampler.deleted) return fail(INVALID_OPERATION);
      if (!PARAM_VALUES[pname]?.includes(value)) return fail(INVALID_ENUM);
      sampler.params.set(pname, value);
    },
    /** Only the level-of-detail clamps, which take any value. */
    samplerParameterf(sampler: DoubleSampler | null, pname: number, value: number) {
      if (!sampler || sampler.deleted) return fail(INVALID_OPERATION);
      if (pname !== TEXTURE_MIN_LOD && pname !== TEXTURE_MAX_LOD) return fail(INVALID_ENUM);
      sampler.params.set(pname, value);
    },
    /** A level range is the texture object's alone (no sampler has
     * one), any non-negative level. */
    texParameteri(target: number, pname: number, value: number) {
      const texture = textureBindings.get(unitKey(target));
      if (!texture) return fail(INVALID_OPERATION);
      if (pname === TEXTURE_BASE_LEVEL || pname === TEXTURE_MAX_LEVEL) {
        if (value < 0) return fail(INVALID_VALUE);
      } else if (!PARAM_VALUES[pname]?.includes(value)) return fail(INVALID_ENUM);
      texture.params.set(pname, value);
    },
    /** Only the level-of-detail clamps, which take any value. */
    texParameterf(target: number, pname: number, value: number) {
      const texture = textureBindings.get(unitKey(target));
      if (!texture) return fail(INVALID_OPERATION);
      if (pname !== TEXTURE_MIN_LOD && pname !== TEXTURE_MAX_LOD) return fail(INVALID_ENUM);
      texture.params.set(pname, value);
    },
    /** ES 3.0.6 §3.8.4 as WebGL 2 judges it: a bound mutable texture, a
     * sized format with a Table 3.2 row, and levels within the sizes. */
    texStorage(target: number, levels: number, internalformat: number, width: number, height: number,
      depth: number) {
      const texture = textureBindings.get(unitKey(target));
      if (!texture) return fail(INVALID_OPERATION);
      if (texture.immutableLevels !== undefined) return fail(INVALID_OPERATION);
      const row = SIZED_PAIRS.find(([i]) => i === internalformat);
      if (!row) return fail(INVALID_ENUM);
      if (levels < 1 || width < 1 || height < 1 || depth < 1) return fail(INVALID_VALUE);
      const volume = target === TEXTURE_3D;
      const largest = volume ? Math.max(width, height, depth) : Math.max(width, height);
      if (levels > Math.floor(Math.log2(largest)) + 1) return fail(INVALID_OPERATION);
      const [, format, type, bpp] = row;
      const faces = target === TEXTURE_CUBE_MAP ? [0, 1, 2, 3, 4, 5].map(i => CUBE_POSITIVE_X + i) : [target];
      texture.images.clear();
      for (const face of faces) {
        for (let level = 0, w = width, h = height, d = depth; level < levels; level++) {
          const layered = target === TEXTURE_3D || target === TEXTURE_2D_ARRAY;
          texture.images.set(`${face}:${level}`, { width: w, height: h, format, type, sized: internalformat,
            data: new Uint8Array(w * h * d * bpp), ...(layered ? { depth: d } : {}) });
          w = Math.max(1, w >> 1); h = Math.max(1, h >> 1); if (volume) d = Math.max(1, d >> 1);
        }
      }
      texture.immutableLevels = levels;
    },
    texStorage2D(target: number, levels: number, internalformat: number, width: number, height: number) {
      if (target !== TEXTURE_2D && target !== TEXTURE_CUBE_MAP) return fail(INVALID_ENUM);
      gl.texStorage(target, levels, internalformat, width, height, 1);
    },
    texStorage3D(target: number, levels: number, internalformat: number, width: number, height: number,
      depth: number) {
      if (target !== TEXTURE_3D && target !== TEXTURE_2D_ARRAY) return fail(INVALID_ENUM);
      gl.texStorage(target, levels, internalformat, width, height, depth);
    },
    generateMipmap(target: number) {
      const texture = textureBindings.get(unitKey(target));
      if (!texture) return fail(INVALID_OPERATION);
      const faces = target === TEXTURE_CUBE_MAP ? [0, 1, 2, 3, 4, 5].map(i => CUBE_POSITIVE_X + i) : [TEXTURE_2D];
      for (const face of faces) {
        const base = texture.images.get(`${face}:0`);
        if (!base || base.width === 0 || base.height === 0) return fail(INVALID_OPERATION);
        const bpp = PIXEL_FORMATS[`${base.format}/${base.type}`]!;
        // ES 3.0.6 §3.8.10: a sized base level must be color-renderable
        // and filterable (RGBA16F with EXT_color_buffer_float).
        if (base.sized === RGBA16F && !colorBufferFloat) return fail(INVALID_OPERATION);
        for (let level = 1, w = base.width, h = base.height; w > 1 || h > 1; level++) {
          w = Math.max(1, w >> 1); h = Math.max(1, h >> 1);
          // Contents are a filter's choice; sizes and format are GL's.
          texture.images.set(`${face}:${level}`, { width: w, height: h, format: base.format, type: base.type,
            data: new Uint8Array(w * h * bpp), ...(base.sized ? { sized: base.sized } : {}) });
        }
      }
    },
    clearColor(r: number, g: number, b: number, a: number) { clear = [r, g, b, a]; },
    clearDepth(depth: number) { clearDepth = Math.min(1, Math.max(0, depth)); },
    clearStencil(s: number) { clearStencil = s; },
    clear(mask: number) {
      if (loseOnFirstClear && clears++ === 0) canvas.dispatchEvent(new Event('kgpu-test-lose'));
      if (lost) return;
      const fb = drawFramebuffer;
      if (!fb) return fail(INVALID_OPERATION);
      if (gl.checkFramebufferStatus(DRAW_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      void dither; // Dithering a constant clear color changes no RGBA8 value here.
      const color = gl.colorTarget(fb);
      const size = color ?? gl.imageOf((fb.depth ?? fb.stencil)!, fb.depth ? 'depth' : 'stencil');
      // The rectangle a clear writes: the scissor box when the test is on.
      const [x0, y0, x1, y1] = scissorTest
        ? [Math.max(0, scissor[0]), Math.max(0, scissor[1]),
           Math.min(size.width, scissor[0] + scissor[2]), Math.min(size.height, scissor[1] + scissor[3])]
        : [0, 0, size.width, size.height];
      const each = (f: (i: number, x: number, y: number) => void) => {
        for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) f(y * size.width + x, x, y);
      };
      if (mask & COLOR_BUFFER_BIT && color && fb.drawn !== false) {
        // A fixed-point buffer clamps the clear color; a floating-point one
        // takes it as it is (ES 3.0.6 §4.2.3).
        const rgba = color.float ? clear : clear.map(unorm);
        each((_, x, y) => color.set(x, y, rgba, colorMask));
      }
      const depth = gl.values(fb.depth, 'depth');
      if (mask & DEPTH_BUFFER_BIT && depth && depthMask) {
        each(i => depth.set(i, clearDepth));
      }
      const stencil = gl.values(fb.stencil, 'stencil');
      if (mask & STENCIL_BUFFER_BIT && stencil) {
        // Masked to the buffer's 8 bits, through the front writemask.
        const write = stencilMask[FRONT]! & 0xff, value = clearStencil & 0xff;
        each(i => stencil.set(i, (stencil.get(i) & ~write) | (value & write)));
      }
    },
    drawBuffers(buffers: number[]) {
      const fb = drawFramebuffer;
      if (!fb || buffers.length > 4 || buffers.some((b, i) => b !== 0 && b !== COLOR_ATTACHMENT0 + i)) return fail(INVALID_OPERATION);
      fb.drawn = buffers[0] === COLOR_ATTACHMENT0;
    },
    readBuffer(source: number) {
      const fb = readFramebuffer;
      if (!fb || (source !== 0 && (source < COLOR_ATTACHMENT0 || source > COLOR_ATTACHMENT0 + 3))) return fail(INVALID_OPERATION);
      fb.read = source === COLOR_ATTACHMENT0;
    },
    /** glClearBuffer as glClear of the one buffer with the value given:
     * the double models color attachment 0 and the float clears only. */
    clearBufferfv(buffer: number, drawbuffer: number, values: Float32Array) {
      if (buffer === 0x1800 && drawbuffer === 0) {
        const saved = clear;
        clear = [values[0]!, values[1]!, values[2]!, values[3]!];
        gl.clear(COLOR_BUFFER_BIT);
        clear = saved;
      } else if (buffer === 0x1801 && drawbuffer === 0) {
        const saved = clearDepth;
        clearDepth = values[0]!;
        gl.clear(DEPTH_BUFFER_BIT);
        clearDepth = saved;
      } else {
        throw new Error('kgpu WebGL 2 double models clearBufferfv of COLOR 0 and DEPTH only');
      }
    },
    /** glClearBuffer of color attachment 0 of unsigned integers, whose
     * values are not clamped; WebGL 2 refuses it for any other buffer. */
    clearBufferuiv(buffer: number, drawbuffer: number, values: Uint32Array) {
      if (buffer !== 0x1800 || drawbuffer !== 0) throw new Error('kgpu WebGL 2 double models clearBufferuiv of COLOR 0 only');
      if (gl.checkFramebufferStatus(DRAW_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      const color = gl.colorTarget(drawFramebuffer);
      if (!color?.integer) return fail(INVALID_OPERATION);
      for (let y = 0; y < color.height; y++) for (let x = 0; x < color.width; x++) {
        const outside = x < scissor[0] || y < scissor[1] || x >= scissor[0] + scissor[2] || y >= scissor[1] + scissor[3];
        if (!scissorTest || !outside) color.set(x, y, Array.from(values), colorMask);
      }
    },
    /** glClearBuffer of the stencil, as glClear of it with the value given. */
    clearBufferiv(buffer: number, drawbuffer: number, values: Int32Array) {
      if (buffer !== 0x1802 || drawbuffer !== 0) throw new Error('kgpu WebGL 2 double models clearBufferiv of STENCIL only');
      const saved = clearStencil;
      clearStencil = values[0]!;
      gl.clear(STENCIL_BUFFER_BIT);
      clearStencil = saved;
    },
    /** WebGL 2's extensions the double models: EXT_color_buffer_float
     * only; every other name is absent (null). */
    getExtension(name: string): object | null {
      if (name !== 'EXT_color_buffer_float') return null;
      colorBufferFloat = true;
      return {};
    },
    getParameter(name: number): unknown {
      // The framebuffer bindings, answered from state as WebGL does.
      if (name === 0x8ca6) return drawFramebuffer;
      if (name === 0x8caa) return readFramebuffer;
      const value = LIMITS[name];
      if (value === undefined) { fail(INVALID_ENUM); return null; }
      if (typeof value === 'number') return value;
      return name === 0x0d3a ? new Int32Array(value) : new Float32Array(value);
    },
    readPixels(x: number, y: number, w: number, h: number, format: number, type: number, out: ArrayBufferView | number) {
      const pack = bufferBindings.get(PIXEL_PACK_BUFFER) ?? null;
      if (typeof out === 'number') {
        // Into the pack buffer at `out`, through a view of its bytes there.
        if (!pack) return fail(INVALID_OPERATION);
        const bytes = w * h * 4 * (type === FLOAT ? 4 : 1);
        if (w < 0 || h < 0 || out < 0) return fail(INVALID_VALUE);
        if (out % (type === FLOAT ? 4 : 1) !== 0 || out + bytes > pack.data.length) return fail(INVALID_OPERATION);
        const at = pack.data.subarray(out, out + bytes);
        if (type !== FLOAT) { gl.readPixelsInto(x, y, w, h, format, type, at); return; }
        const floats = new Float32Array(at.slice().buffer);
        if (gl.readPixelsInto(x, y, w, h, format, type, floats)) at.set(new Uint8Array(floats.buffer));
        return;
      }
      if (pack) return fail(INVALID_OPERATION);
      gl.readPixelsInto(x, y, w, h, format, type, out);
    },
    /** readPixels' read into memory; whether it wrote. */
    readPixelsInto(x: number, y: number, w: number, h: number, format: number, type: number, out: ArrayBufferView): boolean {
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) { fail(INVALID_FRAMEBUFFER_OPERATION); return false; }
      if (gl.readMultisampled()) { fail(INVALID_OPERATION); return false; }
      // A read buffer of NONE reads nothing (ES 3.0.6 §4.3.2).
      const color = readFramebuffer?.read === false ? null : gl.colorTarget();
      // ES 3.0.6 §4.3.2: RGBA/UNSIGNED_BYTE from a fixed-point buffer,
      // RGBA/FLOAT (into a Float32Array) from a floating-point one,
      // RGBA_INTEGER/UNSIGNED_INT (into a Uint32Array) from one of unsigned
      // integers, RGBA_INTEGER/INT (into an Int32Array) from one of signed
      // integers, and RGBA/UNSIGNED_INT_2_10_10_10_REV (a word a pixel,
      // into a Uint32Array) from one of RGB10_A2.
      if (color?.packed) {
        if (format !== RGBA || type !== UI_2101010 || !(out instanceof Uint32Array)) { fail(INVALID_OPERATION); return false; }
        if (w < 0 || h < 0 || out.length < w * h) { fail(INVALID_VALUE); return false; }
        for (let row = 0; row < h; row++) for (let col = 0; col < w; col++) {
          const sx = x + col, sy = y + row;
          if (sx < 0 || sy < 0 || sx >= color.width || sy >= color.height) continue;
          const [r, g, b, a] = color.get(sx, sy) as [number, number, number, number];
          out[row * w + col] = (r | g << 10 | b << 20 | a << 30) >>> 0;
        }
        return true;
      }
      const [named, as] = color?.integer ? [RGBAI, color.signed ? I : UI] : [RGBA, color?.float ? FLOAT : UNSIGNED_BYTE];
      if (!color || format !== named || type !== as) { fail(INVALID_OPERATION); return false; }
      if (color.float || color.integer) {
        if (!(out instanceof (color.float ? Float32Array : color.signed ? Int32Array : Uint32Array))) { fail(INVALID_OPERATION); return false; }
        if (w < 0 || h < 0 || out.length < w * h * 4) { fail(INVALID_VALUE); return false; }
        for (let row = 0; row < h; row++) for (let col = 0; col < w; col++) {
          const sx = x + col, sy = y + row;
          if (sx < 0 || sy < 0 || sx >= color.width || sy >= color.height) continue;
          out.set(color.get(sx, sy), (row * w + col) * 4);
        }
        return true;
      }
      if (!(out instanceof Uint8Array)) { fail(INVALID_OPERATION); return false; }
      if (w < 0 || h < 0 || out.byteLength < w * h * 4) { fail(INVALID_VALUE); return false; }
      // Pixels outside the framebuffer are left untouched, as in WebGL.
      for (let row = 0; row < h; row++) for (let col = 0; col < w; col++) {
        const sx = x + col, sy = y + row;
        if (sx < 0 || sy < 0 || sx >= color.width || sy >= color.height) continue;
        out.set(color.get(sx, sy), (row * w + col) * 4);
      }
      return true;
    },
    createShader(type: number): DoubleShader | null {
      if (!STAGE[type]) { fail(INVALID_ENUM); return null; }
      return { type, source: '', compiled: false, log: '', deleted: false };
    },
    shaderSource(shader: DoubleShader, source: string) {
      if (!shader || shader.deleted) return fail(INVALID_VALUE);
      shader.source = source;
    },
    compileShader(shader: DoubleShader) {
      if (!shader || shader.deleted) return fail(INVALID_VALUE);
      const refusal = webglRefusal(shader.source);
      if (refusal) {
        [shader.compiled, shader.log] = [false, `ERROR: ${refusal}`];
        return;
      }
      [shader.compiled, shader.log] = glslang([], [[`s.${STAGE[shader.type]}`, shader.source]]);
    },
    getShaderParameter(shader: DoubleShader, pname: number): unknown {
      if (pname === SHADER_TYPE) return shader.type;
      if (pname !== COMPILE_STATUS) throw new Error('kgpu WebGL 2 double models only COMPILE_STATUS and SHADER_TYPE');
      return shader.compiled;
    },
    getShaderInfoLog: (shader: DoubleShader): string => shader.log,
    deleteShader(shader: DoubleShader | null) { if (shader) shader.deleted = true; },
    createProgram: (): DoubleProgram => ({
      shaders: [], bindings: new Map(), linked: false, log: '', uniforms: new Map(), types: new Map(), values: new Map(),
      feedback: { varyings: [], mode: INTERLEAVED_ATTRIBS }, captured: { varyings: [], mode: INTERLEAVED_ATTRIBS },
      blocks: [], deleted: false,
    }),
    attachShader(program: DoubleProgram, shader: DoubleShader) {
      if (program.deleted || shader.deleted) return fail(INVALID_VALUE);
      if (program.shaders.some(s => s === shader || s.type === shader.type)) return fail(INVALID_OPERATION);
      program.shaders.push(shader);
    },
    getAttachedShaders: (program: DoubleProgram): DoubleShader[] => [...program.shaders],
    getShaderSource: (shader: DoubleShader): string => shader.source,
    bindAttribLocation(program: DoubleProgram, index: number, name: string) {
      if (program.deleted || index < 0 || index >= MAX_VERTEX_ATTRIBS || name.length > 1024) return fail(INVALID_VALUE);
      if (/^(gl_|_?webgl_)/.test(name)) return fail(INVALID_OPERATION);
      program.bindings.set(name, index);
    },
    transformFeedbackVaryings(program: DoubleProgram, varyings: string[], bufferMode: number) {
      if (program.deleted) return fail(INVALID_VALUE);
      if (bufferMode !== INTERLEAVED_ATTRIBS && bufferMode !== SEPARATE_ATTRIBS) return fail(INVALID_ENUM);
      if (bufferMode === SEPARATE_ATTRIBS && varyings.length > MAX_SEPARATE_ATTRIBS) return fail(INVALID_VALUE);
      program.feedback = { varyings: [...varyings], mode: bufferMode };
    },
    linkProgram(program: DoubleProgram) {
      if (program.deleted) return fail(INVALID_VALUE);
      program.uniforms = new Map();
      program.types = new Map();
      program.values = new Map();
      program.captured = { varyings: [], mode: INTERLEAVED_ATTRIBS };
      program.blocks = [];
      const vertex = program.shaders.find(s => s.type === VERTEX_SHADER);
      const fragment = program.shaders.find(s => s.type === FRAGMENT_SHADER);
      if (!vertex?.compiled || !fragment?.compiled) {
        [program.linked, program.log] = [false, 'ERROR: a stage is missing or did not compile'];
        return;
      }
      const [linked, out] = glslang(['-l', '-q'], [['p.vert', vertex.source], ['p.frag', fragment.source]]);
      [program.linked, program.log] = [linked, linked ? '' : out];
      if (!linked) return;
      // As WebGL's link: each captured name is a built-in or an output the
      // vertex shader writes, or an element of an output array, and none
      // repeats. (Component limits are left to the guest driver's linker.)
      const unknown = program.feedback.varyings.find((name, i, all) => {
        if (all.indexOf(name) !== i) return true;
        if (name === 'gl_Position' || name === 'gl_PointSize') return !new RegExp(`\\b${name}\\s*=`).test(vertex.source);
        const m = /^(\w+)(?:\[(\d+)\])?$/.exec(name);
        if (!m) return true;
        const declared = new RegExp(`\\bout\\s+(?:\\w+\\s+)*${m[1]}(?:\\[(\\d+)\\])?\\s*;`).exec(vertex.source);
        if (!declared) return true;
        return m[2] !== undefined && (declared[1] === undefined || Number(m[2]) >= Number(declared[1]));
      });
      if (unknown !== undefined) {
        [program.linked, program.log] = [false, `ERROR: transform feedback varying ${unknown} is not a vertex output`];
        return;
      }
      program.captured = { varyings: [...program.feedback.varyings], mode: program.feedback.mode };
      // The executable keeps its sources once the shaders are detached.
      program.executable = { vertex: vertex.source, fragment: fragment.source };
      // "Uniform reflection:" lists each active uniform as
      // `name: offset -1, type 8b52, size N, ...` until a blank line.
      const section = out.split('Uniform reflection:')[1]?.split(/\n\s*\n/)[0] ?? '';
      for (const line of section.split('\n')) {
        const m = /^(\S+): .*\btype ([0-9a-f]+), size (\d+)/.exec(line.trim());
        if (m) {
          program.uniforms.set(m[1]!, Number(m[3]));
          program.types.set(m[1]!, parseInt(m[2]!, 16));
        }
      }
      // "Uniform block reflection:" lists each active block as
      // `name: offset -1, type ffffffff, size N, index I, ...`.
      const blocks = out.split('Uniform block reflection:')[1]?.split(/\n\s*\n/)[0] ?? '';
      for (const line of blocks.split('\n')) {
        const m = /^(\S+): .*\bsize (\d+), index (\d+)/.exec(line.trim());
        if (m) program.blocks[Number(m[3])] = { name: m[1]!, size: Number(m[2]), binding: 0 };
      }
    },
    getProgramParameter(program: DoubleProgram, pname: number): unknown {
      if (pname !== LINK_STATUS) throw new Error('kgpu WebGL 2 double models only LINK_STATUS');
      return program.linked;
    },
    getProgramInfoLog: (program: DoubleProgram): string => program.log,
    deleteProgram(program: DoubleProgram | null) {
      if (!program) return;
      // A program in use is deleted when no longer in use (WebGL 2 follows
      // ES 3.0 §2.12.3): it stays installed until useProgram changes it.
      program.deleted = true;
    },
    getUniformLocation(program: DoubleProgram, name: string): DoubleUniformLocation | null {
      if (!program.linked) { fail(INVALID_OPERATION); return null; }
      if (name.length > 1024) { fail(INVALID_VALUE); return null; }
      // `a[i]` names element i of an active array `a` (reflected as `a` or
      // `a[0]`); a bare array name is its element 0.
      const m = /^(.*)\[(\d+)\]$/.exec(name);
      const [base, index] = m ? [m[1]!, Number(m[2])] : [name, 0];
      const reflected = [name, base, `${base}[0]`].find(n => program.uniforms.has(n));
      const size = reflected === undefined ? undefined : program.uniforms.get(reflected);
      if (size === undefined || index >= size) return null;
      // A name with an index is an array element even when glslang
      // reflects its array by the bare name.
      const array = size > 1 || reflected!.endsWith('[0]') || m !== null;
      return { program, name, base: array ? base.replace(/\[0\]$/, '') : reflected!, index: array ? index : -1 };
    },
    /** WebGL's result types: a number or boolean for one component, a typed
     * array for several, and an array of booleans for a boolean vector. */
    getUniform(program: DoubleProgram, location: DoubleUniformLocation): unknown {
      const { base, index } = location;
      const type = program.types.get(base) ?? program.types.get(`${base}[0]`);
      const [cls, components] = UNIFORM_TYPES[type ?? 0] ?? ['?', 0];
      const values = program.values.get(index < 0 ? base : `${base}[${index}]`) ?? new Array<number>(components).fill(0);
      if (cls === 'b') return components === 1 ? values[0] !== 0 : values.map(v => v !== 0);
      if (components === 1) return values[0];
      if (cls === 'i') return Int32Array.from(values);
      if (cls === 'u') return Uint32Array.from(values);
      return Float32Array.from(values);
    },
    getUniformBlockIndex(program: DoubleProgram, name: string): number {
      if (!program.linked) { fail(INVALID_OPERATION); return INVALID_INDEX; }
      const index = program.blocks.findIndex(b => b.name === name);
      return index < 0 ? INVALID_INDEX : index;
    },
    uniformBlockBinding(program: DoubleProgram, index: number, binding: number) {
      if (!program.linked) return fail(INVALID_OPERATION);
      if (index >= program.blocks.length || binding < 0 || binding >= MAX_UNIFORM_BUFFER_BINDINGS) {
        return fail(INVALID_VALUE);
      }
      program.blocks[index]!.binding = binding;
    },
    /** bindBufferBase and bindBufferRange of TRANSFORM_FEEDBACK_BUFFER
     * (`bindPoint`: a base binding, `size` 0, is the whole store) or of
     * UNIFORM_BUFFER (`bindUniform`: a size of -1 is the whole store). */
    bindBufferBase(target: number, index: number, buffer: DoubleBuffer | null) {
      if (target === TRANSFORM_FEEDBACK_BUFFER) return bindPoint(target, index, buffer, 0, 0);
      return gl.bindUniform(target, index, buffer, 0, -1);
    },
    bindBufferRange(target: number, index: number, buffer: DoubleBuffer | null, offset: number, size: number) {
      if (target === TRANSFORM_FEEDBACK_BUFFER) {
        if (buffer && size <= 0) return fail(INVALID_VALUE);
        return bindPoint(target, index, buffer, offset, size);
      }
      return gl.bindUniform(target, index, buffer, offset, size);
    },
    /** A UNIFORM_BUFFER point: an other-data buffer (WebGL 2.0 §5.1), a
     * range at the offset alignment and never empty. */
    bindUniform(target: number, index: number, buffer: DoubleBuffer | null, offset: number, size: number) {
      if (target !== UNIFORM_BUFFER) throw new Error('kgpu WebGL 2 double models indexed binds of UNIFORM_BUFFER only');
      if (index < 0 || index >= MAX_UNIFORM_BUFFER_BINDINGS) return fail(INVALID_VALUE);
      if (buffer?.deleted) return fail(INVALID_OPERATION);
      if (buffer && size !== -1 && (offset < 0 || offset % UNIFORM_BUFFER_OFFSET_ALIGNMENT !== 0 || size <= 0)) {
        return fail(INVALID_VALUE);
      }
      // WebGL 2.0 §5.1: an element buffer binds nowhere else.
      if (buffer?.type === 'element') return fail(INVALID_OPERATION);
      if (buffer) buffer.type = 'other';
      uniformBuffers[index] = buffer ? { buffer, offset: size === -1 ? 0 : offset, size } : null;
      bufferBindings.set(UNIFORM_BUFFER, buffer);
    },
    /** What uniform buffer binding point `index` holds, for tests. */
    uniformBufferBinding: (index: number) => uniformBuffers[index] ?? null,
    ...uniformCalls(),
    useProgram(program: DoubleProgram | null) {
      if (program && (program.deleted || !program.linked)) return fail(INVALID_OPERATION);
      if (feedback) return fail(INVALID_OPERATION);
      currentProgram = program;
    },
    /** The program in use, for tests. */
    // Draw-time state (WebGL 2 over ES 3.0 §4.1): what the draw rules
    // below read is kept; the rest is accepted as WebGL accepts it.
    blendEquationSeparate(rgb: number, alpha: number) {
      if (![rgb, alpha].every(e => [0x8006, 0x800a, 0x800b, 0x8007, 0x8008].includes(e))) fail(INVALID_ENUM);
    },
    blendFuncSeparate(srcRgb: number, dstRgb: number, _srcAlpha: number, _dstAlpha: number) {
      // WebGL 1.0 §6.13, kept by WebGL 2: no constant color against a
      // constant alpha in the RGB pair.
      const mix = (a: number, b: number) => CONSTANT_COLOR.includes(a) && CONSTANT_ALPHA.includes(b);
      if (mix(srcRgb, dstRgb) || mix(dstRgb, srcRgb)) fail(INVALID_OPERATION);
    },
    blendColor(_r: number, _g: number, _b: number, _a: number) {},
    depthFunc(func: number) { depthFunc = func; },
    depthRange(near: number, far: number) {
      // WebGL 1.0 §6.12, kept by WebGL 2.
      if (near > far) return fail(INVALID_OPERATION);
      depthRange = [near, far];
    },
    stencilFuncSeparate(face: number, func: number, ref: number, mask: number) {
      for (const f of face === 0x0408 ? [FRONT, BACK] : [face]) stencilFunc[f] = [func, ref, mask >>> 0];
    },
    stencilOpSeparate(face: number, fail: number, zfail: number, zpass: number) {
      for (const f of face === 0x0408 ? [FRONT, BACK] : [face]) stencilKeeps[f] = [fail, zfail, zpass].every(op => op === 0x1e00);
    },
    stencilMask(mask: number) { stencilMask[FRONT] = stencilMask[BACK] = mask >>> 0; },
    cullFace(_mode: number) {},
    frontFace(_mode: number) {},
    polygonOffset(_factor: number, _units: number) {},
    sampleCoverage(_value: number, _invert: boolean) {},
    lineWidth(width: number) { if (!(width > 0)) fail(INVALID_VALUE); },
    drawArrays(mode: number, first: number, count: number) { gl.draw(mode, first, count, null, 0, 1); },
    drawElements(mode: number, count: number, type: number, offset: number) { gl.draw(mode, 0, count, type, offset, 1); },
    drawArraysInstanced(mode: number, first: number, count: number, instances: number) {
      gl.draw(mode, first, count, null, 0, instances);
    },
    drawElementsInstanced(mode: number, count: number, type: number, offset: number, instances: number) {
      gl.draw(mode, 0, count, type, offset, instances);
    },
    /** WebGL 2's draw-time refusals, then the draw (`rasterize`). Out-of-
     * range reads are refused, as WebGL 1.0 §6.6 specifies and ANGLE does
     * without robust access; the guest driver checks ranges first. */
    draw(mode: number, first: number, count: number, type: number | null, offset: number, instances: number) {
      if (!(mode >= 0 && mode <= 6)) return fail(INVALID_ENUM);
      if (first < 0 || count < 0 || instances < 0) return fail(INVALID_VALUE);
      const program = currentProgram;
      if (!program) return fail(INVALID_OPERATION);
      const fb = drawFramebuffer;
      if (!fb || gl.checkFramebufferStatus(DRAW_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      // WebGL 1.0 §6.10: one stencil reference and masks for both faces.
      if (fb.stencil) {
        const ref = (f: number) => Math.min(255, Math.max(0, stencilFunc[f]![1]!));
        if (ref(FRONT) !== ref(BACK) || (stencilFunc[FRONT]![2]! & 0xff) !== (stencilFunc[BACK]![2]! & 0xff)
          || (stencilMask[FRONT]! & 0xff) !== (stencilMask[BACK]! & 0xff)) return fail(INVALID_OPERATION);
      }
      // ES 3.0.6 §2.12.7 as WebGL 2 enforces it: every active block reads
      // a buffer whose range holds the block's data.
      for (const block of program.blocks) {
        const bound = uniformBuffers[block.binding];
        if (!bound) return fail(INVALID_OPERATION);
        const stored = bound.buffer.data.length;
        const size = bound.size === -1 ? stored : Math.min(bound.size, stored - bound.offset);
        if (size < block.size) return fail(INVALID_OPERATION);
      }
      let vertices = first + count;
      if (type !== null) {
        const size = INDEX_SIZES[type];
        if (size === undefined) return fail(INVALID_ENUM);
        const element = vertexArray.element;
        if (!element || offset % size !== 0 || offset + count * size > element.data.length) return fail(INVALID_OPERATION);
        const view = new DataView(element.data.buffer, element.data.byteOffset);
        vertices = 0;
        for (let i = 0; i < count; i++) {
          const at = offset + i * size;
          const index = size === 1 ? view.getUint8(at) : size === 2 ? view.getUint16(at, true) : view.getUint32(at, true);
          vertices = Math.max(vertices, index + 1);
        }
      }
      // Every enabled array has a buffer covering the elements read: the
      // vertices, or ceil(instances / divisor) for an instanced array.
      for (const a of vertexArray.attribs) {
        if (!a.enabled) continue;
        if (!a.buffer) return fail(INVALID_OPERATION);
        const element = a.size * attribUnit(a);
        const stride = a.stride || element;
        const read = count === 0 || instances === 0 ? 0 : a.divisor === 0 ? vertices : Math.ceil(instances / a.divisor);
        if (read > 0 && a.offset + (read - 1) * stride + element > a.buffer.data.length) {
          return fail(INVALID_OPERATION);
        }
      }
      // A texture an active sampler reads may not be the color image drawn
      // to (WebGL 2.0 §5.?? feedback loops), and must hold what the
      // sampler reads.
      const textures = new Map<string, DoubleTexture | null>();
      const samplers = new Map<string, DoubleSampler | null>();
      for (const [name, t] of program.types) {
        const sampler = SAMPLER_TYPES[t];
        if (!sampler) continue;
        const unit = program.values.get(name)?.[0] ?? 0;
        samplers.set(name, samplerBindings.get(unit) ?? null);
        const texture = textureBindings.get(unit * 0x10000 + sampler[0]) ?? null;
        if (texture && isImageRef(fb.color) && fb.color.texture === texture) return fail(INVALID_OPERATION);
        if (texture && sampledKind(texture) !== sampler[1]) return fail(INVALID_OPERATION);
        textures.set(name, texture);
      }
      if (feedback) {
        if (type !== null || mode !== feedback.mode) return fail(INVALID_OPERATION);
        if (!gl.capture(program, mode, first, count, instances)) return;
      }
      const before = samplesPassed;
      const rasterized = !rasterizerDiscard && gl.rasterize(program, mode, first, count, type, offset, fb, textures,
        instances);
      if (activeQueries.size > 0) {
        // A draw the double checks but does not rasterize may or may not
        // pass samples; it cannot answer a query around one.
        if (!rasterized && !rasterizerDiscard) throw new Error('kgpu WebGL 2 double: a query spans a draw it cannot rasterize');
        if (samplesPassed > before) for (const query of activeQueries.values()) query.passed = true;
      }
      draws.push({ mode, first, count, type, offset, instances, program, rasterized, textures, samplers });
    },
    /** Writes the pixels of a TRIANGLES draw whose program the double can
     * evaluate, and answers whether it did: a vertex shader that sets
     * gl_Position from one vec4 input, and a fragment shader that writes
     * one vec4 uniform, one vec4 varying the vertex shader copies from
     * a vec4 input, interpolated, or `texture(<sampler2D>, vec2(...))`,
     * which reads texel (0, 0) of level 0 of an image of bytes, packed
     * shorts or half floats ((0, 0, 0, 1) for no texture). Only the scissor test, a stencil
     * test that keeps the stencil, the depth test and the color and depth masks apply; with
     * blending, a stencil operation other than KEEP or culling enabled, or
     * any other program, the draw is checked and recorded but writes no
     * pixels. The executor's read of depth and stencil is the exception:
     * its stencil draws pass the test and add as it sets them. So is its
     * upload of depth and stencil, whose draws write the depth and replace
     * the stencil of each pixel of the scissor box. A pixel is written when its center is inside the triangle
     * or on an edge. Each instance draws in turn, an array with a divisor
     * reading element floor(instance / divisor). */
    rasterize(program: DoubleProgram, mode: number, first: number, count: number, type: number | null, offset: number,
      fb: Framebuffer, textures: Map<string, DoubleTexture | null> = new Map(), instances = 1): boolean {
      const vs = program.executable?.vertex ?? '';
      const fs = program.executable?.fragment ?? '';
      // The executor's read of depth and stencil for a checkpoint
      // (crates/gpu-executor/src/webgl/copies.rs `depth_stencil_read`):
      // each pixel takes the bytes of the depth of its texel, or adds one
      // bit where the stencil test finds that bit set.
      if (mode === 4 && fs.includes('floatBitsToUint(texelFetch(uDepth')) {
        const target = gl.colorTarget(fb), bit = program.values.get('uBit')?.[0] ?? 0;
        if (!target || target.float) return false;
        const pixels = (write: (i: number, x: number, y: number) => void) => {
          for (let y = 0; y < target.height; y++) for (let x = 0; x < target.width; x++) write(y * target.width + x, x, y);
        };
        if (bit < 0) {
          const sampled = textures.get('uDepth');
          const image = sampled?.images.get(`${TEXTURE_2D}:${sampled.params.get(TEXTURE_BASE_LEVEL) ?? 0}`);
          const depth = image && depthTexels(image, 'depth');
          if (!depth || [BLEND, DEPTH_TEST, STENCIL_TEST].some(c => caps.has(c))) return false;
          pixels((i, x, y) => {
            target.set(x, y, Array.from(new Uint8Array(new Float32Array([depth.get(i)]).buffer)), colorMask);
          });
          return true;
        }
        const stencil = gl.values(fb.stencil, 'stencil'), [func, ref, mask] = stencilFunc[FRONT]!;
        const tested = caps.has(BLEND) && caps.has(STENCIL_TEST) && !caps.has(DEPTH_TEST) && func === 0x0202;
        if (!stencil || !tested) return false;
        pixels((i, x, y) => {
          if ((stencil.get(i) & mask!) !== (ref! & mask!)) return;
          target.set(x, y, target.get(x, y).map(v => Math.min(255, v + (1 << bit))), colorMask);
        });
        return true;
      }
      // The executor's upload of depth and stencil
      // (crates/gpu-executor/src/webgl/copies.rs `depth_stencil_drawn`):
      // each pixel of the scissor box takes the depth of its texel, or, in
      // the draw of a bit, the stencil reference through the writemask
      // where its texel has that bit.
      if (mode === 4 && fs.includes('gl_FragDepth = texelFetch(uDepth, p, 0).r')) {
        const bit = program.values.get('uBit')?.[0] ?? 0, [ox, oy] = program.values.get('uOrigin') ?? [0, 0];
        const size = gl.imageOf((fb.color ?? fb.depth ?? fb.stencil)!, 'color');
        const texels = (name: string) => textures.get(name)?.images.get(`${TEXTURE_2D}:0`);
        const box = (image: DoubleImage, write: (pixel: number, texel: number) => void) => {
          for (let y = scissor[1]; y < scissor[1] + scissor[3]; y++) for (let x = scissor[0]; x < scissor[0] + scissor[2]; x++) {
            const [tx, ty] = [x - ox!, y - oy!];
            if (x < size.width && y < size.height && tx < image.width && ty < image.height) write(y * size.width + x, ty * image.width + tx);
          }
        };
        if (bit < 0) {
          const depth = gl.values(fb.depth, 'depth'), image = texels('uDepth');
          const written = scissorTest && caps.has(DEPTH_TEST) && !caps.has(STENCIL_TEST) && depthFunc === 0x0207 && depthMask;
          if (!depth || !image || !written) return false;
          const floats = new Float32Array(image.data.slice().buffer);
          box(image, (pixel, texel) => depth.set(pixel, floats[texel]!));
          return true;
        }
        const stencil = gl.values(fb.stencil, 'stencil'), image = texels('uStencil');
        const [func, ref] = stencilFunc[FRONT]!, mask = stencilMask[FRONT]! & 0xff;
        const replaced = scissorTest && caps.has(STENCIL_TEST) && !caps.has(DEPTH_TEST) && func === 0x0207 && !stencilKeeps[FRONT];
        if (!stencil || !image || !replaced) return false;
        box(image, (pixel, texel) => {
          if (image.data[texel]! & (1 << bit)) stencil.set(pixel, (stencil.get(pixel) & ~mask) | (ref! & mask));
        });
        return true;
      }
      const writesStencil = caps.has(STENCIL_TEST) && !(stencilKeeps[FRONT] && stencilKeeps[BACK]);
      if (mode !== 4 || writesStencil || [BLEND, CULL_FACE].some(c => caps.has(c))) return false;
      // The executor's copy of a level of a 2D texture
      // (crates/gpu-executor/src/webgl/copies.rs `level_by_draw`): each
      // pixel takes the texel at its position in the base level.
      if (fs.includes('texelFetch(uFlat, ivec2(gl_FragCoord.xy), 0)') && (program.values.get('uFace')?.[0] ?? 0) < 0) {
        const flat = textures.get('uFlat'), target = gl.colorTarget(fb);
        const image = flat?.images.get(`${TEXTURE_2D}:${flat.params.get(TEXTURE_BASE_LEVEL) ?? 0}`);
        if (!image || !target || target.float || image.type === HALF_FLOAT) return false;
        const bpp = PIXEL_FORMATS[`${image.format}/${image.type}`]!;
        for (let y = 0; y < image.height; y++) for (let x = 0; x < image.width; x++) {
          const at = (y * image.width + x) * bpp;
          target.set(x, y, unpackPixel(image.data.subarray(at, at + bpp), image.format, image.type), colorMask);
        }
        return true;
      }
      const input = (name: string) => vs.match(new RegExp(`layout\\(location=(\\d+)\\) in highp vec4 ${name};`));
      const position = vs.match(/\(gl_Position = (\w+)\);/);
      const sampler = fs.match(/\(_gFragColor = texture\((\w+), vec2\([^)]*\)\)\);/);
      const out = sampler ? ['', ''] : fs.match(/\(_gFragColor = (\w+)\);/);
      if (!position || !out || !input(position[1]!)) return false;
      const fetch = (location: number, vertex: number, instance: number): number[] => {
        const a = vertexArray.attribs[location]!;
        if (!a.enabled) return current[location]!.slice();
        if (a.divisor !== 0) vertex = Math.floor(instance / a.divisor);
        const unit = attribUnit(a), stride = a.stride || a.size * unit;
        const view = new DataView(a.buffer!.data.buffer, a.buffer!.data.byteOffset);
        const v = [0, 0, 0, 1];
        for (let c = 0; c < a.size; c++) {
          const at = a.offset + vertex * stride + c * unit;
          if (a.type === 0x1406) v[c] = view.getFloat32(at, true);
          else if (a.type === UNSIGNED_BYTE) v[c] = a.normalized ? view.getUint8(at) / 255 : view.getUint8(at);
          else throw new Error('kgpu WebGL 2 double rasterizes only FLOAT and UNSIGNED_BYTE arrays');
        }
        return v;
      };
      const positionAt = Number(input(position[1]!)![1]);
      let colorAt: number | null = null, uniform: number[] | null = null;
      if (sampler) {
        const image = textures.get(sampler[1]!)?.images.get(`${TEXTURE_2D}:0`);
        const texel = image?.data.subarray(0, PIXEL_FORMATS[`${image.format}/${image.type}`]);
        uniform = !image || !texel ? [0, 0, 0, 1]
          : image.type === HALF_FLOAT ? unpackHalf(texel, image.format)
          : unpackPixel(texel, image.format, image.type).map(b => b / 255);
      } else if (fs.match(new RegExp(`uniform (?:highp|mediump|lowp) vec4 ${out[1]};`))) {
        uniform = program.values.get(out[1]!) ?? [0, 0, 0, 0];
      } else {
        const copy = vs.match(new RegExp(`\\(${out[1]} = (\\w+)\\);`));
        if (!copy || !input(copy[1]!)) return false;
        colorAt = Number(input(copy[1]!)![1]);
      }
      const element = vertexArray.element;
      const index = (i: number) => {
        if (type === null) return first + i;
        const view = new DataView(element!.data.buffer, element!.data.byteOffset);
        const at = offset + i * INDEX_SIZES[type]!;
        return type === UNSIGNED_BYTE ? view.getUint8(at) : view.getUint16(at, true);
      };
      const color = gl.colorTarget(fb);
      // Floating-point targets are checked and recorded, not rasterized.
      if (!color || color.float) return false;
      const [vx, vy, vw, vh] = viewportBox;
      const tested = caps.has(DEPTH_TEST) ? gl.values(fb.depth, 'depth') : null;
      const compares = (func: number, a: number, b: number) =>
        [false, a < b, a === b, a <= b, a > b, a !== b, a >= b, true][func - 0x0200]!;
      const stencilled = caps.has(STENCIL_TEST) ? gl.values(fb.stencil, 'stencil') : null;
      const [stencilCompare, stencilRef, stencilValueMask] = stencilFunc[FRONT]!;
      for (let instance = 0; instance < instances; instance++) for (let t = 0; t + 2 < count; t += 3) {
        const verts = [0, 1, 2].map(k => {
          const v = index(t + k), p = fetch(positionAt, v, instance);
          return { x: vx + (p[0]! / p[3]! + 1) * vw / 2, y: vy + (p[1]! / p[3]! + 1) * vh / 2,
            z: depthRange[0]! + (p[2]! / p[3]! + 1) * (depthRange[1]! - depthRange[0]!) / 2,
            c: uniform ?? fetch(colorAt!, v, instance) };
        });
        const [a, b, c] = verts as [typeof verts[0], typeof verts[0], typeof verts[0]];
        const area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
        if (area === 0) continue;
        for (let y = 0; y < color.height; y++) for (let x = 0; x < color.width; x++) {
          if (scissorTest && !(x >= scissor[0] && x < scissor[0] + scissor[2] && y >= scissor[1] && y < scissor[1] + scissor[3])) continue;
          const px = x + 0.5, py = y + 0.5;
          const w0 = ((b.x - px) * (c.y - py) - (b.y - py) * (c.x - px)) / area;
          const w1 = ((c.x - px) * (a.y - py) - (c.y - py) * (a.x - px)) / area;
          const w2 = 1 - w0 - w1;
          if (w0 < 0 || w1 < 0 || w2 < 0) continue;
          // A framebuffer with no stencil or depth buffer passes every
          // fragment.
          const held = stencilled?.get(y * color.width + x) ?? 0;
          if (stencilled && !compares(stencilCompare!, stencilRef! & stencilValueMask!, held & stencilValueMask!)) continue;
          if (tested) {
            const z = Math.fround(w0 * a.z + w1 * b.z + w2 * c.z);
            if (!compares(depthFunc, z, tested.get(y * color.width + x))) continue;
            if (depthMask) tested.set(y * color.width + x, z);
          }
          const rgba = [0, 1, 2, 3].map(k => unorm(w0 * a.c[k]! + w1 * b.c[k]! + w2 * c.c[k]!));
          samplesPassed++;
          color.set(x, y, rgba, colorMask);
        }
      }
      return true;
    },
    draws: (): DoubleDraw[] => draws,
    currentProgram: (): DoubleProgram | null => currentProgram,
    getError(): number { const e = error; error = NO_ERROR; return e; },
    isContextLost: (): boolean => lost,
    fenceSync(condition: number, flags: number) {
      if (lost) return null;
      if (condition !== SYNC_GPU_COMMANDS_COMPLETE) { fail(INVALID_ENUM); return null; }
      if (flags !== 0) { fail(INVALID_VALUE); return null; }
      const sync = { signaled: false, flushed: false, due: false };
      syncs.add(sync);
      setTimeout(() => { sync.due = true; sync.signaled = sync.flushed; }, fenceHoldMs);
      return sync;
    },
    flush() {
      for (const sync of syncs) { sync.flushed = true; sync.signaled = sync.due; }
    },
    getSyncParameter(sync: { signaled: boolean }, pname: number) {
      if (lost) return null;
      if (!syncs.has(sync)) { fail(INVALID_OPERATION); return null; }
      if (pname !== SYNC_STATUS) { fail(INVALID_ENUM); return null; }
      return sync.signaled ? SIGNALED : UNSIGNALED;
    },
    deleteSync(sync: { signaled: boolean; flushed: boolean; due: boolean }) {
      if (!lost && sync !== null) syncs.delete(sync);
    },
    createQuery(): DoubleQuery | null {
      if (lost) return null;
      return { target: null, passed: false, available: false, deleted: false };
    },
    /** ES 3.0.6 §2.14: one active query per target, a query of one target
     * only, and none active twice. */
    beginQuery(target: number, query: DoubleQuery) {
      if (target !== ANY_SAMPLES_PASSED && target !== ANY_SAMPLES_PASSED_CONSERVATIVE) return fail(INVALID_ENUM);
      if (query.deleted || activeQueries.has(target)) return fail(INVALID_OPERATION);
      if ((query.target !== null && query.target !== target) || [...activeQueries.values()].includes(query)) {
        return fail(INVALID_OPERATION);
      }
      query.target = target;
      query.passed = false;
      query.available = false;
      activeQueries.set(target, query);
    },
    endQuery(target: number) {
      const query = activeQueries.get(target);
      if (!query) return fail(INVALID_OPERATION);
      activeQueries.delete(target);
      setTimeout(() => { query.available = true; }, fenceHoldMs);
    },
    getQueryParameter(query: DoubleQuery, pname: number): boolean | number | null {
      if (lost) return null;
      if (query.deleted || [...activeQueries.values()].includes(query)) { fail(INVALID_OPERATION); return null; }
      if (pname === QUERY_RESULT_AVAILABLE) return query.available;
      if (pname !== QUERY_RESULT) { fail(INVALID_ENUM); return null; }
      // WebGL 2 would answer a result it does not have yet (stale, or after
      // a stall); the backend asks only once it is available.
      if (!query.available) throw new Error('kgpu WebGL 2 double: a query result read before it is available');
      return query.passed ? 1 : 0;
    },
    deleteQuery(query: DoubleQuery | null) {
      if (lost || !query) return;
      for (const [target, active] of activeQueries) if (active === query) activeQueries.delete(target);
      query.deleted = true;
    },
  };
  /** Calls `refuseNext` named: the next call of each fails with
   * INVALID_OPERATION and has no effect, as WebGL refuses a call. */
  const refusing = new Set<string>();
  /** Every call made through the context, by name (`callLog`). */
  const log: string[] = [];
  const control = {
    refuseNext(name: string) { refusing.add(name); },
    callLog: (): string[] => log,
    /** Every buffer created, in creation order, as GL holds it. */
    buffers: (): DoubleBuffer[] => createdBuffers,
    /** What GL holds bound now, at every binding point the backend uses:
     * the program, the vertex array object (null for the default one),
     * each buffer target, the default object's and every created object's
     * element binding (in creation order), each unit's textures, the
     * framebuffers, the renderbuffer and the active unit. */
    bindings: () => ({
      program: currentProgram,
      vertexArray: vertexArray === defaultVertexArray ? null : vertexArray,
      buffers: [...bufferBindings].filter(([, b]) => b !== null),
      defaultElement: defaultVertexArray.element,
      elements: vertexArrays.map(v => (v.deleted ? null : v.element)),
      textures: [...textureBindings].filter(([, t]) => t !== null),
      drawFramebuffer, readFramebuffer, renderbuffer, activeUnit,
    }),
  };
  /** `?trace=`: each clear of the color buffer (its color, as stored)
   * and each draw (the textures its program samples), naming the color
   * image drawn into by object number: a test can tell which storage a
   * client rendered and which draw sampled it. */
  const traceDraw = (key: string, args: unknown[]): void => {
    const color = drawFramebuffer?.color ?? null;
    const target = traceId(isImageRef(color) ? color.texture : color);
    if (key === 'clear') {
      if ((args[0] as number) & COLOR_BUFFER_BIT) {
        tracePost({ call: 'clear', target, color: clear.map(unorm) });
      }
      return;
    }
    const sampled: (number | null)[] = [];
    for (const [name, t] of currentProgram?.types ?? []) {
      if (t !== 0x8b5e) continue;
      const unit = currentProgram!.values.get(name)?.[0] ?? 0;
      sampled.push(traceId(textureBindings.get(unit * 0x10000 + TEXTURE_2D) ?? null));
    }
    tracePost({ call: 'draw', target, sampled });
  };
  const strict = new Proxy(gl, {
    get(target, key) {
      if (typeof key === 'string' && key in control) return control[key as keyof typeof control];
      if (typeof key === 'string' && !(key in target)) throw new Error(`kgpu WebGL 2 double does not model ${key}`);
      const value = Reflect.get(target, key);
      if (typeof key !== 'string' || typeof value !== 'function') return value;
      return (...args: unknown[]) => {
        log.push(key);
        if (refusing.delete(key)) return fail(INVALID_OPERATION);
        if (uploadTrace && (key === 'texImage2D' || key === 'texSubImage2D')) traceUpload(key, args);
        if (uploadTrace && key === 'bindTexture') tracedBound = traceId(args[1]);
        if (uploadTrace && key === 'renderbufferStorageMultisample') {
          tracePost({ call: key, samples: args[1], format: args[2], width: args[3], height: args[4] });
        }
        if (uploadTrace && key === 'blitFramebuffer') tracePost({ call: key, mask: args[8] });
        if (uploadTrace && key.startsWith('delete') && TRACED_OBJECTS.has(key)) {
          tracePost({ call: key, id: traceId(args[0]) });
        }
        const result = (value as (...a: unknown[]) => unknown).apply(target, args);
        if (uploadTrace && key.startsWith('create') && TRACED_OBJECTS.has(key)) {
          tracePost({ call: key, id: traceId(result) });
        }
        if (uploadTrace && (key === 'clear' || key === 'drawArrays' || key === 'drawElements')) traceDraw(key, args);
        return result;
      };
    },
  });
  // A test can lose the context the way a browser does.
  canvas.addEventListener('kgpu-test-lose', () => { lost = true; canvas.dispatchEvent(new Event('webglcontextlost')); });
  return { gl: strict, canvas };
}
