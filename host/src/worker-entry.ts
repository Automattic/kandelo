import { parentPort, workerData } from "node:worker_threads";
import { centralizedWorkerMain, centralizedThreadWorkerMain } from "./worker-main";
import type { CentralizedWorkerInitMessage, CentralizedThreadInitMessage } from "./worker-protocol";
import { runWithProcessWorkerQuiescence } from "./worker-quiescence";
import { receiveGroupedWorkerInitialization } from "./grouped-worker-initialization";
import { isNodeWorkerInitByMessage } from "./node-worker-initialization";
import { isDirectPrepareMessage, type DirectPrepareMessage } from "./worker-protocol";
import { prepareDirectKernel } from "./direct/direct-kernel-instance";
import { holdWorkerLifeLock } from "./worker-life-lock";
import { isKernelPortMessage, type LifeLockHeldMessage } from "./worker-supervisor-protocol";
import { readKernelPort } from "./kernel-port-reader";

/** @internal Exported so one-shot process-init ownership can be tested. */
export function receiveNodeWorkerInit(
  port: {
    once(event: "message", listener: (value: unknown) => void): unknown;
  },
  workerDataValue: unknown,
  prepare: (message: DirectPrepareMessage) => void = (message) => prepareDirectKernel(message.preparation),
): Promise<unknown> {
  // WHY: `wasm-posix-host/worker-entry` is a public entry point. Existing
  // embedders may start it directly with workerData, while Kandelo's built-in
  // adapter deliberately keeps process memory out of Node's workerData startup
  // path and sends one message instead.
  if (isNodeWorkerInitByMessage(workerDataValue)) {
    // A spare may first receive its direct-kernel preparation.
    return new Promise<unknown>((resolve) => {
      const receive = (value: unknown): void => {
        if (!isDirectPrepareMessage(value)) {
          resolve(value);
          return;
        }
        prepare(value);
        port.once("message", receive);
      };
      port.once("message", receive);
    });
  }
  if (workerDataValue === undefined) {
    return Promise.reject(new Error("Node worker initialization is missing"));
  }
  return Promise.resolve(workerDataValue);
}

/**
 * Whether the realm holds nothing but the parent port after a process's
 * activation returned: no timer, handle, request or other message port that
 * guest-serving code started, and no listener left on the parent port. Such
 * a realm can wait for another init message and run another process.
 * Anything else may still call into the finished process, so its realm
 * closes. Node lists the parent port as one "MessagePort" once a listener
 * has been attached to it, and keeps listing it after the listener is gone.
 */
function realmIsIdle(port: { listenerCount(event: string): number }): boolean {
  if (port.listenerCount("message") !== 0) return false;
  const resources = process.getActiveResourcesInfo();
  return resources.length <= 1 && resources.every((kind) => kind === "MessagePort");
}

if (parentPort) {
  // Capture the narrowed port for the asynchronous closure. The top-level
  // import remains nullable because this module can be evaluated outside a
  // worker during tooling, but this activation cannot change realms.
  const port = parentPort;
  // Held before the activation can attach an in-thread kernel instance and
  // until it returns; the Worker supervisor watches it (worker-life-lock.ts).
  const holdLifeLock = (lifeLock: string | undefined) => holdWorkerLifeLock(lifeLock,
    () => port.postMessage({ type: "kandelo_life_lock_held" } satisfies LifeLockHeldMessage));
  const activate = async (): Promise<boolean> => {
    // WHY: default process init carries Shared WebAssembly.Memory through one
    // ordinary message, so its listener is gone before guest execution. The
    // public entry also accepts workerData from existing direct callers.
    const received = await receiveNodeWorkerInit(port, workerData);
    // Started by the Worker supervisor: the kernel's messages come on this
    // Worker's own channel from the kernel Worker, not from the parent. The
    // channel is closed once the init is in, so an idle realm holds only its
    // parent port again.
    const fromKernel = isKernelPortMessage(received)
      ? readKernelPort((deliver) => {
        const kernelPort = received.port as unknown as import("node:worker_threads").MessagePort;
        kernelPort.on("message", deliver);
        return () => { kernelPort.off("message", deliver); kernelPort.close(); };
      })
      : undefined;
    const first = fromKernel ? await fromKernel.next() : received;
    const { init: initData, grouped, stopped } = await receiveGroupedWorkerInitialization(first,
      fromKernel ? () => fromKernel.next() : () => new Promise(resolve => port.once('message', resolve)),
      message => port.postMessage(message)).finally(() => fromKernel?.close());
    if (stopped) {
      await runWithProcessWorkerQuiescence(port, { pid: stopped.pid,
        ...(stopped.tid === stopped.pid ? {} : { tid: stopped.tid }), memoryGroup: stopped }, async () => {}, () => {});
      return false;
    }
    // WHY: only an init sent by message can be followed by another one, and
    // a grouped-memory realm stays attached to its group.
    const reusable = !grouped && isNodeWorkerInitByMessage(workerData)
      ? () => realmIsIdle(port)
      : undefined;
    const data = initData as { type: string };
    if (data.type === "centralized_init") {
      const init = initData as CentralizedWorkerInitMessage;
      return runWithProcessWorkerQuiescence(
        port,
        { pid: init.pid, ...(grouped ? { memoryGroup: grouped.descriptor.receipt } : {}) },
        async () => {
          const releaseLifeLock = await holdLifeLock(init.direct?.lifeLock);
          try { await centralizedWorkerMain(port, init, grouped); } finally { releaseLifeLock(); grouped?.detach(); }
        },
        (error) =>
          console.error(`[worker-entry] worker main error: ${error}`),
        reusable,
      );
    } else if (data.type === "centralized_thread_init") {
      const init = initData as CentralizedThreadInitMessage;
      return runWithProcessWorkerQuiescence(
        port,
        { pid: init.pid, tid: init.tid, ...(grouped ? { memoryGroup: grouped.descriptor.receipt } : {}) },
        async () => {
          const releaseLifeLock = await holdLifeLock(init.direct?.lifeLock);
          try { await centralizedThreadWorkerMain(port, init, grouped); } finally { releaseLifeLock(); grouped?.detach(); }
        },
        (error) =>
          console.error(`[worker-entry] thread worker main error: ${error}`),
        reusable,
      );
    } else {
      throw new Error(`Unknown worker init type: ${data.type}`);
    }
  };
  const run = async (): Promise<void> => {
    // An idle realm waits for the adapter's next init message
    // (NodeWorkerHandle.terminate returns its Worker to the spare pool),
    // with a kernel instance prepared again if it had one.
    while (await activate()) prepareDirectKernel();
  };
  void run();
}
