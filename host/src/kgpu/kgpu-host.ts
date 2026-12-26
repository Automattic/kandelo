/**
 * The kernel worker's side of the kgpu device: it moves records between the
 * kernel and a disposable GPU worker.
 *
 * Ownership: the kernel owns the device -- contexts, sequence numbers, pins,
 * waits, and what a lost or reset device means for each guest
 * (crates/runtime-core/src/dri/kgpu). The GPU worker and its Rust executor
 * own what a record does. `KgpuHost` owns only the worker's lifecycle and the
 * transport: it drains the kernel outbox into the submission ring, feeds the
 * completion ring back to the kernel, rings payload-free doorbells, and
 * writes the GPU worker's readbacks into guest memory (ruling G5).
 *
 * WHY each step is where it is:
 * - The worker starts lazily on the first kick: most machines never render,
 *   and a GPU worker holds a renderer and a 16 MiB executor memory.
 * - A kick arrives inside a kernel entry, so it only schedules work; every
 *   kernel call here is its own later entry, retried after contention.
 * - The kernel is drained only when the previous drain has gone into the
 *   ring, so a stalled worker backs pressure up into the kernel outbox,
 *   where a guest submit answers EAGAIN and is retried (Ruling R13), rather
 *   than into unbounded host memory.
 * - The GPU worker never writes guest memory (ruling G5, R21/R22). It posts
 *   each readback on the session port, naming the submission, the table
 *   entry and the offset in it, and this host writes the bytes at the
 *   entry's WRITE extents, parsed from the record it forwarded. Each
 *   completion carries in `aux` the readbacks the worker posted before it,
 *   and is handed to the kernel only once that many have been written, so
 *   a wait never returns before its readback landed. The pins that keep
 *   those frames are released only by that completion.
 * - When the worker exits, errors, reports a fault, or breaks the protocol,
 *   its session port is closed first, then it is terminated, and only once
 *   termination has completed does the kernel reset the device
 *   (`kernel_kgpu_reset`, Ruling R15). In browsers `terminate()` returns
 *   before the worker has stopped, but a worker that outlives it can only
 *   read guest memory: its port reaches no listener and its rings are no
 *   longer read, so nothing it produces reaches guest memory or the kernel.
 * - The kernel decides whether and when the device restarts (ruling G6):
 *   `kernel_kgpu_reset` answers a delay in ms, or -1 to stay down (at most
 *   three resets in 60 s restart, so a crash-looping renderer cannot
 *   churn). This host only obeys it: after the delay it starts a new worker
 *   and only once that is ready sets the renderer again. Until then a
 *   context create waits (the kernel answers EAGAIN, which the host
 *   retries); a device the kernel keeps down answers ENODEV, and stays so until
 *   the embedder calls `restart()`.
 * - The wait is bounded by the kernel (slice 7 ruling T1): from the reset
 *   until the restart serves, this host asks `kernel_kgpu_watchdog` when
 *   the kernel says, and a restart that has not served within the kernel's
 *   bound (10 s) is answered `KGPU_RESTART_TIMED_OUT`. The kernel has then
 *   declared the device down and woken the waiting creates with ENODEV;
 *   this host stops the worker it was starting and reports `down`.
 * - The worker addresses one backing: that of the memory group the kernel
 *   created with the GPU attribute (`groupMemory`). When that group ends,
 *   the kernel has already detached the device from the worker
 *   (`backingEnded`): this host stops the worker and reports it gone, and
 *   the kernel answers `KGPU_RESTART_AWAITS_BACKING`, which is not a fault
 *   and not counted against the restart limit. The device is then
 *   `parked`: no worker runs. When a group with the GPU gets its backing
 *   (`backingStarted`), the kernel's restart begins and this host starts
 *   the worker on that backing. A context create in between waits for it.
 */
import { ByteRing } from "../device-worker/ring";
import { retryKernelEntryResult } from "../kernel-entry-retry";
import type { WorkerHandle } from "../worker-adapter";
import {
  KGPU_COMPLETION_CONTEXT_LOST, KGPU_COMPLETION_RETIRED, KGPU_COMPLETION_SIZE, KGPU_COMPLETION_VBLANK, KGPU_OUTBOX_CAPACITY,
  KGPU_RECORD_FIELDS,
} from "../generated/abi";
import {
  GPU_WORKER_FAILED,
  GPU_WORKER_INIT,
  GPU_WORKER_READY,
  KGPU_DISPLAY_SIZE,
  KGPU_FRAME,
  KGPU_FRAME_ACK,
  KGPU_READBACK,
  type GpuWorkerInit,
  type KgpuFrameAck,
  type KgpuFrameMessage,
  type KgpuExecutorSource,
  type KgpuReadback,
  type KgpuRenderer,
} from "./protocol";
import { submissionRecordLength, writeExtents, type WriteExtents } from "./records";

/** The kernel exports the host drives, each its own kernel entry. Each may
 * throw `KernelReentrantEntryError` under contention and is then retried. */
/** What the kernel worker records of a relayed frame (`onFrame`). */
export interface KgpuFrameStats {
  width: number;
  height: number;
  drawUs: number;
  /** The CRTC's mode, 0 x 0 with none. */
  mode: [number, number];
  /** Where the mode lies in the frame: x, y, w, h from the top left. */
  viewport: [number, number, number, number];
}

/** `kernel_kgpu_watchdog`'s answer when a restart did not serve within
 * the kernel's bound (runtime-core `kgpu::RESTART_TIMED_OUT`). */
export const KGPU_RESTART_TIMED_OUT = -2;

/** `kernel_kgpu_reset`'s answer when no memory group has the GPU
 * (runtime-core `kgpu::RESTART_AWAITS_BACKING`): there is no backing for a
 * worker to address, so none starts until the kernel creates one. */
export const KGPU_RESTART_AWAITS_BACKING = -3;

/** `count` non-negative integers below 2^31 from a GPU worker's frame
 * field, or zeros if it is not that: the stats slots never hold a guess. */
function frameInts(value: unknown, count: number): number[] {
  const ok = Array.isArray(value) && value.length === count
    && value.every(v => Number.isInteger(v) && v >= 0 && v <= 0x7fffffff);
  return ok ? (value as number[]).slice() : new Array<number>(count).fill(0);
}

export interface KgpuKernelPort {
  drain(): Uint8Array;
  complete(records: Uint8Array): number;
  /** The restart delay in ms the kernel decided, -1 to stay down, or
   * `KGPU_RESTART_AWAITS_BACKING` when no memory group has the GPU. */
  reset(): number;
  /** The kernel's GPU hang watchdog (ruling F17): -1 when nothing
   * forwarded is pending, 0 when the device is hung and must be reset,
   * else the ms until it should be asked again. While a restart is
   * outstanding it watches the restart (ruling T1): the ms until it must
   * have served, or `KGPU_RESTART_TIMED_OUT` once the kernel has declared
   * the device down. */
  watchdog(): number;
  setRenderer(available: boolean): void;
  /** A GPU worker's executor runs with no renderer (a display machine
   * without WebGL 2, ruling G13): `kernel_kgpu_executor_ready`, which
   * replays the device state after a reset. */
  executorReady(): void;
}

/** What an embedding host supplies (`KernelConfig.kgpu`). */
export interface KgpuHostConfig {
  /** A new, uninitialized GPU worker (`gpu-worker.ts`); the host posts its
   * init message, with the doorbell port in the transfer list. */
  createWorker: () => WorkerHandle;
  renderer: KgpuRenderer;
  /** A deployment URL, bytes, or a loader invoked when a worker starts. */
  executor?: KgpuExecutorSource | (() => KgpuExecutorSource);
  /** Node: the embedder's WebGL 2 factory module, passed to the worker. */
  webgl2Factory?: string;
  /** Specs only: hooks the first GPU worker runs
   * (`GpuWorkerInit.testHooks`). */
  testHooks?: GpuWorkerInit["testHooks"];
  /** The embedder's display (`BrowserKernelOptions.displayPort`, Task
   * 8b): the presenter's frames are relayed here, to an
   * `attachKgpuDisplaySink`, and its acknowledgements relayed back. With
   * none, each frame is acknowledged (and its bitmap closed) at once. */
  displayPort?: MessagePort;
}

export interface KgpuHostOptions extends KgpuHostConfig {
  /** The backing of the memory group the kernel created with the GPU
   * attribute, or null while no such group has a backing. Records name
   * offsets into it. */
  groupMemory: () => WebAssembly.Memory | null;
  kernel: KgpuKernelPort;
  onDiagnostic?: (message: string) => void;
  /** A display machine's device went down (a failed worker, being reset
   * or kept down) and came back up (a worker is serving again): the
   * kernel worker runs its own timer vblanks, with no presentation, only
   * in between (ruling G6, Task 8a), so flips, events and `WAIT_VBLANK`
   * keep completing while no GPU worker exists. */
  onDown?: () => void;
  onUp?: () => void;
  /** A frame was relayed to the display (Task 8b): the kernel worker
   * writes the presenter's stats slots (0-4 and 7) from it, and the mode
   * and the rectangle it fills (slots 10-15, slice 6 Task 4). */
  onFrame?: (frame: KgpuFrameStats) => void;
  /** The device's state changed after a reset (`GpuDeviceState`): the
   * kernel's answer to each reset, and each restart's completion. */
  onDeviceState?: (state: GpuDeviceState) => void;
}

/** The kgpu device's state as the kernel's restart policy decided it
 * (Rust GPU slice 6 ruling H9), relayed to the embedder
 * (`BrowserKernelOptions.onGpuDeviceState`,
 * `NodeKernelHostOptions.onGpuDeviceState`). TypeScript only reports it:
 * - `restarting`: `kernel_kgpu_reset` answered a delay, `delayMs`, after
 *   which a new GPU worker starts;
 * - `down`: it answered -1 (the restart limit, ruling G6), or the reset
 *   entry itself failed (`resetFailed`, with no restart decided and the
 *   reset not counted); the device stays down until the embedder calls
 *   `restartGpu()`;
 * - `up`: a worker the restart started is serving again.
 * `resets` counts the device resets the kernel performed so far. */
export interface GpuDeviceState {
  state: "up" | "restarting" | "down";
  resets: number;
  delayMs?: number;
  /** Set on `down` when the kernel declared the device down because the
   * restart did not serve within its bound (ruling T1), rather than at the
   * restart limit. */
  restartTimedOut?: boolean;
  /** Set on `down` when the kernel's reset entry threw rather than
   * answering: the error, so a down device is never reported as the
   * kernel's restart limit when the kernel decided nothing (slice 6 Task
   * 5 review m3). */
  resetFailed?: string;
}

export interface KgpuHostStatus {
  /** `parked`: no memory group has the GPU, so no worker runs; one starts
   * when the kernel creates the backing of a group that has it. */
  state: "idle" | "running" | "resetting" | "down" | "parked" | "closed";
  workersStarted: number;
  resets: number;
  /** Drained bytes forwarded into submission rings. */
  submittedBytes: number;
  /** Times a drained chunk waited for room in the submission ring. */
  ringFullStalls: number;
  /** Completion records delivered to the kernel. */
  completions: number;
}

const F = KGPU_RECORD_FIELDS;

/** Forwarded submission bytes travel in chunks this size, so several fit
 * the 64 KiB ring at once. */
const CHUNK_BYTES = 16 * 1024;

interface Session {
  handle: WorkerHandle;
  port: MessagePort;
  /** The group backing the worker was given; records it runs name offsets
   * into this one Memory. */
  memory: WebAssembly.Memory;
  submissions: ByteRing;
  completions: ByteRing;
  /** Drained bytes not yet in the ring, in order. */
  backlog: Uint8Array[];
  /** Settled once the worker serves or will not: it rejects if the worker
   * failed, and resolves, by `abandon`, if its backing ended first. */
  ready: Promise<void>;
  abandon: () => void;
  failing: boolean;
  /** Every forwarded submit with WRITE entries, by sequence number, until
   * the completion that covers it is delivered (ruling G5). */
  writes: Map<bigint, WriteExtents>;
  /** Readbacks written, mod 2^32: compared with each completion's `aux`. */
  received: number;
  /** A completion popped from the ring whose readbacks have not all
   * arrived: it, and everything behind it in the ring, waits. */
  held: Uint8Array | null;
}

export class KgpuHost {
  readonly #options: KgpuHostOptions;
  #session: Session | null = null;
  #state: KgpuHostStatus["state"] = "idle";
  #resetting: Promise<void> | null = null;
  #pumpScheduled = false;
  #pumping = false;
  #pumpAgain = false;
  /** The pump loop running now, which `#pump` hands to a caller that must
   * wait for its completions to reach the kernel. */
  #pumpRun: Promise<void> = Promise.resolve();
  /** The restart the kernel's delay scheduled, until it runs. */
  #restartTimer: ReturnType<typeof setTimeout> | null = null;
  /** The next time the kernel's hang watchdog is asked, while forwarded
   * work is pending (ruling F17). The kernel decides; this only asks. */
  #watchdogTimer: ReturnType<typeof setTimeout> | null = null;
  /** The next time the kernel's restart bound is asked, from a reset the
   * kernel answered with a delay until the restart serves (ruling T1). */
  #restartWatchTimer: ReturnType<typeof setTimeout> | null = null;
  /** Which restart watch is current. Disarming ends it, so an answer still
   * in flight from an ended watch is dropped: once the restart serves, a
   * positive answer is the hang watchdog's, which that watchdog owns
   * (Task 3 review M1). */
  #restartWatchGeneration = 0;
  readonly #completionBuffer = new Uint8Array(KGPU_COMPLETION_SIZE);
  /** The display size `setKmsDisplaySize` reported, for every worker. */
  #displaySize: { width: number; height: number } | null = null;
  /** Frames relayed to the display, numbered across sessions so the sink
   * sees one increasing sequence; the session and its own number of the
   * frame the display has not acknowledged yet. */
  #displaySequence = 0;
  #displayPending: { sequence: number; session: Session; own: number } | null = null;
  readonly #stats = { workersStarted: 0, resets: 0, submittedBytes: 0, ringFullStalls: 0, completions: 0 };
  /** The device state the embedder was last told; `up` until a fault. */
  #reportedState: GpuDeviceState["state"] = "up";

  constructor(options: KgpuHostOptions) {
    this.#options = options;
    if (options.displayPort) {
      options.displayPort.onmessage = (event: MessageEvent) => this.#displayAck(event.data);
    }
  }

  /** Whether this host can render at all: the kernel's renderer flag is set
   * at init only when this is true. */
  get rendererAvailable(): boolean {
    return this.#options.renderer === "webgl2" && this.#options.executor !== undefined;
  }

  /** Whether a GPU worker can run: to render, or for the display alone
   * over the null backend (ruling G13). Every kernel with a kgpu host is a
   * display machine, so only a missing executor stops it. */
  get #workerRunnable(): boolean {
    return this.#options.executor !== undefined;
  }

  /** No executor serves in these states, so the kernel worker's timer
   * drives vblanks (`onDown`). */
  static #isDown(state: KgpuHostStatus["state"]): boolean {
    return state === "down" || state === "resetting" || state === "parked";
  }

  #setState(state: KgpuHostStatus["state"]): void {
    const wasDown = KgpuHost.#isDown(this.#state);
    this.#state = state;
    if (KgpuHost.#isDown(state) && !wasDown) this.#options.onDown?.();
  }

  status(): KgpuHostStatus {
    return { state: this.#state, ...this.#stats };
  }

  /** `host_kgpu_kick`: the outbox turned non-empty. Called inside a kernel
   * entry, so it only schedules. */
  onKick(): void {
    if (this.#state === "closed" || KgpuHost.#isDown(this.#state)) return;
    if (!this.#session) this.#start();
    this.#schedulePump();
  }

  /** The kernel dropped the backing the GPU worker addresses: the memory
   * group that had the GPU ended. The kernel has already detached the
   * device from this worker, so stop it and report it gone. Called inside
   * a kernel entry, so it only schedules. Not a fault: nothing is reported
   * to the embedder. */
  backingEnded(): void {
    if (this.#state === "closed") return;
    const session = this.#session;
    if (session) {
      this.#fail(session, "kgpu: the memory group the GPU served has ended", true);
    } else if (this.#state === "idle" || this.#restartTimer !== null) {
      // No worker serves that group: none ever ran, or one failed and its
      // restart is still scheduled. The kernel now holds the restart until
      // a group has the GPU again, and so does this host: the worker starts
      // with that group's backing, not at a first record, because a
      // context create waits for it.
      this.#park();
    }
    // Resetting: the reset in progress gets the kernel's answer. Kept down
    // by the kernel: it stays down until `restart()`.
  }

  /** No memory group has the GPU: run no worker until one does. A fault the
   * embedder was told of is over, since nothing is being restarted. */
  #park(): void {
    if (this.#restartTimer !== null) clearTimeout(this.#restartTimer);
    this.#restartTimer = null;
    this.#disarmRestartWatch();
    this.#setState("parked");
    if (this.#reportedState !== "up") this.#reportDeviceState({ state: "up", resets: this.#stats.resets });
  }

  /** The kernel created the backing of a group that has the GPU. If the
   * device was waiting for one, the kernel's restart began with it: start
   * the worker on that backing. Called inside a kernel entry, so it only
   * schedules. A device that never ran starts at its first record, as
   * before; one that is resetting restarts when the kernel says. */
  backingStarted(): void {
    if (this.#state !== "parked") return;
    this.#disarmRestartWatch();
    this.#armRestartWatch(0);
    this.#restartTimer = setTimeout(() => {
      this.#restartTimer = null;
      this.restart().catch(error => this.#diagnostic(`kgpu restart failed: ${String(error)}`));
    }, 0);
  }

  /** Tell the embedder the device's state, and remember what it was told:
   * a recovery is reported only after a fault was. A group ending and the
   * next one starting is neither. */
  #reportDeviceState(state: GpuDeviceState): void {
    this.#reportedState = state.state;
    this.#options.onDeviceState?.(state);
  }

  /** A doorbell from the GPU worker: completions or ring room. */
  onDoorbell(): void {
    this.#schedulePump();
  }

  /** Start a new GPU worker after a reset, then set the renderer again once
   * the worker is ready. */
  async restart(): Promise<void> {
    if (this.#restartTimer !== null) {
      clearTimeout(this.#restartTimer);
      this.#restartTimer = null;
    }
    if (!this.#workerRunnable || this.#state === "closed") return;
    await this.#resetting;
    if (this.#session) return this.#session.ready;
    // A parked device is not faulted and has nothing to restart: its worker
    // starts with the next group that has the GPU.
    if (this.#state === "parked" && this.#options.groupMemory() === null) return;
    this.#state = "idle";
    const session = this.#start();
    if (!session) return;
    await session.ready;
    // A retried entry can run after this worker has already failed and
    // the device reset: setting the renderer then would claim a worker
    // that is gone, and consume the kernel's replay. So each attempt
    // checks that this session is still the live one (Task 4 review M2).
    // A display-only worker has no renderer to set; it still gets the
    // device state (ruling G13).
    await retryKernelEntryResult(() => {
      if (this.#session !== session || session.failing) return;
      if (this.rendererAvailable) this.#options.kernel.setRenderer(true);
      else this.#options.kernel.executorReady();
    });
    if (this.#isLive(session)) {
      // Served: the kernel watches no restart now.
      this.#disarmRestartWatch();
      this.#options.onUp?.();
      if (this.#reportedState !== "up") this.#reportDeviceState({ state: "up", resets: this.#stats.resets });
    }
  }

  /** Whether `session` is still the one serving (TypeScript cannot see
   * that an await may change the fields). */
  #isLive(session: Session): boolean {
    return this.#session === session && !session.failing;
  }

  /** Kernel teardown: stop the worker. No reset follows; the kernel itself
   * is going away. */
  async terminate(): Promise<void> {
    this.#state = "closed";
    if (this.#restartTimer !== null) clearTimeout(this.#restartTimer);
    this.#restartTimer = null;
    this.#disarmWatchdog();
    this.#disarmRestartWatch();
    const session = this.#session;
    this.#session = null;
    if (!session) return;
    session.failing = true;
    session.port.close();
    await session.handle.terminate();
  }

  #start(): Session | null {
    const memory = this.#options.groupMemory();
    const executor = this.#options.executor;
    if (!memory || !executor || !this.#workerRunnable) {
      // Records are queued but nothing can run them: say so, and release
      // the device as a reset would. No worker exists, so none can still
      // touch a frame.
      this.#diagnostic(!memory
        ? "kgpu: no memory group has the GPU, so the GPU worker has no backing to address"
        : "kgpu: no renderer");
      this.#setState("resetting");
      this.#resetting = this.#reset();
      return null;
    }
    const channel = new MessageChannel();
    let readyResolve!: () => void, readyReject!: (error: Error) => void;
    const ready = new Promise<void>((resolve, reject) => { readyResolve = resolve; readyReject = reject; });
    void ready.catch(() => {});
    const handle = this.#options.createWorker();
    this.#stats.workersStarted++;
    const session: Session = {
      handle, port: channel.port1, memory,
      submissions: ByteRing.create(), completions: ByteRing.create(),
      backlog: [], ready, abandon: readyResolve, failing: false, writes: new Map(), received: 0, held: null,
    };
    this.#session = session;
    this.#state = "running";
    handle.on("message", (message: unknown) => {
      const type = (message as { type?: unknown } | null)?.type;
      if (type === GPU_WORKER_READY) readyResolve();
      else if (type === GPU_WORKER_FAILED) {
        const error = new Error(`GPU worker failed: ${String((message as { message?: unknown }).message)}`);
        readyReject(error);
        this.#fail(session, error.message);
      } else this.#fail(session, "GPU worker sent an unknown message");
    });
    handle.on("error", (error: Error) => { readyReject(error); this.#fail(session, `GPU worker error: ${error.message}`); });
    handle.on("exit", (code: number) => {
      readyReject(new Error(`GPU worker exited with ${code}`));
      this.#fail(session, `GPU worker exited with code ${code}`);
    });
    channel.port1.onmessage = (event: MessageEvent) => {
      if (event.data === null || event.data === undefined) this.onDoorbell();
      else if ((event.data as { type?: unknown }).type === KGPU_FRAME) this.#frame(session, event.data);
      else this.#readback(session, event.data);
    };
    // The display size reported so far goes to every new worker.
    if (this.#displaySize) channel.port1.postMessage({ type: KGPU_DISPLAY_SIZE, ...this.#displaySize });
    const init: GpuWorkerInit = {
      type: GPU_WORKER_INIT,
      groupMemory: memory,
      submissions: session.submissions.buffer,
      completions: session.completions.buffer,
      port: channel.port2,
      renderer: this.#options.renderer,
      display: true, kernelTimeOrigin: performance.timeOrigin,
      ...(this.#options.webgl2Factory === undefined ? {} : { webgl2Factory: this.#options.webgl2Factory }),
      // Specs only: the hooks go to the first worker alone, so the worker
      // a restart starts shows the device recovered, unless they ask for
      // every worker (to reach the kernel's restart limit).
      ...(this.#options.testHooks === undefined
        || (this.#stats.workersStarted !== 1 && this.#options.testHooks.everyWorker !== true)
        ? {} : {
          testHooks: this.#options.testHooks,
          ...(this.#options.testHooks.capture === undefined ? {} : { capture: { channel: this.#options.testHooks.capture } }),
        }),
    };
    try {
      const source = typeof executor === "function" ? executor() : executor;
      handle.postMessage({ ...init, ...source }, [channel.port2]);
    } catch (error) {
      channel.port2.close();
      this.#fail(session, `GPU worker initialization failed: ${String(error)}`);
    }
    // The kernel kicks only when its outbox turns non-empty. Records queued
    // while no worker ran had their one kick then, so look for them now.
    this.#schedulePump();
    return session;
  }

  /** Terminate the session's worker, and reset the kernel device only once
   * termination has completed (R15). `handoff`: the worker is stopped
   * because its backing ended, not because it failed, so no fault is
   * reported. */
  #fail(session: Session, reason: string, handoff = false): void {
    if (session.failing) return;
    session.failing = true;
    session.port.close();
    // A restart may be waiting for this worker. Its exit is no failed
    // restart: a program that ends within milliseconds stops its worker
    // while that is still starting.
    if (handoff) session.abandon();
    if (this.#session !== session) return;
    this.#disarmWatchdog();
    if (!handoff) this.#diagnostic(reason);
    this.#setState("resetting");
    this.#resetting = (async () => {
      try { await session.handle.terminate(); }
      catch (error) { this.#diagnostic(`GPU worker termination failed: ${String(error)}`); }
      if (this.#session === session) this.#session = null;
      await this.#reset(handoff);
    })();
  }

  async #reset(handoff = false): Promise<void> {
    let delay = -1;
    let resetFailed: string | null = null;
    try {
      delay = await retryKernelEntryResult(() => this.#options.kernel.reset());
      // `resets` counts device faults. Stopping the worker of a group that
      // ended is not one, and neither is finding no group to serve.
      if (!handoff && delay !== KGPU_RESTART_AWAITS_BACKING) this.#stats.resets++;
    } catch (error) {
      resetFailed = String(error);
      this.#diagnostic(`kgpu device reset failed: ${resetFailed}`);
    }
    this.#resetting = null;
    if (this.#state === "resetting" && resetFailed === null && delay === KGPU_RESTART_AWAITS_BACKING) {
      // No memory group has the GPU. If one got its backing while the old
      // worker was stopping, the kernel answers a delay instead, so there
      // is nothing to start now: `backingStarted` does.
      this.#park();
      return;
    }
    if (this.#state === "resetting") this.#setState("down");
    // The kernel's restart policy (ruling G6); this host only obeys it.
    if (this.#state !== "down" || !this.#workerRunnable) return;
    if (resetFailed !== null) {
      // The kernel decided nothing: the device is down because its reset
      // entry failed, which is said as such, not as the restart limit.
      this.#reportDeviceState({ state: "down", resets: this.#stats.resets, resetFailed });
      return;
    }
    if (typeof delay !== "number" || delay < 0) {
      this.#diagnostic("kgpu: the device stays down (the kernel's restart limit was reached); restart() starts it");
      this.#reportDeviceState({ state: "down", resets: this.#stats.resets });
      return;
    }
    if (!handoff) this.#reportDeviceState({ state: "restarting", resets: this.#stats.resets, delayMs: delay });
    // The kernel bounds the restart; ask it at once, then when it says.
    this.#disarmRestartWatch();
    this.#armRestartWatch(0);
    this.#restartTimer = setTimeout(() => {
      this.#restartTimer = null;
      this.restart().catch(error => this.#diagnostic(`kgpu restart failed: ${String(error)}`));
    }, delay);
  }

  #schedulePump(): void {
    if (this.#pumpScheduled) return;
    this.#pumpScheduled = true;
    setTimeout(() => {
      this.#pumpScheduled = false;
      void this.#pump();
    }, 0);
  }

  /** Run the pump, or, while one runs, make it go round again: the
   * promise settles once a pass that started after this call has ended. */
  #pump(): Promise<void> {
    if (this.#pumping) {
      this.#pumpAgain = true;
      return this.#pumpRun;
    }
    this.#pumpRun = this.#pumpLoop();
    return this.#pumpRun;
  }

  async #pumpLoop(): Promise<void> {
    this.#pumping = true;
    try {
      do {
        this.#pumpAgain = false;
        const session = this.#session;
        if (!session || session.failing) return;
        try {
          await this.#pumpOnce(session);
        } catch (error) {
          // Contention is retried inside each call, so anything thrown here
          // is a broken transport or a failed kernel entry.
          this.#fail(session, `kgpu transport fault: ${error instanceof Error ? error.message : String(error)}`);
        }
      } while (this.#pumpAgain);
    } finally {
      this.#pumping = false;
    }
  }

  async #pumpOnce(s: Session): Promise<void> {
    const kernel = this.#options.kernel;
    const live = () => this.#session === s && !s.failing;
    // 1. Completions, in order, as one batch, each only once the readbacks
    //    its `aux` counts have been written (ruling G5).
    const batch: Uint8Array[] = [];
    for (;;) {
      if (s.held === null) {
        const n = s.completions.pop(this.#completionBuffer);
        if (n === 0) break;
        if (n !== KGPU_COMPLETION_SIZE) throw new Error(`completion ring record of ${n} bytes`);
        s.held = this.#completionBuffer.slice();
      }
      const view = new DataView(s.held.buffer);
      if (((view.getUint32(F.completion.aux, true) - s.received) | 0) > 0) break;
      this.#covered(s, view);
      if (view.getUint32(F.completion.kind, true) === KGPU_COMPLETION_VBLANK) {
        // A vblank's time reaches the kernel as its age now, on the kernel
        // worker's clock, as the kernel worker's own vblank pump passes
        // `kernel_vblank_elapsed` an age: the kernel stamps it against its
        // own CLOCK_MONOTONIC (Task 8a).
        const at = view.getBigUint64(F.completion.timeUs, true);
        const now = BigInt(Math.max(0, Math.round(performance.now() * 1000)));
        view.setBigUint64(F.completion.timeUs, now > at ? now - at : 0n, true);
      }
      batch.push(s.held);
      s.held = null;
      if (batch.length * KGPU_COMPLETION_SIZE >= KGPU_OUTBOX_CAPACITY) break;
    }
    let doorbell = s.completions.wakeProducer();
    if (batch.length > 0) {
      const bytes = new Uint8Array(batch.length * KGPU_COMPLETION_SIZE);
      batch.forEach((record, i) => bytes.set(record, i * KGPU_COMPLETION_SIZE));
      const status = await retryKernelEntryResult(() => kernel.complete(bytes));
      if (!live()) return;
      this.#stats.completions += batch.length;
      // A refused batch means the adapter and kernel disagree; the kernel
      // has lost every context, and this worker can no longer be trusted.
      if (status < 0) throw new Error(`kernel refused a completion batch (errno ${-status})`);
    }
    // 2. Forward drained submissions; drain again only once the previous
    //    drain is all in the ring. Drained records name offsets into the
    //    group backing the kernel uses now. A worker bound to a backing
    //    since replaced (its group removed and another created) would read
    //    and write the wrong memory, so it is failed, and the device reset,
    //    before a record can reach it.
    if (this.#options.groupMemory() !== s.memory) {
      throw new Error("the memory-group backing the GPU worker addresses was replaced");
    }
    for (;;) {
      while (s.backlog.length > 0 && s.submissions.push(s.backlog[0]!)) {
        this.#stats.submittedBytes += s.backlog.shift()!.byteLength;
      }
      if (s.backlog.length > 0) {
        if (s.submissions.blocked(s.backlog[0]!.byteLength)) { this.#stats.ringFullStalls++; break; }
        continue;
      }
      const drained = await retryKernelEntryResult(() => kernel.drain());
      if (!live()) return;
      if (drained.byteLength === 0) break;
      // Forwarded work is what the kernel's hang watchdog watches.
      if (this.#watchdogTimer === null) this.#armWatchdog(s, 0);
      this.#noteWrites(s, drained);
      for (let at = 0; at < drained.byteLength; at += CHUNK_BYTES) {
        s.backlog.push(drained.subarray(at, Math.min(at + CHUNK_BYTES, drained.byteLength)));
      }
    }
    if (s.submissions.wakeConsumer()) doorbell = true;
    // 3. Sleep only on an empty completion ring, or on a completion that
    //    waits for its readbacks: their arrival schedules the next pump.
    if (s.held === null && !s.completions.idle()) this.#pumpAgain = true;
    if (doorbell) s.port.postMessage(null);
  }

  /** Ask the kernel's hang watchdog after `delay` ms, and obey it: a hung
   * device fails this session, so the ordinary reset path (terminate the
   * worker, then `kernel_kgpu_reset`, whose restart policy applies)
   * recovers it; otherwise ask again when the kernel says. */
  #armWatchdog(s: Session, delay: number): void {
    this.#watchdogTimer = setTimeout(() => {
      this.#watchdogTimer = null;
      if (this.#session !== s || s.failing) return;
      // Completions the GPU worker has written reach the kernel first
      // (Task 6 review I1): after a stall of this thread, the ring may
      // hold the retirements that show the GPU is not hung. Transport
      // only; the kernel decides, and treats a call well past the time it
      // asked for as a host stall.
      this.#pump().then(() => retryKernelEntryResult(() => this.#options.kernel.watchdog())).then(answer => {
        if (this.#session !== s || s.failing) return;
        // While a restart is outstanding the kernel watches it, and says
        // once that it did not serve in time (ruling T1).
        if (answer === KGPU_RESTART_TIMED_OUT) {
          this.#disarmWatchdog();
          this.#restartTimedOut();
          return;
        }
        // A hang is reported once per reset (Task 7 review I2), so it is
        // acted on even when the pump above re-armed the timer: that timer
        // would only meet the kernel's -1. The kernel log names the
        // submission and the timeout.
        if (answer === 0) {
          this.#disarmWatchdog();
          this.#fail(s, "kgpu: GPU hang: the oldest forwarded submission made no progress (see the kernel log)");
        } else if (answer > 0 && this.#watchdogTimer === null) this.#armWatchdog(s, answer);
      }, error => this.#fail(s, `kgpu watchdog failed: ${String(error)}`));
    }, delay);
  }

  /** Ask the kernel whether the restart it scheduled is still within its
   * bound (ruling T1), and obey it. The kernel decides; this only asks
   * and reports. */
  #armRestartWatch(delay: number): void {
    const generation = this.#restartWatchGeneration;
    this.#restartWatchTimer = setTimeout(() => {
      this.#restartWatchTimer = null;
      if (this.#state === "closed" || generation !== this.#restartWatchGeneration) return;
      retryKernelEntryResult(() => this.#options.kernel.watchdog()).then(answer => {
        if (this.#state === "closed" || generation !== this.#restartWatchGeneration) return;
        if (answer === KGPU_RESTART_TIMED_OUT) this.#restartTimedOut();
        else if (answer === 0 && this.#session !== null) {
          // The restart served and its worker already hung: the hang
          // watchdog's answer, reported once, so act on it here.
          this.#fail(this.#session, "kgpu: GPU hang: the oldest forwarded submission made no progress (see the kernel log)");
        } else if (answer > 0 && this.#restartWatchTimer === null) this.#armRestartWatch(answer);
      }, error => this.#diagnostic(`kgpu restart watch failed: ${String(error)}`));
    }, delay);
  }

  #disarmRestartWatch(): void {
    this.#restartWatchGeneration++;
    if (this.#restartWatchTimer !== null) clearTimeout(this.#restartWatchTimer);
    this.#restartWatchTimer = null;
  }

  /** The kernel declared the device down: its restart did not serve in
   * time. Stop the worker being started (it never served, so the kernel
   * has nothing of it to reset) and report the device down until the
   * embedder's `restart()`. */
  #restartTimedOut(): void {
    if (this.#restartTimer !== null) clearTimeout(this.#restartTimer);
    this.#restartTimer = null;
    const session = this.#session;
    this.#session = null;
    if (session && !session.failing) {
      session.failing = true;
      session.port.close();
      void Promise.resolve(session.handle.terminate()).catch(error =>
        this.#diagnostic(`GPU worker termination failed: ${String(error)}`));
    }
    this.#setState("down");
    this.#diagnostic("kgpu: the device restart did not serve in time; the device stays down (see the kernel log); restart() starts it");
    this.#reportDeviceState({ state: "down", resets: this.#stats.resets, restartTimedOut: true });
  }

  #disarmWatchdog(): void {
    if (this.#watchdogTimer !== null) clearTimeout(this.#watchdogTimer);
    this.#watchdogTimer = null;
  }

  /** Remember where each drained submit's readbacks may land. The kernel
   * drains whole records; anything else means the transport is out of
   * step. */
  #noteWrites(s: Session, drained: Uint8Array): void {
    for (let at = 0; at < drained.byteLength;) {
      const length = submissionRecordLength(drained.subarray(at));
      if (length === null) throw new Error("kgpu drain ended inside a record");
      const writes = writeExtents(drained.subarray(at, at + length));
      if (writes) s.writes.set(writes.seqno, writes);
      at += length;
    }
  }

  /** A completion is being delivered: forget the WRITE extents of the
   * submits it covers. Every readback it counts has been written, and the
   * kernel releases those submits' pins on it. A `Retired` covers its
   * context's submits up to its seqno, a `ContextLost` all of the
   * context's. */
  #covered(s: Session, view: DataView): void {
    const kind = view.getUint32(F.completion.kind, true);
    if (kind !== KGPU_COMPLETION_RETIRED && kind !== KGPU_COMPLETION_CONTEXT_LOST) return;
    const context = view.getUint32(F.completion.context, true);
    const seqno = view.getBigUint64(F.completion.seqno, true);
    for (const [key, writes] of s.writes) {
      if (writes.context === context && (kind === KGPU_COMPLETION_CONTEXT_LOST || key <= seqno)) s.writes.delete(key);
    }
  }

  /** The display's size changed (`setKmsDisplaySize` on a display
   * machine, Task 8b): the presenter draws at it from the next frame. */
  setDisplaySize(width: number, height: number): void {
    this.#displaySize = { width, height };
    this.#session?.port.postMessage({ type: KGPU_DISPLAY_SIZE, width, height });
  }

  /** A frame from the session's GPU worker (Task 8b, ruling G2): relay
   * it to the display, or acknowledge it at once when there is none. A
   * failed session's frames are dropped (G5): its port is closed, and a
   * frame that still arrives here is closed unseen. */
  #frame(s: Session, message: unknown): void {
    const m = message as Partial<KgpuFrameMessage>;
    const bitmap = m.bitmap ?? null;
    if (this.#session !== s || s.failing || !Number.isInteger(m.sequence)) {
      bitmap?.close();
      return;
    }
    const own = m.sequence!;
    const mode = frameInts(m.mode, 2) as [number, number];
    const viewport = frameInts(m.viewport, 4) as [number, number, number, number];
    this.#options.onFrame?.({ width: m.width ?? 0, height: m.height ?? 0, drawUs: m.drawUs ?? 0, mode, viewport });
    const display = this.#options.displayPort;
    if (!display) {
      bitmap?.close();
      s.port.postMessage({ type: KGPU_FRAME_ACK, sequence: own });
      return;
    }
    this.#displaySequence = (this.#displaySequence + 1) >>> 0;
    this.#displayPending = { sequence: this.#displaySequence, session: s, own };
    const relayed: KgpuFrameMessage = {
      type: KGPU_FRAME, sequence: this.#displaySequence, bitmap, width: m.width ?? 0, height: m.height ?? 0,
      mode, viewport, drawUs: m.drawUs ?? 0, capturedAt: m.capturedAt ?? 0,
    };
    display.postMessage(relayed, bitmap ? [bitmap] : []);
  }

  /** The display acknowledged a frame: the session that drew it may draw
   * the next. An acknowledgement of anything else is ignored. */
  #displayAck(message: unknown): void {
    const m = message as Partial<KgpuFrameAck>;
    const pending = this.#displayPending;
    if (m?.type !== KGPU_FRAME_ACK || !pending || m.sequence !== pending.sequence) return;
    this.#displayPending = null;
    if (this.#session === pending.session && !pending.session.failing) {
      pending.session.port.postMessage({ type: KGPU_FRAME_ACK, sequence: pending.own });
    }
  }

  /** A readback from the session's GPU worker: write it at the WRITE
   * extents of the entry it names, every byte checked before any is
   * written. A readback out of order, or that names no forwarded submit
   * or entry, or reaches past its entry, is a protocol fault of the
   * session. */
  #readback(s: Session, message: unknown): void {
    if (this.#session !== s || s.failing) return;
    const m = message as Partial<KgpuReadback>;
    const writes = typeof m.seqno === "bigint" ? s.writes.get(m.seqno) : undefined;
    const entry = writes && Number.isInteger(m.buffer) ? writes.buffers[m.buffer!] : undefined;
    const bytes = m.bytes;
    const fault = (detail: string) => this.#fail(s, `kgpu readback protocol fault: ${detail}`);
    if (m.type !== KGPU_READBACK || !(bytes instanceof Uint8Array)) return fault("a malformed session message");
    // Exactly once, in order (Task 2 review M1): `received` must count
    // exactly the readbacks a completion's `aux` counts.
    if (m.ordinal !== s.received) {
      return fault(`readback ${String(m.ordinal)} arrived when readback ${s.received} was due`);
    }
    if (!writes || writes.context !== m.context) {
      return fault(`no forwarded submit ${String(m.seqno)} of context ${String(m.context)} has WRITE entries`);
    }
    if (!entry) return fault(`submit ${m.seqno} entry ${String(m.buffer)} is not a WRITE entry`);
    const offset = m.offset;
    if (!Number.isInteger(offset) || offset! < 0 || offset! + bytes.byteLength > entry.total) {
      return fault(`${bytes.byteLength} bytes at ${String(offset)} pass submit ${m.seqno} entry ${m.buffer}'s ${entry.total}`);
    }
    const group = new Uint8Array(s.memory.buffer);
    if (entry.extents.some(e => e.offset + e.length > group.byteLength)) {
      return fault(`submit ${m.seqno} entry ${m.buffer} reaches past the group backing`);
    }
    // Skip to `offset` within the entry, then write across its extents.
    let skip = offset!, from = 0;
    for (const { offset: at, length } of entry.extents) {
      if (from === bytes.byteLength) break;
      if (skip >= length) { skip -= length; continue; }
      const n = Math.min(length - skip, bytes.byteLength - from);
      group.set(bytes.subarray(from, from + n), at + skip);
      from += n;
      skip = 0;
    }
    s.received = (s.received + 1) >>> 0;
    this.#schedulePump();
  }

  #diagnostic(message: string): void {
    this.#options.onDiagnostic?.(message);
  }
}
