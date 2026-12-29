/**
 * Start the kernel's fork resume generator Worker on Node: `worker_threads`
 * running `fork-resume-service-worker-node`, as `kgpu-node.ts` runs its
 * GPU worker.
 */
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { Worker } from "node:worker_threads";
import type { ForkResumeServiceWorker } from "../../src/fork-resume-service";
import { nodeCompiledWorkerExecArgv } from "./worker-adapter-node";

export function createNodeForkResumeServiceWorker(): ForkResumeServiceWorker {
  // Source checkouts run the TypeScript entry (Node strips its types); the
  // published package runs Vite's output beside this module's bundle.
  const source = new URL("./fork-resume-service-worker-node.ts", import.meta.url);
  const entry = existsSync(fileURLToPath(source))
    ? source
    : new URL("./fork-resume-service-worker-node.js", import.meta.url);
  // Neither entry needs tsx, which an embedder run through it would pass on
  // to this Worker: loading it took most of a kernel's first fork.
  const worker = new Worker(entry, { execArgv: nodeCompiledWorkerExecArgv() });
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
