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
// bound framebuffer and generateMipmap's level sizes. And it models buffers:
// stores, usages, sub-data bounds and WebGL 2's buffer type (WebGL 2.0
// §5.1): the first bind of an undefined-type buffer fixes it, to element
// data at ELEMENT_ARRAY_BUFFER and to other data at any other target,
// COPY_READ_BUFFER and COPY_WRITE_BUFFER included; an element buffer may
// still bind to the copy targets, and an other-data buffer never to
// ELEMENT_ARRAY_BUFFER.
// Anything else throws, so a backend that starts using more of WebGL fails
// loudly here instead of passing against a no-op. Browsers verify the real
// thing.
//
// Node's native TypeScript stripping loads this file in the GPU worker, so
// it uses only erasable syntax.

const FRAMEBUFFER = 0x8d40, RENDERBUFFER = 0x8d41, RGBA8 = 0x8058, COLOR_ATTACHMENT0 = 0x8ce0;
const DEPTH_COMPONENT24 = 0x81a6, DEPTH24_STENCIL8 = 0x88f0, DEPTH_ATTACHMENT = 0x8d00, DEPTH_STENCIL_ATTACHMENT = 0x821a;
const FRAMEBUFFER_COMPLETE = 0x8cd5, FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT = 0x8cd7;
const RGBA = 0x1908, UNSIGNED_BYTE = 0x1401;
const COLOR_BUFFER_BIT = 0x4000, DEPTH_BUFFER_BIT = 0x100, STENCIL_BUFFER_BIT = 0x400;
const SCISSOR_TEST = 0x0c11, DITHER = 0x0bd0, FRONT = 0x0404, BACK = 0x0405;
const NO_ERROR = 0, INVALID_ENUM = 0x0500, INVALID_OPERATION = 0x0502, INVALID_VALUE = 0x0501;
const TEXTURE_2D = 0x0de1, TEXTURE_CUBE_MAP = 0x8513, CUBE_POSITIVE_X = 0x8515, CUBE_NEGATIVE_Z = 0x851a;
const UNPACK_ALIGNMENT = 0x0cf5, PACK_ALIGNMENT = 0x0d05;
const ALPHA = 0x1906, RGB = 0x1907, LUMINANCE = 0x1909, LUMINANCE_ALPHA = 0x190a;
const US_565 = 0x8363, US_4444 = 0x8033, US_5551 = 0x8034;
const ARRAY_BUFFER = 0x8892, ELEMENT_ARRAY_BUFFER = 0x8893, COPY_READ_BUFFER = 0x8f36, COPY_WRITE_BUFFER = 0x8f37;
const USAGES = [0x88e0, 0x88e4, 0x88e8];
/** ES 2.0 Table 3.4, which WebGL 2 accepts as unsized formats: format/type
 * -> bytes per pixel. */
const PIXEL_FORMATS: Record<string, number> = {
  [`${RGBA}/${UNSIGNED_BYTE}`]: 4, [`${RGB}/${UNSIGNED_BYTE}`]: 3, [`${RGBA}/${US_4444}`]: 2,
  [`${RGBA}/${US_5551}`]: 2, [`${RGB}/${US_565}`]: 2, [`${LUMINANCE_ALPHA}/${UNSIGNED_BYTE}`]: 2,
  [`${LUMINANCE}/${UNSIGNED_BYTE}`]: 1, [`${ALPHA}/${UNSIGNED_BYTE}`]: 1,
};
const PARAM_VALUES: Record<number, number[]> = {
  0x2801: [0x2600, 0x2601, 0x2700, 0x2701, 0x2702, 0x2703], // MIN_FILTER
  0x2800: [0x2600, 0x2601], // MAG_FILTER
  0x2802: [0x2901, 0x812f, 0x8370], // WRAP_S
  0x2803: [0x2901, 0x812f, 0x8370], // WRAP_T
};

/** One texture image: its size, format, type and bytes in tight rows. */
export interface DoubleImage { width: number; height: number; format: number; type: number; data: Uint8Array }
/** A texture: its target once bound, `${face}:${level}` images, params. */
export interface DoubleTexture {
  target: number; images: Map<string, DoubleImage>; params: Map<number, number>; deleted: boolean;
}

/** A buffer: its store, its usage, and its WebGL buffer type once its
 * first bind has fixed it (WebGL 2.0 §5.1). */
export interface DoubleBuffer { data: Uint8Array; usage: number; type: 'element' | 'other' | null; deleted: boolean }

/** A renderbuffer: RGBA8 `pixels`, or `depth` (and, for DEPTH24_STENCIL8,
 * `stencil`) values, once it has storage. */
export interface DoubleRenderbuffer {
  width: number; height: number; format: number;
  pixels: Uint8Array | null; depth: Float32Array | null; stencil: Uint8Array | null; deleted: boolean;
}
type Renderbuffer = DoubleRenderbuffer;
interface Framebuffer { color: Renderbuffer | null; depth: Renderbuffer | null; stencil: Renderbuffer | null; deleted: boolean }

const params = new URL(import.meta.url).searchParams;
// `?lose=first-clear` on this module's URL loses the context during its
// first clear, the way a browser can lose one mid-frame.
const loseOnFirstClear = params.get('lose') === 'first-clear';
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
  let framebuffer: Framebuffer | null = null;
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
  let unpackAlignment = 4;
  const textureBindings = new Map<number, DoubleTexture | null>();
  const bufferBindings = new Map<number, DoubleBuffer | null>();
  /** The texture a face or texture target addresses, and its key's face. */
  const boundFor = (target: number): [DoubleTexture | null, number] => {
    if (target === TEXTURE_2D) return [textureBindings.get(TEXTURE_2D) ?? null, target];
    if (target >= CUBE_POSITIVE_X && target <= CUBE_NEGATIVE_Z) return [textureBindings.get(TEXTURE_CUBE_MAP) ?? null, target];
    return [null, 0];
  };
  const fail = (code: number) => { if (error === NO_ERROR) error = code; };
  const unorm = (value: number) => Math.round(Math.min(1, Math.max(0, value)) * 255);
  const gl = {
    createFramebuffer: (): Framebuffer => ({ color: null, depth: null, stencil: null, deleted: false }),
    createRenderbuffer: (): Renderbuffer =>
      ({ width: 0, height: 0, format: 0, pixels: null, depth: null, stencil: null, deleted: false }),
    deleteFramebuffer(fb: Framebuffer | null) { if (fb) fb.deleted = true; if (framebuffer === fb) framebuffer = null; },
    deleteRenderbuffer(rb: Renderbuffer | null) {
      if (rb) { rb.deleted = true; rb.pixels = rb.depth = rb.stencil = null; }
      if (renderbuffer === rb) renderbuffer = null;
    },
    bindFramebuffer(target: number, fb: Framebuffer | null) {
      if (target !== FRAMEBUFFER || fb?.deleted) return fail(INVALID_OPERATION);
      framebuffer = fb;
    },
    bindRenderbuffer(target: number, rb: Renderbuffer | null) {
      if (target !== RENDERBUFFER || rb?.deleted) return fail(INVALID_OPERATION);
      renderbuffer = rb;
    },
    renderbufferStorage(target: number, format: number, width: number, height: number) {
      if (target !== RENDERBUFFER || !renderbuffer) return fail(INVALID_OPERATION);
      if (![RGBA8, DEPTH_COMPONENT24, DEPTH24_STENCIL8].includes(format)) return fail(INVALID_ENUM);
      if (width < 0 || height < 0) return fail(INVALID_VALUE);
      renderbuffer.width = width; renderbuffer.height = height; renderbuffer.format = format;
      if (format === RGBA8) renderbuffer.pixels = new Uint8Array(width * height * 4);
      else renderbuffer.depth = new Float32Array(width * height);
      if (format === DEPTH24_STENCIL8) renderbuffer.stencil = new Uint8Array(width * height);
    },
    framebufferRenderbuffer(target: number, attachment: number, rbTarget: number, rb: Renderbuffer | null) {
      if (target !== FRAMEBUFFER || rbTarget !== RENDERBUFFER || !framebuffer) return fail(INVALID_OPERATION);
      if (attachment === COLOR_ATTACHMENT0) framebuffer.color = rb;
      else if (attachment === DEPTH_ATTACHMENT) framebuffer.depth = rb;
      else if (attachment === DEPTH_STENCIL_ATTACHMENT) framebuffer.depth = framebuffer.stencil = rb;
      else fail(INVALID_ENUM);
    },
    checkFramebufferStatus(target: number): number {
      if (target !== FRAMEBUFFER || !framebuffer) return FRAMEBUFFER_COMPLETE; // the default framebuffer
      const { color, depth, stencil } = framebuffer;
      const fits = (rb: Renderbuffer | null) => !rb || (rb.width === color?.width && rb.height === color?.height);
      if (!color?.pixels || (depth && !depth.depth) || (stencil && !stencil.stencil)) {
        return FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
      }
      return fits(depth) && fits(stencil) ? FRAMEBUFFER_COMPLETE : FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
    },
    // The 1x1 default framebuffer is not modelled: the backend must render
    // into its own framebuffers. Clears ignore the viewport.
    viewport(_x: number, _y: number, _w: number, _h: number) {},
    enable(capability: number) { gl.setCapability(capability, true); },
    disable(capability: number) { gl.setCapability(capability, false); },
    setCapability(capability: number, on: boolean) {
      if (capability === SCISSOR_TEST) scissorTest = on;
      else if (capability === DITHER) dither = on;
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
    createBuffer: (): DoubleBuffer => ({ data: new Uint8Array(0), usage: 0x88e4, type: null, deleted: false }),
    deleteBuffer(buffer: DoubleBuffer | null) {
      if (!buffer) return;
      buffer.deleted = true;
      for (const [target, bound] of bufferBindings) if (bound === buffer) bufferBindings.set(target, null);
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
      bufferBindings.set(target, buffer);
    },
    bufferData(target: number, sizeOrData: number | ArrayBufferView, usage: number) {
      const buffer = bufferBindings.get(target);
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
      const buffer = bufferBindings.get(target);
      if (!buffer) return fail(INVALID_OPERATION);
      if (offset < 0 || offset + data.byteLength > buffer.data.byteLength) return fail(INVALID_VALUE);
      buffer.data.set(new Uint8Array(data.buffer, data.byteOffset, data.byteLength), offset);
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
      textureBindings.set(target, texture);
    },
    texImage2D(target: number, level: number, internalformat: number, width: number, height: number, border: number,
      format: number, type: number, pixels: ArrayBufferView | null) {
      const [texture, face] = boundFor(target);
      if (!texture) return fail(face === 0 ? INVALID_ENUM : INVALID_OPERATION);
      const bpp = PIXEL_FORMATS[`${format}/${type}`];
      if (bpp === undefined || internalformat !== format) return fail(INVALID_OPERATION);
      if (width < 0 || height < 0 || border !== 0) return fail(INVALID_VALUE);
      const packed = type !== UNSIGNED_BYTE;
      if (pixels && (packed ? !(pixels instanceof Uint16Array) : !(pixels instanceof Uint8Array))) return fail(INVALID_OPERATION);
      const data = new Uint8Array(width * height * bpp);
      if (pixels && !gl.unpack(pixels, width, height, bpp, data)) return fail(INVALID_OPERATION);
      texture.images.set(`${face}:${level}`, { width, height, format, type, data });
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
      const bpp = PIXEL_FORMATS[`${format}/${type}`];
      // WebGL 2 takes the image's own format and type.
      if (bpp === undefined || format !== image.format || type !== image.type) return fail(INVALID_OPERATION);
      if (x < 0 || y < 0 || x + width > image.width || y + height > image.height) return fail(INVALID_VALUE);
      const packed = type !== UNSIGNED_BYTE;
      if (packed ? !(pixels instanceof Uint16Array) : !(pixels instanceof Uint8Array)) return fail(INVALID_OPERATION);
      const tight = new Uint8Array(width * height * bpp);
      if (!gl.unpack(pixels, width, height, bpp, tight)) return fail(INVALID_OPERATION);
      for (let r = 0; r < height; r++) {
        image.data.set(tight.subarray(r * width * bpp, (r + 1) * width * bpp), ((y + r) * image.width + x) * bpp);
      }
    },
    /** The bound framebuffer's color pixel at (x, y), or zeros outside. */
    sourcePixel(x: number, y: number): number[] {
      const color = framebuffer?.color;
      if (!color?.pixels || x < 0 || y < 0 || x >= color.width || y >= color.height) return [0, 0, 0, 0];
      return Array.from(color.pixels.subarray((y * color.width + x) * 4, (y * color.width + x) * 4 + 4));
    },
    /** RGBA bytes as an unsized format keeps them. */
    keep(rgba: number[], format: number): number[] {
      if (format === RGBA) return rgba;
      if (format === RGB) return rgba.slice(0, 3);
      if (format === LUMINANCE) return [rgba[0]!];
      if (format === LUMINANCE_ALPHA) return [rgba[0]!, rgba[3]!];
      return [rgba[3]!];
    },
    copyTexImage2D(target: number, level: number, internalformat: number, x: number, y: number, width: number,
      height: number, border: number) {
      const [texture, face] = boundFor(target);
      const bpp = PIXEL_FORMATS[`${internalformat}/${UNSIGNED_BYTE}`];
      if (!texture || bpp === undefined || !framebuffer?.color?.pixels) return fail(INVALID_OPERATION);
      if (width < 0 || height < 0 || border !== 0) return fail(INVALID_VALUE);
      const data = new Uint8Array(width * height * bpp);
      for (let r = 0; r < height; r++) for (let c = 0; c < width; c++) {
        data.set(gl.keep(gl.sourcePixel(x + c, y + r), internalformat), (r * width + c) * bpp);
      }
      texture.images.set(`${face}:${level}`, { width, height, format: internalformat, type: UNSIGNED_BYTE, data });
    },
    copyTexSubImage2D(target: number, level: number, xoffset: number, yoffset: number, x: number, y: number,
      width: number, height: number) {
      const [texture, face] = boundFor(target);
      const image = texture?.images.get(`${face}:${level}`);
      if (!texture || !image || !framebuffer?.color?.pixels) return fail(INVALID_OPERATION);
      if (xoffset < 0 || yoffset < 0 || xoffset + width > image.width || yoffset + height > image.height) return fail(INVALID_VALUE);
      const bpp = PIXEL_FORMATS[`${image.format}/${image.type}`]!;
      for (let r = 0; r < height; r++) for (let c = 0; c < width; c++) {
        image.data.set(gl.keep(gl.sourcePixel(x + c, y + r), image.format), ((yoffset + r) * image.width + xoffset + c) * bpp);
      }
    },
    texParameteri(target: number, pname: number, value: number) {
      const texture = textureBindings.get(target);
      if (!texture) return fail(INVALID_OPERATION);
      if (!PARAM_VALUES[pname]?.includes(value)) return fail(INVALID_ENUM);
      texture.params.set(pname, value);
    },
    generateMipmap(target: number) {
      const texture = textureBindings.get(target);
      if (!texture) return fail(INVALID_OPERATION);
      const faces = target === TEXTURE_CUBE_MAP ? [0, 1, 2, 3, 4, 5].map(i => CUBE_POSITIVE_X + i) : [TEXTURE_2D];
      for (const face of faces) {
        const base = texture.images.get(`${face}:0`);
        if (!base || base.width === 0 || base.height === 0) return fail(INVALID_OPERATION);
        const bpp = PIXEL_FORMATS[`${base.format}/${base.type}`]!;
        for (let level = 1, w = base.width, h = base.height; w > 1 || h > 1; level++) {
          w = Math.max(1, w >> 1); h = Math.max(1, h >> 1);
          // Contents are a filter's choice; sizes and format are GL's.
          texture.images.set(`${face}:${level}`, { width: w, height: h, format: base.format, type: base.type, data: new Uint8Array(w * h * bpp) });
        }
      }
    },
    clearColor(r: number, g: number, b: number, a: number) { clear = [r, g, b, a]; },
    clearDepth(depth: number) { clearDepth = Math.min(1, Math.max(0, depth)); },
    clearStencil(s: number) { clearStencil = s; },
    clear(mask: number) {
      if (loseOnFirstClear && clears++ === 0) canvas.dispatchEvent(new Event('kgpu-test-lose'));
      if (lost) return;
      const fb = framebuffer;
      const color = fb?.color;
      if (!fb || !color?.pixels) return fail(INVALID_OPERATION);
      void dither; // Dithering a constant clear color changes no RGBA8 value here.
      // The rectangle a clear writes: the scissor box when the test is on.
      const [x0, y0, x1, y1] = scissorTest
        ? [Math.max(0, scissor[0]), Math.max(0, scissor[1]),
           Math.min(color.width, scissor[0] + scissor[2]), Math.min(color.height, scissor[1] + scissor[3])]
        : [0, 0, color.width, color.height];
      const each = (f: (i: number) => void) => {
        for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) f(y * color.width + x);
      };
      if (mask & COLOR_BUFFER_BIT) {
        const rgba = clear.map(unorm);
        each(i => { for (let c = 0; c < 4; c++) if (colorMask[c]) color.pixels![i * 4 + c] = rgba[c]!; });
      }
      if (mask & DEPTH_BUFFER_BIT && fb.depth?.depth && depthMask) {
        const depth = fb.depth.depth;
        each(i => { depth[i] = clearDepth; });
      }
      if (mask & STENCIL_BUFFER_BIT && fb.stencil?.stencil) {
        // Masked to the buffer's 8 bits, through the front writemask.
        const stencil = fb.stencil.stencil, write = stencilMask[FRONT]! & 0xff, value = clearStencil & 0xff;
        each(i => { stencil[i] = (stencil[i]! & ~write) | (value & write); });
      }
    },
    getParameter(name: number): unknown {
      const value = LIMITS[name];
      if (value === undefined) { fail(INVALID_ENUM); return null; }
      if (typeof value === 'number') return value;
      return name === 0x0d3a ? new Int32Array(value) : new Float32Array(value);
    },
    readPixels(x: number, y: number, w: number, h: number, format: number, type: number, out: Uint8Array) {
      const color = framebuffer?.color;
      if (!color?.pixels || format !== RGBA || type !== UNSIGNED_BYTE) return fail(INVALID_OPERATION);
      if (w < 0 || h < 0 || out.byteLength < w * h * 4) return fail(INVALID_VALUE);
      // Pixels outside the framebuffer are left untouched, as in WebGL.
      for (let row = 0; row < h; row++) for (let col = 0; col < w; col++) {
        const sx = x + col, sy = y + row;
        if (sx < 0 || sy < 0 || sx >= color.width || sy >= color.height) continue;
        out.set(color.pixels.subarray((sy * color.width + sx) * 4, (sy * color.width + sx) * 4 + 4), (row * w + col) * 4);
      }
    },
    getError(): number { const e = error; error = NO_ERROR; return e; },
    isContextLost: (): boolean => lost,
  };
  const strict = new Proxy(gl, {
    get(target, key) {
      if (typeof key === 'string' && !(key in target)) throw new Error(`kgpu WebGL 2 double does not model ${key}`);
      return Reflect.get(target, key);
    },
  });
  // A test can lose the context the way a browser does.
  canvas.addEventListener('kgpu-test-lose', () => { lost = true; canvas.dispatchEvent(new Event('webglcontextlost')); });
  return { gl: strict, canvas };
}
