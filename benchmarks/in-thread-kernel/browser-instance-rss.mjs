// Per-Worker cost of an in-thread kernel in each browser engine. N idle
// dedicated Workers, in one of three modes:
//   bare    nothing
//   kernel  an instance of the kernel module on the shared kernel memory
//   run     a process memory, the guest-memory bridge, a kernel instance
//           attached to its own process, and 20,000 direct getpid calls from a
//           Wasm process module (what a direct process does, without host JS)
// Reports browser process-tree RSS per Worker for each mode.
// Usage (outside scripts/dev-shell.sh): node browser-instance-rss.mjs <kernel.wasm> <workers> [engine...]
import { chromium, firefox, webkit } from "playwright";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import http from "node:http";

const here = new URL(".", import.meta.url);
const [kpath, nArg, ...engineArgs] = process.argv.slice(2);
const n = Number(nArg ?? 50);
const engines = engineArgs.length ? engineArgs : ["chromium", "firefox", "webkit"];
const types = readFileSync(new URL("wasm-types.mjs", here), "utf8").replace(/^export /gm, "");

const workerSrc = `${types}
let keep;
onmessage = (e) => {
  const d = e.data;
  try {
    if (d.mode === "kernel") keep = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem)).exports;
    if (d.mode === "run") {
      const pmem = new WebAssembly.Memory({ initial: 2, maximum: 65536, shared: true });
      const br = new WebAssembly.Instance(d.bridge, { k: { memory: d.kmem }, p: { memory: pmem },
        b: { pid: new WebAssembly.Global({ value: "i32", mutable: false }, d.pid) } }).exports;
      const k = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem, {
        host_proc_read_bytes: br.host_proc_read_bytes, host_proc_write_bytes: br.host_proc_write_bytes,
        host_proc_validate_range: br.host_proc_validate_range }, new Map())).exports;
      selfAttach(k, d.kmem, d.pid);
      const p = new WebAssembly.Instance(d.pmod, { p: { memory: pmem }, kernel: { syscall: k.kernel_direct_syscall } }).exports;
      if (p.loop(28, 20000) !== BigInt(d.pid) * 20000n) throw new Error("bad getpid sum");
      keep = [pmem, br, k, p];
    }
    postMessage("ready");
  } catch (err) { postMessage(String(err && err.stack || err)); }
};`;
const page = `<!doctype html><script>
${types}
const workerUrl = URL.createObjectURL(new Blob([${JSON.stringify(workerSrc)}], { type: "text/javascript" }));
window.workers = [];
const fetchModule = async (url) => new WebAssembly.Module(new Uint8Array(await (await fetch(url)).arrayBuffer()));
window.start = async (mode, n) => {
  const bytes = new Uint8Array(await (await fetch("/kernel.wasm")).arrayBuffer());
  const kmod = new WebAssembly.Module(bytes);
  const sigs = importSignatures(bytes);
  const kmem = kernelMemory(sigs);
  const bridge = await fetchModule("/bridge32.wasm");
  const pmod = await fetchModule("/pspike.wasm");
  // The first instance initializes the shared memory, as the kernel Worker's
  // does, and creates the processes the run mode attaches to.
  const k = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  for (let i = 0; i < n; i++) {
    const pid = mode === "run" ? k.kernel_create_process() : 0;
    const w = new Worker(workerUrl);
    const reply = await new Promise((r) => { w.onmessage = (e) => r(e.data); w.postMessage({ mode, kmod, sigs, kmem, bridge, pmod, pid }); });
    if (reply !== "ready") throw new Error(reply);
    window.workers.push(w);
  }
};
</script>`;

const server = http.createServer((req, res) => {
  const headers = { "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp" };
  const wasm = { "/kernel.wasm": kpath, "/bridge32.wasm": new URL("../../.scratch/in-thread-kernel/bridge32.wasm", import.meta.url),
    "/pspike.wasm": new URL("../../.scratch/in-thread-kernel/pspike.wasm", import.meta.url) }[req.url];
  if (wasm) { res.writeHead(200, { ...headers, "Content-Type": "application/wasm" }); res.end(readFileSync(wasm)); return; }
  res.writeHead(200, { ...headers, "Content-Type": "text/html" }); res.end(page);
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}/`;

// Same accounting as browser/run.mjs: the launch server's process tree, or
// every Playwright WebKit process (its helpers are XPC services on macOS).
function rssMiB(root, engine) {
  if (engine === "webkit") {
    let kb = 0;
    for (const row of execFileSync("ps", ["-axo", "rss=,command="], { encoding: "utf8" }).trim().split("\n")) {
      const m = /^\s*(\d+)\s+(.*)$/.exec(row);
      if (m && /ms-playwright\/webkit-/.test(m[2])) kb += Number(m[1]);
    }
    return kb / 1024;
  }
  const rows = execFileSync("ps", ["-axo", "pid=,ppid=,rss="], { encoding: "utf8" }).trim().split("\n").map((l) => l.trim().split(/\s+/).map(Number));
  const kids = new Map();
  for (const [pid, ppid] of rows) (kids.get(ppid) ?? kids.set(ppid, []).get(ppid)).push(pid);
  const rss = new Map(rows.map(([pid, , kb]) => [pid, kb]));
  let total = 0; const stack = [root];
  while (stack.length) { const p = stack.pop(); total += rss.get(p) ?? 0; stack.push(...(kids.get(p) ?? [])); }
  return total / 1024;
}
const settle = () => new Promise((r) => setTimeout(r, 2000));
const launchers = { chromium, firefox, webkit };
for (const engine of engines) {
  const perWorker = {};
  for (const mode of ["bare", "kernel", "run"]) {
    const srv = await launchers[engine].launchServer();
    const browser = await launchers[engine].connect(srv.wsEndpoint());
    const p = await (await browser.newContext()).newPage();
    await p.goto(base);
    await settle();
    const idle = rssMiB(srv.process().pid, engine);
    await p.evaluate(([m, k]) => window.start(m, k), [mode, n]);
    await settle();
    const live = rssMiB(srv.process().pid, engine);
    perWorker[mode] = (live - idle) / n;
    await browser.close(); await srv.close();
  }
  const f = (x) => x.toFixed(2);
  console.log(`${engine} n=${n}: bare ${f(perWorker.bare)} MiB/Worker; kernel instance +${f(perWorker.kernel - perWorker.bare)}; attached and running +${f(perWorker.run - perWorker.bare)}`);
}
server.close();
