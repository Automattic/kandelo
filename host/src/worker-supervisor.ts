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
import { createWorkerQuiescence, type WorkerQuiescence } from "./worker-quiescence";
import {
  isInstancesDrainedMessage, isLifeLockHeldMessage,
  type KernelPortMessage,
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
   * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
   * End a Worker only once every instance it held on a shared memory is
   * collected: it says so with `kandelo_instances_drained`, after its
   * terminal fence (worker-quiescence.ts). Ending it sooner can destroy an
   * instance on the kernel memory while another Worker grows that memory.
   * A Worker whose activation returned (its life lock was released) posts
   * its fence at once, so the kernel is answered `terminated` after the
   * fence. A Worker still in its activation may be running guest code that
   * never returns (a killed compute loop): the kernel is answered at once
   * and retires it as forced. Either way the Worker is ended only after its
   * drain, or once it is gone; WebKit's `terminate()` would not stop a Wasm
   * loop anyway.
   */
  terminateAfterFence?: boolean;
  /** Web Locks, where the engine has them (`navigator.locks`). */
  locks?: LockManager;
}

interface Supervised {
  readonly id: number;
  readonly handle: WorkerHandle;
  /** From `create`, or from `attach` for a grouped Worker. */
  direct: SupervisedWorkerDirect | undefined;
  /** The Worker said it holds its life lock (`kandelo_life_lock_held`). */
  lifeLockHeld: boolean;
  /** The Worker is known to be gone: its exit or error event. */
  gone: boolean;
  /**
   * The Worker can no longer run kernel code: its life lock was released.
   * It may still be alive, draining and posting its terminal fence.
   */
  outOfKernel: boolean;
  /** The kernel asked to terminate it. */
  terminating: boolean;
  exited: boolean;
  /**
   * Settled by its terminal fence, or once it is gone. Every supervised
   * Worker is created with its init, and the entry posts the fence however
   * that init ends (worker-entry-browser.ts).
   */
  readonly fence: WorkerQuiescence;
  /** Settled by `kandelo_instances_drained`, or once it is gone. */
  readonly drained: WorkerQuiescence;
}

/**
 * Serve the kernel Worker on `port`, creating Workers through `adapter`
 * (which owns the spare pool). Returns a function that disposes of the
 * spares.
 */
export function runWorkerSupervisor(
  port: SupervisorPort,
  adapter: WorkerAdapter & { dispose?(): void | Promise<void> },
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
   * The Worker `direct` names can no longer run kernel code. If it held the kernel
   * lock, poison it before anything is forwarded, so a kernel Worker
   * blocked acquiring the lock wakes and fails instead of waiting forever.
   */
  const poisonIfHolder = (direct: SupervisedWorkerDirect | undefined): void => {
    if (direct === undefined || observer === null) return;
    if (observer.poisonIfHolder(direct.owner)) {
      console.error(
        `[worker-supervisor] Worker ${direct.owner} ended holding the kernel lock; the lock is poisoned`,
      );
    }
  };

  /** Worker `record` is gone: it will post nothing more, its fence included. */
  const gone = (record: Supervised): void => {
    record.gone = true;
    record.fence.settle();
    record.drained.settle();
    poisonIfHolder(record.direct);
  };

  const watchLifeLock = (record: Supervised): void => {
    const direct = record.direct;
    if (direct === undefined || !record.lifeLockHeld || options.locks === undefined) return;
    // Queued behind the Worker's own hold, so the grant comes exactly when
    // the Worker can no longer run kernel code: it ended (however it ended,
    // with or without an event) or its process activation finished. Only
    // the lock is settled here: a Worker whose activation finished is still
    // alive, posting its terminal fence and then draining, so the grant is
    // not proof that it is gone.
    void options.locks.request(direct.lifeLock, () => {
      record.outOfKernel = true;
      poisonIfHolder(direct);
    }).catch((error: unknown) => {
      console.error(`[worker-supervisor] life lock for Worker ${direct.owner} failed`, error);
    });
  };

  const attach = (id: number, direct: SupervisedWorkerDirect): void => {
    const record = workers.get(id);
    // The launch travels on the Worker's own channel, so the Worker may have
    // attached, and even died, before this message was handled. Whatever it
    // did before its identity was known is settled now.
    if (record === undefined || record.gone) {
      poisonIfHolder(direct);
      return;
    }
    record.direct = direct;
    watchLifeLock(record);
  };

  const create = (id: number, kernelPort: MessagePort, direct: SupervisedWorkerDirect | undefined): void => {
    let handle: WorkerHandle;
    try {
      // The Worker reads its init from the kernel Worker on this port; the
      // supervisor never sees it (KernelPortMessage).
      handle = adapter.createWorker(
        { type: "kandelo_kernel_port", port: kernelPort } satisfies KernelPortMessage, [kernelPort]);
    } catch (error) {
      kernelPort.close();
      // The kernel's createWorker returned already; report the failure the
      // way a Worker that failed to start reports it.
      const failure = error instanceof Error ? error : new Error(String(error));
      post({ type: "error", id, message: failure.message, name: failure.name, stack: failure.stack });
      post({ type: "exit", id, code: 1 });
      return;
    }
    const record: Supervised = {
      id, handle, direct, lifeLockHeld: false, gone: false, outOfKernel: false, terminating: false, exited: false,
      fence: createWorkerQuiescence(), drained: createWorkerQuiescence(),
    };
    workers.set(id, record);
    handle.on("message", (message: unknown) => {
      if (isLifeLockHeldMessage(message)) {
        record.lifeLockHeld = true;
        watchLifeLock(record);
        return;
      }
      if (isInstancesDrainedMessage(message)) {
        record.drained.settle();
        return;
      }
      if (isTerminalFence(message)) record.fence.settle();
      // Worker-to-kernel messages carry no transfer list (the relay cannot
      // see one), but an ArrayBuffer in them is this realm's own copy, so it
      // moves on instead of being copied again, and a MessagePort, which can
      // only be transferred, moves on to the kernel (a process Worker's
      // fork_resume_connect hands its generator channel this way).
      post({ type: "message", id, message }, relayedTransferables(message));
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
      if (record.direct !== undefined && observer !== null && !record.gone && !record.outOfKernel) {
        await observer.waitUntilNotHeldBy(record.direct.owner);
      }
      if (options.terminateAfterFence && !record.gone && !record.drained.settled) {
        // Its activation returned: its fence follows at once. One still
        // running guest code may never return (a killed compute loop), so
        // the kernel is answered without it.
        if (record.outOfKernel) await record.fence.promise;
        // The drain waits for the collector: answer the kernel now and end
        // the Worker after it.
        if (!record.drained.settled) {
          void record.drained.promise.then(() => end(record));
          return 0;
        }
      }
    }
    return end(record);
  };

  const end = async (record: Supervised): Promise<number> => {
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
        create(message.id, message.port, message.direct);
        return;
      case "attach":
        attach(message.id, message.direct);
        return;
      case "dispose":
        // Destroy waits for this answer, so no spare outlives the machine.
        void Promise.resolve()
          .then(() => adapter.dispose?.())
          .catch((error: unknown) => console.error("[worker-supervisor] spare disposal failed", error))
          .then(() => post({ type: "disposed" }));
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

/**
 * What a relayed message must transfer: its top-level non-shared
 * ArrayBuffers (the realm's own copies) and MessagePorts (which cannot be
 * cloned; posting one without transferring it throws DataCloneError).
 */
function relayedTransferables(message: unknown): Transferable[] {
  if (typeof message !== "object" || message === null) return [];
  const transfer = new Set<Transferable>();
  for (const value of Object.values(message as Record<string, unknown>)) {
    if (value instanceof ArrayBuffer) transfer.add(value);
    else if (typeof MessagePort !== "undefined" && value instanceof MessagePort) transfer.add(value);
  }
  return [...transfer];
}

/** A Worker's terminal fence for a realm that will not run another process. */
function isTerminalFence(message: unknown): boolean {
  if (typeof message !== "object" || message === null) return false;
  const fence = message as { type?: unknown; reusable?: unknown };
  return fence.type === "memory_quiescent" && fence.reusable !== true;
}
