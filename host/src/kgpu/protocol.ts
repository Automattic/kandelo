/**
 * The kernel worker's contract with its GPU worker.
 *
 * Ownership: `KgpuHost` (kernel worker) creates the rings, the session
 * channel and the init message; `gpu-worker.ts` consumes them. The init
 * message is the only structured message either side sends on the worker's
 * own channel besides the worker's single `ready`/`failed` report; all
 * traffic after that is ring records, payload-free doorbells on `port`,
 * and the GPU worker's readbacks (`KgpuReadback`) on `port`.
 *
 * Node loads the GPU worker through native TypeScript stripping, so this
 * file and everything the worker imports use explicit `.ts` specifiers and
 * erasable syntax only.
 */

export const GPU_WORKER_INIT = "kandelo.kgpu.worker-init.v1" as const;

/**
 * Executor linear memory, in 64 KiB pages. The module declares 2 MiB initial
 * and a 256 MiB ceiling; the worker supplies its own, smaller ceiling.
 *
 * WHY 16 MiB: JavaScriptCore charges a Memory's declared maximum against
 * the page's reservation pool at construction (runtime-memory-profile.ts),
 * so the ceiling is spent whether or not it is used. Slice 1's steady state
 * is the worker's three reusable buffers -- one outbox-sized record (256
 * KiB), one maximal stream (1 MiB) and one poll's completions (2 KiB) --
 * plus the executor's per-call plan of a maximal stream and per-context
 * state for at most 256 contexts. A plan decodes each record to a 128-byte
 * `Command`, so stream version 20 bounds a stream to
 * `kgpu_stream::MAX_RECORDS` (16,384) records: a 2 MiB plan, 3 MiB while
 * its vector last grows, as slice 1 assumed. Before that bound a 1 MiB
 * stream of small records planned in up to 11 MiB and exhausted this
 * memory (found when the driver's staging arena, slice review S1, let
 * client-array draws fill whole streams). The persistent tables are
 * bounded separately (`PERSISTENT_CEILING` in the executor). 16 MiB keeps
 * one GPU worker's charge small.
 */
export const GPU_EXECUTOR_INITIAL_PAGES = 32;
export const GPU_EXECUTOR_MAX_PAGES = 256;

export type KgpuRenderer = "webgl2" | "null";

/** Where the worker gets the executor module's bytes. */
export type KgpuExecutorSource = { executorBytes: ArrayBuffer } | { executorUrl: string };

export interface GpuWorkerInit {
  type: typeof GPU_WORKER_INIT;
  executorBytes?: ArrayBuffer;
  executorUrl?: string;
  /** The memory group's shared backing: the only guest memory the worker
   * receives, read only at the extents records name, and never written
   * (ruling G5: readbacks travel as `KgpuReadback`). */
  groupMemory: WebAssembly.Memory;
  /** Ring of forwarded submission bytes (kernel worker -> GPU worker). */
  submissions: SharedArrayBuffer;
  /** Ring of completion records (GPU worker -> kernel worker), each
   * `KGPU_COMPLETION_SIZE` bytes. */
  completions: SharedArrayBuffer;
  /** The session port: payload-free doorbells (`null`) in both
   * directions, and the GPU worker's readbacks (`KgpuReadback`). */
  port: MessagePort;
  renderer: KgpuRenderer;
  /** Node only: a module URL whose `createWebGL2Context()` returns
   * `{ gl, canvas }`, supplied by the embedder. Browsers use an
   * OffscreenCanvas. */
  webgl2Factory?: string;
  /** Debugging only (default false): each WebGL call is followed by
   * `getError`, not only once per context run (ruling G4), and a refused one
   * is named on the console. Which context faults, and with
   * which errno, does not change. */
  checkEachCall?: boolean;
  /** A kgpu display machine (Rust GPU slice 5 ruling G1, Task 8a): the
   * worker runs the display's vblank clock and answers each vblank with
   * the executor's `Vblank` completion, with or without a renderer
   * (`renderer: "null"` on a host with no WebGL 2, ruling G13). */
  display?: boolean;
  /** `performance.timeOrigin` of the kernel worker: a `Vblank`'s `time_us`
   * is on the kernel worker's `performance.now()` timeline, in µs. */
  kernelTimeOrigin?: number;
  /** Browser specs only (`apps/browser-demos/test/kgpu-reset.spec.ts`):
   * `loseContextAfter: n` loses the worker's WebGL context through
   * `WEBGL_lose_context.loseContext()` once it has handled `n` records,
   * so a spec can show a real renderer loss, reset and restart.
   * `stopVblanks` keeps the display's vblank clock stopped, so a test can
   * hold a commit (and its out-fence) pending. `stalledFrames` gives the
   * worker a `requestAnimationFrame` that never calls back, as a hidden
   * page's is (Task 8b, review M1), so the clock's absent-frame timer
   * must keep vblanks at the mode's rate. `everyWorker` gives the hooks to
   * every worker, not only the first, so each restarted worker loses its
   * context too and the kernel's restart limit is reached (slice 6 Task 5).
   * The host reads it; the worker ignores it. */
  testHooks?: {
    loseContextAfter?: number; stopVblanks?: boolean; stalledFrames?: boolean; everyWorker?: boolean;
    /** The BroadcastChannel a capture goes to: `KgpuHost` passes it to
     * the first worker as `capture`. */
    capture?: string;
  };
  /** Browser specs only (Rust GPU slice 7 J8, `replay-capture.ts`): the
   * executor captures everything it consumes from the worker's start, for
   * a regression replay, posting the bytes on this BroadcastChannel until
   * the spec stops it there. Off in production: only a development
   * build's spec hook sets it, through `testHooks.capture`. */
  capture?: { channel: string };
  /** The device contents of the machine checkpoint this machine was
   * restored from (`KgpuSnapshot.snapshot` of the frozen host's worker).
   * The executor of the first worker after the restore gives them to the
   * buffer objects that the kernel creates again, and makes from them the
   * GL contexts that the kernel names again. */
  snapshot?: Uint8Array[];
}

/** Regression replays (slice 7 J8): start a GPU worker with no kernel that
 * feeds `replay` (a decompressed `kgpu-replay` v1 file) to a fresh
 * executor and posts `KgpuReplayResult` on `port`. Test-only. */
export const GPU_REPLAY_INIT = "kandelo.kgpu.replay-init.v1" as const;

export interface GpuReplayInit {
  type: typeof GPU_REPLAY_INIT;
  executorBytes?: ArrayBuffer;
  executorUrl?: string;
  replay: ArrayBuffer;
  port: MessagePort;
  /** Node only, as `GpuWorkerInit.webgl2Factory`. */
  webgl2Factory?: string;
}

export type KgpuReplayResult =
  | { type: "kandelo.kgpu.replay-done.v1"; frames: number; frame: KgpuFrameMessage | null }
  | { type: "kandelo.kgpu.replay-failed.v1"; message: string };

export type GpuWorkerReport =
  | { type: "kandelo.kgpu.worker-ready.v1" }
  | { type: "kandelo.kgpu.worker-failed.v1"; message: string };

export const GPU_WORKER_READY = "kandelo.kgpu.worker-ready.v1" as const;
export const GPU_WORKER_FAILED = "kandelo.kgpu.worker-failed.v1" as const;

/**
 * One readback result, posted by the GPU worker on the session port with
 * `bytes.buffer` transferred (ruling G5). The GPU worker never writes guest
 * memory: it names where the bytes go -- byte `offset` of entry `buffer` of
 * the buffer table of submission `seqno` of `context`. `KgpuHost` asks the kernel
 * which guest memory that is, and writes it. Each completion the worker pushes
 * carries in `aux` how many readbacks it had posted before it (mod 2^32), and the
 * kernel holds a completion back until that many have come in, so a readback
 * always lands before the retirement that covers it.
 *
 * WHY the kernel worker writes: in browsers `Worker.terminate()` returns
 * before the worker stops (R21/R22), so a GPU worker that wrote guest
 * memory could still be writing frames a device reset has released. The
 * failed session's port is closed first, so a worker that outlives
 * `terminate()` reaches no listener.
 */
export const KGPU_READBACK = "readback" as const;

export interface KgpuReadback {
  type: typeof KGPU_READBACK;
  context: number;
  seqno: bigint;
  buffer: number;
  offset: number;
  bytes: Uint8Array;
  /** How many readbacks the worker posted before this one (mod 2^32):
   * the kernel accepts only the one it expects next, so a duplicate, a
   * dropped or a reordered readback faults the session instead of letting
   * a completion's `aux` count the wrong bytes (Task 2 review M1). */
  ordinal: number;
}

/**
 * The device contents for a machine checkpoint, on the session port.
 * `KgpuHost` asks with `{ type: "snapshot" }` once every record of the
 * frozen machine is in the submission ring. The GPU worker answers when its
 * executor has handled them all and holds no unfinished work: `snapshot`
 * is the executor's index of the contents (crates/gpu-executor
 * `snapshot`), then each run of contents in the order the executor read
 * or wrote them, every buffer transferred. The bytes are opaque to both
 * hosts.
 */
export const KGPU_SNAPSHOT = "snapshot" as const;

export interface KgpuSnapshot {
  type: typeof KGPU_SNAPSHOT;
  snapshot: Uint8Array[];
}

/**
 * The presenter's frames (Rust GPU slice 5 Task 8b, ruling G2), on the
 * session port. The GPU worker posts each frame its executor drew, with
 * `bitmap` transferred (`transferToImageBitmap()` of its canvas, or null
 * over the null backend); `KgpuHost` relays it to the embedder's
 * `displayPort`, where `attachKgpuDisplaySink` shows it and
 * acknowledges it, and relays the acknowledgement back. The executor
 * draws no new frame while one is unacknowledged, so frames are skipped,
 * never queued (review focus 4).
 *
 * WHY a relay through the kernel worker rather than the page's canvas
 * transferred into the GPU worker: the display must outlive a GPU worker
 * (reset and restart, ruling G6), and the kernel worker can drop a failed
 * session's frames (G5) (Open decision 3).
 */
export const KGPU_FRAME = "frame" as const;
export const KGPU_FRAME_ACK = "frame-ack" as const;
/** `KgpuHost` -> GPU worker: the display's size in device pixels, from
 * `kmsSetDisplaySize` (0 x 0 until one is reported: the mode's size). */
export const KGPU_DISPLAY_SIZE = "display-size" as const;

export interface KgpuFrameMessage {
  type: typeof KGPU_FRAME;
  /** This session's frame count (mod 2^32); the acknowledgement names it. */
  sequence: number;
  bitmap: ImageBitmap | null;
  width: number;
  height: number;
  /** The CRTC's mode (0 x 0 with none) and the rectangle of the frame it
   * fills (x, y, w, h from the top left), as the executor's presenter
   * letterboxed it. */
  mode: [number, number];
  viewport: [number, number, number, number];
  /** How long the vblank's executor call took, composing included, µs. */
  drawUs: number;
  /** When the frame was taken, as `performance.timeOrigin + now()` ms, so
   * the sink can measure the relay (Open decision 3). */
  capturedAt: number;
}

export interface KgpuFrameAck {
  type: typeof KGPU_FRAME_ACK;
  sequence: number;
}
