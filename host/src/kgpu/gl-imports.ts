/**
 * The WebGL 2 calls the GPU executor makes (crates/gpu-executor/src/webgl), as
 * the import table `gl` of its module.
 *
 * WHY in TypeScript: only JavaScript reaches a WebGL context. Each import is
 * the WebGL 2 call of its name and decides nothing: it looks up the objects
 * named by its numbers, makes the call, and moves bytes between guest memory,
 * executor memory and WebGL. What to call, and when, is the executor's.
 *
 * Objects: a `create` call answers the number of a new object, or 0 if WebGL
 * gives none, and 0 names null. A deleted object's number is used again.
 *
 * WebGL converts its own arguments: a `u32` arrives here as a signed number,
 * which WebIDL takes as the unsigned one it is.
 */

/** What a WebGL 2 factory returns: the context, and the canvas whose
 * `webglcontextlost` event reports its loss (if it has one). */
export interface KgpuWebgl2Context {
  gl: WebGL2RenderingContext;
  canvas: EventTarget | null;
}

/** The browser's renderer: a WebGL 2 context on a 1x1 OffscreenCanvas, or
 * null when this realm cannot create one. */
export function createOffscreenWebgl2(): KgpuWebgl2Context | null {
  if (typeof OffscreenCanvas !== "function") return null;
  const canvas = new OffscreenCanvas(1, 1);
  const gl = canvas.getContext("webgl2", {
    alpha: true, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: false,
  });
  return gl ? { gl, canvas } : null;
}

/** The bytes an import moves, which the shell owns. */
export interface GlBytes {
  readonly memory: WebAssembly.Memory;
  /** A copy of the guest bytes of `count` extents at `extentsPtr` of executor
   * memory, or a negative errno. */
  gather(extentsPtr: number, count: number): Uint8Array | number;
  /** The staged rows of a CPU plane (`stagePlane`). */
  plane(which: number): Uint8Array;
  /** Keep a readback until its run's check. */
  stage(context: number, seqno: bigint, entry: number, at: number, bytes: Uint8Array): void;
  /** Append to the snapshot bytes of a checkpoint: where `bytes` begin. */
  keep(bytes: Uint8Array): number;
  /** The run of the snapshot bytes the worker was started with that begins
   * at `at`, or a negative errno. */
  kept(at: number): Uint8Array | number;
}

export interface GlImports {
  imports: WebAssembly.ModuleImports;
  isLost(): boolean;
  /** The picture just drawn, taken from the canvas. */
  takeBitmap(): ImageBitmap;
}

export interface GlOptions {
  /** `GpuWorkerInit.checkEachCall`. */
  checkEachCall?: boolean;
}

/** Where an upload's bytes are (crates/gpu-executor `webgl::gl::Source`), with
 * `len` their count, the plane, or the offset in the unpack buffer. */
const SRC_NONE = 0, SRC_GUEST = 1, SRC_EXECUTOR = 2, SRC_PLANE = 3, SRC_BUFFER = 4, SRC_SNAPSHOT = 5;
const RGBA = 0x1908, UNSIGNED_BYTE = 0x1401, SHADER_TYPE = 0x8b4f;
/** The error flags one executor check drains (crates/gpu-executor
 * `MAX_ERROR_FLAGS`); a 17th faults the device. */
const MAX_CHECK_FLAGS = 16;

interface PixelView {
  readonly BYTES_PER_ELEMENT: number;
  new(buffer: ArrayBufferLike, byteOffset: number, length: number): ArrayBufferView;
}
const PIXEL_VIEWS: Readonly<Record<number, PixelView>> = {
  0x1400: Int8Array,
  0x1402: Int16Array,
  0x1403: Uint16Array, 0x8363: Uint16Array, 0x8033: Uint16Array, 0x8034: Uint16Array, 0x140b: Uint16Array,
  0x1404: Int32Array,
  0x1405: Uint32Array, 0x8368: Uint32Array, 0x8c3b: Uint32Array, 0x8c3e: Uint32Array, 0x84fa: Uint32Array,
  0x1406: Float32Array,
};

/** The bytes as the array view WebGL 2 takes for a pixel type (WebGL 2.0
 * texImage2D's table): it refuses any other view. Bytes in executor memory may
 * begin anywhere, and a view of wider elements only at a multiple of their
 * size, so those are copied. */
function pixelView(bytes: Uint8Array, type: number): ArrayBufferView {
  const View = PIXEL_VIEWS[type];
  if (View === undefined) return bytes;
  const { buffer, byteOffset, byteLength } = bytes.byteOffset % View.BYTES_PER_ELEMENT === 0 ? bytes : bytes.slice();
  return new View(buffer, byteOffset, byteLength / View.BYTES_PER_ELEMENT);
}

/** The `gl` table over `context`, or, with no renderer, over nothing: the
 * executor then makes no GL call. */
export function createGlImports(context: KgpuWebgl2Context | null, bytes: GlBytes, onLost: () => void,
  options: GlOptions = {}): GlImports {
  const gl = context?.gl as WebGL2RenderingContext;
  const canvas = (context?.canvas ?? null) as (EventTarget & {
    width: number; height: number; transferToImageBitmap?: () => ImageBitmap;
  }) | null;
  let lost = false;
  canvas?.addEventListener("webglcontextlost", (event) => {
    // The default is no restore, which this renderer does not do either.
    event.preventDefault();
    if (lost) return;
    lost = true;
    // The event can fire inside a GL call the executor made, so the owner
    // only records it here and acts once that call has returned.
    onLost();
  });
  const isLost = () => lost || (context !== null && gl.isContextLost());

  // eslint-disable-next-line @typescript-eslint/no-explicit-any -- each number names an object of the kind its call takes
  const objects: any[] = [null];
  const free: number[] = [];
  const name = (object: unknown): number => {
    if (object === null || object === undefined) return 0;
    const n = free.pop() ?? objects.length;
    objects[n] = object;
    return n;
  };
  const drop = (n: number) => {
    const object = objects[n];
    if (n !== 0 && object !== undefined) {
      objects[n] = undefined;
      free.push(n);
    }
    return object;
  };

  // Views of executor memory, made again when it has grown.
  let u8 = new Uint8Array(0), f32 = new Float32Array(0), i32 = new Int32Array(0), u32 = new Uint32Array(0);
  const fresh = () => {
    if (u8.byteLength !== 0) return;
    const { buffer } = bytes.memory;
    u8 = new Uint8Array(buffer);
    f32 = new Float32Array(buffer);
    i32 = new Int32Array(buffer);
    u32 = new Uint32Array(buffer);
  };
  const floats = () => { fresh(); return f32; };
  const ints = () => { fresh(); return i32; };
  const uints = () => { fresh(); return u32; };
  const own = (ptr: number, len: number) => { fresh(); return u8.subarray(ptr >>> 0, (ptr >>> 0) + len); };
  let warnedNoCanvas = false;
  const decoder = new TextDecoder(), encoder = new TextEncoder();
  const text = (ptr: number, len: number) => decoder.decode(own(ptr, len));
  const log = (message: string | null, ptr: number, cap: number) =>
    encoder.encodeInto(message ?? "", own(ptr, cap)).written;

  /** Make an upload with its bytes, or answer why they cannot be read. */
  const upload = (src: number, ptr: number, len: number, type: number,
    call: (pixels: ArrayBufferView | null) => void): number => {
    if (src === SRC_NONE) call(null);
    else if (src === SRC_EXECUTOR) call(pixelView(own(ptr, len), type));
    else if (src === SRC_PLANE) call(pixelView(bytes.plane(len), type));
    else if (src === SRC_SNAPSHOT) {
      const kept = bytes.kept(len >>> 0);
      if (typeof kept === "number") return kept;
      call(pixelView(kept, type));
    }
    else if (src === SRC_GUEST) {
      const gathered = bytes.gather(ptr >>> 0, len);
      if (typeof gathered === "number") return gathered;
      call(pixelView(gathered, type));
    }
    return 0;
  };

  const table = {
    createFramebuffer: () => name(gl.createFramebuffer()),
    deleteFramebuffer: (n: number) => gl.deleteFramebuffer(drop(n)),
    bindFramebuffer: (target: number, n: number) => gl.bindFramebuffer(target, objects[n]),
    framebufferIsBound: (pname: number, n: number) => gl.getParameter(pname) === objects[n] ? 1 : 0,
    framebufferRenderbuffer: (target: number, attachment: number, kind: number, n: number) =>
      gl.framebufferRenderbuffer(target, attachment, kind, objects[n]),
    framebufferTexture2D: (target: number, attachment: number, textarget: number, n: number, level: number) =>
      gl.framebufferTexture2D(target, attachment, textarget, objects[n], level),
    framebufferTextureLayer: (target: number, attachment: number, n: number, level: number, layer: number) =>
      gl.framebufferTextureLayer(target, attachment, objects[n], level, layer),
    checkFramebufferStatus: (target: number) => gl.checkFramebufferStatus(target),
    drawBuffers: (ptr: number, count: number) => gl.drawBuffers([...uints().subarray(ptr >>> 2, (ptr >>> 2) + count)]),
    readBuffer: (source: number) => gl.readBuffer(source),
    blitFramebuffer: (sx0: number, sy0: number, sx1: number, sy1: number, dx0: number, dy0: number, dx1: number,
      dy1: number, mask: number, filter: number) =>
      gl.blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter),
    invalidateSubFramebuffer: (target: number, ptr: number, count: number, x: number, y: number, w: number, h: number) =>
      gl.invalidateSubFramebuffer(target, [...uints().subarray(ptr >>> 2, (ptr >>> 2) + count)], x, y, w, h),

    createRenderbuffer: () => name(gl.createRenderbuffer()),
    deleteRenderbuffer: (n: number) => gl.deleteRenderbuffer(drop(n)),
    bindRenderbuffer: (target: number, n: number) => gl.bindRenderbuffer(target, objects[n]),
    renderbufferStorage: (target: number, format: number, w: number, h: number) =>
      gl.renderbufferStorage(target, format, w, h),
    renderbufferStorageMultisample: (target: number, samples: number, format: number, w: number, h: number) =>
      gl.renderbufferStorageMultisample(target, samples, format, w, h),

    createTexture: () => name(gl.createTexture()),
    deleteTexture: (n: number) => gl.deleteTexture(drop(n)),
    bindTexture: (target: number, n: number) => gl.bindTexture(target, objects[n]),
    activeTexture: (unit: number) => gl.activeTexture(unit),
    texParameteri: (target: number, pname: number, value: number) => gl.texParameteri(target, pname, value),
    texParameterf: (target: number, pname: number, value: number) => gl.texParameterf(target, pname, value),
    generateMipmap: (target: number) => gl.generateMipmap(target),
    pixelStorei: (pname: number, value: number) => gl.pixelStorei(pname, value),
    texImage2D: (target: number, level: number, internalformat: number, w: number, h: number, format: number,
      type: number, src: number, ptr: number, len: number) => upload(src, ptr, len, type, pixels =>
      gl.texImage2D(target, level, internalformat, w, h, 0, format, type, pixels)),
    texSubImage2D: (target: number, level: number, x: number, y: number, w: number, h: number, format: number,
      type: number, src: number, ptr: number, len: number) => {
      if (src !== SRC_BUFFER) {
        return upload(src, ptr, len, type, pixels => gl.texSubImage2D(target, level, x, y, w, h, format, type, pixels));
      }
      gl.texSubImage2D(target, level, x, y, w, h, format, type, len);
      return 0;
    },
    texImage3D: (target: number, level: number, internalformat: number, w: number, h: number, d: number,
      format: number, type: number, src: number, ptr: number, len: number) => upload(src, ptr, len, type, pixels =>
      gl.texImage3D(target, level, internalformat, w, h, d, 0, format, type, pixels)),
    texSubImage3D: (target: number, level: number, x: number, y: number, z: number, w: number, h: number, d: number,
      format: number, type: number, src: number, ptr: number, len: number) => {
      if (src !== SRC_BUFFER) {
        return upload(src, ptr, len, type, pixels =>
          gl.texSubImage3D(target, level, x, y, z, w, h, d, format, type, pixels));
      }
      gl.texSubImage3D(target, level, x, y, z, w, h, d, format, type, len);
      return 0;
    },
    texStorage2D: (target: number, levels: number, format: number, w: number, h: number) =>
      gl.texStorage2D(target, levels, format, w, h),
    texStorage3D: (target: number, levels: number, format: number, w: number, h: number, d: number) =>
      gl.texStorage3D(target, levels, format, w, h, d),
    copyTexImage2D: (target: number, level: number, format: number, x: number, y: number, w: number, h: number) =>
      gl.copyTexImage2D(target, level, format, x, y, w, h, 0),
    copyTexSubImage2D: (target: number, level: number, xo: number, yo: number, x: number, y: number, w: number,
      h: number) => gl.copyTexSubImage2D(target, level, xo, yo, x, y, w, h),
    copyTexSubImage3D: (target: number, level: number, xo: number, yo: number, zo: number, x: number, y: number,
      w: number, h: number) => gl.copyTexSubImage3D(target, level, xo, yo, zo, x, y, w, h),

    createSampler: () => name(gl.createSampler()),
    deleteSampler: (n: number) => gl.deleteSampler(drop(n)),
    bindSampler: (unit: number, n: number) => gl.bindSampler(unit, objects[n]),
    samplerParameteri: (n: number, pname: number, value: number) => gl.samplerParameteri(objects[n], pname, value),
    samplerParameterf: (n: number, pname: number, value: number) => gl.samplerParameterf(objects[n], pname, value),

    createBuffer: () => name(gl.createBuffer()),
    deleteBuffer: (n: number) => gl.deleteBuffer(drop(n)),
    bindBuffer: (target: number, n: number) => gl.bindBuffer(target, objects[n]),
    bindBufferBase: (target: number, index: number, n: number) => gl.bindBufferBase(target, index, objects[n]),
    bindBufferRange: (target: number, index: number, n: number, offset: number, size: number) =>
      gl.bindBufferRange(target, index, objects[n], offset, size),
    bufferData: (target: number, size: number, usage: number, src: number, ptr: number, len: number) =>
      upload(src, ptr, len, UNSIGNED_BYTE, data =>
        data ? gl.bufferData(target, data, usage) : gl.bufferData(target, size, usage)),
    bufferSubData: (target: number, offset: number, src: number, ptr: number, len: number) =>
      upload(src, ptr, len, UNSIGNED_BYTE, data => gl.bufferSubData(target, offset, data!)),
    copyBufferSubData: (read: number, write: number, readOffset: number, writeOffset: number, size: number) =>
      gl.copyBufferSubData(read, write, readOffset, writeOffset, size),
    seedBufferData: (from: number, to: number, size: number, usage: number) => {
      const data = new Uint8Array(size);
      gl.getBufferSubData(from, 0, data);
      gl.bufferData(to, data, usage);
    },
    getBufferSubData: (target: number, offset: number, owner: number, seqno: bigint, entry: number, at: number,
      len: number) => {
      const out = new Uint8Array(len);
      gl.getBufferSubData(target, offset, out);
      bytes.stage(owner, seqno, entry, at, out);
    },
    getBufferSubDataToSnapshot: (target: number, size: number) => {
      const out = new Uint8Array(size);
      gl.getBufferSubData(target, 0, out);
      return bytes.keep(out);
    },

    createVertexArray: () => name(gl.createVertexArray()),
    deleteVertexArray: (n: number) => gl.deleteVertexArray(drop(n)),
    bindVertexArray: (n: number) => gl.bindVertexArray(objects[n]),
    vertexAttribPointer: (index: number, size: number, type: number, normalized: number, stride: number,
      offset: number) => gl.vertexAttribPointer(index, size, type, normalized !== 0, stride, offset),
    vertexAttribIPointer: (index: number, size: number, type: number, stride: number, offset: number) =>
      gl.vertexAttribIPointer(index, size, type, stride, offset),
    enableVertexAttribArray: (index: number) => gl.enableVertexAttribArray(index),
    disableVertexAttribArray: (index: number) => gl.disableVertexAttribArray(index),
    vertexAttribDivisor: (index: number, divisor: number) => gl.vertexAttribDivisor(index, divisor),
    vertexAttrib4f: (index: number, x: number, y: number, z: number, w: number) => gl.vertexAttrib4f(index, x, y, z, w),
    vertexAttribI4i: (index: number, x: number, y: number, z: number, w: number) => gl.vertexAttribI4i(index, x, y, z, w),
    vertexAttribI4ui: (index: number, x: number, y: number, z: number, w: number) =>
      gl.vertexAttribI4ui(index, x >>> 0, y >>> 0, z >>> 0, w >>> 0),

    createShader: (type: number) => name(gl.createShader(type)),
    deleteShader: (n: number) => gl.deleteShader(drop(n)),
    shaderSource: (n: number, src: number, ptr: number, len: number) => upload(src, ptr, len, UNSIGNED_BYTE, source =>
      gl.shaderSource(objects[n], decoder.decode(source!))),
    compileShader: (n: number) => gl.compileShader(objects[n]),
    getShaderParameter: (n: number, pname: number) => Number(gl.getShaderParameter(objects[n], pname)),
    getShaderInfoLog: (n: number, ptr: number, cap: number) => log(gl.getShaderInfoLog(objects[n]), ptr, cap),
    createProgram: () => name(gl.createProgram()),
    deleteProgram: (n: number) => gl.deleteProgram(drop(n)),
    attachShader: (program: number, shader: number) => gl.attachShader(objects[program], objects[shader]),
    getShaderSourceToSnapshot: (program: number, type: number, lenPtr: number) => {
      const shader = gl.getAttachedShaders(objects[program])?.find(s => gl.getShaderParameter(s, SHADER_TYPE) === type);
      const source = encoder.encode((shader && gl.getShaderSource(shader)) ?? "");
      new DataView(bytes.memory.buffer).setUint32(lenPtr >>> 0, source.byteLength, true);
      return bytes.keep(source);
    },
    getUniform: (program: number, location: number, float: number, ptr: number, cap: number) => {
      const value: unknown = gl.getUniform(objects[program], objects[location]);
      const words = typeof value === "object" ? Array.from(value as ArrayLike<number | boolean>, Number) : [Number(value)];
      if (words.length > cap) return 0;
      const out = new DataView(bytes.memory.buffer, ptr >>> 0, cap * 4);
      words.forEach((word, i) => float ? out.setFloat32(i * 4, word, true) : out.setUint32(i * 4, word >>> 0, true));
      return words.length;
    },
    bindAttribLocation: (n: number, index: number, ptr: number, len: number) =>
      gl.bindAttribLocation(objects[n], index, text(ptr, len)),
    transformFeedbackVaryings: (n: number, ptr: number, len: number, mode: number) =>
      gl.transformFeedbackVaryings(objects[n], text(ptr, len).split("\n"), mode),
    linkProgram: (n: number) => gl.linkProgram(objects[n]),
    getProgramParameter: (n: number, pname: number) => Number(gl.getProgramParameter(objects[n], pname)),
    getProgramInfoLog: (n: number, ptr: number, cap: number) => log(gl.getProgramInfoLog(objects[n]), ptr, cap),
    getUniformLocation: (n: number, ptr: number, len: number) => name(gl.getUniformLocation(objects[n], text(ptr, len))),
    forgetUniformLocation: (n: number) => { drop(n); },
    getUniformBlockIndex: (n: number, ptr: number, len: number) => gl.getUniformBlockIndex(objects[n], text(ptr, len)),
    uniformBlockBinding: (n: number, index: number, binding: number) => gl.uniformBlockBinding(objects[n], index, binding),
    useProgram: (n: number) => gl.useProgram(objects[n]),
    uniform1fv: (n: number, ptr: number, words: number) => gl.uniform1fv(objects[n], floats(), ptr >>> 2, words),
    uniform2fv: (n: number, ptr: number, words: number) => gl.uniform2fv(objects[n], floats(), ptr >>> 2, words),
    uniform3fv: (n: number, ptr: number, words: number) => gl.uniform3fv(objects[n], floats(), ptr >>> 2, words),
    uniform4fv: (n: number, ptr: number, words: number) => gl.uniform4fv(objects[n], floats(), ptr >>> 2, words),
    uniform1iv: (n: number, ptr: number, words: number) => gl.uniform1iv(objects[n], ints(), ptr >>> 2, words),
    uniform2iv: (n: number, ptr: number, words: number) => gl.uniform2iv(objects[n], ints(), ptr >>> 2, words),
    uniform3iv: (n: number, ptr: number, words: number) => gl.uniform3iv(objects[n], ints(), ptr >>> 2, words),
    uniform4iv: (n: number, ptr: number, words: number) => gl.uniform4iv(objects[n], ints(), ptr >>> 2, words),
    uniform1uiv: (n: number, ptr: number, words: number) => gl.uniform1uiv(objects[n], uints(), ptr >>> 2, words),
    uniform2uiv: (n: number, ptr: number, words: number) => gl.uniform2uiv(objects[n], uints(), ptr >>> 2, words),
    uniform3uiv: (n: number, ptr: number, words: number) => gl.uniform3uiv(objects[n], uints(), ptr >>> 2, words),
    uniform4uiv: (n: number, ptr: number, words: number) => gl.uniform4uiv(objects[n], uints(), ptr >>> 2, words),
    uniformMatrix2fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix2fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix3fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix3fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix4fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix4fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix2x3fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix2x3fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix2x4fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix2x4fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix3x2fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix3x2fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix3x4fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix3x4fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix4x2fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix4x2fv(objects[n], false, floats(), ptr >>> 2, words),
    uniformMatrix4x3fv: (n: number, ptr: number, words: number) =>
      gl.uniformMatrix4x3fv(objects[n], false, floats(), ptr >>> 2, words),

    viewport: (x: number, y: number, w: number, h: number) => gl.viewport(x, y, w, h),
    scissor: (x: number, y: number, w: number, h: number) => gl.scissor(x, y, w, h),
    enable: (cap: number) => gl.enable(cap),
    disable: (cap: number) => gl.disable(cap),
    colorMask: (r: number, g: number, b: number, a: number) => gl.colorMask(r !== 0, g !== 0, b !== 0, a !== 0),
    depthMask: (on: number) => gl.depthMask(on !== 0),
    stencilMask: (mask: number) => gl.stencilMask(mask >>> 0),
    stencilMaskSeparate: (face: number, mask: number) => gl.stencilMaskSeparate(face, mask >>> 0),
    clearColor: (r: number, g: number, b: number, a: number) => gl.clearColor(r, g, b, a),
    clearDepth: (depth: number) => gl.clearDepth(depth),
    clearStencil: (stencil: number) => gl.clearStencil(stencil),
    clear: (mask: number) => gl.clear(mask),
    clearBufferfv: (buffer: number, drawbuffer: number, ptr: number) =>
      gl.clearBufferfv(buffer, drawbuffer, floats().subarray(ptr >>> 2, (ptr >>> 2) + 4)),
    clearBufferiv: (buffer: number, drawbuffer: number, ptr: number) =>
      gl.clearBufferiv(buffer, drawbuffer, ints().subarray(ptr >>> 2, (ptr >>> 2) + 4)),
    clearBufferuiv: (buffer: number, drawbuffer: number, ptr: number) =>
      gl.clearBufferuiv(buffer, drawbuffer, uints().subarray(ptr >>> 2, (ptr >>> 2) + 4)),
    clearBufferfi: (buffer: number, drawbuffer: number, depth: number, stencil: number) =>
      gl.clearBufferfi(buffer, drawbuffer, depth, stencil),
    blendEquationSeparate: (rgb: number, alpha: number) => gl.blendEquationSeparate(rgb, alpha),
    blendFuncSeparate: (srcRgb: number, dstRgb: number, srcAlpha: number, dstAlpha: number) =>
      gl.blendFuncSeparate(srcRgb, dstRgb, srcAlpha, dstAlpha),
    blendColor: (r: number, g: number, b: number, a: number) => gl.blendColor(r, g, b, a),
    depthFunc: (func: number) => gl.depthFunc(func),
    depthRange: (near: number, far: number) => gl.depthRange(near, far),
    stencilFuncSeparate: (face: number, func: number, ref: number, mask: number) =>
      gl.stencilFuncSeparate(face, func, ref, mask >>> 0),
    stencilOpSeparate: (face: number, fail: number, zfail: number, zpass: number) =>
      gl.stencilOpSeparate(face, fail, zfail, zpass),
    cullFace: (mode: number) => gl.cullFace(mode),
    frontFace: (mode: number) => gl.frontFace(mode),
    polygonOffset: (factor: number, units: number) => gl.polygonOffset(factor, units),
    sampleCoverage: (value: number, invert: number) => gl.sampleCoverage(value, invert !== 0),
    lineWidth: (width: number) => gl.lineWidth(width),

    drawArrays: (mode: number, first: number, count: number) => gl.drawArrays(mode, first, count),
    drawElements: (mode: number, count: number, type: number, offset: number) => gl.drawElements(mode, count, type, offset),
    drawArraysInstanced: (mode: number, first: number, count: number, instances: number) =>
      gl.drawArraysInstanced(mode, first, count, instances),
    drawElementsInstanced: (mode: number, count: number, type: number, offset: number, instances: number) =>
      gl.drawElementsInstanced(mode, count, type, offset, instances),
    beginTransformFeedback: (mode: number) => gl.beginTransformFeedback(mode),
    endTransformFeedback: () => gl.endTransformFeedback(),

    readPixels: (x: number, y: number, w: number, h: number, format: number, type: number, owner: number,
      seqno: bigint, entry: number, at: number, len: number) => {
      const out = new Uint8Array(len);
      gl.readPixels(x, y, w, h, format, type, pixelView(out, type));
      bytes.stage(owner, seqno, entry, at, out);
    },
    readPixelsHere: (x: number, y: number, w: number, h: number, format: number, type: number, ptr: number,
      len: number) => gl.readPixels(x, y, w, h, format, type, pixelView(own(ptr, len), type)),
    readPixelsToSnapshot: (x: number, y: number, w: number, h: number) => {
      const out = new Uint8Array(w * h * 4);
      gl.readPixels(x, y, w, h, RGBA, UNSIGNED_BYTE, out);
      return bytes.keep(out);
    },
    readPixelsToBuffer: (x: number, y: number, w: number, h: number, format: number, type: number, offset: number) =>
      gl.readPixels(x, y, w, h, format, type, offset),

    createQuery: () => name(gl.createQuery()),
    deleteQuery: (n: number) => gl.deleteQuery(drop(n)),
    beginQuery: (target: number, n: number) => gl.beginQuery(target, objects[n]),
    endQuery: (target: number) => gl.endQuery(target),
    getQueryParameter: (n: number, pname: number) => Number(gl.getQueryParameter(objects[n], pname)),
    fenceSync: (condition: number, flags: number) => name(gl.fenceSync(condition, flags)),
    deleteSync: (n: number) => gl.deleteSync(drop(n) ?? null),
    getSyncParameter: (n: number, pname: number) => {
      if (!objects[n]) throw new Error(`unknown kgpu fence ${n}: a GPU worker defect`);
      return Number(gl.getSyncParameter(objects[n], pname));
    },
    flush: () => gl.flush(),
    getError: () => gl.getError(),
    isContextLost: () => isLost() ? 1 : 0,
    getParameter: (pname: number, index: number) => {
      const value = gl.getParameter(pname);
      if (typeof value === "number" || typeof value === "boolean") return index === 0 ? Number(value) : NaN;
      return ArrayBuffer.isView(value) ? Number((value as unknown as ArrayLike<number>)[index] ?? NaN) : NaN;
    },
    getExtension: (ptr: number, len: number) => gl.getExtension(text(ptr, len)) === null ? 0 : 1,

    canvasSize: (w: number, h: number) => {
      if (typeof canvas?.transferToImageBitmap !== "function") {
        if (!warnedNoCanvas) console.error("kgpu: the renderer has no canvas to present on");
        warnedNoCanvas = true;
        return 0;
      }
      if (canvas.width !== w) canvas.width = w;
      if (canvas.height !== h) canvas.height = h;
      return 1;
    },
  };
  return {
    imports: (options.checkEachCall ? checked(table) : table) as unknown as WebAssembly.ModuleImports,
    isLost,
    takeBitmap: () => canvas!.transferToImageBitmap!(),
  };
}

/** `GpuWorkerInit.checkEachCall`, for debugging: read `getError` after every
 * call, name the call WebGL refused on the console, and keep each flag for the
 * executor's next drain, so nothing else changes. */
function checked<T extends { getError(): number }>(table: T): T {
  const flags: number[] = [];
  const quiet = new Set(["getError", "isContextLost", "getSyncParameter", "deleteSync"]);
  const calls = Object.entries(table as unknown as Record<string, (...args: unknown[]) => unknown>);
  const wrapped = Object.fromEntries(calls.map(([key, call]) => [key, quiet.has(key) ? call : (...args: unknown[]) => {
    const result = call(...args);
    // Drained as the executor drains: until no flag, and past its 16 flags only
    // far enough for its 17th read to find one, which faults the device. GL
    // keeps each flag at most once until it is read, so a flag already kept is
    // not kept again: seventeen refused calls of one run leave one
    // INVALID_OPERATION and fault their context, not the device. Only a
    // renderer still answering errors after 17 reads is the broken device the
    // executor would find itself: it then sees 17 flags here too.
    let reads = 0;
    for (let flag; reads <= MAX_CHECK_FLAGS && (flag = table.getError()) !== 0; reads++) {
      if (!flags.includes(flag)) flags.push(flag);
      if (reads === 0) console.error(`kgpu: WebGL refused ${key}(${args.join(", ")}): 0x${flag.toString(16)}`);
    }
    if (reads > MAX_CHECK_FLAGS) while (flags.length <= MAX_CHECK_FLAGS) flags.push(0x0502);
    return result;
  }]));
  return { ...wrapped, getError: () => flags.shift() ?? table.getError() } as unknown as T;
}
