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
import { readFileSync } from "node:fs";
import { Worker } from "node:worker_threads";
import { resolveBinary } from "../../shared/binary-resolver";
import type { KgpuHostConfig } from "../kgpu-host";
import { nodeWorkerPlain } from "../../shared/node/worker-files";
import { NodeWorkerHandle, type WorkerHandle } from "../../shared/worker-adapter";

export function createNodeGpuWorker(): WorkerHandle {
  return new NodeWorkerHandle(new Worker(nodeWorkerPlain("gpu-worker-node"), {
    resourceLimits: { stackSizeMb: 4, maxOldGenerationSizeMb: 64, maxYoungGenerationSizeMb: 16 },
  }));
}

export function nodeKgpuConfig(webgl2Factory: string | undefined, displayPort?: MessagePort): KgpuHostConfig {
  const shown = displayPort ? { displayPort } : {};
  // A package recipe can boot a text-only guest before the build publishes
  // its binary projection. Pin the selected bytes when the GPU needs them
  // and reuse them if this computer restarts its GPU worker.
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
