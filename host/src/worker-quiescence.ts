import type { MemoryGroupTaskReceipt } from "./memory-group-protocol";
import { createWorkerAbsence, DeferredWorkerHandle, type WorkerAbsence } from "./deferred-worker-handle";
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
 * `drain`, when given, runs after the fence of a realm that will not be
 * reused, which then posts `kandelo_instances_drained` (see the
 * JavaScriptCore note in the body).
 *
 * `reusable`, when given, says after a returned activation whether the realm
 * can run another process. The fence then says so, the port stays open for
 * the next init message, and this resolves true; the caller waits for that
 * message. A rejected activation never reuses its realm.
 */
export async function runWithProcessWorkerQuiescence(
  port: ProcessWorkerTerminalPort,
  identity: ProcessWorkerIdentity,
  run: () => Promise<void>,
  reportError: (error: unknown) => void,
  reusable?: () => boolean,
  drain?: () => Promise<void>,
): Promise<boolean> {
  let returned = false;
  let reuse = false;
  try {
    await run();
    returned = true;
  } catch (error) {
    try {
      reportError(error);
    } catch {
      // Diagnostics must not suppress the ownership fence.
    }
  } finally {
    try {
      reuse = returned && (reusable?.() ?? false);
    } catch {
      reuse = false;
    }
    let posted = false;
    try {
      port.postMessage({
        type: "memory_quiescent",
        pid: identity.pid,
        ...(identity.tid === undefined ? {} : { tid: identity.tid }),
        ...(identity.memoryGroup === undefined ? {} : { memoryGroup: identity.memoryGroup }),
        ...(reuse ? { reusable: true } : {}),
      });
      posted = true;
      // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] On
      // JavaScriptCore this Worker must not end while one of its instances
      // is still registered on a shared memory another thread grows. The
      // fence goes first: from here the Worker runs no guest or kernel code
      // and touches no process memory, so the kernel can reap the process
      // now, and a drain that takes longer than usual (an instance still
      // reachable) never holds up the exit. The drain's message then tells
      // the supervisor the Worker can be ended (wasm-instance-retention.ts).
      if (!reuse && drain !== undefined) {
        try {
          await drain();
        } catch (error) {
          try { reportError(error); } catch { /* the Worker must still close */ }
        }
        port.postMessage({ type: "kandelo_instances_drained" } satisfies InstancesDrainedMessage);
      }
    } finally {
      // The message listener/port is otherwise a permanent event-loop root.
      // A reusable realm keeps it open to receive its next init message.
      reuse &&= posted;
      if (!reuse) port.close();
    }
  }
  return reuse;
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

export async function waitForWorkerQuiescence(
  quiescence: WorkerQuiescence,
  timeoutMs: number,
): Promise<boolean> {
  if (quiescence.settled) return true;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([
    quiescence.promise,
    new Promise<void>((resolve) => {
      timeout = setTimeout(resolve, timeoutMs);
    }),
  ]);
  if (timeout !== undefined) clearTimeout(timeout);
  return quiescence.settled;
}

export async function waitForExecRetirement(
  retirement: WorkerQuiescence,
  quiescence: WorkerQuiescence,
  timeoutMs: number,
): Promise<boolean> {
  if (retirement.settled && quiescence.settled) return true;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([
    Promise.all([retirement.promise, quiescence.promise]),
    new Promise<void>((resolve) => {
      timeout = setTimeout(resolve, timeoutMs);
    }),
  ]);
  if (timeout !== undefined) clearTimeout(timeout);
  // exec_retired proves worker-main took the intentional no-SYS_EXIT path;
  // memory_quiescent proves worker-main returned and no longer owns Memory.
  return retirement.settled && quiescence.settled;
}

/** Retire independent realms together only with exact ownership proof.
 * Callers accept actual terminal fences or a sealed never-constructed realm;
 * absence must never settle a memory_quiescent/exec_retired message fence. */
export async function retireWorkerBatch<T>(options: {
  workers: readonly T[];
  mayRetireTogether: boolean;
  retirementProven: (worker: T) => boolean;
  terminate: (worker: T) => Promise<void>;
  release: (worker: T) => void;
}): Promise<boolean> {
  const { workers, retirementProven, terminate, release } = options;
  const retire = async (worker: T): Promise<void> => {
    await terminate(worker);
    // A sibling's acknowledgement never authorizes this realm's metadata.
    release(worker);
  };
  if (options.mayRetireTogether && workers.every(retirementProven)) {
    // WHY: browser termination has an independent settle interval per realm.
    // Serial waits multiply that interval by thread count and can lose a
    // cooperative exit to destroy's forced-retirement deadline. Exact terminal
    // fences prove these guests cannot grow memory while siblings retire.
    const results = await Promise.allSettled(workers.map(retire));
    const failure = results.find((result) => result.status === "rejected");
    if (failure?.status === "rejected") throw failure.reason;
  } else {
    // Missing fences retain the existing containment order; a timeout is not
    // evidence that concurrent destruction of live instances is safe.
    for (const worker of workers) await retire(worker);
  }
  // An acknowledgement may arrive while host termination settles. Read exact
  // ownership proofs again rather than freezing a timed-out observation.
  return workers.every(retirementProven);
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

export function processWorkerRetirementProven(generation: ProcessWorkerRetirement): boolean {
  return generation.workerQuiescence.settled || generation.workerAbsence?.proven === true;
}

export async function waitForProcessWorkerRetirement(
  generation: ProcessWorkerRetirement,
  timeoutMs: number,
  requireExecRetirement = false,
): Promise<boolean> {
  if (sealProcessWorkerAbsence(generation)) return true;
  // A throwing factory never attached the fence listeners. Go straight to
  // forced retirement, which cannot authorize reuse of the backing.
  if (DeferredWorkerHandle.factoryThrew(generation.worker)) return false;
  if (!requireExecRetirement) {
    return waitForWorkerQuiescence(generation.workerQuiescence, timeoutMs);
  }
  const retired = generation.threadExit === undefined
    ? generation.execRetirement
    : eitherWorkerQuiescence(generation.execRetirement, generation.threadExit);
  return waitForExecRetirement(retired, generation.workerQuiescence, timeoutMs);
}

/** The clone owner must observe initialization before returning success.
 * Readiness is deliberately distinct from terminal Memory ownership. */
export function createThreadWorkerReadiness() {
  let settled = false;
  let complete!: (started: boolean) => void;
  const promise = new Promise<boolean>((resolve) => { complete = resolve; });
  return {
    promise,
    ready() { if (!settled) { settled = true; complete(true); } },
    retire() { if (!settled) { settled = true; complete(false); } },
  };
}
