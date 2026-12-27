import type { MemoryGroupTaskReceipt } from "./memory-group-protocol";
import { createWorkerAbsence, type WorkerAbsence } from "./deferred-worker-handle";
import type { WorkerHandle } from "./worker-adapter";
import type { InstancesDrainedMessage } from "./worker-supervisor-protocol";

/**
 * Exact worker-owned process-memory retirement fences shared by Node/Bun and
 * browser hosts.
 */
export interface WorkerQuiescence {
  readonly settled: boolean;
  readonly promise: Promise<void>;
  settle(): void;
}

// An exec replacement can own process Memory before its first guest syscall.
// The kernel host can cancel that startup without writing into an idle
// syscall mailbox. A canceled worker still sends its own terminal fence.
const WORKER_STARTING = 0;
const WORKER_EXECUTING = 1;
const WORKER_START_CANCELED = 2;

export function createProcessWorkerStartupPermit(): Int32Array {
  return new Int32Array(new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT));
}

export function cancelProcessWorkerStartup(permit?: Int32Array): boolean {
  if (!permit) return false;
  const previous = Atomics.compareExchange(permit, 0, WORKER_STARTING, WORKER_START_CANCELED);
  return previous === WORKER_STARTING || previous === WORKER_START_CANCELED;
}

export function isProcessWorkerStartupCanceled(permit?: Int32Array): boolean {
  return permit !== undefined && Atomics.load(permit, 0) === WORKER_START_CANCELED;
}

export function beginProcessWorkerExecution(permit?: Int32Array): boolean {
  return permit === undefined || Atomics.compareExchange(permit, 0, WORKER_STARTING, WORKER_EXECUTING) === WORKER_STARTING;
}

export interface ProcessWorkerIdentity {
  readonly pid: number;
  readonly tid?: number;
  readonly memoryGroup?: MemoryGroupTaskReceipt;
}

export interface ProcessWorkerTerminalPort {
  postMessage(message: unknown): void;
  close(): void;
}

/**
 * Run one process-worker activation through its only terminal ownership fence.
 *
 * WHY: Node, Bun, and browser entry modules must publish the fence after
 * worker-main returns on success, cooperative exit, exec retirement, or
 * failure. Keeping the finally path shared prevents one host from closing its
 * realm without acknowledging that it can no longer access process Memory.
 *
 * `drain`, when given, runs after the fence, and the realm then posts
 * `kandelo_instances_drained` (see the JavaScriptCore note in the body).
 */
export async function runWithProcessWorkerQuiescence(
  port: ProcessWorkerTerminalPort,
  identity: ProcessWorkerIdentity,
  run: () => Promise<void>,
  reportError: (error: unknown) => void,
  drain?: () => Promise<void>,
): Promise<void> {
  try {
    await run();
  } catch (error) {
    try {
      reportError(error);
    } catch {
      // Diagnostics must not suppress the ownership fence.
    }
  } finally {
    try {
      port.postMessage({
        type: "memory_quiescent",
        pid: identity.pid,
        ...(identity.tid === undefined ? {} : { tid: identity.tid }),
        ...(identity.memoryGroup === undefined ? {} : { memoryGroup: identity.memoryGroup }),
      });
      // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] On
      // JavaScriptCore this Worker must not end while one of its instances
      // is still registered on a shared memory another thread grows. The
      // fence goes first: from here the Worker runs no guest or kernel code
      // and touches no process memory, so the kernel can reap the process
      // now, and a drain that takes longer than usual (an instance still
      // reachable) never holds up the exit. The drain's message then tells
      // the supervisor the Worker can be ended (wasm-instance-retention.ts).
      if (drain !== undefined) {
        try {
          await drain();
        } catch (error) {
          try { reportError(error); } catch { /* the Worker must still close */ }
        }
        port.postMessage({ type: "kandelo_instances_drained" } satisfies InstancesDrainedMessage);
      }
    } finally {
      // The message listener/port is otherwise a permanent event-loop root.
      port.close();
    }
  }
}

export function createWorkerQuiescence(): WorkerQuiescence {
  let settled = false;
  let resolve!: () => void;
  const promise = new Promise<void>((done) => {
    resolve = done;
  });
  return {
    get settled() {
      return settled;
    },
    promise,
    settle() {
      if (settled) return;
      settled = true;
      resolve();
    },
  };
}

/**
 * A fence that settles when either of two fences does.
 *
 * Exec needs proof that each thread of the old image has left the guest. A
 * thread that exec stops posts exec_retired; a thread that exited by itself
 * just before the exec committed posted thread_exit instead and never takes
 * exec's path. Either proof, followed by memory_quiescent, retires it.
 */
export function eitherWorkerQuiescence(
  first: WorkerQuiescence,
  second: WorkerQuiescence,
): WorkerQuiescence {
  const either = createWorkerQuiescence();
  if (first.settled || second.settled) {
    either.settle();
  } else {
    void Promise.race([first.promise, second.promise]).then(() => either.settle());
  }
  return either;
}

/** Main-realm absence is a different proof from either worker-main ACK. */
export interface ProcessWorkerRetirement {
  readonly worker: WorkerHandle;
  readonly workerQuiescence: WorkerQuiescence;
  readonly execRetirement: WorkerQuiescence;
  /**
   * A thread Worker's own exit. A thread that exited just before an exec
   * committed never takes exec's path, so it never posts exec_retired;
   * its thread_exit proves the same thing.
   */
  readonly threadExit?: WorkerQuiescence;
  workerAbsence?: WorkerAbsence;
}

/** Called once on cold generation admission, before any deferred start. */
export function prepareProcessWorkerAbsence(
  generation: ProcessWorkerRetirement,
  onAbsent: () => void,
): void {
  if (generation.workerAbsence !== undefined) return;
  generation.workerAbsence = createWorkerAbsence(generation.worker, onAbsent);
}

export function sealProcessWorkerAbsence(generation: ProcessWorkerRetirement): boolean {
  // WHY: a lifecycle disposition or terminate() result cannot prove absence.
  // The exact concrete handle must seal its monotonic never-attempted state
  // before a later continue can construct a realm on a retired backing.
  return generation.workerAbsence?.seal() ?? false;
}

/** The clone owner must observe initialization before returning success.
 * Readiness is deliberately distinct from terminal Memory ownership. */
export function createThreadWorkerReadiness() {
  let settled = false;
  let complete!: (started: boolean) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<boolean>((resolve, refused) => { complete = resolve; reject = refused; });
  return {
    promise,
    get settled() { return settled; },
    /** The Worker failed before the thread ran. */
    fail(reason: Error) { if (!settled) { settled = true; reject(reason); } },
    ready() { if (!settled) { settled = true; complete(true); } },
    retire() { if (!settled) { settled = true; complete(false); } },
  };
}
