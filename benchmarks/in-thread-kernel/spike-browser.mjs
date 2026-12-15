// Browser version of spike.mjs: same kernel, bridge and process module, in
// dedicated Workers of a cross-origin-isolated page.
// Usage: node spike-browser.mjs <kernel-direct.wasm> [engine...]
import { chromium, firefox, webkit } from "playwright";
import { readFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";

const here = new URL(".", import.meta.url);
const kpath = process.argv[2];
const engines = process.argv.slice(3).length ? process.argv.slice(3) : ["chromium", "firefox", "webkit"];
const iters = Number(process.env.ITERS ?? 1_000_000);
const types = readFileSync(new URL("wasm-types.mjs", here), "utf8").replace(/^export /gm, "");

const workerSrc = `${types}
onmessage = (e) => {
  const d = e.data;
  try {
    if (d.role === "kernel") {
      const k = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem)).exports;
      const procs = [];
      for (let i = 0; i < d.nprocs; i++) {
        const pid = k.kernel_create_process();
        procs.push({ pid });
      }
      postMessage({ procs });
      return;
    }
    const pmem = new WebAssembly.Memory({ initial: 2, maximum: 65536, shared: true });
    const br = new WebAssembly.Instance(d.bridge, { k: { memory: d.kmem }, p: { memory: pmem },
      b: { pid: new WebAssembly.Global({ value: "i32", mutable: false }, d.pid) } }).exports;
    const unexpected = new Map();
    const k = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem, {
      host_proc_read_bytes: br.host_proc_read_bytes, host_proc_write_bytes: br.host_proc_write_bytes,
      host_proc_validate_range: br.host_proc_validate_range }, unexpected)).exports;
    selfAttach(k, d.kmem, d.pid);
    const p = new WebAssembly.Instance(d.pmod, { p: { memory: pmem }, kernel: { syscall: k.kernel_direct_syscall } }).exports;
    if (p.loop(28, 1) !== BigInt(d.pid)) throw new Error("bad pid");
    p.loop(28, 50000);
    if (d.flag) { const f = new Int32Array(d.flag); Atomics.add(f, 1, 1); while (Atomics.load(f, 0) === 0) Atomics.wait(f, 0, 0, 10); }
    const ns = [];
    for (let r = 0; r < d.rounds; r++) {
      const t0 = performance.now();
      const sum = p.loop(28, d.iters);
      ns.push((performance.now() - t0) * 1e6 / d.iters);
      if (sum !== BigInt(d.pid) * BigInt(d.iters)) throw new Error("bad sum " + sum);
    }
    p.loop_any(9999, 50000);
    const t1 = performance.now(); p.loop_any(9999, d.iters);
    const fallbackNs = (performance.now() - t1) * 1e6 / d.iters;
    postMessage({ ns, fallbackNs, unexpected: [...unexpected], lockSleeps: k.kernel_direct_stat(3) });
  } catch (err) { postMessage({ error: String(err && err.stack || err) }); }
};`;

const b64 = (p) => readFileSync(p).toString("base64");
const page = `<!doctype html><meta charset=utf-8><script>
${types}
const dec = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const workerUrl = URL.createObjectURL(new Blob([${JSON.stringify(workerSrc)}], { type: "text/javascript" }));
const mk = () => new Worker(workerUrl);
const call = (w, m) => new Promise((r, j) => { w.onmessage = (e) => r(e.data); w.onerror = (e) => j(new Error(e.message)); w.postMessage(m); });
const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
window.spike = async (iters) => {
  const out = ["crossOriginIsolated=" + crossOriginIsolated];
  const kbytes = dec(${JSON.stringify(b64(kpath))});
  const kmod = new WebAssembly.Module(kbytes);
  const sigs = importSignatures(kbytes);
  let bridge;
  try { bridge = new WebAssembly.Module(dec(${JSON.stringify(b64(new URL(`../../.scratch/in-thread-kernel/bridge32.wasm`, import.meta.url)))})); }
  catch (e) { out.push("multi-memory bridge failed to compile: " + e.message); return out; }
  const pmod = new WebAssembly.Module(dec(${JSON.stringify(b64(new URL(`../../.scratch/in-thread-kernel/pspike.wasm`, import.meta.url)))}));
  const kmem = kernelMemory(sigs);
  const base = { kmod, sigs, bridge, pmod, kmem };
  const kw = mk();
  const boot = await call(kw, { ...base, role: "kernel", nprocs: 8 });
  if (boot.error) { out.push("kernel worker: " + boot.error); return out; }
  const pw = mk();
  const r = await call(pw, { ...base, role: "proc", ...boot.procs[0], iters, rounds: 7 });
  if (r.error) { out.push("proc: " + r.error); return out; }
  out.push("direct getpid (1 proc): median " + median(r.ns).toFixed(1) + " ns/call, rounds " + r.ns.map((x) => x.toFixed(1)).join(" ") + "; refused-call " + r.fallbackNs.toFixed(1) + " ns; unexpected " + JSON.stringify(r.unexpected));
  pw.terminate();
  for (const K of [2, 4, 8]) {
    const flag = new SharedArrayBuffer(8);
    const ws = boot.procs.slice(0, K).map(() => mk());
    const ps = ws.map((w, i) => call(w, { ...base, role: "proc", ...boot.procs[i], iters: Math.max(100000, iters / 4), rounds: 1, flag }));
    const f = new Int32Array(flag);
    while (Atomics.load(f, 1) < K) await new Promise((r) => setTimeout(r, 5));
    Atomics.store(f, 0, 1); Atomics.notify(f, 0);
    const rs = await Promise.all(ps);
    const bad = rs.find((x) => x.error); if (bad) { out.push("K=" + K + ": " + bad.error); break; }
    out.push("contended K=" + K + ": median " + median(rs.map((x) => x.ns[0])).toFixed(1) + " ns/call per process");
    ws.forEach((w) => w.terminate());
  }
  kw.terminate();
  return out;
};
</script>`;

const server = http.createServer((req, res) => {
  res.writeHead(200, { "Content-Type": "text/html", "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp" });
  res.end(page);
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const port = server.address().port;
const launchers = { chromium, firefox, webkit };
for (const name of engines) {
  const browser = await launchers[name].launch();
  const p = await (await browser.newContext()).newPage();
  p.on("crash", () => console.log(`${name}: page crashed`));
  await p.goto(`http://127.0.0.1:${port}/`);
  console.log(`== ${name} ${browser.version()} load ${os.loadavg().map((x) => x.toFixed(1)).join(" ")}`);
  try { for (const l of await p.evaluate((n) => window.spike(n), iters)) console.log(l); }
  catch (e) { console.log("failed: " + e.message.split("\n")[0]); }
  await browser.close();
}
server.close();
