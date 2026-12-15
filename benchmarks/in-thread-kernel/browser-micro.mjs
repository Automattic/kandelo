// Browser driver for bench-core.mjs: serves a cross-origin-isolated page via
// Playwright routing (no server) and runs the scenarios in dedicated Workers.
// Usage: node browser-micro.mjs [chromium|firefox|webkit ...]
import { chromium, firefox, webkit } from "playwright";
import { readFileSync } from "node:fs";
import os from "node:os";
import http from "node:http";

const here = new URL(".", import.meta.url);
const core = readFileSync(new URL("bench-core.mjs", here), "utf8").replace(/^export /gm, "");
const kmod = readFileSync(new URL(`../../.scratch/in-thread-kernel/kmod.wasm`, import.meta.url)).toString("base64");
const pmod = readFileSync(new URL(`../../.scratch/in-thread-kernel/pmod.wasm`, import.meta.url)).toString("base64");
const iters = Number(process.env.ITERS ?? 2_000_000);

const workerSrc = `${core}
onmessage = (e) => { const m = e.data; postMessage(m.kind === "ping" ? pingPong(m) : runScenario(m)); };`;

const page = `<!doctype html><meta charset=utf-8><script>
const b64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const workerUrl = URL.createObjectURL(new Blob([${JSON.stringify(workerSrc)}], { type: "text/javascript" }));
const mkw = () => new Worker(workerUrl);
const call = (w, m) => new Promise((r, j) => { w.onmessage = (e) => r(e.data); w.onerror = (e) => j(new Error(e.message)); w.postMessage(m); });
const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
window.bench = async (iters) => {
  const out = [];
  out.push("crossOriginIsolated=" + crossOriginIsolated);
  let kmod;
  try { kmod = new WebAssembly.Module(b64(${JSON.stringify(kmod)})); }
  catch (e) { out.push("kmod (multi-memory) compile failed: " + e.message); return out; }
  const pmod = new WebAssembly.Module(b64(${JSON.stringify(pmod)}));
  const kmem = new WebAssembly.Memory({ initial: 1, maximum: 16384, shared: true });
  const w = mkw();
  for (const scenario of ["noop", "nolock", "locked", "js-wrapper", "copy"]) {
    const r = [];
    for (let i = 0; i < 5; i++) r.push((await call(w, { kmod, pmod, kmem, scenario, iters })).nsPerCall);
    out.push(scenario.padEnd(12) + " median " + median(r).toFixed(1) + " ns/call  runs " + r.map((x) => x.toFixed(1)).join(" "));
  }
  w.terminate();
  for (const spins of [0, 1000, 20000]) {
    const r = [];
    for (let i = 0; i < 3; i++) {
      const a = mkw(), b = mkw(); const n = 20000; const offset = 1024 + 64 * i + (spins ? 4096 : 0) + spins % 997 * 8;
      const [ra] = await Promise.all([call(a, { kind: "ping", kmem, role: 0, iters: n, spins, offset }), call(b, { kind: "ping", kmem, role: 1, iters: n, spins, offset })]);
      r.push(ra.nsPerRoundTrip); a.terminate(); b.terminate();
    }
    out.push("pingpong spins=" + spins + " median " + (median(r) / 1000).toFixed(2) + " us/round-trip runs " + r.map((x) => (x / 1000).toFixed(2)).join(" "));
  }
  for (const K of [1, 2, 4, 8, 14, 18]) {
    const ws = Array.from({ length: K }, mkw);
    const flag = new SharedArrayBuffer(8);
    const per = Math.max(200000, Math.floor(iters / 4));
    const ps = ws.map((w, i) => call(w, { kmod, pmod, kmem, scenario: "locked", iters: per, startFlag: flag, tid: i + 1 }));
    const f = new Int32Array(flag);
    while (Atomics.load(f, 1) < K) await new Promise((r) => setTimeout(r, 5));
    Atomics.store(f, 0, 1); Atomics.notify(f, 0);
    const rs = await Promise.all(ps);
    out.push("contended K=" + String(K).padStart(2) + " locked getpid: median " + median(rs.map((x) => x.nsPerCall)).toFixed(1) + " ns/call per worker, max " + Math.max(...rs.map((x) => x.nsPerCall)).toFixed(1));
    ws.forEach((w) => w.terminate());
  }
  return out;
};
</script>`;

const server = http.createServer((req, res) => {
  res.writeHead(200, { "Content-Type": "text/html", "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp" });
  res.end(page);
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const port = server.address().port;
const engines = { chromium, firefox, webkit };
for (const name of process.argv.slice(2).length ? process.argv.slice(2) : ["chromium", "firefox", "webkit"]) {
  const browser = await engines[name].launch();
  const ctx = await browser.newContext();
  const p = await ctx.newPage();
  await p.goto(`http://localhost:${port}/`);
  console.log(`== ${name} ${browser.version()} load ${os.loadavg().map((x) => x.toFixed(1)).join(" ")}`);
  try {
    const lines = await p.evaluate((n) => window.bench(n), iters);
    for (const l of lines) console.log(l);
  } catch (e) { console.log("failed: " + e.message); }
  await browser.close();
}

server.close();
