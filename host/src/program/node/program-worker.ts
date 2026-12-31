import { parentPort, workerData } from "node:worker_threads";
import { centralizedWorkerMain, centralizedThreadWorkerMain } from "../main";
import type { CentralizedWorkerInitMessage, CentralizedThreadInitMessage } from "../worker-protocol";
import { runWithProcessWorkerQuiescence } from "../worker-quiescence";
import { openWorkerInitialization } from "../grouped-worker-initialization";
import { isNodeWorkerInitByMessage } from "../../shared/node/worker-initialization";
import { storeNodeWorkerCode } from "../../shared/node/worker-code-cache";
import { isDirectPrepareMessage, type DirectPrepareMessage } from "../worker-protocol";
import { prepareDirectKernel, serveHostLookups } from "../../direct/direct-kernel-instance";
import type { DirectKernelAttachment } from "../../direct/direct-workers";
import { hostLookupImports } from "../../direct/host-lookup-imports";
import { holdWorkerLifeLock } from "../../supervisor/life-lock";
import { isKernelPortMessage, type LifeLockHeldMessage } from "../../supervisor/protocol";
import { readKernelPort } from "../kernel-port-reader";

/** @internal Exported so one-shot process-init ownership can be tested. */
export function receiveNodeWorkerInit(
  port: {
    once(event: "message", listener: (value: unknown) => void): unknown;
  },
  workerDataValue: unknown,
  prepare: (message: DirectPrepareMessage) => void = (message) => prepareDirectKernel(message.preparation),
): Promise<unknown> {
  // WHY: the host keeps process memory out of Node's workerData and sends one
  // message instead. An adapter that is given this file by its address, as
  // tests and benchmarks do, passes the initialization in workerData.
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

serveHostLookups(hostLookupImports);

if (parentPort) {
  // Capture the narrowed port for the asynchronous closure. The top-level
  // import remains nullable because this module can be evaluated outside a
  // worker during tooling, but this activation cannot change realms.
  const port = parentPort;
  // Held before the activation can attach an in-thread kernel instance and
  // until it returns; the Worker supervisor watches it (supervisor/life-lock.ts).
  const holdLifeLock = (direct: DirectKernelAttachment | undefined) => holdWorkerLifeLock(direct,
    () => port.postMessage({ type: "kandelo_life_lock_held" } satisfies LifeLockHeldMessage));
  const run = async (): Promise<void> => {
    // WHY: default process init carries Shared WebAssembly.Memory through one
    // ordinary message, so its listener is gone before guest execution.
    const received = await receiveNodeWorkerInit(port, workerData);
    // Started by the Worker supervisor: the kernel's messages come on this
    // Worker's own channel from the kernel Worker, not from the parent. The
    // channel is closed once the init is in.
    const fromKernel = isKernelPortMessage(received)
      ? readKernelPort((deliver) => {
        const kernelPort = received.port as unknown as import("node:worker_threads").MessagePort;
        kernelPort.on("message", deliver);
        return () => { kernelPort.off("message", deliver); kernelPort.close(); };
      })
      : undefined;
    const first = fromKernel ? await fromKernel.next().finally(() => fromKernel.close()) : received;
    const { init: initData, grouped, stopped } = openWorkerInitialization(first);
    if (stopped) {
      await runWithProcessWorkerQuiescence(port, { pid: stopped.pid,
        ...(stopped.tid === stopped.pid ? {} : { tid: stopped.tid }), memoryGroup: stopped }, async () => undefined, () => {});
      return;
    }
    const data = initData as { type: string };
    if (data.type === "centralized_init") {
      const init = initData as CentralizedWorkerInitMessage;
      await runWithProcessWorkerQuiescence(
        port,
        { pid: init.pid, ...(grouped ? { memoryGroup: grouped.descriptor.receipt } : {}) },
        async () => {
          const releaseLifeLock = await holdLifeLock(init.direct);
          if (releaseLifeLock === undefined) return undefined;
          try { return await centralizedWorkerMain(port, init, grouped); } finally { releaseLifeLock(); grouped?.detach(); storeNodeWorkerCode(init.isForkChild ? "fork-child" : "program"); }
        },
        (error) =>
          console.error(`[worker-entry] worker main error: ${error}`),
      );
    } else if (data.type === "centralized_thread_init") {
      const init = initData as CentralizedThreadInitMessage;
      await runWithProcessWorkerQuiescence(
        port,
        { pid: init.pid, tid: init.tid, ...(grouped ? { memoryGroup: grouped.descriptor.receipt } : {}) },
        async () => {
          const releaseLifeLock = await holdLifeLock(init.direct);
          if (releaseLifeLock === undefined) return undefined;
          try { return await centralizedThreadWorkerMain(port, init, grouped); } finally { releaseLifeLock(); grouped?.detach(); }
        },
        (error) =>
          console.error(`[worker-entry] thread worker main error: ${error}`),
      );
    } else {
      throw new Error(`Unknown worker init type: ${data.type}`);
    }
  };
  void run();
}
