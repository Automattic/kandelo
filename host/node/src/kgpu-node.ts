/**
 * Node's kgpu GPU worker: `worker_threads` running `kgpu/gpu-worker-node`.
 *
 * WHY a renderer only on request: Node has no WebGL 2, so a Node kernel has
 * no renderer -- guest context creation answers ENODEV -- unless the
 * embedder supplies a WebGL 2 factory module (`kgpuWebGL2Factory`), whose
 * `createWebGL2Context()` the GPU worker calls. Only then is the renderer
 * set. The first GPU worker resolves the executor even for the null
 * renderer, which runs the display (Rust GPU slice 5 ruling G13).
 */
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { Worker } from "node:worker_threads";
import { resolveBinary } from "./binary-resolver";
import type { KgpuHostConfig } from "../../src/kgpu/kgpu-host";
import { NodeWorkerHandle } from "./worker-adapter-node";
import { type WorkerHandle } from "../../src/worker-adapter";

export function createNodeGpuWorker(): WorkerHandle {
  // Source checkouts run the TypeScript entry (Node strips its types); the
  // published package runs Vite's output beside this module's bundle.
  const source = new URL("./kgpu/gpu-worker-node.ts", import.meta.url);
  const entry = existsSync(fileURLToPath(source)) ? source : new URL("./kgpu/gpu-worker-node.js", import.meta.url);
  return new NodeWorkerHandle(new Worker(entry, {
    resourceLimits: { stackSizeMb: 4, maxOldGenerationSizeMb: 64, maxYoungGenerationSizeMb: 16 },
  }));
}

export function nodeKgpuConfig(webgl2Factory: string | undefined, displayPort?: MessagePort): KgpuHostConfig {
  const shown = displayPort ? { displayPort } : {};
  // A package recipe can boot a text-only guest before the build publishes
  // its binary projection. Pin the selected bytes when the GPU needs them
  // and reuse them if this machine restarts its GPU worker.
  let executorBytes: ArrayBuffer | undefined;
  const executor = () => {
    executorBytes ??= Uint8Array.from(readFileSync(resolveBinary("kandelo_gpu_executor32.wasm"))).buffer;
    return { executorBytes };
  };
  if (webgl2Factory === undefined) {
    return { renderer: "null", createWorker: createNodeGpuWorker, executor, ...shown };
  }
  return { renderer: "webgl2", createWorker: createNodeGpuWorker, executor, webgl2Factory, ...shown };
}
