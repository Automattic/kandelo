/**
 * The GPU worker: a disposable worker the kernel worker's `KgpuHost` starts
 * to run kgpu submissions through the Rust executor on one renderer.
 *
 * Ownership: the kernel owns contexts, sequence numbers, pins and waits; the
 * executor module (crates/gpu-executor) owns every decision about a record
 * and renders it; this shell owns only transport, and the WebGL 2 context
 * the executor's calls reach (`gl-imports.ts`). It pops forwarded submission bytes from
 * the submission ring into executor memory, where the executor finds whole
 * records (`ge_next`), copies each submit's stream bytes out of the memory
 * group's backing into executor memory -- once, before the executor reads
 * them -- calls `ge_handle`, and pushes the completion a call returns. A submit that ran answers nothing at once
 * (kernel-executor protocol 2): at the end of each pump the shell calls
 * `ge_flush`, which fences the pump's batch, and `ge_poll`, which answers
 * `Retired` for every batch the GPU has completed. WebGL updates a fence's
 * status only between tasks, so while `ge_pending` is nonzero the shell
 * polls again about every millisecond (`#armPoll`). It holds no guest memory
 * except the group backing, reads that only at extents a record names, and
 * never writes it (ruling G5): every readback is read into a fresh buffer
 * and posted on the session port (`KgpuReadback`), and `KgpuHost` writes
 * it into guest memory. A readback is posted only once the executor
 * reports that its context run passed its error check (`runChecked`,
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
 * faulted; and nothing calls back into the executor from inside an
 * import. Every executor call, the poll timer's included,
 * runs inside one guard (`#enter`), so a renderer loss raised inside a
 * call is reported only once the executor has returned. A lost renderer
 * (WebGL context loss) is the worker's own failure: it stops handling
 * records and reports itself failed, so the device is reset.
 *
 * Browsers run this file as a module Worker (`gpu-worker.ts?worker&url`) and
 * it starts itself on its first message; Node starts it through
 * `gpu-worker-node.ts`.
 */
import { ByteRing } from "../device-worker/ring.ts";
import {
  ERRNO,
  KGPU_COMPLETION_SIZE,
  KGPU_EXTENT_SIZE,
  KGPU_MAX_EXTENTS,
  KGPU_MAX_STREAM,
  KGPU_PROTOCOL_VERSION,
  KGPU_RECORD_FIELDS,
} from "../generated/abi.ts";
import { vblankFrameScheduler, type VblankFrameScope } from "../dri/vblank-frames.ts";
import { workerEventLoopTurns } from "../worker-event-loop-turns.ts";
import { createGlImports, createOffscreenWebgl2, type GlImports, type KgpuWebgl2Context } from "./gl-imports.ts";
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
  KGPU_SNAPSHOT,
  type KgpuFrameMessage,
  type KgpuSnapshot,
} from "./protocol.ts";
import { CaptureSink, ReplayBacking } from "./replay-capture.ts";

const F = KGPU_RECORD_FIELDS;
const { EFAULT, EINVAL, ENOMEM } = ERRNO;
/** The executor's text is UTF-8. */
const DECODER = new TextDecoder();
const RENDERER_LOST = "WebGL context lost";
/** The largest pixel readback or upload the shell stages; larger answers
 * ENOMEM. A 4096x4096 RGBA8 image is exactly this, and so is the largest
 * buffer store (kgpu_stream::buf::MAX_SIZE). */
const MAX_READBACK_BYTES = 64 * 1024 * 1024;
/** The largest CPU plane the presenter stages: a 4096 x 4096 plane of
 * 8-byte pixels (the kernel's framebuffer limit and widest format). */
const MAX_PLANE_BYTES = 4096 * 4096 * 8;
/** The room `ge_snapshot` gets for its index: its header, then an entry for
 * each of the most buffer objects the kernel's budget allows and for each of
 * the most streams (crates/gpu-executor `snapshot`). */
const SNAPSHOT_INDEX_BYTES = 16 + 65_536 * 20 + 16_384 * 12;
/** Completions one `ge_poll` call may write. */
const POLL_COMPLETIONS = 64;
/** The poll chain's interval: WebGL updates sync status only between
 * tasks (WebGL 2.0 §5.15), so each poll is its own task. */
const POLL_INTERVAL_MS = 1;
/** `ge_next` with no whole record left, and the room it needs: 16 bytes that
 * name the record, then the most extents a stream can have. */
const NO_RECORD = -1;
const NEXT_HEADER_BYTES = 16, NEXT_BYTES = NEXT_HEADER_BYTES + KGPU_MAX_EXTENTS * KGPU_EXTENT_SIZE;
/** What `ge_handle`, `ge_flush` and `ge_poll` answer once a device run
 * failed its error check (crates/gpu-executor `GE_DEVICE_FAULT`, review
 * I1): the device must be reset, so the worker fails. */
const GE_DEVICE_FAULT = 0xffff_ffff;
const DEVICE_FAULT = "kgpu device work refused a WebGL call";

/** The executor interface this shell speaks (crates/gpu-executor
 * `GE_INTERFACE_VERSION`; `build-wasm.sh` checks the two agree). */
const GE_INTERFACE_VERSION = 21;
/** The same, for code that instantiates an executor without a shell (the
 * crossing bench), so it refuses a stale one too (Task 3 review M8). */
export const SHELL_INTERFACE_VERSION = GE_INTERFACE_VERSION;

interface ExecutorExports {
  memory: WebAssembly.Memory;
  ge_version(): number;
  ge_interface?(): number;
  ge_open(display: number): void;
  ge_alloc(len: number): number;
  ge_free(ptr: number, len: number): void;
  ge_submissions(ptr: number, len: number): number;
  ge_next(outPtr: number, cap: number): number;
  ge_handle(streamPtr: number, streamLen: number, outPtr: number, outCap: number): number;
  ge_flush(): number;
  ge_poll(outPtr: number, cap: number): number;
  ge_pending(): number;
  ge_vblank(timeUs: bigint, displayWidth: number, displayHeight: number, sinkReady: number, outPtr: number, cap: number): number;
  ge_clock(now: number, frames: number): number;
  ge_frame(time: number): number;
  ge_timer(now: number): number;
  ge_snapshot(outPtr: number, cap: number): number;
  ge_restore(ptr: number, len: number): number;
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

/** The WebGL 2 context to render with (null: no renderer), and what only
 * specs use (`testHooks`): how to lose it on purpose, and their observer. */
async function openRenderer(init: GpuWorkerInit):
    Promise<{ context: KgpuWebgl2Context | null; loseContext?: () => void; observer?: KgpuObserver }> {
  if (init.renderer === "null") return { context: null };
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
  const gl = context.gl as { getExtension?(name: string): { loseContext(): void } | null };
  const extension = init.testHooks?.loseContextAfter === undefined ? null : gl.getExtension?.("WEBGL_lose_context") ?? null;
  return { context, ...(extension ? { loseContext: () => extension.loseContext() } : {}), ...(observer ? { observer } : {}) };
}

/** Start the worker from its init message; `report` reaches the kernel
 * worker on the worker's own channel. Resolves once the worker is serving
 * doorbells, or has reported why it cannot. */
export async function startGpuWorker(message: unknown, report: (report: GpuWorkerReport) => void): Promise<void> {
  const fail = (error: unknown) => report({ type: GPU_WORKER_FAILED, message: String(error instanceof Error ? error.message : error).slice(0, 512) });
  if (!validInit(message)) return fail("invalid GPU worker init message");
  const init = message;
  try {
    const { context, loseContext, observer } = await openRenderer(init);
    const bytes = init.executorBytes ?? await (await fetch(init.executorUrl!)).arrayBuffer();
    const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
    const shell = new GpuShell(init, context, memory, fail);
    if (observer) shell.observer = observer;
    const after = init.testHooks?.loseContextAfter;
    if (after !== undefined) {
      if (!loseContext) throw new Error("testHooks.loseContextAfter needs WEBGL_lose_context");
      shell.loseContextAfter(after, loseContext);
    }
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, ...shell.imports() });
    shell.attach(instance.exports as unknown as ExecutorExports);
    if (shell.isLost()) throw new Error(RENDERER_LOST);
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
    const { context } = await openRenderer(init);
    const bytes = message.executorBytes ?? await (await fetch(message.executorUrl!)).arrayBuffer();
    const memory = new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES });
    const shell = new GpuShell(init, context, memory, failed);
    const { instance } = await WebAssembly.instantiate(bytes, { env: { memory }, ...shell.imports() });
    shell.attach(instance.exports as unknown as ExecutorExports);
    if (shell.isLost()) throw new Error(RENDERER_LOST);
    const { frame, frames } = await shell.replay(new Uint8Array(message.replay));
    const result: KgpuReplayResult = { type: "kandelo.kgpu.replay-done.v1", frames, frame };
    port.postMessage(result, frame?.bitmap ? [frame.bitmap] : []);
  } catch (error) {
    failed(error);
  }
}

/** A frame the presenter drew: the picture taken from the canvas (null with
 * no renderer), its size, and the mode and the viewport it fills. */
type DrawnFrame = Pick<KgpuFrameMessage, "bitmap" | "width" | "height" | "mode" | "viewport">;

/** One GPU worker's executor shell: its rings, its import tables (`gl`,
 * `shell`) and the copies those imports make. Exported so host tests drive
 * the same tables the worker runs. */
export class GpuShell {
  readonly #submissions: ByteRing;
  readonly #completions: ByteRing;
  /** Completions the full completion ring has not taken yet, in order. */
  readonly #pending: Uint8Array[] = [];
  #exports: ExecutorExports | null = null;
  /** Executor buffers: one forwarded chunk, and what `ge_next` writes. */
  #chunk = 0;
  #next = 0;
  #stream = 0;
  #out = 0;
  /** Readbacks of the current context run, in order: posted when the
   * executor reports the run's check passed, dropped when it failed. */
  readonly #staged: KgpuReadback[] = [];
  /** The presenter's staged CPU planes, by plane, and the buffer behind each. */
  readonly #planes: Uint8Array[] = [];
  readonly #staging: Uint8Array[] = [];
  /** The frame the presenter drew, until `takeFrame`. */
  #frame: DrawnFrame | null = null;
  /** `KgpuHost` asked for the device contents (`KGPU_SNAPSHOT`), and the
   * executor still has work to finish first. */
  #snapshotAsked = false;
  /** The runs of contents `ge_snapshot` has read so far, and their bytes. */
  #keeping: Uint8Array[] = [];
  #keptBytes = 0;
  /** The contents of the checkpoint this worker restores from
   * (`GpuWorkerInit.snapshot`), each run by where it begins, until the
   * executor lets them go. */
  #restoring: Map<number, Uint8Array> | null = null;
  /** The executor runs the streams of that checkpoint: an extent names a run
   * of `#restoring`, not bytes of the group backing (`snapshotSource`). */
  #fromSnapshot = false;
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
  /** What the display's vblank clock (`ge_clock`) waits for: the timer, when
   * it fires, and the display frame requested, if frames follow the display. */
  #clockTimer: ReturnType<typeof setTimeout> | null = null;
  #clockAt = -1;
  #clockFrame: number | null = null;
  #frames: ReturnType<typeof vblankFrameScheduler>;
  readonly #frameScope: VblankFrameScope;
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
  readonly #gl: GlImports;
  readonly #rendering: boolean;
  readonly memory: WebAssembly.Memory;
  readonly fail: (error: unknown) => void;

  /** `context`: the WebGL 2 context to render with, or null for no renderer. */
  constructor(init: GpuWorkerInit, context: KgpuWebgl2Context | null, memory: WebAssembly.Memory,
    fail: (error: unknown) => void) {
    this.init = init;
    this.memory = memory;
    this.#rendering = context !== null;
    this.#gl = createGlImports(context, {
      memory,
      gather: (extentsPtr, count) => this.#gather(extentsPtr, count),
      plane: which => this.#planes[which]!,
      stage: (owner, seqno, entry, at, bytes) => this.#stage(owner, BigInt.asUintN(64, seqno), entry, at, bytes),
      keep: bytes => this.#keep(bytes),
      kept: at => this.#restoring?.get(at) ?? -EINVAL,
    }, () => this.rendererLost(), { checkEachCall: init.checkEachCall === true });
    this.fail = fail;
    this.#submissions = new ByteRing(init.submissions);
    this.#completions = new ByteRing(init.completions);
    this.#frameScope = init.testHooks?.stalledFrames === true
      // A hidden page: frames exist but never come (testHooks).
      ? { requestAnimationFrame: () => 1, cancelAnimationFrame: () => {}, navigator: { userAgent: "kgpu-test" } }
      : globalThis as VblankFrameScope;
    this.#frames = vblankFrameScheduler(this.#frameScope);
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
    // Reusable buffers for the worker's life: one ring chunk, one `ge_next`
    // answer, one maximal stream and one poll's completions, which
    // `ge_handle`'s also use (protocol.ts sizes the memory).
    this.#chunk = exports.ge_alloc(ByteRing.maxRecordBytes());
    this.#next = exports.ge_alloc(NEXT_BYTES);
    this.#stream = exports.ge_alloc(KGPU_MAX_STREAM);
    this.#out = exports.ge_alloc(POLL_COMPLETIONS * KGPU_COMPLETION_SIZE);
    if (!this.#chunk || !this.#next || !this.#stream || !this.#out) throw new Error("executor could not allocate its transport buffers");
    this.#exports = exports;
    if (this.#rendering) exports.ge_open(this.init.display === true ? 1 : 0);
    if (this.init.snapshot) this.#restore(exports, this.init.snapshot);
  }

  /** Give the executor the index of the device contents of a checkpoint,
   * and keep the contents for its uploads. The executor refuses bytes that
   * are no index: the buffer objects then start zeroed, as after a device
   * reset. */
  #restore(exports: ExecutorExports, [index, ...contents]: Uint8Array[]): void {
    const length = index?.byteLength ?? 0;
    const at = exports.ge_alloc(length);
    if (at !== 0) new Uint8Array(this.memory.buffer, at, length).set(index!);
    const taken = at !== 0 && exports.ge_restore(at, length) === 0;
    exports.ge_free(at, length);
    if (!taken) {
      console.error("kgpu: the device contents of the checkpoint are not a snapshot of this executor");
      return;
    }
    this.#restoring = new Map();
    let begins = 0;
    for (const run of contents) {
      this.#restoring.set(begins, run);
      begins += run.byteLength;
    }
  }

  /** Append a run to the snapshot bytes of a checkpoint: where it begins. */
  #keep(bytes: Uint8Array): number {
    const at = this.#keptBytes;
    if (at + bytes.byteLength > 0x7fff_ffff) return -ENOMEM;
    this.#keeping.push(bytes);
    this.#keptBytes += bytes.byteLength;
    return at;
  }

  /** Answer `KgpuHost`'s request for the device contents, once the executor
   * has handled every forwarded record and holds no unfinished work. Until
   * then, each later entry tries again. */
  #answerSnapshot(): void {
    const exports = this.#exports!;
    if (!this.#snapshotAsked || this.#rendererLost) return;
    if (this.#pending.length > 0 || !this.#submissions.isEmpty() || exports.ge_pending() !== 0) return;
    this.#snapshotAsked = false;
    const index = exports.ge_alloc(SNAPSHOT_INDEX_BYTES);
    if (!index) throw new Error("executor could not allocate the index of a snapshot");
    const length = exports.ge_snapshot(index, SNAPSHOT_INDEX_BYTES);
    if (length >>> 0 === GE_DEVICE_FAULT) throw this.#deviceFault();
    if (length < 0) throw new Error(`ge_snapshot answered ${length}`);
    const snapshot = [new Uint8Array(this.memory.buffer, index, length).slice(), ...this.#keeping.splice(0)];
    this.#keptBytes = 0;
    exports.ge_free(index, SNAPSHOT_INDEX_BYTES);
    const message: KgpuSnapshot = { type: KGPU_SNAPSHOT, snapshot };
    this.init.port.postMessage(message, snapshot.map(run => run.buffer));
  }

  isLost(): boolean {
    return this.#gl.isLost();
  }

  /** The executor's imports. None calls back into the executor. */
  imports(): { gl: WebAssembly.ModuleImports; shell: WebAssembly.ModuleImports } {
    return { gl: this.#gl.imports, shell: {
      frame: (drawn: number, width: number, height: number, mw: number, mh: number, vx: number, vy: number, vw: number,
        vh: number) => {
        this.#frame = { bitmap: drawn ? this.#gl.takeBitmap() : null, width, height, mode: [mw, mh], viewport: [vx, vy, vw, vh] };
      },
      stagePlane: (plane: number, extents: number, count: number, offset: number, pitch: number, x: number, y: number,
        w: number, h: number, bytesPerPixel: number) =>
        this.#stagePlane(plane, extents >>> 0, count, offset >>> 0, pitch >>> 0, x, y, w, h, bytesPerPixel),
      readGuest: (extents: number, count: number, ptr: number, len: number) =>
        this.#readGuest(extents >>> 0, count, ptr >>> 0, len),
      postReadback: (context: number, seqno: bigint, entry: number, at: number, ptr: number, len: number) =>
        this.#postReadback(context >>> 0, BigInt.asUintN(64, seqno), entry >>> 0, at >>> 0, ptr >>> 0, len),
      runChecked: (ok: number) => this.#runChecked(ok !== 0),
      snapshotRelease: () => { this.#restoring = null; },
      snapshotKeep: (ptr: number, len: number) => this.#keep(this.#executorBytes(ptr >>> 0, len).slice()),
      snapshotSource: (on: number) => { this.#fromSnapshot = on !== 0; },
      diag: (ptr: number, len: number) => console.error(this.#text(ptr >>> 0, len)),
      defect: (ptr: number, len: number) => { throw new Error(`kgpu: ${this.#text(ptr >>> 0, len)}: a GPU worker defect`); },
      // Regression replays (slice 7 J8): bytes only, in the order and at
      // the places the executor names (`replay-capture.ts`).
      captureWrite: (ptr: number, len: number) => {
        if (!this.#capture) throw new Error("kgpu: capture bytes with no capture");
        this.#capture.write(this.#executorBytes(ptr >>> 0, len));
      },
      captureCopy: (offset: bigint, len: number) => {
        if (!this.#capture) throw new Error("kgpu: capture bytes with no capture");
        this.#capture.copy(new Uint8Array(this.#groupBuffer()), Number(BigInt.asUintN(64, offset)), len >>> 0);
      },
      replayBacking: (bytes: bigint) =>
        this.#replayBacking ? this.#replayBacking.resize(Number(BigInt.asUintN(64, bytes))) : -EINVAL,
      replayPoke: (at: bigint, ptr: number, len: number) => this.#replayBacking
        ? this.#replayBacking.poke(Number(BigInt.asUintN(64, at)), this.#executorBytes(ptr >>> 0, len)) : -EINVAL,
    } };
  }

  /** The frame drawn since the last call, if any. */
  #takeFrame(): DrawnFrame | null {
    const frame = this.#frame;
    this.#frame = null;
    return frame;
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
      const frame = this.#takeFrame();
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
      if (this.#rendererLost || this.isLost()) throw new Error(RENDERER_LOST);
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
   * checked against the group backing, or a negative errno. With `snapshot`
   * an extent names a run of the snapshot bytes, which `#gather` checks. */
  #extents(extentsPtr: number, count: number, snapshot = false): { offset: number; length: number }[] | number {
    if (count > KGPU_MAX_EXTENTS) return -EINVAL;
    if (extentsPtr + count * KGPU_EXTENT_SIZE > this.memory.buffer.byteLength) return -EFAULT;
    const table = new DataView(this.memory.buffer, extentsPtr, count * KGPU_EXTENT_SIZE);
    const groupBytes = snapshot ? Infinity : this.#groupBuffer().byteLength;
    const extents: { offset: number; length: number }[] = [];
    for (let i = 0; i < count; i++) {
      const offset = Number(table.getBigUint64(i * KGPU_EXTENT_SIZE + F.extent.offset, true));
      const length = table.getUint32(i * KGPU_EXTENT_SIZE + F.extent.len, true);
      if (offset + length > groupBytes) return -EFAULT;
      extents.push({ offset, length });
    }
    return extents;
  }

  /** Stage a CPU plane's `w` x `h` pixels at (`x`, `y`) of a BO whose bytes
   * the extents hold, starting at byte `offset` with rows `pitch` apart, as
   * tight rows in `plane`'s own buffer (Task 8b, review I7): read once from
   * the group backing, never through executor memory. The buffer is reused
   * across vblanks, since a CPU plane is read at every one. 0, or a negative
   * errno. */
  #stagePlane(plane: number, extentsPtr: number, count: number, offset: number, pitch: number, x: number, y: number,
    w: number, h: number, bytesPerPixel: number): number {
    const extents = this.#extents(extentsPtr, count);
    if (typeof extents === "number") return extents;
    const row = w * bytesPerPixel;
    const total = row * h;
    if (!Number.isSafeInteger(total) || total > MAX_PLANE_BYTES) return -ENOMEM;
    if (!(this.#staging[plane]?.byteLength! >= total)) this.#staging[plane] = new Uint8Array(total);
    const out = this.#planes[plane] = this.#staging[plane]!.subarray(0, total);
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
    return 0;
  }

  /** Copy an upload's bytes, extent by extent, out of the group backing
   * into a fresh buffer: the only read of them, so the guest cannot change
   * what the renderer receives after this point. */
  #gather(extentsPtr: number, count: number): Uint8Array | number {
    const snapshot = this.#fromSnapshot;
    const extents = this.#extents(extentsPtr, count, snapshot);
    if (typeof extents === "number") return extents;
    const total = extents.reduce((sum, e) => sum + e.length, 0);
    if (total > MAX_READBACK_BYTES) return -ENOMEM;
    const group = new Uint8Array(this.#groupBuffer());
    const bytes = new Uint8Array(total);
    let at = 0;
    for (const { offset, length } of extents) {
      const from = snapshot ? this.#restoring?.get(offset)?.subarray(0, length) : group.subarray(offset, offset + length);
      if (from?.byteLength !== length) return -EFAULT;
      bytes.set(from, at);
      at += length;
    }
    return bytes;
  }

  /** Copy the bytes the extents cover out of the group backing into
   * `[ptr, ptr+len)` of executor memory, which they must fill exactly, for
   * the executor to check them (a program's interface table) or show them. */
  #readGuest(extentsPtr: number, count: number, ptr: number, len: number): number {
    const src = this.#gather(extentsPtr, count);
    if (typeof src === "number") return src;
    if (src.byteLength !== len) return -EINVAL;
    this.#executorBytes(ptr, len).set(src);
    return 0;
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
    if (!ok) return;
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
    const bytes = this.#executorBytes(ptr, len).slice();
    const readback = { type: KGPU_READBACK, context, seqno, buffer: entry, offset: at, bytes, ordinal: this.#readbacks };
    this.init.port.postMessage(readback, [bytes.buffer]);
    this.#readbacks = (this.#readbacks + 1) >>> 0;
    return 0;
  }

  /** `[ptr, ptr+len)` of executor memory, for a copy the executor asks for. A
   * range outside it is an executor defect, and throws. The view is used at
   * once: executor memory cannot grow inside an import. */
  #executorBytes(ptr: number, len: number): Uint8Array {
    return new Uint8Array(this.memory.buffer, ptr, len);
  }

  #text(ptr: number, len: number): string {
    return DECODER.decode(this.#executorBytes(ptr, len));
  }

  /** The renderer is lost. Every context on it is gone, which only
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
    return new Error(this.isLost() ? RENDERER_LOST : DEVICE_FAULT);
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

  /** Run the display's vblank clock (Task 8a) as the executor says: it decides
   * whether the clock runs (the kernel's `DisplayOp::Clock`, or a display record
   * still to apply; review M4) and which frame or timer is a vblank. A display
   * machine whose CRTC is dark therefore costs no call per frame. */
  #syncClock(): void {
    const wanted = this.init.display === true && this.init.testHooks?.stopVblanks !== true;
    let at = wanted ? this.#exports!.ge_clock(performance.now(), this.#frames ? 1 : 0) : -1;
    if (at < 0) return this.stopVblanks();
    if (this.#frames && this.#clockFrame === null) {
      try {
        this.#clockFrame = this.#frames.requestFrame.call(this.#frameScope, time => {
          this.#clockFrame = null;
          this.#enter(() => { if (this.#exports!.ge_frame(time) !== 0) this.#vblank(time); });
        });
      } catch {
        // A worker whose global cannot animate (no owning document) throws
        // NotSupportedError; such a host has no display to follow.
        this.#frames = undefined;
        at = this.#exports!.ge_clock(performance.now(), 0);
      }
    }
    if (at === this.#clockAt) return;
    if (this.#clockTimer !== null) clearTimeout(this.#clockTimer);
    this.#clockAt = at;
    this.#clockTimer = setTimeout(() => {
      this.#clockTimer = null;
      this.#clockAt = -1;
      const now = performance.now();
      this.#enter(() => { if (this.#exports!.ge_timer(now) !== 0) this.#vblank(now); });
    }, Math.max(0, at - performance.now()));
    (this.#clockTimer as { unref?: () => void }).unref?.();
  }

  /** Stop the vblank clock: it is not wanted, or the worker failed. */
  stopVblanks(): void {
    if (this.#clockTimer !== null) clearTimeout(this.#clockTimer);
    if (this.#clockFrame !== null) this.#frames!.cancelFrame.call(this.#frameScope, this.#clockFrame);
    this.#clockTimer = this.#clockFrame = null;
    this.#clockAt = -1;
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
    const frame = this.#takeFrame();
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
   * acknowledgement of the last frame, the display's size (Task 8b), or a
   * request for the device contents (`KGPU_SNAPSHOT`). */
  message(data: unknown): void {
    if (data !== null && typeof data === "object") {
      const m = data as { type?: unknown; sequence?: unknown; width?: unknown; height?: unknown };
      if (m.type === KGPU_SNAPSHOT) this.#snapshotAsked = true;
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
      this.#answerSnapshot();
      if (!this.#rendererLost) {
        this.#armPoll();
        this.#syncClock();
      }
    } catch (error) {
      // The executor or an import threw (a trap, or a renderer fault): its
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
      if (this.#handleNext()) continue;
      const n = this.#submissions.pop(new Uint8Array(this.memory.buffer, this.#chunk, ByteRing.maxRecordBytes()));
      if (n > 0) {
        if (this.#exports!.ge_submissions(this.#chunk, n) !== 0) throw new Error("the executor refused a forwarded chunk");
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

  /** Push a completion behind any the full ring has not taken yet, with
   * `aux` set to the readbacks posted before it (ruling G5). */
  #emit(completion: Uint8Array): void {
    const view = new DataView(completion.buffer);
    view.setUint32(F.completion.aux, this.#readbacks, true);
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

  /** Hand the executor its next whole record, if there is one, with the bytes of
   * its stream, and emit what it decided now: a context the record's owner
   * change faulted (ruling G4), then the record's own completion, unless it is a
   * submit that ran (its `Retired` comes from `#poll`) or a display record (the
   * next vblank covers it). Returns whether there was one. */
  #handleNext(): boolean {
    const exports = this.#exports!;
    const extents = exports.ge_next(this.#next, NEXT_BYTES);
    if (extents === NO_RECORD) return false;
    if (extents < 0) throw new Error(`malformed kgpu record stream (${extents})`);
    if (this.observer?.record) {
      const [at, length] = new Uint32Array(this.memory.buffer, this.#next, 2);
      this.observer.record(new Uint8Array(this.memory.buffer, at!, length!).slice());
    }
    const streamLength = this.#copyStream(extents);
    const cap = POLL_COMPLETIONS * KGPU_COMPLETION_SIZE;
    const written = exports.ge_handle(this.#stream, streamLength, this.#out, cap);
    if (written >>> 0 === GE_DEVICE_FAULT) throw this.#deviceFault();
    if (written < 0 || written > cap || written % KGPU_COMPLETION_SIZE !== 0) {
      throw new Error(`ge_handle answered ${written}, expected whole completions`);
    }
    const out = new Uint8Array(this.memory.buffer, this.#out, written).slice();
    for (let at = 0; at < written; at += KGPU_COMPLETION_SIZE) this.#emit(out.slice(at, at + KGPU_COMPLETION_SIZE));
    if (this.#loseAfter > 0 && --this.#loseAfter === 0) this.#loseContext!();
    return true;
  }

  /** Copy a submit's stream bytes, extent by extent, from the group backing
   * into the executor's stream buffer: the only read of those bytes. A
   * stream that is too long or reaches past the backing copies nothing, and
   * the executor refuses its length mismatch as a fault of that context. */
  #copyStream(count: number): number {
    const extents = this.#extents(this.#next + NEXT_HEADER_BYTES, count);
    if (typeof extents === "number") return 0;
    const total = extents.reduce((sum, { length }) => sum + length, 0);
    if (total > KGPU_MAX_STREAM) return 0;
    const group = new Uint8Array(this.#groupBuffer());
    // Executor memory may grow inside any call, so views are made fresh.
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
