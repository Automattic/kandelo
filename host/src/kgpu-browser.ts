/**
 * The browser's kgpu GPU worker: a module Worker running `kgpu/gpu-worker`,
 * whose renderer is a WebGL 2 context on its own OffscreenCanvas.
 *
 * WHY the executor URL comes from the embedder: the executor module is a
 * build artifact (`kandelo_gpu_executor32.wasm`) the deployment serves, like
 * the kernel. Without its URL, or without OffscreenCanvas in this realm,
 * the machine has no renderer and kgpu context creation answers ENODEV. A
 * realm that has OffscreenCanvas but cannot create WebGL 2 learns so when
 * the worker starts; its failure resets the device.
 */
import gpuWorkerUrl from "./kgpu/gpu-worker.ts?worker&url";
import type { KgpuHostConfig } from "./kgpu/kgpu-host";
import { wrapBrowserWorker } from "./worker-adapter-browser";

export function browserKgpuConfig(executorUrl: string | undefined,
  testHooks?: KgpuHostConfig["testHooks"], displayPort?: MessagePort): KgpuHostConfig {
  // Module Workers, like every Kandelo Worker (see BrowserWorkerAdapter).
  const createWorker = () => wrapBrowserWorker(new Worker(gpuWorkerUrl, { type: "module" }));
  const shown = displayPort ? { displayPort } : {};
  // Every machine is a kgpu display machine. A deployment that serves no
  // executor has no GPU worker at all: the device goes down at its first
  // kick, and the kernel worker's down-mode vblanks keep KMS flips
  // completing while GL answers ENODEV.
  if (executorUrl === undefined) return { renderer: "null", createWorker, ...shown };
  // Without OffscreenCanvas the executor still runs the display, over the
  // null backend (ruling G13).
  if (typeof OffscreenCanvas !== "function") {
    return { renderer: "null", createWorker, executor: { executorUrl }, ...shown };
  }
  return { renderer: "webgl2", createWorker, executor: { executorUrl }, ...(testHooks ? { testHooks } : {}), ...shown };
}
