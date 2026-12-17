// End-to-end checks of the kernel lock on the real direct-entry kernel.
// WHY JavaScript: it drives the compiled kernel the way the hosts do, with
// several kernel instances on one shared memory in Node Worker threads.
// Several kernel instances share one kernel memory, as process Workers do:
//   1. An unattached instance (a process Worker before attach) must never
//      poison a lock the kernel Worker holds.
//   2. An attached thread that holds the lock and "traps" (calls
//      kernel_direct_poison_if_held, as worker-main does after a trap)
//      poisons it. A waiter sleeping in another thread must then trap instead
//      of waiting forever, and so must every later entry.
//   3. A Worker that held the lock and went away without a trap handler is
//      detected by the kernel Worker through the holder word.
//   4. A passive observer waiting on the lock word (as the kernel Worker does
//      before retrying a deferred entry) cannot take the release's wakeup
//      from a contender sleeping on the lock.
// Exits 0 when every expectation holds.
// Usage (in scripts/dev-shell.sh): node direct-kernel-check.mjs <kernel.wasm>
// with a kernel built with the direct-entry feature.
import { readFileSync } from "node:fs";
import { Worker, isMainThread, workerData, parentPort } from "node:worker_threads";
import { importSignatures, stubImports, kernelMemory, selfAttach } from "./wasm-types.mjs";

const trapped = (fn) => {
  try { fn(); return false; } catch (error) { return error instanceof WebAssembly.RuntimeError; }
};

if (!isMainThread) {
  const { kmod, sigs, kmem, role } = workerData;
  if (role === "observer") {
    // Watch the lock word without taking the lock, bounded like the host.
    const word = new Int32Array(kmem.buffer, workerData.lockAddress, 1);
    const seen = Atomics.load(word, 0);
    parentPort.postMessage("waiting");
    parentPort.postMessage(Atomics.wait(word, 0, seen, 5000));
  } else {
    // The kernel Worker's role in another thread: block on the held lock.
    const k = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
    parentPort.postMessage("waiting");
    const outcome = trapped(() => k.kernel_direct_bkl_enter()) ? "trapped" : "acquired";
    if (outcome === "acquired" && role === "contender") k.kernel_direct_bkl_exit();
    parentPort.postMessage(outcome);
  }
} else {
  const start = (data) => {
    const worker = new Worker(new URL(import.meta.url), { workerData: data });
    const messages = [];
    const next = () => new Promise((resolve) => {
      if (messages.length) resolve(messages.shift());
      else worker.once("message", () => resolve(messages.shift()));
    });
    worker.on("message", (m) => messages.push(m));
    return { worker, next };
  };
  const within = (promise, ms, late) =>
    Promise.race([promise, new Promise((resolve) => setTimeout(() => resolve(late), ms))]);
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
  const waiter = start({ kmod, sigs, kmem, role: "waiter" });
  await waiter.next(); // "waiting"
  await new Promise((resolve) => setTimeout(resolve, 200)); // let it spin out and sleep
  expect(proc.kernel_direct_poison_if_held(0) === 1, "the holding thread poisons the lock");
  const result = await within(waiter.next(), 5000, "still waiting");
  expect(result === "trapped", `a sleeping waiter traps instead of waiting forever (got ${result})`);
  expect(trapped(() => kernel.kernel_direct_bkl_enter()), "a later kernel Worker entry traps");
  expect(trapped(() => proc.kernel_direct_bkl_enter()), "a later entry by the dead holder's instance traps");
  await waiter.worker.terminate();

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

  // 4. A thread holds the lock. An observer starts waiting on the lock word
  //    first, then a contender sleeps on the lock; V8 wakes waiters oldest
  //    first. Releasing must still let the contender in, even though a
  //    single wake would reach the observer. Fresh memory again.
  const kmem3 = kernelMemory(sigs);
  const kernel3 = new WebAssembly.Instance(kmod, stubImports(sigs, kmem3)).exports;
  const pid3 = kernel3.kernel_create_process();
  const proc3 = new WebAssembly.Instance(kmod, stubImports(sigs, kmem3)).exports;
  selfAttach(proc3, kmem3, pid3);
  proc3.kernel_direct_bkl_enter();
  const lockAddress = Number(kernel3.kernel_direct_bkl_addr());
  const observer = start({ kmod, sigs, kmem: kmem3, role: "observer", lockAddress });
  await observer.next(); // "waiting"
  await new Promise((resolve) => setTimeout(resolve, 100)); // in the wait queue
  const contender = start({ kmod, sigs, kmem: kmem3, role: "contender" });
  await contender.next(); // "waiting"
  await new Promise((resolve) => setTimeout(resolve, 300)); // spun out, asleep
  proc3.kernel_direct_bkl_exit();
  const entered = await within(contender.next(), 3000, "still asleep");
  expect(entered === "acquired", `a sleeping contender gets the lock past a passive observer (got ${entered})`);
  await within(observer.next(), 6000, "observer still waiting");
  await observer.worker.terminate();
  await contender.worker.terminate();
  process.exit(failures.length ? 1 : 0);
}
