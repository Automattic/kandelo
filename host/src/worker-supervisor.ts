// The Worker supervisor: owner of every process and pthread Worker.
//
// The kernel Worker takes the kernel lock blocking. Were it also the parent
// of the process and pthread Workers, a Worker that died holding the lock
// while the kernel Worker waited for it could never be detected: the
// Worker's error and exit events are delivered on its parent's event loop,
// which is the one blocked. The supervisor is a sibling of the kernel Worker
// that never takes the kernel lock, so it always sees those events. It
// poisons the lock for a Worker that died holding it before it forwards the
// event, and the poison ends the kernel Worker's wait (it traps and fails
// the kernel instance naming that Worker). docs/in-thread-kernel.md
// "The Worker supervisor" describes the design.
//
// WHY JavaScript: Worker creation, termination and their events are host
// Worker management, which only the JavaScript hosts can do
// (Implementation Language Contract). What a dead holder means for the
// kernel is decided in Rust (`kernel_direct_poison_if_holder`).

import type { WorkerAdapter, WorkerHandle } from "./worker-adapter";
import type { DirectKernelPreparation } from "./kernel-worker";
import { DirectLockObserver } from "./direct/direct-lock-observer";
import {
  isLifeLockHeldMessage,
  type KernelToSupervisorMessage,
  type SupervisedWorkerDirect,
  type SupervisorToKernelMessage,
} from "./worker-supervisor-protocol";

/** The supervisor's end of its channel to the kernel Worker. */
export interface SupervisorPort {
  postMessage(message: SupervisorToKernelMessage, transfer?: Transferable[]): void;
  onMessage(handler: (message: KernelToSupervisorMessage) => void): void;
}

export interface WorkerSupervisorOptions {
  /**
   * Run between the decision to terminate a live Worker and its
   * `terminate()`, after the Worker has left the kernel lock. For an
   * engine that must let a Worker release its instances itself before it
   * is ended (JavaScriptCore); absent elsewhere.
   */
  beforeTerminate?: (worker: WorkerHandle, direct: SupervisedWorkerDirect | undefined) => Promise<void>;
  /** Web Locks, where the engine has them (`navigator.locks`). */
  locks?: LockManager;
}

interface Supervised {
  readonly id: number;
  readonly handle: WorkerHandle;
  readonly direct: SupervisedWorkerDirect | undefined;
  /** The Worker is known to be gone: exit, error or its life lock's release. */
  gone: boolean;
  /** The kernel asked to terminate it. */
  terminating: boolean;
  exited: boolean;
}

/**
 * Serve the kernel Worker on `port`, creating Workers through `adapter`
 * (which owns the spare pool). Returns a function that disposes of the
 * spares.
 */
export function runWorkerSupervisor(
  port: SupervisorPort,
  adapter: WorkerAdapter & { dispose?(): void },
  options: WorkerSupervisorOptions = {},
): () => void {
  const workers = new Map<number, Supervised>();
  let observer: DirectLockObserver | null = null;
  const post = (message: SupervisorToKernelMessage, transfer?: Transferable[]): void => {
    port.postMessage(message, transfer);
  };

  const observe = (preparation: DirectKernelPreparation): void => {
    if (observer !== null && observer.kernelId === preparation.kernelId) return;
    // A failure here leaves every holder death undetected, which would be a
    // silent deadlock later; fail now, where the cause is visible.
    observer = new DirectLockObserver(preparation);
  };

  /**
   * Worker `record` is gone. If it held the kernel lock, poison it before
   * anything is forwarded, so a kernel Worker blocked acquiring the lock
   * wakes and fails instead of waiting forever.
   */
  const gone = (record: Supervised): void => {
    record.gone = true;
    if (record.direct === undefined || observer === null) return;
    if (observer.poisonIfHolder(record.direct.owner)) {
      console.error(
        `[worker-supervisor] Worker ${record.direct.owner} ended holding the kernel lock; the lock is poisoned`,
      );
    }
  };

  const watchLifeLock = (record: Supervised): void => {
    const direct = record.direct;
    if (direct === undefined || options.locks === undefined) return;
    // Queued behind the Worker's own hold, so the grant comes exactly when
    // the Worker can no longer run kernel code: it ended (however it ended,
    // with or without an event) or its process activation finished.
    void options.locks.request(direct.lifeLock, () => {
      if (!record.gone) gone(record);
      else if (observer !== null) observer.poisonIfHolder(direct.owner);
    }).catch((error: unknown) => {
      console.error(`[worker-supervisor] life lock for Worker ${direct.owner} failed`, error);
    });
  };

  const create = (id: number, workerData: unknown, direct: SupervisedWorkerDirect | undefined): void => {
    let handle: WorkerHandle;
    try {
      handle = adapter.createWorker(workerData);
    } catch (error) {
      // The kernel's createWorker returned already; report the failure the
      // way a Worker that failed to start reports it.
      const failure = error instanceof Error ? error : new Error(String(error));
      post({ type: "error", id, message: failure.message, name: failure.name, stack: failure.stack });
      post({ type: "exit", id, code: 1 });
      return;
    }
    const record: Supervised = { id, handle, direct, gone: false, terminating: false, exited: false };
    workers.set(id, record);
    handle.on("message", (message: unknown) => {
      if (isLifeLockHeldMessage(message)) {
        watchLifeLock(record);
        return;
      }
      // Worker-to-kernel messages carry no transfer list (the relay cannot
      // see one), but an ArrayBuffer in them is this realm's own copy, so it
      // moves on instead of being copied again.
      post({ type: "message", id, message }, ownedBuffers(message));
    });
    handle.on("error", (error: Error) => {
      gone(record);
      post({ type: "error", id, message: error.message, name: error.name, stack: error.stack });
    });
    handle.on("exit", (code: number) => {
      gone(record);
      record.exited = true;
      post({ type: "exit", id, code });
      if (!record.terminating) workers.delete(id);
    });
  };

  const terminate = async (record: Supervised): Promise<number> => {
    record.terminating = true;
    if (!record.exited) {
      // Never end a Worker inside kernel code: wait, with no time limit,
      // until it does not hold the kernel lock.
      if (record.direct !== undefined && observer !== null && !record.gone) {
        await observer.waitUntilNotHeldBy(record.direct.owner);
      }
      if (!record.gone) await options.beforeTerminate?.(record.handle, record.direct);
    }
    let code = 0;
    try {
      code = await record.handle.terminate();
    } catch (error) {
      console.warn(`[worker-supervisor] Worker termination failed: ${String(error)}`);
    }
    // The exit listener normally ran during terminate(); check again in case
    // the handle reported none.
    if (!record.gone) gone(record);
    return code;
  };

  port.onMessage((message) => {
    switch (message.type) {
      case "prepare":
        observe(message.preparation);
        adapter.setSparePreparation?.(() => message.preparation);
        return;
      case "create":
        create(message.id, message.workerData, message.direct);
        return;
      case "post": {
        const record = workers.get(message.id);
        if (record === undefined || record.exited) return;
        record.handle.postMessage(message.message, message.transfer);
        return;
      }
      case "dispose":
        adapter.dispose?.();
        return;
      case "terminate": {
        const record = workers.get(message.id);
        if (record === undefined) {
          post({ type: "terminated", id: message.id, code: 0 });
          return;
        }
        void terminate(record).then((code) => {
          workers.delete(message.id);
          post({ type: "terminated", id: message.id, code });
        });
        return;
      }
    }
  });
  return () => adapter.dispose?.();
}

/** Top-level non-shared ArrayBuffers of a relayed message (the realm's own copies). */
function ownedBuffers(message: unknown): Transferable[] {
  if (typeof message !== "object" || message === null) return [];
  const buffers = new Set<ArrayBuffer>();
  for (const value of Object.values(message as Record<string, unknown>)) {
    if (value instanceof ArrayBuffer) buffers.add(value);
  }
  return [...buffers];
}
