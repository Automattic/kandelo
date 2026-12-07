/**
 * Node's kgpu GPU worker: `worker_threads` running `kgpu/gpu-worker-node`,
 * as `program-policy-node.ts` runs its worker.
 *
 * WHY a renderer only on request: Node has no WebGL 2, so a Node kernel has
 * no renderer -- guest context creation answers ENODEV -- unless the
 * embedder supplies a WebGL 2 factory module (`kgpuWebGL2Factory`), whose
 * `createWebGL2Context()` the GPU worker calls. Only then is the renderer
 * set. Every Node kernel is a kgpu display machine, so the executor module
 * is resolved either way: without a renderer its GPU worker runs the
 * display over the null backend (Rust GPU slice 5 ruling G13).
 */
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { Worker } from "node:worker_threads";
import { resolveBinary } from "./binary-resolver";
import type { KgpuHostConfig } from "./kgpu/kgpu-host";
import { NodeWorkerHandle, type WorkerHandle } from "./worker-adapter";

export function createNodeGpuWorker(): WorkerHandle {
  // Source checkouts run the TypeScript entry (Node strips its types); the
  // published package runs tsup's output beside this module's bundle.
  const source = new URL("./kgpu/gpu-worker-node.ts", import.meta.url);
  const entry = existsSync(fileURLToPath(source)) ? source : new URL("./kgpu/gpu-worker-node.js", import.meta.url);
  return new NodeWorkerHandle(new Worker(entry, {
    resourceLimits: { stackSizeMb: 4, maxOldGenerationSizeMb: 64, maxYoungGenerationSizeMb: 16 },
  }));
}

export function nodeKgpuConfig(webgl2Factory: string | undefined, displayPort?: MessagePort): KgpuHostConfig {
  const shown = displayPort ? { displayPort } : {};
  // The executor runs even without a renderer, over the null backend, for
  // the display's records and vblank clock (ruling G13).
  const executorBytes = Uint8Array.from(readFileSync(resolveBinary("kandelo_gpu_executor32.wasm"))).buffer;
  if (webgl2Factory === undefined) {
    return { renderer: "null", createWorker: createNodeGpuWorker, executor: { executorBytes }, ...shown };
  }
  return { renderer: "webgl2", createWorker: createNodeGpuWorker, executor: { executorBytes }, webgl2Factory, ...shown };
}
