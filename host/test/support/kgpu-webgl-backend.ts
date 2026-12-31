// The GPU executor's WebGL 2 renderer (crates/gpu-executor/src/webgl) on its
// own, for tests: each method of its `Backend` as a function, over the `gl`
// imports the GPU worker uses and a WebGL 2 context the test supplies.
//
// The module is the renderer built with its methods as exports
// (`build-wasm.sh --renderer-tests`), which this file builds when it is stale.
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ERRNO } from '../../src/generated/abi';
import { createGlImports, type GlOptions, type KgpuWebgl2Context } from '../../src/kgpu/gl-imports';

export const { ENODEV, EIO, EEXIST, ENOENT, EINVAL, EFAULT, ENOMEM, EPROTO } = ERRNO;
export type { KgpuWebgl2Context };

const root = fileURLToPath(new URL('../../..', import.meta.url));
let compiled: WebAssembly.Module | null = null;
function rendererModule(): WebAssembly.Module {
  if (compiled) return compiled;
  const script = join(root, 'crates/gpu-executor/build-wasm.sh');
  const build = (...args: string[]) =>
    execFileSync('bash', [script, '--renderer-tests', ...args], { cwd: root, stdio: 'pipe', maxBuffer: 1 << 26 });
  try { build('--verify-fresh'); } catch { build(); }
  return compiled = new WebAssembly.Module(readFileSync(join(root, 'local-binaries/kandelo_gpu_renderer_tests32.wasm')));
}

/** kgpu_stream::DrawState, field by field (stencil ops are [func, fail,
 * depth fail, depth pass] per face, front first). */
export interface KgpuDrawState {
  flags: number;
  blendEquation: number[];
  blendFunc: number[];
  blendColor: number[];
  depthFunc: number;
  depthRange: number[];
  stencilRef: number;
  stencilValueMask: number;
  stencilWritemask: number;
  stencilOps: number[][];
  cullFace: number;
  frontFace: number;
  polygonOffset: number[];
  sampleCoverageValue: number;
  lineWidth: number;
}

/** GLES 2.0's initial draw-time state, as a new kgpu context has it. */
export const INITIAL_DRAW_STATE: KgpuDrawState = {
  flags: 0, blendEquation: [0x8006, 0x8006], blendFunc: [1, 0, 1, 0], blendColor: [0, 0, 0, 0],
  depthFunc: 0x0201, depthRange: [0, 1], stencilRef: 0, stencilValueMask: 0xffffffff, stencilWritemask: 0xffffffff,
  stencilOps: [[0x0207, 0x1e00, 0x1e00, 0x1e00], [0x0207, 0x1e00, 0x1e00, 0x1e00]], cullFace: 0x0405,
  frontFace: 0x0901, polygonOffset: [0, 0], sampleCoverageValue: 1, lineWidth: 1,
};

/** Its 31 wire words (crates/kgpu-stream `DrawState::to_words`). */
function drawWords(d: KgpuDrawState): Uint32Array {
  const float = (v: number) => new Uint32Array(Float32Array.of(v).buffer)[0]!;
  return Uint32Array.from([d.flags, ...d.blendEquation, ...d.blendFunc, ...d.blendColor.map(float), d.depthFunc,
    ...d.depthRange.map(float), d.stencilRef, d.stencilValueMask, d.stencilWritemask, ...d.stencilOps.flat(),
    d.cullFace, d.frontFace, ...d.polygonOffset.map(float), float(d.sampleCoverageValue), float(d.lineWidth)]);
}

type Bytes = Uint8Array | Uint32Array | Float32Array;
type Argument = number | boolean | null | string | Bytes | number[];
/** Every method but the few below takes its numbers in order, lists of
 * numbers flattened, and bytes as an array (null: none). */
type Method = (...args: Argument[]) => number;

export interface WebglBackend {
  [method: string]: Method;
}
export interface Frame { bitmap: unknown; width: number; height: number; mode: number[]; viewport: number[] }
export interface TestBackend {
  createProgram(context: number, program: number, vertex: string, fragment: string, attributes: [number, string][],
    uniforms: [number, string][], varyings?: string[], mode?: number, blocks?: string[]): number;
  readPixels(context: number, x: number, y: number, w: number, h: number, out: Uint8Array, type?: number): number;
  readBuffer(context: number, buffer: number, twin: number, offset: number, out: Uint8Array): number;
  drawState(context: number, state: KgpuDrawState): number;
  present(frame: Record<string, number | boolean | number[]>): number;
  takeFrame(): Frame | null;
  isLost(): boolean;
  extension(name: string): boolean;
  /** The runs of contents that `boRead`, `surfaceRead`, `storeRead`,
   * `textureRead`, `textureDepthRead`, `renderbufferRead`, `renderbufferDepthRead`,
   * `renderbufferFloatRead`,
   * `surfaceDepthRead` and `surfaceSamplesRead` have appended, in order. */
  kept(): Uint8Array[];
}

/** The renderer over `context`. */
export function createWebgl2Backend(context: KgpuWebgl2Context, onLost: () => void = () => {},
  options: GlOptions & { display?: boolean; snapshot?: Uint8Array[] } = {}): TestBackend & Omit<WebglBackend, keyof TestBackend> {
  const memory = new WebAssembly.Memory({ initial: 32, maximum: 4096 });
  let read = new Uint8Array(0), frame: Frame | null = null;
  const keeping: Uint8Array[] = [];
  let restoring = options.snapshot;
  const begins = (runs: Uint8Array[], index: number) => runs.slice(0, index).reduce((at, run) => at + run.byteLength, 0);
  const errors = (ptr: number, len: number) => new TextDecoder().decode(new Uint8Array(memory.buffer, ptr, len));
  const gl = createGlImports(context, {
    memory,
    // The test's "guest" memory is the module's own.
    gather: (ptr, count) => {
      const extents = new DataView(memory.buffer, ptr, count * 16);
      return Uint8Array.from(Array.from({ length: count }, (_, i) =>
        [...new Uint8Array(memory.buffer, Number(extents.getBigUint64(i * 16, true)), extents.getUint32(i * 16 + 8, true))]).flat());
    },
    plane: () => { throw new Error('no CPU planes here'); },
    stage: (_context, _seqno, _entry, _at, bytes) => { read = bytes; },
    keep: bytes => begins(keeping, keeping.push(bytes) - 1),
    kept: at => restoring?.find((_, index) => begins(restoring!, index) === at) ?? -EINVAL,
  }, onLost, options);
  const instance = new WebAssembly.Instance(rendererModule(), {
    env: { memory },
    gl: gl.imports,
    shell: {
      frame: (drawn: number, width: number, height: number, mw: number, mh: number, ...viewport: number[]) => {
        frame = { bitmap: drawn ? gl.takeBitmap() : null, width, height, mode: [mw, mh], viewport };
      },
      stagePlane: () => -EINVAL,
      readGuest: (extents: number, _count: number, out: number, len: number) => {
        const at = Number(new DataView(memory.buffer).getBigUint64(extents, true));
        new Uint8Array(memory.buffer).copyWithin(out, at, at + len);
        return 0;
      },
      postReadback: () => -EINVAL,
      runChecked: () => {},
      snapshotRelease: () => { restoring = undefined; },
      snapshotKeep: (ptr: number, len: number) =>
        begins(keeping, keeping.push(new Uint8Array(memory.buffer, ptr, len).slice()) - 1),
      snapshotSource: () => { throw new Error('no streams of a checkpoint here'); },
      diag: (ptr: number, len: number) => console.error(errors(ptr, len)),
      defect: (ptr: number, len: number) => { throw new Error(errors(ptr, len)); },
      captureWrite: () => {}, captureCopy: () => {}, replayBacking: () => -EINVAL, replayPoke: () => -EINVAL,
    },
  });
  const exports = instance.exports as unknown as Record<string, (...args: number[]) => number>;

  /** Call export `be_<name>`, with bytes and text passed through the module's
   * memory for the call. */
  const call = (name: string, args: Argument[]): number => {
    const method = exports[`be_${name}`];
    if (!method) throw new Error(`the renderer has no method ${name}`);
    const held: [number, number][] = [];
    const flat = args.flatMap((arg): number[] => {
      if (arg === null) return [0, 0];
      if (Array.isArray(arg)) return arg;
      if (typeof arg === 'number' || typeof arg === 'boolean') return [Number(arg)];
      const bytes = typeof arg === 'string' ? new TextEncoder().encode(arg)
        : new Uint8Array(arg.buffer, arg.byteOffset, arg.byteLength);
      const size = Math.max(bytes.byteLength, 1), ptr = exports.ge_alloc!(size);
      new Uint8Array(memory.buffer).set(bytes, ptr);
      held.push([ptr, size]);
      return [ptr, bytes.byteLength];
    });
    if (flat.length !== method.length) throw new Error(`${name} takes ${method.length} numbers, not ${flat.length}`);
    try {
      return method(...flat);
    } finally {
      for (const [ptr, size] of held) exports.ge_free!(ptr, size);
    }
  };
  const named = (names: [number, string][]) => names.map(([n, name]) => `${n} ${name}\n`).join('');
  const into = (out: Uint8Array, status: number) => {
    if (status === 0) out.set(read);
    return status;
  };
  const own: TestBackend = {
    createProgram: (owner, program, vertex, fragment, attributes, uniforms, varyings = [], mode = 0, blocks = []) =>
      call('createProgram', [owner, program, vertex, fragment, named(attributes), named(uniforms), varyings.join('\n'),
        mode, blocks.join('\n')]),
    readPixels: (owner, x, y, w, h, out, type = 0x1401) =>
      into(out, call('readPixels', [owner, x, y, w, h, type, out.byteLength])),
    readBuffer: (owner, buffer, twin, offset, out) =>
      into(out, call('readBuffer', [owner, buffer, twin, offset, out.byteLength])),
    drawState: (owner, state) => call('drawState', [owner, drawWords(state)]),
    present: frame => call('present', Object.values(frame)),
    takeFrame: () => { const taken = frame; frame = null; return taken; },
    isLost: () => call('isLost', []) !== 0,
    extension: name => call('extension', [name]) !== 0,
    kept: () => keeping,
  };
  call('open', [options.display === true]);
  return new Proxy(own, {
    get: (target, name) => Reflect.get(target, name) ?? ((...args: Argument[]) => call(String(name), args)),
  }) as never;
}
