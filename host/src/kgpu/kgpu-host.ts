/**
 * The kernel worker's side of the kgpu device: it moves records between the
 * kernel and a disposable GPU worker.
 *
 * Ownership: the kernel owns the device -- contexts, sequence numbers, pins,
 * waits, what a lost or reset device means for each guest, and when a GPU
 * worker runs (crates/runtime-core/src/dri/kgpu). The GPU worker and its Rust
 * executor own what a record does. `KgpuHost` starts and stops the worker as the
 * kernel orders, and moves bytes: it drains the kernel outbox into the
 * submission ring, feeds the completion ring back to the kernel, rings
 * payload-free doorbells, and writes the GPU worker's readbacks into guest
 * memory (ruling G5).
 *
 * WHY each step is where it is:
 * - A kick arrives inside a kernel entry, so it only schedules work; every
 *   kernel call here is its own later entry, retried after contention. The
 *   kernel's orders arrive in those entries.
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
 * - When the kernel stops the worker, or the worker exits, errors, reports a
 *   fault, or breaks the protocol, its session port is closed first, then it is
 *   terminated, and only once termination has completed does the kernel hear
 *   that it is gone (Ruling R15). In browsers `terminate()` returns before the
 *   worker has stopped, but a worker that outlives it can only read guest
 *   memory: its port reaches no listener and its rings are no longer read, so
 *   nothing it produces reaches guest memory or the kernel.
 */
import { ByteRing } from "../device-worker/ring";
import { retryKernelEntryResult } from "../kernel-entry-retry";
import type { WorkerHandle } from "../worker-adapter";
import {
  DEVICE_NOTICE_WIRE, KGPU_COMPLETION_CONTEXT_LOST, KGPU_COMPLETION_RETIRED, KGPU_COMPLETION_SIZE, KGPU_COMPLETION_VBLANK, KGPU_OUTBOX_CAPACITY,
  KGPU_HOST_CONTRACT, KGPU_RECORD_FIELDS,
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

/** `count` non-negative integers below 2^31 from a GPU worker's frame
 * field, or zeros if it is not that: the stats slots never hold a guess. */
function frameInts(value: unknown, count: number): number[] {
  const ok = Array.isArray(value) && value.length === count
    && value.every(v => Number.isInteger(v) && v >= 0 && v <= 0x7fffffff);
  return ok ? (value as number[]).slice() : new Array<number>(count).fill(0);
}

/** The kernel exports the host drives, each its own kernel entry, in which the
 * kernel's orders arrive too (`KgpuHost.onStart`, `onStop`). Each may throw
 * `KernelReentrantEntryError` under contention and is then retried. */
export interface KgpuKernelPort {
  /** Submissions for the worker `generation`, empty for any but the device's. */
  drain(generation: number): Uint8Array;
  complete(generation: number, records: Uint8Array): void;
  workerEvent(generation: number, event: "ready" | "gone"): void;
  /** Whether a worker is on its way, for `restart()` to wait for. */
  restart(): boolean;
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
  kernel: KgpuKernelPort;
  onDiagnostic?: (message: string) => void;
  /** A frame was relayed to the display (Task 8b): the kernel worker
   * writes the presenter's stats slots (0-4 and 7) from it, and the mode
   * and the rectangle it fills (slots 10-15, slice 6 Task 4). */
  onFrame?: (frame: KgpuFrameStats) => void;
  onDeviceState?: (state: GpuDeviceState) => void;
}

/** The kgpu device's state, as the kernel tells it after a fault. `resets` counts
 * the faults that reset the device.
 * - `restarting`: a new GPU worker starts after `delayMs`;
 * - `down`: the device stays down until the embedder calls `restartGpu()`,
 *   because it failed too often, or because its restart did not serve in time
 *   (`restartTimedOut`);
 * - `up`: a restarted worker serves again, or none is needed any more. */
export interface GpuDeviceState {
  state: "up" | "restarting" | "down";
  resets: number;
  delayMs?: number;
  restartTimedOut?: boolean;
}

export interface KgpuHostStatus {
  /** The kernel's view (`shared::kgpu_host::GpuWorkerState`), or `closed` once
   * the machine is torn down. */
  state: keyof typeof KGPU_HOST_CONTRACT.workerStates | "closed";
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
  generation: number;
  handle: WorkerHandle;
  port: MessagePort;
  /** The group backing the worker was given; records it runs name offsets
   * into this one Memory. */
  memory: WebAssembly.Memory;
  submissions: ByteRing;
  completions: ByteRing;
  /** Drained bytes not yet in the ring, in order. */
  backlog: Uint8Array[];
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
  #closed = false;
  /** Callers of `restart()`, until a worker serves or the device is down. */
  #restarts: { resolve: () => void; reject: (error: Error) => void }[] = [];
  #pumpScheduled = false;
  #pumping = false;
  #pumpAgain = false;
  readonly #completionBuffer = new Uint8Array(KGPU_COMPLETION_SIZE);
  /** The display size `setKmsDisplaySize` reported, for every worker. */
  #displaySize: { width: number; height: number } | null = null;
  /** Frames relayed to the display, numbered across sessions so the sink
   * sees one increasing sequence; the session and its own number of the
   * frame the display has not acknowledged yet. */
  #displaySequence = 0;
  #displayPending: { sequence: number; session: Session; own: number } | null = null;
  readonly #stats = { workersStarted: 0, resets: 0, submittedBytes: 0, ringFullStalls: 0, completions: 0 };

  constructor(options: KgpuHostOptions) {
    this.#options = options;
    if (options.displayPort) {
      options.displayPort.onmessage = (event: MessageEvent) => this.#displayAck(event.data);
    }
  }

  /** What `kernel_kgpu_attach` tells the kernel this host can run. */
  get attachFlags(): number {
    const { runs, renders } = KGPU_HOST_CONTRACT.attach;
    if (this.#options.executor === undefined) return 0;
    return this.#options.renderer === "webgl2" ? runs | renders : runs;
  }

  status(state: Exclude<KgpuHostStatus["state"], "closed">): KgpuHostStatus {
    return { state: this.#closed ? "closed" : state, ...this.#stats };
  }

  /** `host_kgpu_kick`: records or an order wait in the kernel. Called inside a
   * kernel entry, so it only schedules. */
  onKick(): void {
    this.#schedulePump();
  }

  /** The kernel stops the worker `generation` (`GPU_WORKER_STOP`). */
  onStop(generation: number): void {
    // A program that ends within milliseconds has its worker stopped while
    // that is still starting. A restart that waited for it ends with it, and
    // did not fail: of a failure the kernel tells first (`onState`).
    for (const { resolve } of this.#restarts.splice(0)) resolve();
    if (this.#session?.generation === generation) this.#stop(this.#session);
  }

  /** The kernel tells the device's state (`KIND_GPU_STATE`). */
  onState(status: number, resets: number): void {
    if (this.#closed) return;
    this.#stats.resets = resets;
    const states = DEVICE_NOTICE_WIRE.gpuState;
    if (status === states.up) this.#options.onDeviceState?.({ state: "up", resets });
    else if (status === states.restarting) {
      this.#options.onDeviceState?.({ state: "restarting", resets, delayMs: KGPU_HOST_CONTRACT.restartDelayMs });
    } else {
      const restartTimedOut = status === states.downTimedOut;
      this.#diagnostic(`kgpu: the device stays down (${restartTimedOut
        ? "its restart did not serve in time" : "the kernel's restart limit was reached"}); restart() starts it`);
      this.#options.onDeviceState?.({ state: "down", resets, ...(restartTimedOut ? { restartTimedOut } : {}) });
      for (const { reject } of this.#restarts.splice(0)) reject(new Error("the GPU device stays down"));
    }
  }

  /** A doorbell from the GPU worker: completions or ring room. */
  onDoorbell(): void {
    this.#schedulePump();
  }

  /** The embedder's restart. Settles once a worker serves, or the device is down
   * again. */
  async restart(): Promise<void> {
    if (this.#closed || !await retryKernelEntryResult(() => this.#options.kernel.restart())) return;
    await new Promise<void>((resolve, reject) => { this.#restarts.push({ resolve, reject }); });
  }

  /** Kernel teardown: stop the worker. The kernel hears nothing more; it is
   * going away. */
  async terminate(): Promise<void> {
    this.#closed = true;
    for (const { resolve } of this.#restarts.splice(0)) resolve();
    const session = this.#session;
    this.#session = null;
    if (!session) return;
    session.failing = true;
    session.port.close();
    await session.handle.terminate();
  }

  /** The kernel starts the worker `generation` (`GPU_WORKER_START`) on `memory`,
   * the backing it names for the device. */
  onStart(generation: number, memory: WebAssembly.Memory | null): void {
    if (this.#closed) return;
    const executor = this.#options.executor;
    if (!memory || !executor) {
      // The backing ended before the order arrived.
      this.#tell(generation, "gone");
      return;
    }
    const channel = new MessageChannel();
    const handle = this.#options.createWorker();
    this.#stats.workersStarted++;
    const session: Session = {
      generation, handle, port: channel.port1, memory,
      submissions: ByteRing.create(), completions: ByteRing.create(),
      backlog: [], failing: false, writes: new Map(), received: 0, held: null,
    };
    this.#session = session;
    handle.on("message", (message: unknown) => {
      const type = (message as { type?: unknown } | null)?.type;
      if (type === GPU_WORKER_READY) this.#ready(session);
      else if (type === GPU_WORKER_FAILED) {
        this.#fail(session, `GPU worker failed: ${String((message as { message?: unknown }).message)}`);
      } else this.#fail(session, "GPU worker sent an unknown message");
    });
    handle.on("error", (error: Error) => this.#fail(session, `GPU worker error: ${error.message}`));
    handle.on("exit", (code: number) => this.#fail(session, `GPU worker exited with code ${code}`));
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
  }

  /** The kernel gives a restarted worker the device's state first. */
  #ready(session: Session): void {
    // A retried entry can run after this worker has failed: the kernel must not
    // hear that one serves which is gone (Task 4 review M2).
    retryKernelEntryResult(() => {
      if (this.#session !== session || session.failing) return;
      this.#options.kernel.workerEvent(session.generation, "ready");
      for (const { resolve } of this.#restarts.splice(0)) resolve();
    }).catch(error => this.#fail(session, `kgpu: the kernel took no word of the worker: ${String(error)}`));
  }

  #tell(generation: number, event: "ready" | "gone"): void {
    retryKernelEntryResult(() => {
      if (!this.#closed) this.#options.kernel.workerEvent(generation, event);
    }).catch(error => this.#diagnostic(`kgpu: the kernel took no word of the worker: ${String(error)}`));
  }

  /** The worker failed. */
  #fail(session: Session, reason: string): void {
    if (session.failing) return;
    if (this.#session === session) this.#diagnostic(reason);
    this.#stop(session);
  }

  /** Terminate the session's worker, and tell the kernel only once termination
   * has completed (R15). */
  #stop(session: Session): void {
    if (session.failing) return;
    session.failing = true;
    session.port.close();
    if (this.#session !== session) return;
    void (async () => {
      try { await session.handle.terminate(); }
      catch (error) { this.#diagnostic(`GPU worker termination failed: ${String(error)}`); }
      if (this.#session === session) this.#session = null;
      this.#tell(session.generation, "gone");
    })();
  }

  #schedulePump(): void {
    if (this.#pumpScheduled || this.#closed) return;
    this.#pumpScheduled = true;
    setTimeout(() => {
      this.#pumpScheduled = false;
      void this.#pump();
    }, 0);
  }

  /** Run the pump, or, while one runs, make it go round again. */
  async #pump(): Promise<void> {
    if (this.#pumping) {
      this.#pumpAgain = true;
      return;
    }
    this.#pumping = true;
    try {
      do {
        this.#pumpAgain = false;
        const session = this.#session;
        if (session?.failing || this.#closed) return;
        try {
          // With no worker, only the order to start one can wait there.
          if (session) await this.#pumpOnce(session);
          else await retryKernelEntryResult(() => this.#options.kernel.drain(0));
        } catch (error) {
          // Contention is retried inside each call, so anything thrown here
          // is a broken transport or a failed kernel entry.
          const reason = `kgpu transport fault: ${error instanceof Error ? error.message : String(error)}`;
          if (session) this.#fail(session, reason);
          else this.#diagnostic(reason);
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
        // worker's clock: the kernel stamps it against its own
        // CLOCK_MONOTONIC (Task 8a).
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
      await retryKernelEntryResult(() => kernel.complete(s.generation, bytes));
      if (!live()) return;
      this.#stats.completions += batch.length;
    }
    // 2. Forward drained submissions; drain again only once the previous
    //    drain is all in the ring.
    for (;;) {
      while (s.backlog.length > 0 && s.submissions.push(s.backlog[0]!)) {
        this.#stats.submittedBytes += s.backlog.shift()!.byteLength;
      }
      if (s.backlog.length > 0) {
        if (s.submissions.blocked(s.backlog[0]!.byteLength)) { this.#stats.ringFullStalls++; break; }
        continue;
      }
      const drained = await retryKernelEntryResult(() => kernel.drain(s.generation));
      if (!live()) return;
      if (drained.byteLength === 0) break;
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
