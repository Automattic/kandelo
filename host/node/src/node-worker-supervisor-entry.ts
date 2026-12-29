// Node entry of the Worker supervisor (host/src/worker-supervisor.ts), a
// worker_thread NodeKernelHost starts beside the kernel Worker.
//
// WHY JavaScript: Node worker_threads management (Implementation Language
// Contract).

import { parentPort, type MessagePort } from "node:worker_threads";
import { NodeWorkerAdapter } from "./worker-adapter-node";
import { runWorkerSupervisor } from "../../src/worker-supervisor";
import type { KernelToSupervisorMessage } from "../../src/worker-supervisor-protocol";

if (parentPort) {
  parentPort.once("message", (init: { type: string; port: MessagePort }) => {
    if (init?.type !== "kandelo_worker_supervisor") {
      throw new Error("the Worker supervisor expects its kernel port first");
    }
    const port = init.port;
    runWorkerSupervisor({
      postMessage: (message, transfer) =>
        port.postMessage(message, (transfer ?? []) as unknown as import("node:worker_threads").Transferable[]),
      onMessage: (handler) => port.on("message", (message: KernelToSupervisorMessage) => handler(message)),
    }, new NodeWorkerAdapter(), {
      locks: (globalThis as { navigator?: { locks?: LockManager } }).navigator?.locks,
    });
  });
}
