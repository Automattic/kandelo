// Node entry of the Worker supervisor (host/src/supervisor/supervisor.ts), a
// worker_thread NodeComputer starts beside the kernel Worker.
//
// WHY JavaScript: Node worker_threads management (Implementation Language
// Contract).

import { parentPort, type MessagePort } from "node:worker_threads";
import { NodeWorkerAdapter } from "../../shared/worker-adapter";
import { runWorkerSupervisor } from "../supervisor";
import type { KernelToSupervisorMessage } from "../protocol";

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
