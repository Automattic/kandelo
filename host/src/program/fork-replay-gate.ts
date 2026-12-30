import type { WorkerHandle } from "../shared/worker-adapter";
import type { WorkerToHostMessage } from "./worker-protocol";

const FORK_REPLAY_PENDING = 0;
const FORK_REPLAY_COMMITTED = 1;
const FORK_REPLAY_CANCELLED = -1;
const FORK_REPLAY_GATE_BYTES = Int32Array.BYTES_PER_ELEMENT;

function gateView(buffer: SharedArrayBuffer): Int32Array {
  if (
    !(buffer instanceof SharedArrayBuffer)
    || buffer.byteLength !== FORK_REPLAY_GATE_BYTES
  ) {
    throw new TypeError("fork replay gate must be one shared i32");
  }
  return new Int32Array(buffer);
}

export function createForkReplayGate(): SharedArrayBuffer {
  return new SharedArrayBuffer(FORK_REPLAY_GATE_BYTES);
}

/**
 * Release a child that proved reconstruction reached the inherited fork site.
 */
export function commitForkReplayGate(buffer: SharedArrayBuffer): void {
  const gate = gateView(buffer);
  if (
    Atomics.compareExchange(
      gate,
      0,
      FORK_REPLAY_PENDING,
      FORK_REPLAY_COMMITTED,
    ) !== FORK_REPLAY_PENDING
  ) {
    throw new Error("fork replay gate is no longer pending");
  }
  Atomics.notify(gate, 0);
}

/**
 * Wake a reconstruction Worker that the kernel host is rolling back.
 */
export function cancelForkReplayGate(buffer: SharedArrayBuffer): void {
  const gate = gateView(buffer);
  if (
    Atomics.compareExchange(
      gate,
      0,
      FORK_REPLAY_PENDING,
      FORK_REPLAY_CANCELLED,
    ) === FORK_REPLAY_PENDING
  ) {
    Atomics.notify(gate, 0);
  }
}

/**
 * Stop the child immediately before the inherited fork() returns zero.
 *
 * WHY this is a blocking shared-memory gate: a JavaScript promise cannot be
 * awaited inside a synchronous Wasm import. Process Workers already execute
 * off the main thread and use Atomics.wait for syscall channels, so the same
 * primitive gives Node and browsers one exact two-phase commit boundary.
 */
export function waitForForkReplayCommit(
  buffer: SharedArrayBuffer,
  context: string,
): void {
  const gate = gateView(buffer);
  for (;;) {
    const state = Atomics.load(gate, 0);
    if (state === FORK_REPLAY_COMMITTED) return;
    if (state === FORK_REPLAY_CANCELLED) {
      throw new Error(`${context}: fork replay was cancelled before commit`);
    }
    if (state !== FORK_REPLAY_PENDING) {
      throw new Error(`${context}: invalid fork replay gate state ${state}`);
    }
    Atomics.wait(gate, 0, FORK_REPLAY_PENDING);
  }
}

type ForkReplayCoordinatorPhase =
  | "pending"
  | "ready"
  | "committed"
  | "cancelled";

const observedReplays = new WeakMap<WorkerHandle, ForkReplayGateCoordinator>();
const forkChildWorkers = new WeakSet<WorkerHandle>();
const processRetirements = new WeakMap<Error, {
  coordinator: ForkReplayGateCoordinator;
  completion: Promise<void>;
}>();

/** A Worker transport failed before the child could complete fork replay. */
export class ForkReplayWorkerStartupError extends Error {}

/** Whether `worker` was to run the child of a `fork` or `vfork`. If the engine
 * makes no Worker, that call fails, and there is no child to end. */
export function startsForkChild(worker: WorkerHandle): boolean {
  return forkChildWorkers.has(worker);
}

/** Called by the exact process-exit owner after publishing its teardown.
 * A Worker exit event alone cannot authorize abandoning a fork transaction. */
export function retireForkReplayWorker(worker: WorkerHandle, completion: Promise<void>): boolean {
  const coordinator = observedReplays.get(worker);
  if (!coordinator || (coordinator.currentPhase !== "pending"
      && coordinator.currentPhase !== "ready")) return false;
  const error = new Error(`${coordinator.context}: process exit owns replay retirement`);
  processRetirements.set(error, { coordinator, completion });
  coordinator.cancel(error);
  return true;
}

/** Preserve the first failure and join the existing exit owner. Never roll
 * back its waitable child or claim that termination proves memory quiescence. */
export async function waitForForkReplayRetirement(
  coordinator: ForkReplayGateCoordinator, error: unknown,
): Promise<boolean> {
  const retirement = error instanceof Error ? processRetirements.get(error) : undefined;
  if (!retirement || retirement.coordinator !== coordinator) return false;
  await retirement.completion;
  return true;
}

function cancellationError(context: string, reason: unknown): Error {
  if (reason instanceof Error) return reason;
  return new Error(
    `${context}: ${reason === undefined ? "fork replay was cancelled" : String(reason)}`,
  );
}

/**
 * Host-side half of the fork replay two-phase commit.
 *
 * `ready()` records the child Worker proving it reconstructed the inherited
 * fork site, but deliberately leaves the shared gate closed. `commit()` is a
 * separate operation performed only after the entrypoint has revalidated the
 * exact child generation. Any launch, protocol, error, or exit path can call
 * `cancel()` idempotently; a child already blocked in its synchronous Wasm
 * import is woken with cancellation rather than leaked forever.
 */
export class ForkReplayGateCoordinator {
  readonly gate = createForkReplayGate();
  private phase: ForkReplayCoordinatorPhase = "pending";
  private cancelledWith: Error | null = null;
  private readonly readyPromise: Promise<void>;
  private resolveReady!: () => void;
  private rejectReady!: (reason: Error) => void;

  constructor(readonly context: string) {
    this.readyPromise = new Promise<void>((resolve, reject) => {
      this.resolveReady = resolve;
      this.rejectReady = reject;
    });
    // A Worker constructor can fail before the launch awaits this. Keep
    // that synchronous rollback from producing an unhandled rejection while
    // preserving the rejected promise for any later waiter.
    void this.readyPromise.catch(() => {});
  }

  get currentPhase(): ForkReplayCoordinatorPhase {
    return this.phase;
  }

  ready(): void {
    if (this.phase === "pending") {
      this.phase = "ready";
      this.resolveReady();
    }
  }

  waitUntilReady(): Promise<void> {
    return this.readyPromise;
  }

  throwIfCancelled(): void {
    if (this.phase === "cancelled") throw this.cancelledWith!;
  }

  commit(): void {
    if (this.phase === "cancelled") {
      throw this.cancelledWith
        ?? new Error(`${this.context}: fork replay was cancelled before commit`);
    }
    if (this.phase !== "ready") {
      throw new Error(
        `${this.context}: cannot commit fork replay while ${this.phase}`,
      );
    }
    commitForkReplayGate(this.gate);
    this.phase = "committed";
  }

  cancel(reason?: unknown): void {
    if (this.phase === "cancelled" || this.phase === "committed") return;
    const error = cancellationError(this.context, reason);
    this.cancelledWith = error;
    this.phase = "cancelled";
    cancelForkReplayGate(this.gate);
    this.rejectReady(error);
  }
}

/**
 * Bind readiness and every premature Worker terminal path to one coordinator.
 *
 * Entry points still own normal process teardown. This observer only controls
 * the launch transaction and is intentionally host-neutral so Node and browser
 * cannot drift in which events release or cancel a fork.
 */
export function observeForkReplayWorker(
  coordinator: ForkReplayGateCoordinator,
  worker: WorkerHandle,
  pid: number,
  isCurrentGeneration: () => boolean,
  retireWithProcessExit = false,
): () => void {
  forkChildWorkers.add(worker);
  // Ordinary fork may join its independent child's exit owner. vfork keeps
  // its borrower-specific completion and address-space containment protocol.
  if (retireWithProcessExit) observedReplays.set(worker, coordinator);
  const protocolFailure = (detail: string): void => {
    coordinator.cancel(new Error(`${coordinator.context}: ${detail}`));
  };

  const onMessage = (raw: unknown): void => {
    const message = raw as Partial<WorkerToHostMessage>;
    if (message.type === "fork_replay_ready") {
      if (message.pid !== pid) {
        protocolFailure(
          `Worker reported replay readiness for pid=${String(message.pid)}, expected pid=${pid}`,
        );
      } else if (!isCurrentGeneration()) {
        protocolFailure("stale Worker generation reported replay readiness");
      } else {
        coordinator.ready();
      }
      return;
    }

    if (message.type === "memory_quiescent") {
      protocolFailure(message.pid !== pid
        ? `Worker reported its end for pid=${String(message.pid)}, expected pid=${pid}`
        : message.failure
          ? `Worker failed before replay readiness: ${message.failure.message}`
          : "Worker ended before replay readiness");
    }
  };

  const onError = (error: Error): void => {
    coordinator.cancel(new ForkReplayWorkerStartupError(
      `${coordinator.context}: Worker error before replay readiness: ${error.message || String(error)}`,
      { cause: error },
    ));
  };
  const onExit = (code: number): void => {
    protocolFailure(`Worker exited before replay readiness (code=${code})`);
  };
  worker.on("message", onMessage);
  worker.on("error", onError);
  worker.on("exit", onExit);
  return () => {
    worker.off("message", onMessage); worker.off("error", onError); worker.off("exit", onExit);
    if (observedReplays.get(worker) === coordinator) observedReplays.delete(worker);
  };
}
