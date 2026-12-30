/**
 * Start the kernel's fork resume generator Worker on Node: `worker_threads`
 * running `fork-resume-service-worker-node`, as `kgpu/node/start.ts` runs its
 * GPU worker.
 */
import { Worker } from "node:worker_threads";
import type { ForkResumeServiceWorker } from "../../program/fork-resume-service";
import { nodeWorkerPlain } from "../../shared/node/worker-files";
import { nodeCompiledWorkerExecArgv } from "../../shared/worker-adapter";

export function createNodeForkResumeServiceWorker(): ForkResumeServiceWorker {
  // Neither the source nor the compiled file needs tsx, which an embedder run through it would pass on
  // to this Worker: loading it took most of a kernel's first fork.
  const worker = new Worker(nodeWorkerPlain("fork-resume-service-worker-node"), { execArgv: nodeCompiledWorkerExecArgv() });
  // An idle generator must not keep the embedding Node process alive.
  worker.unref();
  return {
    postMessage: (message, transfer) =>
      worker.postMessage(message, transfer as import("node:worker_threads").Transferable[] | undefined),
    onFailure: (failed) => {
      let reported = false;
      const report = (reason: string) => {
        if (reported) return;
        reported = true;
        failed(reason);
      };
      worker.on("error", (error) => report(error instanceof Error ? error.message : String(error)));
      worker.on("exit", (code) => report(`exited with code ${code}`));
    },
    terminate: () => {
      void worker.terminate();
    },
  };
}
