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
// blits color, unscaled, between framebuffers. Firefox 155, Chromium 153
// and WebKit accept such copies; the double is strict so the driver never
// relies on that. And it models buffers:
// stores, usages, sub-data bounds and WebGL 2's buffer type (WebGL 2.0
// §5.1): the first bind of an undefined-type buffer fixes it, to element
// data at ELEMENT_ARRAY_BUFFER and to other data at any other target,
// COPY_READ_BUFFER and COPY_WRITE_BUFFER included; an element buffer may
// still bind to the copy targets, and an other-data buffer never to
// ELEMENT_ARRAY_BUFFER. getBufferSubData reads a bound store within its
// size. Vertex array objects hold the ELEMENT_ARRAY_BUFFER binding and
// sixteen arrays, as ES 3.0 makes them (a default one when none is bound);
// vertexAttribPointer takes the ARRAY_BUFFER binding with WebGL's rules
// (WebGL 1.0 "Fixed point support", "Vertex Attribute Data Stride", "Buffer
// Offset and Stride Requirements", and a nonzero offset needing a buffer);
// generic attribute current values are context state. And it models
// shaders and programs, judged by glslang rather than accepted blindly: a
// stage compiles only as GLSL ES 3.00 that glslangValidator accepts, with
// WebGL's identifier rules on top (no webgl_/_webgl_ names, none past 1024
// characters); a program links only if glslangValidator links its two
// stages; getUniformLocation answers for the uniforms glslang's reflection
// finds active, and null for the rest, as WebGL does for inactive names;
// the uniform* calls follow WebGL's rules for the reflected types and
// record each element's value (`DoubleProgram.values`).
// The guest driver's GLSL ES 3.00 emitter is the code under test here, so a
// double that accepted any source would prove nothing. Known gaps, where
// glslang accepts what ANGLE's WebGL validation refuses and only a browser
// judges: structures nested more than 4 levels deep, WebGL's rules on the
// operands of the sequence (,) and selection (?:) operators, and a
// fragment input that no vertex output feeds.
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

const READ_FRAMEBUFFER = 0x8ca8, DRAW_FRAMEBUFFER = 0x8ca9, NEAREST = 0x2600;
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
const ALPHA = 0x1906, RGB = 0x1907, LUMINANCE = 0x1909, LUMINANCE_ALPHA = 0x190a;
const US_565 = 0x8363, US_4444 = 0x8033, US_5551 = 0x8034;
/** WebGL 2's HALF_FLOAT, sized RGBA16F, and FLOAT (readPixels of a
 * floating-point color buffer). Half-float images and RGBA16F
 * renderbuffers are floating point: WebGL 2 renders to them only once
 * EXT_color_buffer_float is enabled (`getExtension`), reads them only as
 * RGBA/FLOAT, and neither clamps a clear nor converts their values. */
const HALF_FLOAT = 0x140b, RGBA16F = 0x881a, FLOAT = 0x1406;
const ARRAY_BUFFER = 0x8892, ELEMENT_ARRAY_BUFFER = 0x8893, COPY_READ_BUFFER = 0x8f36, COPY_WRITE_BUFFER = 0x8f37;
const USAGES = [0x88e0, 0x88e4, 0x88e8];
/** WebGL's vertexAttribPointer types that GLES 2.0 has: type -> bytes. */
const ATTRIB_TYPE_SIZES: Record<number, number> = { 0x1400: 1, 0x1401: 1, 0x1402: 2, 0x1403: 2, 0x1406: 4 };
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
 * in (host/src/kgpu/webgl2-backend.ts `ownTexture`: a CPU scanout plane,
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
/** Whether `pixels` is the typed array WebGL 2 takes for `type`. */
function typedFor(pixels: ArrayBufferView, type: number): boolean {
  if (type === UNSIGNED_BYTE) return pixels instanceof Uint8Array;
  if (type === 0x1405) return pixels instanceof Uint32Array;
  return pixels instanceof Uint16Array;
}
/** Sampler level-of-detail clamps (ES 3.0 Table 3.24), floats. */
const TEXTURE_MIN_LOD = 0x813a, TEXTURE_MAX_LOD = 0x813b;
const PARAM_VALUES: Record<number, number[]> = {
  0x2801: [0x2600, 0x2601, 0x2700, 0x2701, 0x2702, 0x2703], // MIN_FILTER
  0x2800: [0x2600, 0x2601], // MAG_FILTER
  0x2802: [0x2901, 0x812f, 0x8370], // WRAP_S
  0x2803: [0x2901, 0x812f, 0x8370], // WRAP_T
};

/** One texture image: its size, format, type and bytes in tight rows. */
export interface DoubleImage {
  width: number; height: number; format: number; type: number; data: Uint8Array;
  /** The sized internal format it was specified with (RGBA16F), if any. */
  sized?: number;
}
/** A texture: its target once bound, `${face}:${level}` images, params. */
export interface DoubleTexture {
  target: number; images: Map<string, DoubleImage>; params: Map<number, number>; deleted: boolean;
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
  deleted: boolean;
}
/** A location: the program, the reflected uniform it names, and the
 * array element. */
export interface DoubleUniformLocation { program: DoubleProgram; name: string; base: string; index: number }
const VERTEX_SHADER = 0x8b31, FRAGMENT_SHADER = 0x8b30, COMPILE_STATUS = 0x8b81, LINK_STATUS = 0x8b82;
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

/** WebGL 2's uniform* calls: kind ('f' float, 'i' int, 'm' matrix) and
 * components per element. */
const UNIFORM_FUNCTIONS: [string, 'f' | 'i' | 'm', number][] = [
  ['uniform1fv', 'f', 1], ['uniform2fv', 'f', 2], ['uniform3fv', 'f', 3], ['uniform4fv', 'f', 4],
  ['uniform1iv', 'i', 1], ['uniform2iv', 'i', 2], ['uniform3iv', 'i', 3], ['uniform4iv', 'i', 4],
  ['uniformMatrix2fv', 'm', 4], ['uniformMatrix3fv', 'm', 9], ['uniformMatrix4fv', 'm', 16],
];
/** GL uniform type -> [class, components]. */
const UNIFORM_TYPES: Record<number, ['f' | 'i' | 'b' | 'm' | 's', number]> = {
  0x1406: ['f', 1], 0x8b50: ['f', 2], 0x8b51: ['f', 3], 0x8b52: ['f', 4],
  0x1404: ['i', 1], 0x8b53: ['i', 2], 0x8b54: ['i', 3], 0x8b55: ['i', 4],
  0x8b56: ['b', 1], 0x8b57: ['b', 2], 0x8b58: ['b', 3], 0x8b59: ['b', 4],
  0x8b5a: ['m', 4], 0x8b5b: ['m', 9], 0x8b5c: ['m', 16], 0x8b5e: ['s', 1], 0x8b60: ['s', 1],
};
const MAX_COMBINED_TEXTURE_IMAGE_UNITS = 32;

/** A draw the double accepted: its call, the program, and whether it
 * rasterized (`rasterize` documents which draws do). */
export interface DoubleDraw {
  mode: number; first: number; count: number; type: number | null; offset: number;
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
    ({ enabled: false, buffer: null, size: 4, type: 0x1406, normalized: false, stride: 0, offset: 0 })),
});

/** A renderbuffer: RGBA8 `pixels` (quantized to the format's bits), or
 * `depth` and `stencil` values as its format has them, once it has storage. */
export interface DoubleRenderbuffer {
  width: number; height: number; format: number;
  pixels: Uint8Array | null; depth: Float32Array | null; stencil: Uint8Array | null; deleted: boolean;
  /** RGBA16F: four float components a pixel, kept as halves round. */
  floats?: Float32Array | null;
}
type Renderbuffer = DoubleRenderbuffer;
/** A texture image attached: `level` of `face`. */
interface TextureImageRef { texture: DoubleTexture; face: number; level: number }
type Attached = Renderbuffer | TextureImageRef;
interface Framebuffer { color: Attached | null; depth: Attached | null; stencil: Attached | null; deleted: boolean }
const isImageRef = (a: Attached | null): a is TextureImageRef => !!a && 'texture' in a;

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

const RENDERABLE_TEXTURE = new Set([`${RGBA}/${UNSIGNED_BYTE}`, `${RGB}/${UNSIGNED_BYTE}`, `${RGBA}/${US_4444}`,
  `${RGBA}/${US_5551}`, `${RGB}/${US_565}`]);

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
// renderbuffer creation and deletion (by object number), each clear and
// draw (by the object drawn into), and the GPU worker's records and
// completions (below), each with the double's clock (`at`), on the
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
  let currentProgram: DoubleProgram | null = null;
  let unpackAlignment = 4;
  /** Each unit's bindings, keyed `unit * 0x10000 + target`. */
  const textureBindings = new Map<number, DoubleTexture | null>();
  const samplerBindings = new Map<number, DoubleSampler | null>();
  let activeUnit = 0;
  const unitKey = (target: number) => activeUnit * 0x10000 + target;
  const bufferBindings = new Map<number, DoubleBuffer | null>();
  const defaultVertexArray = newVertexArray();
  let vertexArray = defaultVertexArray;
  /** Every buffer created, in creation order. */
  const createdBuffers: DoubleBuffer[] = [];
  /** Every vertex array object created, in creation order. */
  const vertexArrays: DoubleVertexArray[] = [];
  const current = Array.from({ length: MAX_VERTEX_ATTRIBS }, () => [0, 0, 0, 1]);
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
  const uniformCalls = () => Object.fromEntries(UNIFORM_FUNCTIONS.map(([fn, kind, n]) => [fn,
    (location: DoubleUniformLocation | null, ...rest: unknown[]) => {
      if (kind === 'm' && rest[0] !== false) throw new Error('kgpu WebGL 2 double models only untransposed matrices');
      const data = rest[rest.length - 1] as Float32Array | Int32Array;
      if (location === null) return;
      const { program, base, index } = location;
      if (program !== currentProgram) return fail(INVALID_OPERATION);
      const type = program.types.get(base) ?? program.types.get(`${base}[0]`);
      const [cls, components] = UNIFORM_TYPES[type ?? 0] ?? ['?', 0];
      const matches = kind === 'f' ? (cls === 'f' || cls === 'b') && components === n
        : kind === 'i' ? ((cls === 'i' || cls === 'b') && components === n) || (cls === 's' && n === 1)
        : cls === 'm' && components === n;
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
        RGBA16F];
      if (!formats.includes(format)) return fail(INVALID_ENUM);
      if (width < 0 || height < 0) return fail(INVALID_VALUE);
      renderbuffer.width = width; renderbuffer.height = height; renderbuffer.format = format;
      renderbuffer.pixels = renderbuffer.depth = renderbuffer.stencil = renderbuffer.floats = null;
      if (format === RGBA16F) renderbuffer.floats = new Float32Array(width * height * 4);
      if (COLOR_BITS[format]) renderbuffer.pixels = new Uint8Array(width * height * 4);
      if ([DEPTH_COMPONENT24, DEPTH24_STENCIL8, DEPTH_COMPONENT16].includes(format)) renderbuffer.depth = new Float32Array(width * height);
      if (format === DEPTH24_STENCIL8 || format === STENCIL_INDEX8) renderbuffer.stencil = new Uint8Array(width * height);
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
        // EXT_color_buffer_float.
        const renderable = RENDERABLE_TEXTURE.has(`${image.format}/${image.type}`)
          || (image.type === HALF_FLOAT && image.sized === RGBA16F && colorBufferFloat);
        return { width: image.width, height: image.height, ok: point === 'color' && renderable };
      }
      const ok = point === 'color' ? !!a.pixels || (!!a.floats && colorBufferFloat) : point === 'depth' ? !!a.depth : !!a.stencil;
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
      if (framebuffer.depth && framebuffer.stencil && framebuffer.depth !== framebuffer.stencil) return FRAMEBUFFER_UNSUPPORTED;
      return FRAMEBUFFER_COMPLETE;
    },
    /** A framebuffer's color buffer (the read framebuffer's by default),
     * read and written as RGBA8. */
    colorTarget(fb: Framebuffer | null = readFramebuffer): { width: number; height: number; float?: boolean; get(x: number, y: number): number[]; set(x: number, y: number, rgba: number[], mask: boolean[]): void } | null {
      const color = fb?.color;
      if (!color) return null;
      if (isImageRef(color)) {
        const image = color.texture.images.get(`${color.face}:${color.level}`);
        if (!image) return null;
        const bpp = PIXEL_FORMATS[`${image.format}/${image.type}`]!;
        if (image.type === HALF_FLOAT) {
          // Floating point: values in and out, as floats.
          const at = (x: number, y: number) => (y * image.width + x) * bpp;
          const get = (x: number, y: number) => unpackHalf(image.data.subarray(at(x, y), at(x, y) + bpp), image.format);
          return {
            width: image.width, height: image.height, float: true, get,
            set(x, y, rgba, mask) {
              const old = get(x, y);
              image.data.set(packHalf(old.map((v, c) => (mask[c] ? rgba[c]! : v)), image.format), at(x, y));
            },
          };
        }
        const at = (x: number, y: number) => (y * image.width + x) * bpp;
        const get = (x: number, y: number) => unpackPixel(image.data.subarray(at(x, y), at(x, y) + bpp), image.format, image.type);
        return {
          width: image.width, height: image.height, get,
          set(x, y, rgba, mask) {
            const old = get(x, y);
            image.data.set(packPixel(old.map((v, c) => (mask[c] ? rgba[c]! : v)), image.format, image.type), at(x, y));
          },
        };
      }
      const rb = color, bits = COLOR_BITS[rb.format];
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
    /** A renderbuffer's depth or stencil values, if `a` has them. */
    values(a: Attached | null, kind: 'depth' | 'stencil') {
      return a && !isImageRef(a) ? a[kind] : null;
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
      // ES 3.0: a deleted buffer is detached from the bound vertex array
      // object only.
      if (vertexArray.element === buffer) vertexArray.element = null;
      for (const a of vertexArray.attribs) if (a.buffer === buffer) a.buffer = null;
    },
    bindBuffer(target: number, buffer: DoubleBuffer | null) {
      if (![ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER, COPY_READ_BUFFER, COPY_WRITE_BUFFER].includes(target)) return fail(INVALID_ENUM);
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
      vertexArray.attribs[index] = { ...vertexArray.attribs[index]!, buffer, size, type, normalized, stride, offset };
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
    },
    getVertexAttrib(index: number, pname: number): Float32Array | null {
      if (index < 0 || index >= MAX_VERTEX_ATTRIBS) { fail(INVALID_VALUE); return null; }
      if (pname !== CURRENT_VERTEX_ATTRIB) throw new Error('kgpu WebGL 2 double models only CURRENT_VERTEX_ATTRIB');
      return Float32Array.from(current[index]!);
    },
    createTexture: (): DoubleTexture => ({ target: 0, images: new Map(), params: new Map(), deleted: false }),
    deleteTexture(texture: DoubleTexture | null) {
      if (!texture) return;
      texture.deleted = true;
      for (const [target, bound] of textureBindings) if (bound === texture) textureBindings.set(target, null);
    },
    bindTexture(target: number, texture: DoubleTexture | null) {
      if (target !== TEXTURE_2D && target !== TEXTURE_CUBE_MAP) return fail(INVALID_ENUM);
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
      const presenter = PRESENTER_FORMATS[internalformat];
      const bpp = presenter ? (presenter[0] === format && presenter[1] === type ? presenter[2] : undefined)
        : PIXEL_FORMATS[`${format}/${type}`];
      // An unsized format, or RGBA8/RGB8 with its unsized format (kgpu BO
      // storage, slice 5 ruling G9), as WebGL 2 accepts them, or one of
      // the presenter's sized formats with its own pair, or RGBA16F with
      // RGBA/HALF_FLOAT (ES 3.0.6 Table 3.2).
      const half16 = internalformat === RGBA16F && format === RGBA && type === HALF_FLOAT;
      const sized = internalformat === 0x8058 ? 0x1908 : internalformat === 0x8051 ? 0x1907
        : presenter || half16 ? format : internalformat;
      if (bpp === undefined || sized !== format) return fail(INVALID_OPERATION);
      if (type === HALF_FLOAT && !half16) return fail(INVALID_OPERATION);
      if (width < 0 || height < 0 || border !== 0) return fail(INVALID_VALUE);
      if (pixels && !typedFor(pixels, type)) return fail(INVALID_OPERATION);
      const data = new Uint8Array(width * height * bpp);
      if (pixels && !gl.unpack(pixels, width, height, bpp, data)) return fail(INVALID_OPERATION);
      texture.images.set(`${face}:${level}`, { width, height, format, type, data, ...(half16 ? { sized: RGBA16F } : {}) });
    },
    /** Reads `pixels` as GL does under UNPACK_ALIGNMENT into tight `out`. */
    unpack(pixels: ArrayBufferView, width: number, height: number, bpp: number, out: Uint8Array): boolean {
      const bytes = new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength);
      const row = width * bpp, stride = Math.ceil(row / unpackAlignment) * unpackAlignment;
      if (height > 0 && bytes.byteLength < stride * (height - 1) + row) return false;
      for (let r = 0; r < height; r++) out.set(bytes.subarray(r * stride, r * stride + row), r * row);
      return true;
    },
    texSubImage2D(target: number, level: number, x: number, y: number, width: number, height: number,
      format: number, type: number, pixels: ArrayBufferView) {
      const [texture, face] = boundFor(target);
      const image = texture?.images.get(`${face}:${level}`);
      if (!texture || !image) return fail(INVALID_OPERATION);
      const bpp = uploadPixelSize(format, type);
      // WebGL 2 takes the image's own format and type.
      if (bpp === undefined || format !== image.format || type !== image.type) return fail(INVALID_OPERATION);
      if (x < 0 || y < 0 || x + width > image.width || y + height > image.height) return fail(INVALID_VALUE);
      if (!typedFor(pixels, type)) return fail(INVALID_OPERATION);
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
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      const type = gl.copyType(internalformat);
      const bpp = PIXEL_FORMATS[`${internalformat}/${type}`];
      if (!texture || bpp === undefined || !gl.colorTarget()) return fail(INVALID_OPERATION);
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
      if (!texture || !image || !gl.colorTarget()) return fail(INVALID_OPERATION);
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
    /** An unscaled color blit (all the backend makes), through the scissor
     * test only: masks and dither do not apply (ES 3.0.6 §4.3.3). */
    blitFramebuffer(sx0: number, sy0: number, sx1: number, sy1: number, dx0: number, dy0: number, dx1: number,
      dy1: number, mask: number, filter: number) {
      if (mask !== COLOR_BUFFER_BIT || filter !== NEAREST || sx1 - sx0 !== dx1 - dx0 || sy1 - sy0 !== dy1 - dy0) {
        throw new Error('kgpu WebGL 2 double models only unscaled color blits');
      }
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE
        || gl.checkFramebufferStatus(DRAW_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      const src = gl.colorTarget(readFramebuffer), dst = gl.colorTarget(drawFramebuffer);
      if (!src || !dst) return;
      // ES 3.0.6 §4.3.3 refuses only integer to non-integer blits, and
      // the double has no integer formats: fixed and floating point blit
      // to each other (half-float review I1).
      const a = readFramebuffer?.color, b = drawFramebuffer?.color;
      if (a === b || (isImageRef(a ?? null) && isImageRef(b ?? null) && (a as TextureImageRef).texture === (b as TextureImageRef).texture
        && (a as TextureImageRef).face === (b as TextureImageRef).face && (a as TextureImageRef).level === (b as TextureImageRef).level)) {
        return fail(INVALID_OPERATION); // The same image.
      }
      for (let y = Math.max(0, dy0); y < Math.min(dst.height, dy1); y++) for (let x = Math.max(0, dx0); x < Math.min(dst.width, dx1); x++) {
        if (scissorTest && (x < scissor[0] || y < scissor[1] || x >= scissor[0] + scissor[2] || y >= scissor[1] + scissor[3])) continue;
        const sx = sx0 + x - dx0, sy = sy0 + y - dy0;
        if (sx < 0 || sy < 0 || sx >= src.width || sy >= src.height) continue;
        // Fixed-point targets hold bytes and floating-point ones floats:
        // a blit between them converts (normalized, clamped into bytes).
        const texel = src.get(sx, sy);
        const value = !!src.float === !!dst.float ? texel : src.float
          ? texel.map(v => Math.round(Math.min(Math.max(v, 0), 1) * 255)) : texel.map(v => v / 255);
        dst.set(x, y, value, [true, true, true, true]);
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
    texParameteri(target: number, pname: number, value: number) {
      const texture = textureBindings.get(unitKey(target));
      if (!texture) return fail(INVALID_OPERATION);
      if (!PARAM_VALUES[pname]?.includes(value)) return fail(INVALID_ENUM);
      texture.params.set(pname, value);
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
      if (mask & COLOR_BUFFER_BIT && color) {
        // A fixed-point buffer clamps the clear color; a floating-point one
        // takes it as it is (ES 3.0.6 §4.2.3).
        const rgba = color.float ? clear : clear.map(unorm);
        each((_, x, y) => color.set(x, y, rgba, colorMask));
      }
      const depth = gl.values(fb.depth, 'depth');
      if (mask & DEPTH_BUFFER_BIT && depth && depthMask) {
        each(i => { depth[i] = clearDepth; });
      }
      const stencil = gl.values(fb.stencil, 'stencil');
      if (mask & STENCIL_BUFFER_BIT && stencil) {
        // Masked to the buffer's 8 bits, through the front writemask.
        const write = stencilMask[FRONT]! & 0xff, value = clearStencil & 0xff;
        each(i => { stencil[i] = (stencil[i]! & ~write) | (value & write); });
      }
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
    readPixels(x: number, y: number, w: number, h: number, format: number, type: number, out: ArrayBufferView) {
      if (gl.checkFramebufferStatus(READ_FRAMEBUFFER) !== FRAMEBUFFER_COMPLETE) return fail(INVALID_FRAMEBUFFER_OPERATION);
      const color = gl.colorTarget();
      // ES 3.0.6 §4.3.2: RGBA/UNSIGNED_BYTE from a fixed-point buffer,
      // RGBA/FLOAT (into a Float32Array) from a floating-point one.
      if (!color || format !== RGBA || type !== (color.float ? FLOAT : UNSIGNED_BYTE)) return fail(INVALID_OPERATION);
      if (color.float) {
        if (!(out instanceof Float32Array)) return fail(INVALID_OPERATION);
        if (w < 0 || h < 0 || out.length < w * h * 4) return fail(INVALID_VALUE);
        for (let row = 0; row < h; row++) for (let col = 0; col < w; col++) {
          const sx = x + col, sy = y + row;
          if (sx < 0 || sy < 0 || sx >= color.width || sy >= color.height) continue;
          out.set(color.get(sx, sy), (row * w + col) * 4);
        }
        return;
      }
      if (!(out instanceof Uint8Array)) return fail(INVALID_OPERATION);
      if (w < 0 || h < 0 || out.byteLength < w * h * 4) return fail(INVALID_VALUE);
      // Pixels outside the framebuffer are left untouched, as in WebGL.
      for (let row = 0; row < h; row++) for (let col = 0; col < w; col++) {
        const sx = x + col, sy = y + row;
        if (sx < 0 || sy < 0 || sx >= color.width || sy >= color.height) continue;
        out.set(color.get(sx, sy), (row * w + col) * 4);
      }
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
      if (pname !== COMPILE_STATUS) throw new Error('kgpu WebGL 2 double models only COMPILE_STATUS');
      return shader.compiled;
    },
    getShaderInfoLog: (shader: DoubleShader): string => shader.log,
    deleteShader(shader: DoubleShader | null) { if (shader) shader.deleted = true; },
    createProgram: (): DoubleProgram =>
      ({ shaders: [], bindings: new Map(), linked: false, log: '', uniforms: new Map(), types: new Map(), values: new Map(), deleted: false }),
    attachShader(program: DoubleProgram, shader: DoubleShader) {
      if (program.deleted || shader.deleted) return fail(INVALID_VALUE);
      if (program.shaders.some(s => s === shader || s.type === shader.type)) return fail(INVALID_OPERATION);
      program.shaders.push(shader);
    },
    detachShader(program: DoubleProgram, shader: DoubleShader) {
      const at = program.shaders.indexOf(shader);
      if (at < 0) return fail(INVALID_OPERATION);
      program.shaders.splice(at, 1);
    },
    bindAttribLocation(program: DoubleProgram, index: number, name: string) {
      if (program.deleted || index < 0 || index >= MAX_VERTEX_ATTRIBS || name.length > 1024) return fail(INVALID_VALUE);
      if (/^(gl_|_?webgl_)/.test(name)) return fail(INVALID_OPERATION);
      program.bindings.set(name, index);
    },
    linkProgram(program: DoubleProgram) {
      if (program.deleted) return fail(INVALID_VALUE);
      program.uniforms = new Map();
      program.types = new Map();
      program.values = new Map();
      const vertex = program.shaders.find(s => s.type === VERTEX_SHADER);
      const fragment = program.shaders.find(s => s.type === FRAGMENT_SHADER);
      if (!vertex?.compiled || !fragment?.compiled) {
        [program.linked, program.log] = [false, 'ERROR: a stage is missing or did not compile'];
        return;
      }
      const [linked, out] = glslang(['-l', '-q'], [['p.vert', vertex.source], ['p.frag', fragment.source]]);
      [program.linked, program.log] = [linked, linked ? '' : out];
      if (!linked) return;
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
    ...uniformCalls(),
    useProgram(program: DoubleProgram | null) {
      if (program && (program.deleted || !program.linked)) return fail(INVALID_OPERATION);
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
    depthFunc(_func: number) {},
    depthRange(near: number, far: number) {
      // WebGL 1.0 §6.12, kept by WebGL 2.
      if (near > far) fail(INVALID_OPERATION);
    },
    stencilFuncSeparate(face: number, func: number, ref: number, mask: number) {
      for (const f of face === 0x0408 ? [FRONT, BACK] : [face]) stencilFunc[f] = [func, ref, mask >>> 0];
    },
    stencilOpSeparate(_face: number, _fail: number, _zfail: number, _zpass: number) {},
    stencilMask(mask: number) { stencilMask[FRONT] = stencilMask[BACK] = mask >>> 0; },
    cullFace(_mode: number) {},
    frontFace(_mode: number) {},
    polygonOffset(_factor: number, _units: number) {},
    sampleCoverage(_value: number, _invert: boolean) {},
    lineWidth(width: number) { if (!(width > 0)) fail(INVALID_VALUE); },
    drawArrays(mode: number, first: number, count: number) { gl.draw(mode, first, count, null, 0); },
    drawElements(mode: number, count: number, type: number, offset: number) { gl.draw(mode, 0, count, type, offset); },
    /** WebGL 2's draw-time refusals, then the draw (`rasterize`). Out-of-
     * range reads are refused, as WebGL 1.0 §6.6 specifies and ANGLE does
     * without robust access; the guest driver checks ranges first. */
    draw(mode: number, first: number, count: number, type: number | null, offset: number) {
      if (!(mode >= 0 && mode <= 6)) return fail(INVALID_ENUM);
      if (first < 0 || count < 0) return fail(INVALID_VALUE);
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
      // Every enabled array has a buffer covering the vertices read.
      for (const a of vertexArray.attribs) {
        if (!a.enabled) continue;
        if (!a.buffer) return fail(INVALID_OPERATION);
        const element = a.size * ATTRIB_TYPE_SIZES[a.type]!;
        const stride = a.stride || element;
        if (count > 0 && vertices > 0 && a.offset + (vertices - 1) * stride + element > a.buffer.data.length) {
          return fail(INVALID_OPERATION);
        }
      }
      // A texture an active sampler reads may not be the color image drawn
      // to (WebGL 2.0 §5.?? feedback loops).
      const textures = new Map<string, DoubleTexture | null>();
      const samplers = new Map<string, DoubleSampler | null>();
      for (const [name, t] of program.types) {
        if (t !== 0x8b5e && t !== 0x8b60) continue;
        const unit = program.values.get(name)?.[0] ?? 0;
        samplers.set(name, samplerBindings.get(unit) ?? null);
        const texture = textureBindings.get(unit * 0x10000 + (t === 0x8b5e ? TEXTURE_2D : TEXTURE_CUBE_MAP)) ?? null;
        if (texture && isImageRef(fb.color) && fb.color.texture === texture) return fail(INVALID_OPERATION);
        textures.set(name, texture);
      }
      const rasterized = gl.rasterize(program, mode, first, count, type, offset, fb, textures);
      draws.push({ mode, first, count, type, offset, program, rasterized, textures, samplers });
    },
    /** Writes the pixels of a TRIANGLES draw whose program the double can
     * evaluate, and answers whether it did: a vertex shader that sets
     * gl_Position from one vec4 input, and a fragment shader that writes
     * one vec4 uniform, one vec4 varying the vertex shader copies from
     * a vec4 input, interpolated, or `texture(<sampler2D>, vec2(...))`,
     * which reads texel (0, 0) of level 0 of an RGBA/UNSIGNED_BYTE image
     * ((0, 0, 0, 1) for no texture or another format). Only the scissor test and color mask
     * apply; with blending, depth or stencil tests or culling enabled, or
     * any other program, the draw is checked and recorded but writes no
     * pixels. A pixel is written when its center is inside the triangle
     * or on an edge. */
    rasterize(program: DoubleProgram, mode: number, first: number, count: number, type: number | null, offset: number,
      fb: Framebuffer, textures: Map<string, DoubleTexture | null> = new Map()): boolean {
      if (mode !== 4 || [BLEND, DEPTH_TEST, STENCIL_TEST, CULL_FACE].some(c => caps.has(c))) return false;
      const vs = program.executable?.vertex ?? '';
      const fs = program.executable?.fragment ?? '';
      const input = (name: string) => vs.match(new RegExp(`layout\\(location=(\\d+)\\) in highp vec4 ${name};`));
      const position = vs.match(/\(gl_Position = (\w+)\);/);
      const sampler = fs.match(/\(_gFragColor = texture\((\w+), vec2\([^)]*\)\)\);/);
      const out = sampler ? ['', ''] : fs.match(/\(_gFragColor = (\w+)\);/);
      if (!position || !out || !input(position[1]!)) return false;
      const fetch = (location: number, vertex: number): number[] => {
        const a = vertexArray.attribs[location]!;
        if (!a.enabled) return current[location]!.slice();
        const unit = ATTRIB_TYPE_SIZES[a.type]!, stride = a.stride || a.size * unit;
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
        uniform = image && image.format === RGBA && image.type === UNSIGNED_BYTE
          ? [...image.data.subarray(0, 4)].map(b => b / 255) : [0, 0, 0, 1];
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
      for (let t = 0; t + 2 < count; t += 3) {
        const verts = [0, 1, 2].map(k => {
          const v = index(t + k), p = fetch(positionAt, v);
          return { x: vx + (p[0]! / p[3]! + 1) * vw / 2, y: vy + (p[1]! / p[3]! + 1) * vh / 2,
            c: uniform ?? fetch(colorAt!, v) };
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
          const rgba = [0, 1, 2, 3].map(k => unorm(w0 * a.c[k]! + w1 * b.c[k]! + w2 * c.c[k]!));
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
