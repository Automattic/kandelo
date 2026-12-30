import { SupervisedWorkerAdapter } from "../../src/kernel/supervised-worker-adapter";
import { runWorkerSupervisor } from "../../src/supervisor/supervisor";
import type { KernelToSupervisorMessage, SupervisorToKernelMessage } from "../../src/supervisor/protocol";

/**
 * The kernel Worker's adapter, joined to a real Worker supervisor whose engine
 * makes no Worker. The kernel's side hears of that only later, as when they
 * are Workers of their own.
 */
export function refusingSupervisor(error = new Error("no more threads")): SupervisedWorkerAdapter {
  let toKernel!: (message: SupervisorToKernelMessage) => void;
  let toSupervisor!: (message: KernelToSupervisorMessage) => void;
  runWorkerSupervisor({
    postMessage: (message) => { setTimeout(() => toKernel(message)); },
    onMessage: (handler) => { toSupervisor = handler; },
  }, { createWorker: () => { throw error; } });
  return new SupervisedWorkerAdapter({
    postMessage: (message) => { setTimeout(() => toSupervisor(message)); },
    onMessage: (handler) => { toKernel = handler; },
  });
}
