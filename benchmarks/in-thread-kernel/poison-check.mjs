// End-to-end check of kernel-lock poisoning on the real direct-entry kernel.
// Several kernel instances share one kernel memory, as process Workers do:
//   1. An unattached instance (a process Worker before attach) must never
//      poison a lock the kernel Worker holds.
//   2. An attached thread that holds the lock and "traps" (calls
//      kernel_direct_poison_if_held, as worker-main does after a trap)
//      poisons it. A waiter sleeping in another thread must then trap instead
//      of waiting forever, and so must every later entry.
//   3. A Worker that held the lock and went away without a trap handler is
//      detected by the kernel Worker through the holder word.
// Exits 0 when every expectation holds.
// Usage (in scripts/dev-shell.sh): node poison-check.mjs <kernel-direct.wasm>
import { readFileSync } from "node:fs";
import { Worker, isMainThread, workerData, parentPort } from "node:worker_threads";
import { importSignatures, stubImports, kernelMemory, selfAttach } from "./wasm-types.mjs";

const trapped = (fn) => {
  try { fn(); return false; } catch (error) { return error instanceof WebAssembly.RuntimeError; }
};

if (!isMainThread) {
  // The kernel Worker's role in another thread: block on the held lock.
  const { kmod, sigs, kmem } = workerData;
  const k = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  parentPort.postMessage("waiting");
  parentPort.postMessage(trapped(() => k.kernel_direct_bkl_enter()) ? "trapped" : "acquired");
} else {
  const bytes = readFileSync(process.argv[2]);
  const kmod = new WebAssembly.Module(bytes);
  const sigs = importSignatures(bytes);
  const kmem = kernelMemory(sigs);
  const failures = [];
  const expect = (ok, what) => { console.log(`${ok ? "ok  " : "FAIL"} ${what}`); if (!ok) failures.push(what); };

  const kernel = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  const pid = kernel.kernel_create_process();
  if (pid < 0) throw new Error(`create_process ${pid}`);

  // 1. The kernel Worker holds the lock; an unattached instance must not
  //    take its id for its own.
  const unattached = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  kernel.kernel_direct_bkl_enter();
  expect(unattached.kernel_direct_poison_if_held(0) === 0, "an unattached instance does not poison the kernel Worker's lock");
  kernel.kernel_direct_bkl_exit();

  // 2. An attached thread dies holding the lock.
  const proc = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  selfAttach(proc, kmem, pid);
  proc.kernel_direct_bkl_enter();
  const waiter = new Worker(new URL(import.meta.url), { workerData: { kmod, sigs, kmem } });
  const messages = [];
  const outcome = new Promise((resolve) => waiter.on("message", (m) => { messages.push(m); if (m !== "waiting") resolve(m); }));
  await new Promise((resolve) => waiter.once("message", resolve));
  await new Promise((resolve) => setTimeout(resolve, 200)); // let it spin out and sleep
  expect(proc.kernel_direct_poison_if_held(0) === 1, "the holding thread poisons the lock");
  const result = await Promise.race([outcome, new Promise((resolve) => setTimeout(() => resolve("still waiting"), 5000))]);
  expect(result === "trapped", `a sleeping waiter traps instead of waiting forever (got ${result})`);
  expect(trapped(() => kernel.kernel_direct_bkl_enter()), "a later kernel Worker entry traps");
  expect(trapped(() => proc.kernel_direct_bkl_enter()), "a later entry by the dead holder's instance traps");
  await waiter.terminate();

  // 3. A Worker killed outright while holding the lock (no trap handler
  //    ran): the kernel Worker learns its generation is gone and poisons the
  //    lock through the holder word. Fresh memory, so the lock is clean.
  const kmem2 = kernelMemory(sigs);
  const kernel2 = new WebAssembly.Instance(kmod, stubImports(sigs, kmem2)).exports;
  const pid2 = kernel2.kernel_create_process();
  const proc2 = new WebAssembly.Instance(kmod, stubImports(sigs, kmem2)).exports;
  selfAttach(proc2, kmem2, pid2); // owner id = pid2
  expect(kernel2.kernel_direct_lock_holder() === 0, "no holder while the lock is free");
  proc2.kernel_direct_bkl_enter();
  expect(kernel2.kernel_direct_lock_holder() === pid2, "the holder word names the holding generation");
  expect(kernel2.kernel_direct_poison_if_holder(pid2 + 1) === 0, "another generation's exit does not poison");
  expect(kernel2.kernel_direct_poison_if_holder(pid2) === 1, "the holding generation's exit poisons");
  expect(trapped(() => kernel2.kernel_direct_bkl_enter()), "the kernel Worker's next entry traps");
  process.exit(failures.length ? 1 : 0);
}
