// Spike: the real Kandelo kernel, built with `direct-entry`, instantiated in
// a kernel Worker and in each process Worker on one shared kernel memory.
// Each process Worker calls `kernel_direct_syscall` from a Wasm process
// module through a plain import. Measures direct getpid and lock contention.
//
// Usage: node spike.mjs <kernel-direct.wasm> [iters] [maxProcs]
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";
import { readFileSync } from "node:fs";
import os from "node:os";
import { importSignatures, kernelMemory, selfAttach, stubImports } from "./wasm-types.mjs";

const here = new URL(".", import.meta.url);

if (isMainThread) {
  const kpath = process.argv[2];
  const iters = Number(process.argv[3] ?? 1_000_000);
  const maxProcs = Number(process.argv[4] ?? 18);
  const kbytes = readFileSync(kpath);
  const kmod = new WebAssembly.Module(kbytes);
  const sigs = importSignatures(kbytes);
  const bridge = new WebAssembly.Module(readFileSync(new URL(`../../.scratch/in-thread-kernel/bridge32.wasm`, import.meta.url)));
  const pmod = new WebAssembly.Module(readFileSync(new URL(`../../.scratch/in-thread-kernel/pspike.wasm`, import.meta.url)));
  const kmem = kernelMemory(sigs);
  const mk = (role, extra) => new Worker(new URL(import.meta.url), { workerData: { role, kmod, sigs, bridge, pmod, kmem, ...extra } });
  const once = (w) => new Promise((res, rej) => { w.once("message", res); w.once("error", rej); });
  const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };

  const kw = mk("kernel", { nprocs: maxProcs });
  const boot = await once(kw);
  console.log(`node ${process.version} load ${os.loadavg().map((x) => x.toFixed(1)).join(" ")}`);
  console.log(`kernel worker: tls_base=${boot.tlsBase} tls_size=${boot.tlsSize} tls_align=${boot.tlsAlign} stack_pointer=${boot.sp} pids=${boot.procs.map((p) => p.pid).join(",")}`);
  if (boot.unexpected.length) console.log("kernel worker host imports called:", boot.unexpected);

  // Single process, repeated batches.
  {
    const p = mk("proc", { ...boot.procs[0], iters, rounds: 7 });
    const r = await once(p);
    if (r.error) { console.log("proc error:", r.error); process.exit(1); }
    console.log(`direct getpid (1 proc): median ${median(r.ns).toFixed(1)} ns/call, rounds ${r.ns.map((x) => x.toFixed(1)).join(" ")} pid=${r.result} refused-call ${r.fallbackNs.toFixed(1)} ns, JS lock enter+exit ${r.lockJsNs.toFixed(1)} ns, unexpected=${JSON.stringify(r.unexpected)} stats=${JSON.stringify(r.stats)}`);
    await p.terminate();
  }
  // Contention: K processes in parallel getpid loops.
  for (const K of [1, 2, 4, 8, 14, 18].filter((k) => k <= maxProcs)) {
    const flag = new SharedArrayBuffer(8);
    const ws = boot.procs.slice(0, K).map((pr) => mk("proc", { ...pr, iters: Math.max(100_000, iters / 4), rounds: 1, flag }));
    const ready = ws.map(once);
    const f = new Int32Array(flag);
    while (Atomics.load(f, 1) < K) await new Promise((r) => setTimeout(r, 5));
    Atomics.store(f, 0, 1); Atomics.notify(f, 0);
    const rs = await Promise.all(ready);
    const ns = rs.map((r) => r.ns[0]);
    const lockSleeps = Math.max(...rs.map((r) => r.stats.lockSleeps));
    console.log(`contended K=${String(K).padStart(2)}: median ${median(ns).toFixed(1)} ns/call per process, max ${Math.max(...ns).toFixed(1)}, kernel-lock sleeps ${lockSleeps}`);
    for (const w of ws) await w.terminate();
  }
  await kw.terminate();
  process.exit(0);
}

const d = workerData;
if (d.role === "kernel") {
  const unexpected = new Map();
  const k = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem, {}, unexpected)).exports;
  const procs = [];
  for (let i = 0; i < d.nprocs; i++) {
    const pid = k.kernel_create_process();
    if (pid < 0) throw new Error("create_process " + pid);
    procs.push({ pid });
  }
  parentPort.postMessage({
    tlsBase: k.__tls_base.value, tlsSize: k.__tls_size.value, tlsAlign: k.__tls_align.value,
    sp: k.__stack_pointer.value, procs, unexpected: [...unexpected],
  });
  setInterval(() => {}, 1 << 30);
} else {
  try {
    const unexpected = new Map();
    const pmem = new WebAssembly.Memory({ initial: 2, maximum: 65536, shared: true });
    const br = new WebAssembly.Instance(d.bridge, {
      k: { memory: d.kmem }, p: { memory: pmem },
      b: { pid: new WebAssembly.Global({ value: "i32", mutable: false }, d.pid) },
    }).exports;
    const k = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem, {
      host_proc_read_bytes: br.host_proc_read_bytes,
      host_proc_write_bytes: br.host_proc_write_bytes,
      host_proc_validate_range: br.host_proc_validate_range,
    }, unexpected)).exports;
    // Install this instance's own stack and TLS before any kernel code runs.
    selfAttach(k, d.kmem, d.pid);
    const p = new WebAssembly.Instance(d.pmod, { p: { memory: pmem }, kernel: { syscall: k.kernel_direct_syscall } }).exports;
    const first = p.loop(28, 1);
    if (first !== BigInt(d.pid)) throw new Error(`getpid returned ${first}, expected ${d.pid}`);
    p.loop(28, 50_000); // tier up
    if (d.flag) {
      const f = new Int32Array(d.flag);
      Atomics.add(f, 1, 1);
      while (Atomics.load(f, 0) === 0) Atomics.wait(f, 0, 0, 10);
    }
    const ns = [];
    let result = 0n;
    for (let r = 0; r < d.rounds; r++) {
      const t0 = performance.now();
      result = p.loop(28, d.iters);
      ns.push(((performance.now() - t0) * 1e6) / d.iters);
      if (result !== BigInt(d.pid) * BigInt(d.iters)) throw new Error(`bad sum ${result}`);
    }
    // Refused syscall (falls back before the lock): entry + header copy.
    p.loop_any(9999, 50_000);
    const t1 = performance.now();
    p.loop_any(9999, d.iters);
    const fallbackNs = ((performance.now() - t1) * 1e6) / d.iters;
    // Lock entry/exit from JavaScript (what a kernel-Worker entry pays).
    const t2 = performance.now();
    for (let i = 0; i < d.iters; i++) { k.kernel_direct_bkl_enter(); k.kernel_direct_bkl_exit(); }
    const lockJsNs = ((performance.now() - t2) * 1e6) / d.iters;
    parentPort.postMessage({
      fallbackNs, lockJsNs,
      ns, result: Number(result / BigInt(d.iters)), unexpected: [...unexpected],
      stats: { calls: k.kernel_direct_stat(0), fallbacks: k.kernel_direct_stat(1), lockSleeps: k.kernel_direct_stat(3) },
    });
  } catch (e) {
    parentPort.postMessage({ error: String(e && e.stack || e) });
  }
  setInterval(() => {}, 1 << 30);
}
