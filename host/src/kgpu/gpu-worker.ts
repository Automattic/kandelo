/**
 * The GPU worker: a disposable worker the kernel worker's `KgpuHost` starts
 * to run kgpu submissions through the Rust executor on one renderer.
 *
 * Ownership: the kernel owns contexts, sequence numbers, pins and waits; the
 * executor module (crates/gpu-executor) owns every decision about a record;
 * this shell owns only transport. It pops forwarded submission bytes from
 * the submission ring, reassembles whole records, copies each submit's
 * stream bytes out of the memory group's backing into executor memory --
 * once, before the executor reads them -- calls `ge_handle`, and pushes the
 * completion a call returns. A submit that ran answers nothing at once
 * (kernel-executor protocol 2): at the end of each pump the shell calls
 * `ge_flush`, which fences the pump's batch, and `ge_poll`, which answers
 * `Retired` for every batch the GPU has completed. WebGL updates a fence's
 * status only between tasks, so while `ge_pending` is nonzero the shell
 * polls again about every millisecond (`#armPoll`). It holds no guest memory
 * except the group backing, reads that only at extents a record names, and
 * never writes it (ruling G5): every readback is read into a fresh buffer
 * and posted on the session port (`KgpuReadback`), and `KgpuHost` writes
 * it into guest memory. A readback is posted only once the executor
 * reports that its context run passed its error check (`run_checked`,
 * ruling G4), and dropped if the run failed, so nothing a refused call
 * tainted reaches the guest. Each completion the shell pushes carries in
 * `aux` how many readbacks it posted before it, so the kernel worker can
 * hold the completion until they have landed.
 *
 * WHY its own worker: the executor drives a renderer that needs an event
 * loop of its own, and a renderer fault or hang must be containable by
 * terminating one disposable worker. The kernel worker then resets the
 * kernel device (Ruling R15). The worker never blocks: no `Atomics.wait`;
 * it sleeps in its event loop and wakes on payload-free doorbell messages.
 *
 * Executor rules this shell keeps: every pointer it passes is inside a live
 * `ge_alloc` allocation; `ge_handle` answers one completion or none (0),
 * and `ge_poll` whole completions, or the shell treats the worker as
 * faulted; and nothing calls back into the executor from inside a
 * `kgpu_backend` import. Every executor call, the poll timer's included,
 * runs inside one guard (`#enter`), so a renderer loss raised inside a
 * call is reported only once the executor has returned. A context the executor has
 * reported lost gets no stream bytes copied for its later records, since
 * the kernel released that context's pins (Ruling R16). A lost renderer
 * (WebGL context loss) is the worker's own failure: it stops handling
 * records and reports itself failed, so the device is reset.
 *
 * Browsers run this file as a module Worker (`gpu-worker.ts?worker&url`) and
 * it starts itself on its first message; Node starts it through
 * `gpu-worker-node.ts`.
 */
import { ByteRing } from "../device-worker/ring.ts";
import {
  KGPU_COMPLETION_CONTEXT_LOST,
  KGPU_COMPLETION_SIZE,
  KGPU_EXTENT_SIZE,
  KGPU_MAX_EXTENTS,
  KGPU_MAX_STREAM,
  KGPU_OUTBOX_CAPACITY,
  KGPU_PROTOCOL_VERSION,
  KGPU_RECORD_FIELDS,
  KGPU_SUBMISSION_CONTEXT_CREATE,
  KGPU_SUBMISSION_CONTEXT_DESTROY,
  KGPU_SUBMISSION_DISPLAY,
  KGPU_SUBMISSION_SUBMIT,
} from "../generated/abi.ts";
import { VblankClock, vblankFrameScheduler, type VblankFrameScope } from "../dri/vblank-clock.ts";
import { workerEventLoopTurns } from "../worker-event-loop-turns.ts";
import { EFAULT, EINVAL, ENOMEM, decodeDrawState, type KgpuBackend } from "./backend.ts";
import { createNullBackend } from "./null-backend.ts";

/** The bytes one pixel of each glReadPixels type takes in a read the
 * executor hands over (see `KgpuBackend.readPixels`). */
const READ_PIXEL_BYTES = new Map([[0x1401, 4], [0x1406, 16], [0x1404, 16], [0x1405, 16], [0x8368, 4]]);

/** Program sources and names are UTF-8 (the executor checked the names). */
const DECODER = new TextDecoder();
import {
  GPU_EXECUTOR_INITIAL_PAGES,
  GPU_EXECUTOR_MAX_PAGES,
  GPU_WORKER_FAILED,
  GPU_WORKER_INIT,
  GPU_WORKER_READY,
  GPU_REPLAY_INIT,
  KGPU_READBACK,
  type GpuReplayInit,
  type KgpuReplayResult,
  type GpuWorkerInit,
  type GpuWorkerReport,
  type KgpuReadback,
  KGPU_DISPLAY_SIZE,
  KGPU_FRAME,
  KGPU_FRAME_ACK,
  type KgpuFrameMessage,
} from "./protocol.ts";
import { RecordAssembler, streamExtents } from "./records.ts";
import { CaptureSink, ReplayBacking } from "./replay-capture.ts";
import { createOffscreenWebgl2, createWebgl2Backend, type KgpuWebgl2Context } from "./webgl2-backend.ts";

const F = KGPU_RECORD_FIELDS;
const RENDERER_LOST = "WebGL context lost";
/** The largest pixel readback or upload the shell stages; larger answers
 * ENOMEM. A 4096x4096 RGBA8 image is exactly this, and so is the largest
 * buffer store (kgpu_stream::buf::MAX_SIZE). */
const MAX_READBACK_BYTES = 64 * 1024 * 1024;
/** The largest CPU plane the presenter stages: a 4096 x 4096 plane of
 * 8-byte pixels (the kernel's framebuffer limit and widest format). */
const MAX_PLANE_BYTES = 4096 * 4096 * 8;
const GL_UNSIGNED_SHORT = 0x1403, GL_UNSIGNED_INT = 0x1405, GL_HALF_FLOAT = 0x140b;
/** Completions one `ge_poll` call may write. */
const POLL_COMPLETIONS = 64;
/** The poll chain's interval: WebGL updates sync status only between
 * tasks (WebGL 2.0 §5.15), so each poll is its own task. */
const POLL_INTERVAL_MS = 1;
/** What `ge_handle`, `ge_flush` and `ge_poll` answer once a device run
 * failed its error check (crates/gpu-executor `GE_DEVICE_FAULT`, review
 * I1): the device must be reset, so the worker fails. */
const GE_DEVICE_FAULT = 0xffff_ffff;
const DEVICE_FAULT = "kgpu device work refused a WebGL call";

/** The executor interface this shell speaks (crates/gpu-executor
 * `GE_INTERFACE_VERSION`; `build-wasm.sh` checks the two agree). */
const GE_INTERFACE_VERSION = 15;
/** The same, for code that instantiates an executor without a shell (the
 * crossing bench), so it refuses a stale one too (Task 3 review M8). */
export const SHELL_INTERFACE_VERSION = GE_INTERFACE_VERSION;

interface ExecutorExports {
  memory: WebAssembly.Memory;
  ge_version(): number;
  ge_interface?(): number;
  ge_alloc(len: number): number;
  ge_free(ptr: number, len: number): void;
  ge_handle(recordPtr: number, recordLen: number, streamPtr: number, streamLen: number, outPtr: number,
    outCap: number): number;
  ge_flush(): number;
  ge_poll(outPtr: number, cap: number): number;
  ge_pending(): number;
  ge_vblank(timeUs: bigint, displayWidth: number, displayHeight: number, sinkReady: number, outPtr: number, cap: number): number;
  ge_clock(): number;
  /** Regression replays (slice 7 J8), test-only: `replay-capture.ts`. */
  ge_capture(on: number): void;
  ge_replay_feed(ptr: number, len: number): number;
  ge_replay_finish(): number;
  ge_replay_message(outPtr: number, cap: number): number;
}

function validInit(message: unknown): message is GpuWorkerInit {
  const m = message as Partial<GpuWorkerInit> | null;
  return !!m && m.type === GPU_WORKER_INIT
    && m.groupMemory instanceof WebAssembly.Memory
    && m.submissions instanceof SharedArrayBuffer && m.completions instanceof SharedArrayBuffer
    && !!m.port && typeof (m.port as MessagePort).postMessage === "function"
    && (m.renderer === "webgl2" || m.renderer === "null")
    && (m.display === undefined || typeof m.display === "boolean")
    && (m.capture === undefined || typeof m.capture?.channel === "string")
    && (m.executorBytes instanceof ArrayBuffer || typeof m.executorUrl === "string");
}

/** What a test's WebGL 2 factory module may watch of the shell's traffic
 * (`observeKgpuRecord`, `observeKgpuCompletion`): each whole record the
 * worker takes from the kernel, before the executor handles it, and each
 * completion it hands back. Read-only copies, for tests only: the factory
 * is the Node test seam (host/test/support/kgpu-webgl2-double.ts), and the
 * shell decides nothing from them.
 *
 * WHY a factory export and not a patch of this module's classes: Node may
 * run this worker from tsup's bundle (dist/kgpu), whose classes are not
 * the source modules a test imports. */
interface KgpuObserver {
  record?(record: Uint8Array): void;
  completion?(completion: Uint8Array): void;
}

/** The renderer's backend, and (specs only, `testHooks`) how to lose its
 * WebGL context on purpose. */
async function openRenderer(init: GpuWorkerInit, onLost: () => void):
    Promise<{ backend: KgpuBackend; loseContext?: () => void; observer?: KgpuObserver }> {
  if (init.renderer === "null") return { backend: createNullBackend() };
  let context: KgpuWebgl2Context | null;
  let observer: KgpuObserver | undefined;
  if (init.webgl2Factory !== undefined) {
    const factory = await import(/* @vite-ignore */ init.webgl2Factory) as {
      createWebGL2Context?: () => KgpuWebgl2Context;
      observeKgpuRecord?: (record: Uint8Array) => void;
      observeKgpuCompletion?: (completion: Uint8Array) => void;
    };
    if (typeof factory.createWebGL2Context !== "function") throw new Error("WebGL 2 factory exports no createWebGL2Context");
    context = factory.createWebGL2Context();
    if (typeof factory.observeKgpuRecord === "function" || typeof factory.observeKgpuCompletion === "function") {
      observer = { record: factory.observeKgpuRecord, completion: factory.observeKgpuCompletion };
    }
  } else {
    context = createOffscreenWebgl2();
  }
  if (!context) throw new Error("this realm cannot create a WebGL 2 context");
  const backend = createWebgl2Backend(context, onLost,
    { checkEachCall: init.checkEachCall === true, display: init.display === true });
  const gl = context.gl as { getExtension?(name: string): { loseContext(): void } | null };
  const extension = init.testHooks?.loseContextAfter === undefined ? null : gl.getExtension?.("WEBGL_lose_context") ?? null;
  return { backend, ...(extension ? { loseContext: () => extension.loseContext() } : {}), ...(observer ? { observer } : {}) };
}

/** Start the worker from its init message; `report` reaches the kernel
 * worker on the worker's own channel. Resolves once the worker is serving
 * doorbells, or has reported why it cannot. */
export async function startGpuWorker(message: unknown, report: (report: GpuWorkerReport) => void): Promise<void> {
  const fail = (error: unknown) => report({ type: GPU_WORKER_FAILED, message: String(error instanceof Error ? error.message : error).slice(0, 512) });
  if (!validInit(message)) return fail("invalid GPU worker init message");
  const init = message;
  try {
    let shell: GpuShell | null = null;
    let lostBeforeStart = false;
    const { backend, loseContext, observer } = await openRenderer(init, () => {
      if (shell) shell.rendererLost();
      else lostBeforeStart = true;
    });
    const bytes = init.executorBytes ?? await (await fetch(init.executorUrl!)).arrayBuffer();
    const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
    shell = new GpuShell(init, backend, memory, fail);
    if (observer) shell.observer = observer;
    const after = init.testHooks?.loseContextAfter;
    if (after !== undefined) {
      if (!loseContext) throw new Error("testHooks.loseContextAfter needs WEBGL_lose_context");
      shell.loseContextAfter(after, loseContext);
    }
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, kgpu_backend: shell.imports() });
    shell.attach(instance.exports as unknown as ExecutorExports);
    if (lostBeforeStart || backend.isLost()) throw new Error(RENDERER_LOST);
    // Specs only (slice 7 J8): capture from the worker's first record.
    if (init.capture) shell.startCapture(init.capture.channel);
    workerEventLoopTurns().noteMessagesFrom(init.port);
    init.port.onmessage = (event: MessageEvent) => shell.message(event.data);
    report({ type: GPU_WORKER_READY });
    // Records forwarded before the worker was listening are already queued.
    // On a display machine the pump also starts the vblank clock once the
    // executor wants it (`ge_clock`).
    shell.pump();
  } catch (error) {
    fail(error);
  }
}

/** Regression replays (slice 7 J8; `GpuReplayInit`): run one replay
 * through a fresh executor on this worker's WebGL 2 renderer, with no
 * kernel, and post the presenter's last frame (or the failure) on the
 * init's port. Test-only. */
export async function startGpuReplay(message: GpuReplayInit): Promise<void> {
  const port = message.port;
  const failed = (error: unknown) => {
    const result: KgpuReplayResult = {
      type: "kandelo.kgpu.replay-failed.v1",
      message: String(error instanceof Error ? error.message : error).slice(0, 4096),
    };
    port.postMessage(result);
  };
  try {
    if (!(message.replay instanceof ArrayBuffer)) throw new Error("replay init carries no replay bytes");
    // A display machine's shell with no kernel: its rings stay empty and
    // its group backing is the replay's (`ReplayBacking`).
    const init: GpuWorkerInit = {
      type: GPU_WORKER_INIT,
      groupMemory: new WebAssembly.Memory({ initial: 0, maximum: 0 }),
      submissions: ByteRing.create().buffer,
      completions: ByteRing.create().buffer,
      port,
      renderer: "webgl2",
      display: true,
      ...(message.webgl2Factory === undefined ? {} : { webgl2Factory: message.webgl2Factory }),
    };
    let lost = false;
    const { backend } = await openRenderer(init, () => { lost = true; });
    const bytes = message.executorBytes ?? await (await fetch(message.executorUrl!)).arrayBuffer();
    const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
    const shell = new GpuShell(init, backend, memory, failed);
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, kgpu_backend: shell.imports() });
    shell.attach(instance.exports as unknown as ExecutorExports);
    if (lost) throw new Error(RENDERER_LOST);
    const { frame, frames } = await shell.replay(new Uint8Array(message.replay));
    const result: KgpuReplayResult = { type: "kandelo.kgpu.replay-done.v1", frames, frame };
    port.postMessage(result, frame?.bitmap ? [frame.bitmap] : []);
  } catch (error) {
    failed(error);
  }
}

/** One GPU worker's executor shell: its rings, its `kgpu_backend` import
 * table and the copies those imports make. Exported so host tests drive
 * the same import table the worker runs. */
export class GpuShell {
  readonly #submissions: ByteRing;
  readonly #completions: ByteRing;
  readonly #assembler = new RecordAssembler();
  readonly #chunk = new Uint8Array(ByteRing.maxRecordBytes());
  /** Completions the full completion ring has not taken yet, in order. */
  readonly #pending: Uint8Array[] = [];
  /** Contexts the executor reported lost and has not yet seen destroyed. */
  readonly #lost = new Set<number>();
  /** Contexts whose create the shell has handed the executor and whose
   * destroy it has not: only these can join `#lost`, so a loss reported
   * after a context's destroy (a lost renderer answering its pending work)
   * leaves no entry behind for the worker's life. */
  readonly #live = new Set<number>();
  #exports: ExecutorExports | null = null;
  #record = 0;
  #stream = 0;
  #out = 0;
  /** Readbacks of the current context run, in order: posted when the
   * executor reports the run's check passed, dropped when it failed. */
  readonly #staged: KgpuReadback[] = [];
  /** The presenter's staging buffers for CPU planes, by plane. */
  readonly #staging = new Map<string, Uint8Array>();
  /** Readbacks posted on the session port, mod 2^32: the `aux` of every
   * completion pushed after them. */
  #readbacks = 0;
  #failed = false;
  #pumping = false;
  /** The armed poll timer, if any. */
  #pollTimer: ReturnType<typeof setTimeout> | null = null;
  #pollPort: MessagePort | null = null;
  /** The renderer is gone (a lost WebGL context). */
  #rendererLost = false;
  /** The display's vblank clock (a kgpu display machine, Task 8a). */
  #vblankClock: VblankClock | null = null;
  /** The last frame posted, and whether the sink has yet to acknowledge
   * it (Task 8b): the executor draws no new frame until it has. */
  #frameSequence = 0;
  #frameOutstanding = false;
  /** The display size `KgpuHost` reported (0 x 0: none, the mode's). */
  #displaySize: [number, number] = [0, 0];
  /** Specs only (`GpuWorkerInit.testHooks`): records left before the
   * worker loses its WebGL context on purpose, and how. */
  #loseAfter = -1;
  #loseContext: (() => void) | null = null;
  /** Regression replays only (`replay-capture.ts`): the capture being
   * written, or the backing a replay stands in for the group's. */
  #capture: CaptureSink | null = null;
  #replayBacking: ReplayBacking | null = null;

  // Plain fields, not parameter properties: Node's type stripping cannot
  // emit those.
  readonly init: GpuWorkerInit;
  /** A test factory's observer (`KgpuObserver`), or none. */
  observer: KgpuObserver | null = null;
  readonly backend: KgpuBackend;
  readonly memory: WebAssembly.Memory;
  readonly fail: (error: unknown) => void;

  constructor(init: GpuWorkerInit, backend: KgpuBackend, memory: WebAssembly.Memory, fail: (error: unknown) => void) {
    this.init = init;
    this.backend = backend;
    this.memory = memory;
    this.fail = fail;
    this.#submissions = new ByteRing(init.submissions);
    this.#completions = new ByteRing(init.completions);
  }

  attach(exports: ExecutorExports): void {
    if (exports.ge_version() !== KGPU_PROTOCOL_VERSION) {
      throw new Error(`executor speaks kgpu protocol ${exports.ge_version()}, expected ${KGPU_PROTOCOL_VERSION}`);
    }
    // The protocol can stay while the shell interface changes, so a stale
    // executor is named as such here, not left to misread an argument.
    const interfaceVersion = typeof exports.ge_interface === "function" ? exports.ge_interface() : "none";
    if (interfaceVersion !== GE_INTERFACE_VERSION) {
      throw new Error(`executor has shell interface ${interfaceVersion}, expected ${GE_INTERFACE_VERSION}: `
        + "a stale kandelo_gpu_executor32.wasm; rebuild it (crates/gpu-executor/build-wasm.sh) and re-project it");
    }
    // Reusable buffers for the worker's life: one outbox-sized record, one
    // maximal stream and one poll's completions, which `ge_handle`'s single
    // completion also uses (protocol.ts sizes the memory).
    this.#record = exports.ge_alloc(KGPU_OUTBOX_CAPACITY);
    this.#stream = exports.ge_alloc(KGPU_MAX_STREAM);
    this.#out = exports.ge_alloc(POLL_COMPLETIONS * KGPU_COMPLETION_SIZE);
    if (!this.#record || !this.#stream || !this.#out) throw new Error("executor could not allocate its transport buffers");
    this.#exports = exports;
  }

  /** The `kgpu_backend` imports. None calls back into the executor. */
  imports(): WebAssembly.ModuleImports {
    const b = this.backend;
    return {
      create_context: (context: number) => b.createContext(context >>> 0),
      destroy_context: (context: number) => b.destroyContext(context >>> 0),
      create_surface: (context: number, surface: number, width: number, height: number, depth: number, stencil: number,
        rgb: number) =>
        b.createSurface(context >>> 0, surface >>> 0, width >>> 0, height >>> 0, depth >>> 0, stencil >>> 0, rgb !== 0),
      destroy_surface: (context: number, surface: number) => b.destroySurface(context >>> 0, surface >>> 0),
      bind_surface: (context: number, surface: number) => b.bindSurface(context >>> 0, surface >>> 0),
      viewport: (context: number, x: number, y: number, w: number, h: number) => b.viewport(context >>> 0, x, y, w, h),
      clear_color: (context: number, r: number, g: number, bl: number, a: number) => b.clearColor(context >>> 0, r, g, bl, a),
      scissor: (context: number, x: number, y: number, w: number, h: number) => b.scissor(context >>> 0, x, y, w, h),
      set_enabled: (context: number, cap: number, on: number) => b.setEnabled(context >>> 0, cap >>> 0, on >>> 0),
      color_mask: (context: number, r: number, g: number, bl: number, a: number) =>
        b.colorMask(context >>> 0, r >>> 0, g >>> 0, bl >>> 0, a >>> 0),
      depth_mask: (context: number, on: number) => b.depthMask(context >>> 0, on >>> 0),
      stencil_mask: (context: number, front: number, back: number) => b.stencilMask(context >>> 0, front >>> 0, back >>> 0),
      clear_depth: (context: number, depth: number) => b.clearDepth(context >>> 0, depth),
      clear_stencil: (context: number, stencil: number) => b.clearStencil(context >>> 0, stencil),
      get_parameter: (pname: number, index: number) => b.getParameter(pname >>> 0, index >>> 0),
      extension: (ptr: number, len: number) => {
        const name = this.#executorBytes(ptr >>> 0, len >>> 0);
        if (typeof name === "number") return name;
        return b.extension(new TextDecoder().decode(name.slice())) ? 1 : 0;
      },
      clear: (context: number, mask: number) => b.clear(context >>> 0, mask >>> 0),
      clear_buffer: (context: number, buffer: number, drawbuffer: number, kind: number, v0: number, v1: number,
        v2: number, v3: number, depth: number, stencil: number) =>
        b.clearBuffer(context >>> 0, buffer >>> 0, drawbuffer, kind >>> 0, [v0 >>> 0, v1 >>> 0, v2 >>> 0, v3 >>> 0], depth,
          stencil),
      blit_framebuffer: (context: number, read: number, draw: number, sx0: number, sy0: number, sx1: number, sy1: number,
        dx0: number, dy0: number, dx1: number, dy1: number, mask: number, filter: number, width: number, height: number,
        color: number, depth: number, stencil: number) =>
        b.blitFramebuffer(context >>> 0, read >>> 0, draw >>> 0, [sx0, sy0, sx1, sy1], [dx0, dy0, dx1, dy1], mask >>> 0,
          filter >>> 0, [width, height, color >>> 0, depth >>> 0, stencil >>> 0]),
      invalidate_framebuffer: (context: number, framebuffer: number, attachments: number, x: number, y: number,
        w: number, h: number) =>
        b.invalidateFramebuffer(context >>> 0, framebuffer >>> 0, attachments >>> 0, x, y, w, h),
      read_pixels: (context: number, x: number, y: number, w: number, h: number, type: number, seqno: bigint,
        buffer: number, offset: number, len: number) =>
        this.#readPixels(context >>> 0, x, y, w, h, type >>> 0, BigInt.asUintN(64, seqno), buffer >>> 0, offset >>> 0,
          len >>> 0),
      create_texture: (context: number, texture: number, target: number) =>
        b.createTexture(context >>> 0, texture >>> 0, target >>> 0),
      destroy_texture: (context: number, texture: number) => b.destroyTexture(context >>> 0, texture >>> 0),
      texture_image: (context: number, texture: number, face: number, level: number, internalformat: number,
        width: number, height: number, format: number, type: number, hasSrc: number, extents: number, count: number) => {
        let pixels: Uint8Array | null = null;
        if (hasSrc !== 0) {
          const src = this.#gather(extents >>> 0, count >>> 0);
          if (typeof src === "number") return src;
          pixels = src;
        }
        return b.textureImage(context >>> 0, texture >>> 0, face >>> 0, level, internalformat >>> 0, width, height,
          format >>> 0, type >>> 0, pixels);
      },
      texture_sub_image: (context: number, texture: number, face: number, level: number, x: number, y: number,
        width: number, height: number, format: number, type: number, extents: number, count: number) => {
        const src = this.#gather(extents >>> 0, count >>> 0);
        if (typeof src === "number") return src;
        return b.textureSubImage(context >>> 0, texture >>> 0, face >>> 0, level, x, y, width, height, format >>> 0,
          type >>> 0, src);
      },
      texture_copy: (context: number, texture: number, face: number, level: number, internalformat: number,
        x: number, y: number, width: number, height: number) =>
        b.textureCopy(context >>> 0, texture >>> 0, face >>> 0, level, internalformat >>> 0, x, y, width, height),
      texture_copy_sub: (context: number, texture: number, face: number, level: number, xoffset: number,
        yoffset: number, x: number, y: number, width: number, height: number) =>
        b.textureCopySub(context >>> 0, texture >>> 0, face >>> 0, level, xoffset, yoffset, x, y, width, height),
      texture_blit_sub: (context: number, texture: number, face: number, level: number, xoffset: number,
        yoffset: number, x: number, y: number, width: number, height: number, flipY: number) =>
        b.textureBlitSub(context >>> 0, texture >>> 0, face >>> 0, level, xoffset, yoffset, x, y, width, height,
          flipY !== 0),
      read_rgba8: (context: number, x: number, y: number, w: number, h: number, ptr: number, len: number) =>
        this.#readIntoExecutor(context >>> 0, x, y, w, h, ptr >>> 0, len >>> 0),
      texture_sub_image_bytes: (context: number, texture: number, face: number, level: number, x: number, y: number,
        width: number, height: number, format: number, type: number, ptr: number, len: number) => {
        const src = this.#executorBytes(ptr >>> 0, len >>> 0);
        if (typeof src === "number") return src;
        // A copy of its own, as for guest uploads: the renderer takes it
        // at offset 0, which 16-bit pixel views need.
        return b.textureSubImage(context >>> 0, texture >>> 0, face >>> 0, level, x, y, width, height, format >>> 0,
          type >>> 0, src.slice());
      },
      tex_image_3d: (context: number, texture: number, target: number, level: number, internalformat: number,
        width: number, height: number, depth: number, format: number, type: number, hasSrc: number, extents: number,
        count: number) => {
        let pixels: Uint8Array | null = null;
        if (hasSrc !== 0) {
          const src = this.#gather(extents >>> 0, count >>> 0);
          if (typeof src === "number") return src;
          pixels = src;
        }
        return b.texImage3D(context >>> 0, texture >>> 0, target >>> 0, level, internalformat >>> 0, width, height,
          depth, format >>> 0, type >>> 0, pixels);
      },
      tex_sub_image_3d: (context: number, texture: number, target: number, level: number, x: number, y: number,
        z: number, width: number, height: number, depth: number, format: number, type: number, extents: number,
        count: number) => {
        const src = this.#gather(extents >>> 0, count >>> 0);
        if (typeof src === "number") return src;
        return b.texSubImage3D(context >>> 0, texture >>> 0, target >>> 0, level, x, y, z, width, height, depth,
          format >>> 0, type >>> 0, src);
      },
      tex_sub_image_3d_bytes: (context: number, texture: number, target: number, level: number, x: number,
        y: number, z: number, width: number, height: number, depth: number, format: number, type: number,
        ptr: number, len: number) => {
        const src = this.#executorBytes(ptr >>> 0, len >>> 0);
        if (typeof src === "number") return src;
        // A copy of its own, as for `texture_sub_image_bytes`.
        return b.texSubImage3D(context >>> 0, texture >>> 0, target >>> 0, level, x, y, z, width, height, depth,
          format >>> 0, type >>> 0, src.slice());
      },
      depth_stencil_sub_image: (context: number, texture: number, target: number, level: number, x: number,
        y: number, layer: number, width: number, height: number, depthPtr: number, stencilPtr: number,
        count: number) => {
        const depth = this.#executorBytes(depthPtr >>> 0, (count >>> 0) * 4);
        if (typeof depth === "number") return depth;
        const stencil = this.#executorBytes(stencilPtr >>> 0, count >>> 0);
        if (typeof stencil === "number") return stencil;
        // Copies of their own, at offset 0, as for the other uploads from
        // executor memory: the depths are then a Float32Array.
        return b.depthStencilSubImage(context >>> 0, texture >>> 0, target >>> 0, level, x, y, layer, width, height,
          new Float32Array(depth.slice().buffer), stencil.slice());
      },
      tex_copy_sub_3d: (context: number, texture: number, target: number, level: number, xoffset: number,
        yoffset: number, zoffset: number, x: number, y: number, width: number, height: number) =>
        b.textureCopySub3D(context >>> 0, texture >>> 0, target >>> 0, level, xoffset, yoffset, zoffset, x, y,
          width, height),
      tex_sub_image_from_buffer: (context: number, texture: number, target: number, level: number, x: number,
        y: number, z: number, width: number, height: number, depth: number, format: number, type: number,
        buffer: number, offset: number, rowLength: number, imageHeight: number, alignment: number) =>
        b.textureSubImageFromBuffer(context >>> 0, texture >>> 0, target >>> 0, level, x, y, z, width, height,
          depth, format >>> 0, type >>> 0, buffer >>> 0, offset >>> 0, rowLength, imageHeight, alignment >>> 0),
      texture_param: (context: number, texture: number, pname: number, value: number) =>
        b.textureParam(context >>> 0, texture >>> 0, pname >>> 0, value >>> 0),
      texture_param_f: (context: number, texture: number, pname: number, value: number) =>
        b.textureParamF(context >>> 0, texture >>> 0, pname >>> 0, value),
      tex_storage: (context: number, texture: number, target: number, levels: number, internalformat: number,
        width: number, height: number, depth: number) =>
        b.texStorage(context >>> 0, texture >>> 0, target >>> 0, levels, internalformat >>> 0, width, height, depth),
      generate_mipmap: (context: number, texture: number) => b.generateMipmap(context >>> 0, texture >>> 0),
      create_buffer: (context: number, buffer: number, twin: number) => b.createBuffer(context >>> 0, buffer >>> 0, twin >>> 0),
      destroy_buffer: (context: number, buffer: number, twin: number) =>
        b.destroyBuffer(context >>> 0, buffer >>> 0, twin >>> 0),
      buffer_data: (context: number, buffer: number, twin: number, size: number, usage: number, hasSrc: number,
        extents: number, count: number) => {
        let data: Uint8Array | null = null;
        if (hasSrc !== 0) {
          const src = this.#gather(extents >>> 0, count >>> 0);
          if (typeof src === "number") return src;
          data = src;
        }
        return b.bufferData(context >>> 0, buffer >>> 0, twin >>> 0, size >>> 0, usage >>> 0, data);
      },
      buffer_sub_data: (context: number, buffer: number, twin: number, offset: number, extents: number, count: number) => {
        const src = this.#gather(extents >>> 0, count >>> 0);
        if (typeof src === "number") return src;
        return b.bufferSubData(context >>> 0, buffer >>> 0, twin >>> 0, offset >>> 0, src);
      },
      seed_buffer: (context: number, buffer: number, from: number, size: number, usage: number) =>
        b.seedBuffer(context >>> 0, buffer >>> 0, from >>> 0, size >>> 0, usage >>> 0),
      read_guest: (extents: number, count: number, ptr: number, len: number) =>
        this.#readGuest(extents >>> 0, count >>> 0, ptr >>> 0, len >>> 0),
      create_program: (context: number, program: number, vertexPtr: number, vertexCount: number, fragmentPtr: number,
        fragmentCount: number, namesPtr: number, attributes: number, uniforms: number) =>
        this.#createProgram(context >>> 0, program >>> 0, vertexPtr >>> 0, vertexCount >>> 0, fragmentPtr >>> 0,
          fragmentCount >>> 0, namesPtr >>> 0, attributes >>> 0, uniforms >>> 0, 0, 0, 0),
      create_program_es3: (context: number, program: number, vertexPtr: number, vertexCount: number,
        fragmentPtr: number, fragmentCount: number, namesPtr: number, attributes: number, uniforms: number,
        varyings: number, mode: number, blocks: number) =>
        this.#createProgram(context >>> 0, program >>> 0, vertexPtr >>> 0, vertexCount >>> 0, fragmentPtr >>> 0,
          fragmentCount >>> 0, namesPtr >>> 0, attributes >>> 0, uniforms >>> 0, varyings >>> 0, mode >>> 0,
          blocks >>> 0),
      destroy_program: (context: number, program: number) => b.destroyProgram(context >>> 0, program >>> 0),
      use_program: (context: number, program: number) => b.useProgram(context >>> 0, program >>> 0),
      uniform: (context: number, program: number, location: number, type: number, count: number, ptr: number,
        words: number) => {
        // The executor's own memory: a failure is an executor defect.
        const bytes = this.#executorBytes(ptr >>> 0, (words >>> 0) * 4);
        if (typeof bytes === "number") throw new Error(`kgpu: uniform values outside executor memory (${bytes})`);
        // A copy of its own, aligned for the renderer's typed views.
        const values = new Uint32Array(bytes.slice().buffer);
        return b.uniform(context >>> 0, program >>> 0, location >>> 0, type >>> 0, count >>> 0, values);
      },
      read_buffer: (context: number, buffer: number, twin: number, offset: number, seqno: bigint, entry: number,
        at: number, len: number) =>
        this.#readBuffer(context >>> 0, buffer >>> 0, twin >>> 0, offset >>> 0, BigInt.asUintN(64, seqno), entry >>> 0,
          at >>> 0, len >>> 0),
      copy_buffer: (context: number, twin: number, read: number, write: number, readOffset: number,
        writeOffset: number, size: number) =>
        b.copyBuffer(context >>> 0, twin >>> 0, read >>> 0, write >>> 0, readOffset >>> 0, writeOffset >>> 0, size >>> 0),
      read_pixels_to_buffer: (context: number, x: number, y: number, w: number, h: number, type: number,
        buffer: number, offset: number) =>
        b.readPixelsToBuffer(context >>> 0, x, y, w, h, type >>> 0, buffer >>> 0, offset >>> 0),
      uniform_buffer: (context: number, index: number, buffer: number, offset: number, size: number) =>
        b.uniformBuffer(context >>> 0, index >>> 0, buffer >>> 0, offset >>> 0, size >>> 0),
      attrib_pointer: (context: number, index: number, buffer: number, size: number, type: number, normalized: number,
        stride: number, offset: number) =>
        b.attribPointer(context >>> 0, index >>> 0, buffer >>> 0, size, type >>> 0, normalized >>> 0, stride, offset >>> 0),
      attrib_enable: (context: number, index: number, enabled: number) => b.attribEnable(context >>> 0, index >>> 0, enabled >>> 0),
      attrib_current: (context: number, index: number, x: number, y: number, z: number, w: number) =>
        b.attribCurrent(context >>> 0, index >>> 0, x, y, z, w),
      draw_state: (context: number, ptr: number, words: number) => {
        // The executor's own memory: a failure is an executor defect.
        const bytes = this.#executorBytes(ptr >>> 0, (words >>> 0) * 4);
        if (typeof bytes === "number") throw new Error(`kgpu: draw state outside executor memory (${bytes})`);
        b.drawState(context >>> 0, decodeDrawState(new Uint32Array(bytes.slice().buffer)));
      },
      texture_bind: (context: number, unit: number, target: number, texture: number) =>
        b.textureBind(context >>> 0, unit >>> 0, target >>> 0, texture >>> 0),
      texture_bind_black: (context: number, unit: number, target: number, kind: number) =>
        b.textureBindBlack(context >>> 0, unit >>> 0, target >>> 0, kind >>> 0),
      create_sampler: (context: number, sampler: number) => b.createSampler(context >>> 0, sampler >>> 0),
      destroy_sampler: (context: number, sampler: number) => b.destroySampler(context >>> 0, sampler >>> 0),
      sampler_param: (context: number, sampler: number, pname: number, value: number) =>
        b.samplerParam(context >>> 0, sampler >>> 0, pname >>> 0, value >>> 0),
      sampler_param_f: (context: number, sampler: number, pname: number, value: number) =>
        b.samplerParamF(context >>> 0, sampler >>> 0, pname >>> 0, value),
      sampler_bind: (context: number, unit: number, sampler: number) =>
        b.samplerBind(context >>> 0, unit >>> 0, sampler >>> 0),
      draw: (context: number, mode: number, first: number, count: number) =>
        b.draw(context >>> 0, mode >>> 0, first >>> 0, count >>> 0),
      draw_indexed: (context: number, mode: number, count: number, type: number, buffer: number, offset: number) =>
        b.drawIndexed(context >>> 0, mode >>> 0, count >>> 0, type >>> 0, buffer >>> 0, offset >>> 0),
      attrib_i_pointer: (context: number, index: number, buffer: number, size: number, type: number, stride: number,
        offset: number) =>
        b.attribIPointer(context >>> 0, index >>> 0, buffer >>> 0, size, type >>> 0, stride, offset >>> 0),
      attrib_current_i: (context: number, index: number, unsigned: number, x: number, y: number, z: number,
        w: number) => b.attribCurrentI(context >>> 0, index >>> 0, unsigned >>> 0, x >>> 0, y >>> 0, z >>> 0, w >>> 0),
      attrib_divisor: (context: number, index: number, divisor: number) =>
        b.attribDivisor(context >>> 0, index >>> 0, divisor >>> 0),
      draw_instanced: (context: number, mode: number, first: number, count: number, instances: number) =>
        b.drawInstanced(context >>> 0, mode >>> 0, first >>> 0, count >>> 0, instances >>> 0),
      draw_indexed_instanced: (context: number, mode: number, count: number, type: number, buffer: number,
        offset: number, instances: number) =>
        b.drawIndexedInstanced(context >>> 0, mode >>> 0, count >>> 0, type >>> 0, buffer >>> 0, offset >>> 0,
          instances >>> 0),
      feedback_range: (context: number, index: number, buffer: number, offset: number, size: number) =>
        b.feedbackRange(context >>> 0, index >>> 0, buffer >>> 0, offset >>> 0, size >>> 0),
      feedback_draw: (context: number, mode: number, first: number, count: number, instances: number,
        discard: number) =>
        b.feedbackDraw(context >>> 0, mode >>> 0, first >>> 0, count >>> 0, instances >>> 0, discard >>> 0),
      attrib_detach: (context: number, index: number) => b.attribDetach(context >>> 0, index >>> 0),
      query_begin: (context: number, segment: number, target: number) =>
        b.queryBegin(context >>> 0, segment >>> 0, target >>> 0),
      query_end: (context: number, target: number) => b.queryEnd(context >>> 0, target >>> 0),
      query_result: (context: number, segment: number) => b.queryResult(context >>> 0, segment >>> 0),
      query_delete: (context: number, segment: number) => b.queryDelete(context >>> 0, segment >>> 0),
      post_readback: (context: number, seqno: bigint, entry: number, at: number, ptr: number, len: number) =>
        this.#postReadback(context >>> 0, seqno, entry >>> 0, at >>> 0, ptr >>> 0, len >>> 0),
      create_renderbuffer: (context: number, renderbuffer: number) => b.createRenderbuffer(context >>> 0, renderbuffer >>> 0),
      destroy_renderbuffer: (context: number, renderbuffer: number) => b.destroyRenderbuffer(context >>> 0, renderbuffer >>> 0),
      renderbuffer_storage: (context: number, renderbuffer: number, internalformat: number, width: number, height: number) =>
        b.renderbufferStorage(context >>> 0, renderbuffer >>> 0, internalformat >>> 0, width, height),
      renderbuffer_storage_multisample: (context: number, renderbuffer: number, samples: number, internalformat: number,
        width: number, height: number) =>
        b.renderbufferStorageMultisample(context >>> 0, renderbuffer >>> 0, samples, internalformat >>> 0, width, height),
      create_framebuffer: (context: number, framebuffer: number) => b.createFramebuffer(context >>> 0, framebuffer >>> 0),
      destroy_framebuffer: (context: number, framebuffer: number) => b.destroyFramebuffer(context >>> 0, framebuffer >>> 0),
      framebuffer_attach: (context: number, framebuffer: number, attachment: number, kind: number, name: number,
        target: number, level: number) =>
        b.framebufferAttach(context >>> 0, framebuffer >>> 0, attachment >>> 0, kind >>> 0, name >>> 0, target >>> 0, level),
      framebuffer_attach_layer: (context: number, framebuffer: number, attachment: number, name: number, level: number,
        layer: number) =>
        b.framebufferAttachLayer(context >>> 0, framebuffer >>> 0, attachment >>> 0, name >>> 0, level, layer),
      framebuffer_buffers: (context: number, framebuffer: number, draw: number, read: number) =>
        b.framebufferBuffers(context >>> 0, framebuffer >>> 0, draw >>> 0, read >>> 0),
      bind_framebuffer: (context: number, framebuffer: number) => b.bindFramebuffer(context >>> 0, framebuffer >>> 0),
      is_lost: () => (b.isLost() ? 1 : 0),
      fence_insert: () => b.fenceInsert(),
      fence_status: (fence: number) => b.fenceStatus(fence >>> 0),
      fence_delete: (fence: number) => b.fenceDelete(fence >>> 0),
      get_error: () => b.getError() >>> 0,
      release_bindings: () => b.releaseBindings(),
      run_checked: (ok: number) => this.#runChecked(ok !== 0),
      bo_create: (bo: number, width: number, height: number, rgbOnly: number) =>
        b.boCreate(bo >>> 0, width >>> 0, height >>> 0, rgbOnly !== 0),
      bo_destroy: (bo: number) => b.boDestroy(bo >>> 0),
      surface_bo: (context: number, surface: number, anchor: number, width: number, height: number, rgbOnly: number,
        depthBits: number, stencilBits: number, samples: number) =>
        b.surfaceBo(context >>> 0, surface >>> 0, anchor >>> 0, width >>> 0, height >>> 0, rgbOnly !== 0, depthBits >>> 0,
          stencilBits >>> 0, samples >>> 0),
      surface_color: (context: number, surface: number, bo: number) => b.surfaceColor(context >>> 0, surface >>> 0, bo >>> 0),
      surface_resolve: (context: number, surface: number) => b.surfaceResolve(context >>> 0, surface >>> 0),
      zero_bo: (bo: number) => b.zeroBo(bo >>> 0),
      texture_from_bo: (context: number, texture: number, bo: number) =>
        b.textureFromBo(context >>> 0, texture >>> 0, bo >>> 0),
      renderbuffer_from_bo: (context: number, renderbuffer: number, bo: number) =>
        b.renderbufferFromBo(context >>> 0, renderbuffer >>> 0, bo >>> 0),
      image_create: (context: number, key: number, kind: number, object: number, face: number, level: number,
        width: number, height: number, format: number, type: number) =>
        b.imageCreate(context >>> 0, key >>> 0, kind >>> 0, object >>> 0, face >>> 0, level | 0, width | 0, height | 0,
          format >>> 0, type >>> 0),
      image_destroy: (key: number) => b.imageDestroy(key >>> 0),
      texture_from_image: (context: number, texture: number, key: number) =>
        b.textureFromImage(context >>> 0, texture >>> 0, key >>> 0),
      renderbuffer_from_image: (context: number, renderbuffer: number, key: number) =>
        b.renderbufferFromImage(context >>> 0, renderbuffer >>> 0, key >>> 0),
      texture_orphan: (context: number, texture: number) => b.textureOrphan(context >>> 0, texture >>> 0),
      texture_keep: (context: number, texture: number, face: number, level: number, width: number, height: number,
        internalFormat: number, format: number, type: number) =>
        b.textureKeep(context >>> 0, texture >>> 0, face >>> 0, level | 0, width | 0, height | 0,
          internalFormat >>> 0, format >>> 0, type >>> 0),
      scanout_upload: (extents: number, count: number, internalFormat: number, format: number, type: number,
        bytesPerPixel: number, x: number, y: number, w: number, h: number, pitch: number, offset: number) =>
        this.#scanoutUpload(extents >>> 0, count >>> 0, internalFormat >>> 0, format >>> 0, type >>> 0,
          bytesPerPixel >>> 0, x >>> 0, y >>> 0, w >>> 0, h >>> 0, pitch >>> 0, offset >>> 0),
      cursor_upload: (extents: number, count: number, width: number, height: number) => {
        if (this.init.renderer === "null") return b.cursorUpload(new Uint8Array(0), width >>> 0, height >>> 0);
        const pixels = this.#plane(extents >>> 0, count >>> 0, 0, width * 4, 0, 0, width >>> 0, height >>> 0, 4, "cursor");
        return typeof pixels === "number" ? pixels : b.cursorUpload(pixels, width >>> 0, height >>> 0);
      },
      gamma_upload: (ptr: number, entries: number) => {
        if (entries === 0) return b.gammaUpload(null);
        if (entries !== 768) return -EINVAL;
        const bytes = this.#executorBytes(ptr >>> 0, 768 * 2);
        if (typeof bytes === "number") return bytes;
        // Copied: executor memory may move before the backend is done.
        return b.gammaUpload(new Uint16Array(bytes.slice().buffer));
      },
      present: (source: number, sourceArg: number, sx: number, sy: number, sw: number, sh: number, mw: number,
        mh: number, cursor: number, cursorBo: number, cx: number, cy: number, cw: number, ch: number, gamma: number,
        dw: number, dh: number, vx: number, vy: number, vw: number, vh: number) => b.present({
        source: source >>> 0, sourceArg: sourceArg >>> 0, src: [sx >>> 0, sy >>> 0, sw >>> 0, sh >>> 0],
        mode: [mw >>> 0, mh >>> 0], cursor: cursor >>> 0, cursorBo: cursorBo >>> 0, cursorRect: [cx, cy, cw >>> 0, ch >>> 0],
        gamma: gamma !== 0, display: [dw >>> 0, dh >>> 0], viewport: [vx >>> 0, vy >>> 0, vw >>> 0, vh >>> 0],
      }),
      // Regression replays (slice 7 J8): bytes only, in the order and at
      // the places the executor names (`replay-capture.ts`).
      capture_write: (ptr: number, len: number) => {
        const bytes = this.#executorBytes(ptr >>> 0, len >>> 0);
        if (typeof bytes === "number" || !this.#capture) throw new Error("kgpu: capture bytes with no capture");
        this.#capture.write(bytes);
      },
      capture_copy: (offset: bigint, len: number) => {
        if (!this.#capture) throw new Error("kgpu: capture bytes with no capture");
        this.#capture.copy(new Uint8Array(this.#groupBuffer()), Number(BigInt.asUintN(64, offset)), len >>> 0);
      },
      replay_backing: (bytes: bigint) =>
        this.#replayBacking ? this.#replayBacking.resize(Number(BigInt.asUintN(64, bytes))) : -EINVAL,
      replay_poke: (at: bigint, ptr: number, len: number) => {
        const bytes = this.#executorBytes(ptr >>> 0, len >>> 0);
        if (typeof bytes === "number") return bytes;
        return this.#replayBacking ? this.#replayBacking.poke(Number(BigInt.asUintN(64, at)), bytes) : -EINVAL;
      },
      diag: (ptr: number, len: number) => {
        // The executor's own memory: a failure is an executor defect.
        const bytes = this.#executorBytes(ptr >>> 0, len >>> 0);
        if (typeof bytes === "number") throw new Error(`kgpu: diagnostic outside executor memory (${bytes})`);
        console.error(DECODER.decode(bytes.slice()));
      },
    };
  }

  /** The memory group's backing, or a replay's stand-in for it. */
  #groupBuffer(): ArrayBufferLike {
    return (this.#replayBacking?.memory ?? this.init.groupMemory).buffer;
  }

  /** Specs only (slice 7 J8): capture everything the executor consumes
   * from now on; each mark on the channel names the last frame drawn as a
   * present the capture may be packed at. */
  startCapture(channel: string): void {
    this.#capture = new CaptureSink(channel, () => this.#enter(() => {
      this.#exports!.ge_capture(2);
      this.#capture!.marked();
    }));
    this.#exports!.ge_capture(1);
  }

  /** Regression replays (slice 7 J8): feed `replay` to this fresh
   * executor, which runs it (crates/gpu-executor `Replayer`), and resolve
   * with the presenter's last frame once it reaches its named present.
   * The shell moves bytes and takes frames; a failure rejects with the
   * executor's message. */
  async replay(replay: Uint8Array): Promise<{ frame: KgpuFrameMessage | null; frames: number }> {
    const exports = this.#exports!;
    this.#replayBacking = new ReplayBacking();
    const piece = 1 << 20;
    const feed = exports.ge_alloc(piece);
    const message = exports.ge_alloc(4096);
    if (!feed || !message) throw new Error("executor could not allocate the replay's buffers");
    const fail = () => {
      const n = exports.ge_replay_message(message, 4096);
      return new Error(n > 0 ? DECODER.decode(new Uint8Array(this.memory.buffer, message, n).slice()) : "replay failed");
    };
    let last: KgpuFrameMessage | null = null;
    let frames = 0;
    const take = () => {
      const frame = this.backend.takeFrame();
      if (!frame) return;
      last?.bitmap?.close();
      frames++;
      last = {
        type: KGPU_FRAME, sequence: frames, bitmap: frame.bitmap, width: frame.width, height: frame.height,
        mode: frame.mode, viewport: frame.viewport, drawUs: 0, capturedAt: performance.timeOrigin + performance.now(),
      };
    };
    let at = 0;
    for (;;) {
      if (this.#rendererLost || this.backend.isLost()) throw new Error(RENDERER_LOST);
      const n = Math.min(piece, replay.byteLength - at);
      new Uint8Array(this.memory.buffer, feed, n).set(replay.subarray(at, at + n));
      at += n;
      let status = exports.ge_replay_feed(feed, n);
      while (status === 1) {
        take();
        // Let the renderer breathe between frames.
        await new Promise(resolve => setTimeout(resolve, 0));
        status = exports.ge_replay_feed(feed, 0);
      }
      if (status === 2) {
        take();
        return { frame: last, frames };
      }
      if (status !== 0) throw fail();
      if (at === replay.byteLength) {
        if (exports.ge_replay_finish() !== 2) throw fail();
        return { frame: last, frames };
      }
    }
  }

  /** The extent table at `extentsPtr` of executor memory: each extent
   * checked against the group backing, or a negative errno. */
  #extents(extentsPtr: number, count: number): { offset: number; length: number }[] | number {
    if (count > KGPU_MAX_EXTENTS) return -EINVAL;
    if (extentsPtr + count * KGPU_EXTENT_SIZE > this.memory.buffer.byteLength) return -EFAULT;
    const table = new DataView(this.memory.buffer, extentsPtr, count * KGPU_EXTENT_SIZE);
    const groupBytes = this.#groupBuffer().byteLength;
    const extents: { offset: number; length: number }[] = [];
    for (let i = 0; i < count; i++) {
      const offset = Number(table.getBigUint64(i * KGPU_EXTENT_SIZE + F.extent.offset, true));
      const length = table.getUint32(i * KGPU_EXTENT_SIZE + F.extent.len, true);
      if (offset + length > groupBytes) return -EFAULT;
      extents.push({ offset, length });
    }
    return extents;
  }

  /** A CPU plane's `w` x `h` pixels at (`x`, `y`) of a BO whose bytes the
   * extents hold, starting at byte `offset` with rows `pitch` apart, as
   * tight rows in the presenter's own staging buffer (Task 8b, review I7):
   * read once from the group backing, never through executor memory.
   * Reused across vblanks, since a CPU plane is read at every one. */
  #plane(extentsPtr: number, count: number, offset: number, pitch: number, x: number, y: number, w: number, h: number,
    bytesPerPixel: number, which: "scanout" | "cursor"): Uint8Array | number {
    const extents = this.#extents(extentsPtr, count);
    if (typeof extents === "number") return extents;
    const row = w * bytesPerPixel;
    const total = row * h;
    if (!Number.isSafeInteger(total) || total > MAX_PLANE_BYTES) return -ENOMEM;
    let staging = this.#staging.get(which);
    if (!staging || staging.byteLength < total) {
      staging = new Uint8Array(total);
      this.#staging.set(which, staging);
    }
    const out = staging.subarray(0, total);
    const group = new Uint8Array(this.#groupBuffer());
    // Each extent's start within the BO's bytes, for the row lookup.
    let at = 0;
    const starts = extents.map(e => { const start = at; at += e.length; return start; });
    let e = 0;
    for (let r = 0; r < h; r++) {
      let from = offset + (y + r) * pitch + x * bytesPerPixel;
      if (from + row > at) return -EFAULT;
      let done = 0;
      while (done < row) {
        while (e > 0 && from < starts[e]!) e--;
        while (e + 1 < extents.length && from >= starts[e + 1]!) e++;
        const extent = extents[e]!, inside = from - starts[e]!;
        const n = Math.min(row - done, extent.length - inside);
        out.set(group.subarray(extent.offset + inside, extent.offset + inside + n), r * row + done);
        done += n;
        from += n;
      }
    }
    return out;
  }

  #scanoutUpload(extentsPtr: number, count: number, internalFormat: number, format: number, type: number,
    bytesPerPixel: number, x: number, y: number, w: number, h: number, pitch: number, offset: number): number {
    if (![1, 2, 4, 8].includes(bytesPerPixel)) return -EINVAL;
    // With no renderer nothing is drawn, so nothing need be read: the
    // null backend's frames carry no pixels (G13).
    if (this.init.renderer === "null") return this.backend.scanoutUpload(new Uint8Array(0), internalFormat, format, type, w, h);
    const bytes = this.#plane(extentsPtr, count, offset, pitch, x, y, w, h, bytesPerPixel, "scanout");
    if (typeof bytes === "number") return bytes;
    // WebGL 2 takes 16- and 32-bit texels only from views of their width;
    // the staging buffer starts aligned.
    const view = type === GL_UNSIGNED_SHORT || type === GL_HALF_FLOAT
      ? new Uint16Array(bytes.buffer, bytes.byteOffset, bytes.byteLength / 2)
      : type === GL_UNSIGNED_INT ? new Uint32Array(bytes.buffer, bytes.byteOffset, bytes.byteLength / 4) : bytes;
    return this.backend.scanoutUpload(view, internalFormat, format, type, w, h);
  }

  /** Copy an upload's bytes, extent by extent, out of the group backing
   * into a fresh buffer: the only read of them, so the guest cannot change
   * what the renderer receives after this point. */
  #gather(extentsPtr: number, count: number): Uint8Array | number {
    const extents = this.#extents(extentsPtr, count);
    if (typeof extents === "number") return extents;
    const total = extents.reduce((sum, e) => sum + e.length, 0);
    if (total > MAX_READBACK_BYTES) return -ENOMEM;
    const group = new Uint8Array(this.#groupBuffer());
    const bytes = new Uint8Array(total);
    let at = 0;
    for (const { offset, length } of extents) {
      bytes.set(group.subarray(offset, offset + length), at);
      at += length;
    }
    return bytes;
  }

  /** Read pixels into a fresh buffer and stage it as a readback for
   * entry `buffer` of submission `seqno`, at byte `offset` (ruling G5).
   * The executor has checked the entry holds them. */
  #readPixels(context: number, x: number, y: number, w: number, h: number, type: number, seqno: bigint,
    buffer: number, offset: number, len: number): number {
    if (w < 0 || h < 0) return -EINVAL;
    // The executor hands exactly the bytes the read writes: RGBA bytes,
    // or RGBA floats (FLOAT, stream version 21); from stream version 24
    // RGBA ints or unsigned ints (INT, UNSIGNED_INT), or one packed word
    // a pixel (UNSIGNED_INT_2_10_10_10_REV).
    const pixel = READ_PIXEL_BYTES.get(type);
    if (pixel === undefined) return -EINVAL;
    if (len !== w * h * pixel) return -EINVAL;
    if (len > MAX_READBACK_BYTES) return -ENOMEM;
    const bytes = new Uint8Array(len);
    const status = this.backend.readPixels(context, x, y, w, h, bytes, type);
    if (status === 0) this.#stage(context, seqno, buffer, offset, bytes);
    return status;
  }

  /** Copy the bytes the extents cover out of the group backing into
   * `[ptr, ptr+len)` of executor memory, which they must fill exactly, for
   * the executor to check them (a program's interface table). */
  #readGuest(extentsPtr: number, count: number, ptr: number, len: number): number {
    const src = this.#gather(extentsPtr, count);
    if (typeof src === "number") return src;
    if (src.byteLength !== len) return -EINVAL;
    const out = this.#executorBytes(ptr, len);
    if (typeof out === "number") return out;
    out.set(src);
    return 0;
  }

  /** Gather a program's sources from the group backing and its names from
   * executor memory, where the executor checked them, and hand them to the
   * renderer: the attributes', the uniforms', then the captured varyings'
   * (`varyings` of them, in buffer `mode`; none from `create_program`). */
  #createProgram(context: number, program: number, vertexPtr: number, vertexCount: number, fragmentPtr: number,
    fragmentCount: number, namesPtr: number, attributes: number, uniforms: number, varyings: number,
    mode: number, blocks: number): number {
    const vertex = this.#gather(vertexPtr, vertexCount);
    if (typeof vertex === "number") return vertex;
    const fragment = this.#gather(fragmentPtr, fragmentCount);
    if (typeof fragment === "number") return fragment;
    const count = attributes + uniforms + varyings + blocks;
    if (namesPtr + count * 12 > this.memory.buffer.byteLength) return -EFAULT;
    const triples = new DataView(this.memory.buffer, namesPtr, count * 12);
    const names: [number, string][] = [];
    for (let i = 0; i < count; i++) {
      const name = this.#executorBytes(triples.getUint32(i * 12 + 4, true), triples.getUint32(i * 12 + 8, true));
      if (typeof name === "number") return name;
      names.push([triples.getUint32(i * 12, true), DECODER.decode(name.slice())]);
    }
    return this.backend.createProgram(context, program, DECODER.decode(vertex), DECODER.decode(fragment),
      names.slice(0, attributes), names.slice(attributes, attributes + uniforms),
      names.slice(attributes + uniforms, attributes + uniforms + varyings).map(([, name]) => name), mode,
      names.slice(attributes + uniforms + varyings).map(([, name]) => name));
  }

  /** Read a region of a buffer's store into a fresh buffer and stage it as
   * a readback, as for pixels. */
  #readBuffer(context: number, buffer: number, twin: number, offset: number, seqno: bigint, entry: number,
    at: number, len: number): number {
    if (len > MAX_READBACK_BYTES) return -ENOMEM;
    const bytes = new Uint8Array(len);
    const status = this.backend.readBuffer(context, buffer, twin, offset, bytes);
    if (status === 0) this.#stage(context, seqno, entry, at, bytes);
    return status;
  }

  /** Keep one readback until its run's check posts or drops it
   * (`#runChecked`). An empty one
   * has nothing to write and is not posted. */
  #stage(context: number, seqno: bigint, buffer: number, offset: number, bytes: Uint8Array): void {
    if (bytes.byteLength > 0) this.#staged.push({ type: KGPU_READBACK, context, seqno, buffer, offset, bytes, ordinal: 0 });
  }

  /** The executor ended a context run with its error check (ruling G4):
   * post the run's staged readbacks on the session port, each buffer
   * transferred, and count them; or drop them, since a refused call in the
   * run may have read another context's object. The executor reports a
   * run before it hands back any completion that covers the run's work,
   * so a completion's `aux` counts every readback of the work it covers.
   * Every readback staged belongs to the current run: a run ends before
   * another owner's work. */
  #runChecked(ok: boolean): void {
    const staged = this.#staged.splice(0);
    if (!ok) {
      this.backend.forgetState();
      return;
    }
    for (const readback of staged) {
      // Its ordinal is the count posted before it, fixed only now: a
      // dropped run's readbacks take none.
      readback.ordinal = this.#readbacks;
      this.init.port.postMessage(readback, [readback.bytes.buffer]);
      this.#readbacks = (this.#readbacks + 1) >>> 0;
    }
  }

  /** Post bytes the executor computed (an occlusion query's result) as a
   * readback for entry `entry` of submission `seqno` at byte `at`, at
   * once: the executor posts one only outside any context run, and before
   * the completion that covers its submission, so that completion's `aux`
   * counts it as it counts a run's readbacks. */
  #postReadback(context: number, seqno: bigint, entry: number, at: number, ptr: number, len: number): number {
    const view = this.#executorBytes(ptr, len);
    if (typeof view === "number") return view;
    const bytes = view.slice();
    const readback = { type: KGPU_READBACK, context, seqno, buffer: entry, offset: at, bytes, ordinal: this.#readbacks };
    this.init.port.postMessage(readback, [bytes.buffer]);
    this.#readbacks = (this.#readbacks + 1) >>> 0;
    return 0;
  }

  /** `[ptr, ptr+len)` of executor memory, which the executor passes for a
   * copy through its own memory, or -EFAULT outside it. The view is used
   * at once: executor memory cannot grow inside an import. */
  #executorBytes(ptr: number, len: number): Uint8Array | number {
    if (len > MAX_READBACK_BYTES) return -ENOMEM;
    if (ptr + len > this.memory.buffer.byteLength) return -EFAULT;
    return new Uint8Array(this.memory.buffer, ptr, len);
  }

  /** Read RGBA8 pixels of the bound target straight into executor memory
   * (exactly `w*h*4` bytes). */
  #readIntoExecutor(context: number, x: number, y: number, w: number, h: number, ptr: number, len: number): number {
    if (w < 0 || h < 0 || len !== w * h * 4) return -EINVAL;
    const out = this.#executorBytes(ptr, len);
    if (typeof out === "number") return out;
    return this.backend.readPixels(context, x, y, w, h, out);
  }

  /** The backend lost its renderer. Every context on it is gone, which only
   * a device reset expresses truthfully: report this worker failed, so
   * KgpuHost terminates it and resets the kernel device once it is gone
   * (R15), rather than keep claiming a renderer. Inside a pump the event
   * came from a GL call the executor made, so the report waits until the
   * executor has returned. */
  rendererLost(): void {
    this.#rendererLost = true;
    if (!this.#pumping) this.#failRendererLost();
  }

  /** A device run failed its error check (`GE_DEVICE_FAULT`). If the
   * renderer is lost by then, the loss is the cause: a WebGL call made
   * after the context was lost (before the browser dispatches its event,
   * or after the specs' `loseContext`) fails like a refused call, and the
   * report must name the loss, not a refused call (slice 7 Task 3, J5). */
  #deviceFault(): Error {
    return new Error(this.backend.isLost() ? RENDERER_LOST : DEVICE_FAULT);
  }

  #failRendererLost(): void {
    if (this.#failed) return;
    this.#failed = true;
    this.stopVblanks();
    this.fail(new Error(RENDERER_LOST));
  }

  /** Specs only: lose the WebGL context, as a browser may at any time,
   * once `records` more records have been handled. */
  loseContextAfter(records: number, lose: () => void): void {
    this.#loseAfter = records;
    this.#loseContext = lose;
  }

  /** Run the display's vblank clock (Task 8a): display frames where they
   * follow the display (`vblankFrameScheduler`), else, and whenever frames
   * stop (a hidden page), the timer at the mode's 60 Hz. Each vblank asks
   * the executor to apply the display records received since the last one
   * and pushes its `Vblank` completion, stamped on the kernel worker's
   * clock. On Node and over the null backend the same clock runs over its
   * timer (ruling G13). */
  startVblanks(): void {
    if (this.#vblankClock) return;
    const scope: VblankFrameScope = this.init.testHooks?.stalledFrames === true
      // A hidden page: frames exist but never come (testHooks).
      ? { requestAnimationFrame: () => 1, cancelAnimationFrame: () => {}, navigator: { userAgent: "kgpu-test" } }
      : globalThis as VblankFrameScope;
    const frames = vblankFrameScheduler(scope);
    const clock = new VblankClock({
      now: () => performance.now(),
      setTimer: (callback, delayMs) => {
        const timer = setTimeout(callback, delayMs);
        (timer as { unref?: () => void }).unref?.();
        return timer;
      },
      clearTimer: timer => clearTimeout(timer as ReturnType<typeof setTimeout>),
      ...(frames ? {
        requestFrame: (callback: (time: number) => void) => frames.requestFrame.call(scope, callback),
        cancelFrame: (handle: unknown) => frames.cancelFrame.call(scope, handle as number),
      } : {}),
    }, timeMs => this.#enter(() => this.#vblank(timeMs)));
    this.#vblankClock = clock;
    clock.start();
  }

  /** Run the vblank clock exactly while the executor says it is needed
   * (`ge_clock`: the kernel's `DisplayOp::Clock`, or a display record still
   * to apply; Task 8a review M4). Rust decides; the shell only starts and
   * stops the clock, so a display machine whose CRTC is dark costs no
   * executor call, doorbell or kernel entry per frame. */
  #syncClock(): void {
    if (this.init.display !== true || this.init.testHooks?.stopVblanks === true) return;
    if (this.#exports!.ge_clock() !== 0) this.startVblanks();
    else this.stopVblanks();
  }

  /** Stop the vblank clock: the worker failed, or is being retired. */
  stopVblanks(): void {
    this.#vblankClock?.stop();
    this.#vblankClock = null;
  }

  /** One vblank at `timeMs` of this worker's clock: the executor's
   * `Vblank` (inside the one executor guard, review M4), then whatever
   * fences have signaled, and a doorbell if the kernel worker must look. */
  #vblank(timeMs: number): void {
    const exports = this.#exports!;
    // The kernel worker's `performance.now()` timeline, in microseconds.
    const origin = this.init.kernelTimeOrigin ?? performance.timeOrigin;
    const timeUs = BigInt(Math.max(0, Math.round((performance.timeOrigin + timeMs - origin) * 1000)));
    const cap = POLL_COMPLETIONS * KGPU_COMPLETION_SIZE;
    const started = performance.now();
    const written = exports.ge_vblank(timeUs, this.#displaySize[0], this.#displaySize[1], this.#frameOutstanding ? 0 : 1,
      this.#out, cap);
    if (written >>> 0 === GE_DEVICE_FAULT) throw this.#deviceFault();
    if (written !== KGPU_COMPLETION_SIZE) throw new Error(`ge_vblank answered ${written}, expected one completion`);
    // A frame the presenter drew and took in this vblank goes to the sink
    // (Task 8b, ruling G2); the executor drew one only if the last was
    // acknowledged, so at most one is ever outstanding.
    const frame = this.backend.takeFrame();
    if (frame) {
      this.#frameSequence = (this.#frameSequence + 1) >>> 0;
      this.#frameOutstanding = true;
      const message: KgpuFrameMessage = {
        type: KGPU_FRAME, sequence: this.#frameSequence, bitmap: frame.bitmap, width: frame.width, height: frame.height,
        mode: frame.mode, viewport: frame.viewport,
        drawUs: Math.round((performance.now() - started) * 1000), capturedAt: performance.timeOrigin + performance.now(),
      };
      this.init.port.postMessage(message, frame.bitmap ? [frame.bitmap] : []);
    }
    this.#emit(new Uint8Array(this.memory.buffer, this.#out, written).slice());
    this.#poll();
    if (this.#completions.wakeConsumer()) this.init.port.postMessage(null);
  }

  /** A message on the session port: a doorbell (null), the sink's
   * acknowledgement of the last frame, or the display's size (Task 8b). */
  message(data: unknown): void {
    if (data !== null && typeof data === "object") {
      const m = data as { type?: unknown; sequence?: unknown; width?: unknown; height?: unknown };
      if (m.type === KGPU_FRAME_ACK) {
        if (m.sequence === this.#frameSequence) this.#frameOutstanding = false;
        return;
      }
      if (m.type === KGPU_DISPLAY_SIZE && Number.isInteger(m.width) && Number.isInteger(m.height)) {
        // The executor decides what the size means (0 x 0: the mode's).
        this.#displaySize = [Math.min(Math.max(m.width as number, 0), 4096), Math.min(Math.max(m.height as number, 0), 4096)];
        return;
      }
    }
    this.pump();
  }

  /** Doorbell, and the poll timer: move every record and completion that
   * can move now. */
  pump(): void {
    this.#enter(() => this.#run());
  }

  /** Run `work`, which calls into the executor, as the only executor
   * activity: never re-entrantly, never after a failure, and with a
   * renderer loss raised inside it reported only once it has returned.
   * Then keep polling while the executor has fenced work. */
  #enter(work: () => void): void {
    if (this.#failed || this.#pumping || !this.#exports) return;
    this.#pumping = true;
    try {
      work();
      if (!this.#rendererLost) {
        this.#armPoll();
        this.#syncClock();
      }
    } catch (error) {
      // The executor or a backend threw (a trap, or a renderer fault): its
      // state can no longer be trusted, so stop and let KgpuHost terminate
      // this worker and reset the kernel device.
      this.#failed = true;
      this.stopVblanks();
      this.fail(error);
    } finally {
      this.#pumping = false;
    }
    if (this.#rendererLost) this.#failRendererLost();
  }

  /** While the executor holds fenced batches, poll again in a later task.
   *
   * WHY the timer posts a message that polls: browsers stretch a timer set
   * from a chain of timers to 4 ms, and then programs learn of finished work
   * that much later. A message task starts no such chain. */
  #armPoll(): void {
    if (this.#pollTimer !== null || this.#exports!.ge_pending() === 0) return;
    this.#pollTimer = setTimeout(() => this.#pollTurn().postMessage(null), POLL_INTERVAL_MS);
  }

  /** The port that polls when posted to, made at the first poll. */
  #pollTurn(): MessagePort {
    if (this.#pollPort === null) {
      const { port1, port2 } = new MessageChannel();
      port1.onmessage = () => {
        this.#pollTimer = null;
        this.pump();
      };
      this.#pollPort = port2;
    }
    return this.#pollPort;
  }

  #run(): void {
    let doorbell = false;
    for (;;) {
      // Records after a renderer loss are moot: the device is being reset.
      if (this.#rendererLost) return;
      if (this.#pendingBlocked()) break;
      if (this.#handleStaged()) continue;
      const n = this.#submissions.pop(this.#chunk);
      if (n > 0) {
        this.#assembler.append(this.#chunk.subarray(0, n));
        continue;
      }
      if (this.#submissions.idle()) break;
    }
    if (!this.#rendererLost) {
      // End the pump's batch, then answer every batch already complete.
      // Wasm answers i32, so the executor's u32::MAX arrives as -1.
      if (this.#exports!.ge_flush() >>> 0 === GE_DEVICE_FAULT) throw this.#deviceFault();
      this.#poll();
    }
    if (this.#completions.wakeConsumer()) doorbell = true;
    if (this.#submissions.wakeProducer()) doorbell = true;
    if (doorbell) this.init.port.postMessage(null);
  }

  /** Push the completions that waited for room. Returns whether some still
   * wait: the ring then holds the blocked mark, so the host rings once it
   * has made room. */
  #pendingBlocked(): boolean {
    for (;;) {
      while (this.#pending.length > 0 && this.#completions.push(this.#pending[0]!)) this.#pending.shift();
      if (this.#pending.length === 0) return false;
      if (this.#completions.blocked(KGPU_COMPLETION_SIZE)) return true;
    }
  }

  /** Handle every whole staged record while completions can be queued;
   * returns whether it handled any. */
  #handleStaged(): boolean {
    let handled = false;
    for (let record; this.#pending.length === 0 && !this.#rendererLost && (record = this.#assembler.next()) !== null;) {
      this.observer?.record?.(record.slice());
      this.#handle(record);
      handled = true;
    }
    return handled;
  }

  /** Push a completion behind any the full ring has not taken yet, with
   * `aux` set to the readbacks posted before it (ruling G5). */
  #emit(completion: Uint8Array): void {
    const view = new DataView(completion.buffer);
    view.setUint32(F.completion.aux, this.#readbacks, true);
    if (view.getUint32(F.completion.kind, true) === KGPU_COMPLETION_CONTEXT_LOST) {
      const context = view.getUint32(F.completion.context, true);
      if (this.#live.has(context)) this.#lost.add(context);
    }
    this.observer?.completion?.(completion.slice());
    if (this.#pending.length > 0 || !this.#completions.push(completion)) this.#pending.push(completion);
  }

  /** Every completion the executor has decided (`ge_poll`), in order. Ends
   * a pump and a vblank, so whatever the full ring left over must ask for a
   * doorbell here: no later pass is certain. */
  #poll(): void {
    const exports = this.#exports!;
    const cap = POLL_COMPLETIONS * KGPU_COMPLETION_SIZE;
    for (;;) {
      const written = exports.ge_poll(this.#out, cap);
      if (written >>> 0 === GE_DEVICE_FAULT) throw this.#deviceFault();
      if (written < 0 || written > cap || written % KGPU_COMPLETION_SIZE !== 0) {
        throw new Error(`ge_poll answered ${written}, expected whole completions`);
      }
      const out = new Uint8Array(this.memory.buffer, this.#out, written).slice();
      for (let at = 0; at < written; at += KGPU_COMPLETION_SIZE) {
        this.#emit(out.slice(at, at + KGPU_COMPLETION_SIZE));
      }
      if (written < cap) break;
    }
    this.#pendingBlocked();
  }

  /** Hand one record to the executor and emit what it decided now: a
   * context the record's owner change faulted (ruling G4), then the
   * record's own completion, unless it is a submit that ran (its
   * `Retired` comes from `#poll`). */
  #handle(record: Uint8Array): void {
    const exports = this.#exports!;
    const view = new DataView(record.buffer, record.byteOffset, record.byteLength);
    const kind = view.getUint32(F.submission.kind, true);
    const context = view.getUint32(F.submission.context, true);
    // Executor memory may grow inside any call, so views are made fresh.
    new Uint8Array(this.memory.buffer, this.#record, record.byteLength).set(record);
    if (kind === KGPU_SUBMISSION_CONTEXT_CREATE) this.#live.add(context);
    const streamLength = kind === KGPU_SUBMISSION_SUBMIT && !this.#lost.has(context) ? this.#copyStream(record) : 0;
    const cap = POLL_COMPLETIONS * KGPU_COMPLETION_SIZE;
    const written = exports.ge_handle(this.#record, record.byteLength, this.#stream, streamLength, this.#out, cap);
    if (written >>> 0 === GE_DEVICE_FAULT) throw this.#deviceFault();
    // Every completion the record decided, the record's own last; a
    // submit that ran may answer none (interface 4: never dropped), and a
    // display record answers none: the next vblank covers it (interface 7).
    const own = kind === KGPU_SUBMISSION_SUBMIT || kind === KGPU_SUBMISSION_DISPLAY ? 0 : KGPU_COMPLETION_SIZE;
    if (written < own || written > cap || written % KGPU_COMPLETION_SIZE !== 0) {
      throw new Error(`ge_handle answered ${written}, expected whole completions`);
    }
    const out = new Uint8Array(this.memory.buffer, this.#out, written).slice();
    for (let at = 0; at < written; at += KGPU_COMPLETION_SIZE) this.#emit(out.slice(at, at + KGPU_COMPLETION_SIZE));
    if (kind === KGPU_SUBMISSION_CONTEXT_DESTROY) {
      this.#live.delete(context);
      this.#lost.delete(context);
    }
    if (this.#loseAfter > 0 && --this.#loseAfter === 0) this.#loseContext!();
  }

  /** Copy a submit's stream bytes, extent by extent, from the group backing
   * into the executor's stream buffer: the only read of those bytes. A
   * stream that is too long or reaches past the backing copies nothing, and
   * the executor refuses its length mismatch as a fault of that context. */
  #copyStream(record: Uint8Array): number {
    const extents = streamExtents(record);
    const group = new Uint8Array(this.#groupBuffer());
    let total = 0;
    for (const { offset, length } of extents) {
      if (offset + length > group.byteLength) return 0;
      total += length;
    }
    if (total > KGPU_MAX_STREAM) return 0;
    const target = new Uint8Array(this.memory.buffer, this.#stream, total);
    let at = 0;
    for (const { offset, length } of extents) {
      target.set(group.subarray(offset, offset + length), at);
      at += length;
    }
    return total;
  }
}

// A browser module Worker starts itself from its first message.
const scope = globalThis as unknown as {
  WorkerGlobalScope?: unknown;
  postMessage?: (message: unknown) => void;
  addEventListener?: (type: string, listener: (event: MessageEvent) => void, options?: { once?: boolean }) => void;
};
if (scope.WorkerGlobalScope !== undefined && typeof scope.addEventListener === "function") {
  // [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] This Worker is idle
  // while nothing draws, and drawing again can take it several messages.
  workerEventLoopTurns();
  scope.addEventListener("message", (event) => {
    if ((event.data as { type?: unknown } | null)?.type === GPU_REPLAY_INIT) void startGpuReplay(event.data as GpuReplayInit);
    else void startGpuWorker(event.data, (report) => scope.postMessage!(report));
  }, { once: true });
}
