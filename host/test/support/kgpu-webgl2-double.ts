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
// normalized bytes, and the getParameter limits the executor checks.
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
    pixelStorei(_name: number, _value: number) {},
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
