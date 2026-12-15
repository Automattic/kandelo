// Node driver for bench-core.mjs. Usage: node node-micro.mjs [iters]
import { Worker, isMainThread, parentPort } from "node:worker_threads";
import { readFileSync } from "node:fs";
import { runScenario, pingPong } from "./bench-core.mjs";
import os from "node:os";

if (!isMainThread) {
  parentPort.on("message", (m) => parentPort.postMessage(m.kind === "ping" ? pingPong(m) : runScenario(m)));
} else {
  const iters = Number(process.argv[2] ?? 2_000_000);
  const kmod = new WebAssembly.Module(readFileSync(new URL(`../../.scratch/in-thread-kernel/kmod.wasm`, import.meta.url)));
  const pmod = new WebAssembly.Module(readFileSync(new URL(`../../.scratch/in-thread-kernel/pmod.wasm`, import.meta.url)));
  const kmem = new WebAssembly.Memory({ initial: 1, maximum: 16384, shared: true });
  const mkw = () => new Worker(new URL(import.meta.url));
  const call = (w, m) => new Promise((r) => { w.once("message", r); w.postMessage(m); });
  const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
  console.log(`node ${process.version} load ${os.loadavg().map((x) => x.toFixed(1)).join(" ")}`);
  const w = mkw();
  for (const scenario of ["noop", "nolock", "locked", "js-wrapper", "copy"]) {
    const r = [];
    for (let i = 0; i < 5; i++) r.push((await call(w, { kmod, pmod, kmem, scenario, iters })).nsPerCall);
    console.log(`${scenario.padEnd(12)} median ${median(r).toFixed(1)} ns/call  runs ${r.map((x) => x.toFixed(1)).join(" ")}`);
  }
  await w.terminate();
  for (const spins of [0, 1000, 20000]) {
    const r = [];
    for (let i = 0; i < 3; i++) {
      const a = mkw(), b = mkw();
      const n = 50000;
      const [ra] = await Promise.all([call(a, { kind: "ping", kmem, role: 0, iters: n, spins, offset: 1024 + 64 * i + 4096 * (spins ? 1 : 0) }), call(b, { kind: "ping", kmem, role: 1, iters: n, spins, offset: 1024 + 64 * i + 4096 * (spins ? 1 : 0) })]);
      r.push(ra.nsPerRoundTrip); await a.terminate(); await b.terminate();
    }
    console.log(`pingpong spins=${spins} median ${(median(r) / 1000).toFixed(2)} us/round-trip runs ${r.map((x) => (x / 1000).toFixed(2)).join(" ")}`);
  }
  // Contention: K workers hammering the locked getpid concurrently.
  for (const K of [1, 2, 4, 8, 14, 18]) {
    const ws = Array.from({ length: K }, mkw);
    const flag = new SharedArrayBuffer(8);
    const per = Math.max(200000, Math.floor(iters / 4));
    const ps = ws.map((w, i) => call(w, { kmod, pmod, kmem, scenario: "locked", iters: per, startFlag: flag, tid: i + 1 }));
    const f = new Int32Array(flag);
    while (Atomics.load(f, 1) < K) await new Promise((r) => setTimeout(r, 5));
    Atomics.store(f, 0, 1); Atomics.notify(f, 0);
    const rs = await Promise.all(ps);
    console.log(`contended K=${String(K).padStart(2)} locked getpid: median ${median(rs.map((x) => x.nsPerCall)).toFixed(1)} ns/call per worker, max ${Math.max(...rs.map((x) => x.nsPerCall)).toFixed(1)}`);
    for (const w of ws) await w.terminate();
  }
  process.exit(0);
}
