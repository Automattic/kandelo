// Fresh-process Worker RSS comparison. Usage: node --expose-gc worker-rss.mjs <kernel.wasm> <bare|kernel> <W>
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";
import { readFileSync } from "node:fs";
import { importSignatures, kernelMemory } from "./wasm-types.mjs";
const settle = async () => { for (let i = 0; i < 3; i++) { globalThis.gc?.(); await new Promise((r) => setTimeout(r, 150)); } };
if (isMainThread) {
  const [path, mode, Ws] = process.argv.slice(2); const W = Number(Ws);
  const bytes = readFileSync(path);
  const module = new WebAssembly.Module(bytes);
  const memory = kernelMemory(importSignatures(bytes));
  // Instantiate once on the main thread so the shared memory is initialized
  // and code is compiled before measuring.
  const stub = () => { const im = {}; for (const i of WebAssembly.Module.imports(module)) { im[i.module] ??= {}; im[i.module][i.name] = i.kind === "memory" ? memory : () => 0; } return im; };
  const warm = new WebAssembly.Instance(module, stub());
  void warm;
  await settle();
  const before = process.memoryUsage().rss;
  const ws = [];
  await Promise.all(Array.from({ length: W }, () => new Promise((res, rej) => {
    const w = new Worker(new URL(import.meta.url), { workerData: mode === "kernel" ? { module, memory } : {} });
    ws.push(w); w.once("message", res); w.once("error", rej);
  })));
  await settle();
  const after = process.memoryUsage().rss;
  console.log(JSON.stringify({ mode, W, perWorkerMiB: (after - before) / W / 1048576 }));
  process.exit(0);
} else {
  if (workerData.module) {
    const { module, memory } = workerData;
    const im = {}; for (const i of WebAssembly.Module.imports(module)) { im[i.module] ??= {}; im[i.module][i.name] = i.kind === "memory" ? memory : () => 0; }
    const instance = new WebAssembly.Instance(module, im);
    globalThis.k = instance; // keep it alive while RSS is sampled
  }
  parentPort.postMessage(1); setInterval(() => {}, 1 << 30);
}
