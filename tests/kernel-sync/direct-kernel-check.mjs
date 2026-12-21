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
//      detected through the lock word, which names the holder from the
//      instant it takes the lock.
//   4. A passive observer waiting on the lock word (as the Worker supervisor
//      does before terminating a Worker) cannot take the release's wakeup
//      from a contender sleeping on the lock.
//   5. A Worker killed while it holds the lock and the kernel Worker sleeps
//      waiting for it: the supervisor's observer instance poisons the lock
//      for the dead Worker, and the kernel Worker's wait traps instead of
//      lasting forever. The lock keeps naming the dead holder.
// Exits 0 when every expectation holds.
// Usage (in scripts/dev-shell.sh): node direct-kernel-check.mjs <kernel.wasm>
// with a kernel built with the direct-entry feature.
import { readFileSync } from "node:fs";
import { Worker, isMainThread, workerData, parentPort } from "node:worker_threads";
import { importSignatures, stubImports, kernelMemory, selfAttach, lockObserver } from "./wasm-types.mjs";

const trapped = (fn) => {
  try { fn(); return false; } catch (error) { return error instanceof WebAssembly.RuntimeError; }
};

if (!isMainThread) {
  const { kmod, sigs, kmem, role } = workerData;
  if (role === "holder") {
    // A process Worker that takes the lock and is killed while it holds it.
    const k = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
    selfAttach(k, kmem, workerData.pid, workerData.owner);
    k.kernel_direct_bkl_enter();
    parentPort.postMessage("holding");
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
  } else if (role === "observer") {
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
  const owner2 = 0x7fff_fff0; // the largest ids are valid too
  selfAttach(proc2, kmem2, pid2, owner2);
  const word2 = new Int32Array(kmem2.buffer, Number(kernel2.kernel_direct_bkl_addr()), 1);
  expect(kernel2.kernel_direct_lock_holder() === 0, "no holder while the lock is free");
  kernel2.kernel_direct_bkl_enter();
  expect(kernel2.kernel_direct_lock_holder() === 1, "the kernel Worker holds as id 1");
  expect(kernel2.kernel_direct_poison_if_holder(1) === 0, "id 1 never names a Worker");
  kernel2.kernel_direct_bkl_exit();
  proc2.kernel_direct_bkl_enter();
  expect((Atomics.load(word2, 0) & 0x7fff_ffff) === owner2,
    "the lock word itself names the holder from the acquiring compare-exchange");
  expect(kernel2.kernel_direct_lock_holder() === owner2, "the holder export names the holding Worker");
  expect(kernel2.kernel_direct_poison_if_holder(owner2 - 1) === 0, "another Worker's exit does not poison");
  expect(kernel2.kernel_direct_poison_if_holder(owner2) === 1, "the holding Worker's exit poisons");
  expect(kernel2.kernel_direct_lock_holder() === owner2, "a poisoned lock keeps naming its dead holder");
  expect((kernel2.kernel_direct_bkl_prepare_wait() & 0x7fff_ffff) === 0,
    "an observer is told not to wait on a poisoned lock");
  expect(trapped(() => kernel2.kernel_direct_bkl_enter()), "the kernel Worker's next entry traps");
  const proc2b = new WebAssembly.Instance(kmod, stubImports(sigs, kmem2)).exports;
  let refused = false;
  try { selfAttach(proc2b, kmem2, pid2, 1); } catch { refused = true; }
  expect(refused, "attach refuses owner id 1, the kernel Worker's lock identity");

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

  // 5. The kernel Worker sleeps waiting for a lock whose holder is killed.
  //    Fresh memory again.
  const kmem5 = kernelMemory(sigs);
  const kernel5 = new WebAssembly.Instance(kmod, stubImports(sigs, kmem5)).exports;
  const pid5 = kernel5.kernel_create_process();
  const owner5 = 4242;
  const holder = start({ kmod, sigs, kmem: kmem5, role: "holder", pid: pid5, owner: owner5 });
  expect(await holder.next() === "holding", "a process Worker holds the lock");
  const word5 = new Int32Array(kmem5.buffer, Number(kernel5.kernel_direct_bkl_addr()), 1);
  const blocked = start({ kmod, sigs, kmem: kmem5, role: "waiter" });
  await blocked.next(); // "waiting"
  // Asleep on the lock: it marked the word's waiters bit.
  while ((Atomics.load(word5, 0) & 0x8000_0000) === 0) await new Promise((resolve) => setTimeout(resolve, 5));
  await holder.worker.terminate(); // killed holding the lock: no trap handler runs
  const supervisor = lockObserver(kmod, sigs, kmem5);
  expect(supervisor.kernel_direct_lock_holder() === owner5, "the observer sees the dead Worker hold the lock");
  expect(supervisor.kernel_direct_poison_if_holder(owner5) === 1, "the observer poisons the lock for the dead Worker");
  const outcome5 = await within(blocked.next(), 5000, "still waiting");
  expect(outcome5 === "trapped", `the blocked kernel Worker traps instead of waiting forever (got ${outcome5})`);
  expect(kernel5.kernel_direct_lock_holder() === owner5, "the kernel Worker can name the dead holder");
  await blocked.worker.terminate();
  process.exit(failures.length ? 1 : 0);
}
