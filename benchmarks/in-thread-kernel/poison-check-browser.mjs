// poison-check.mjs in each browser engine: kernel-lock poisoning relies on
// engine behavior (Wasm traps, memory.atomic.wait woken by notify), so the
// rules are checked in Chromium, Firefox and WebKit as well as Node. Every
// kernel operation runs in a dedicated Worker (browsers forbid waiting on
// the main thread). Exits 0 when every expectation holds in every engine.
// Usage (outside scripts/dev-shell.sh): node poison-check-browser.mjs <kernel-direct.wasm> [engine...]
import { chromium, firefox, webkit } from "playwright";
import { readFileSync } from "node:fs";
import http from "node:http";

const [kpath, ...engineArgs] = process.argv.slice(2);
const engines = engineArgs.length ? engineArgs : ["chromium", "firefox", "webkit"];
const types = readFileSync(new URL("wasm-types.mjs", import.meta.url), "utf8").replace(/^export /gm, "");

const workerSrc = `${types}
const trapped = (fn) => { try { fn(); return false; } catch (e) { return e instanceof WebAssembly.RuntimeError; } };
let ex = {};
onmessage = (e) => {
  const d = e.data;
  try {
    if (d.op === "kernel") { ex = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem)).exports; postMessage(ex.kernel_create_process()); }
    if (d.op === "instance") { ex = new WebAssembly.Instance(d.kmod, stubImports(d.sigs, d.kmem)).exports; postMessage(0); }
    if (d.op === "attach") { selfAttach(ex, d.kmem, d.pid); postMessage(0); }
    if (d.op === "call") postMessage(ex[d.name](...(d.args ?? [])));
    if (d.op === "traps") postMessage(trapped(() => ex[d.name](...(d.args ?? []))));
    if (d.op === "block") { postMessage("waiting"); postMessage(trapped(() => ex.kernel_direct_bkl_enter()) ? "trapped" : "acquired"); }
  } catch (err) { postMessage("error: " + String(err && err.stack || err)); }
};`;

const page = `<!doctype html><script>
${types}
const url = URL.createObjectURL(new Blob([${JSON.stringify(workerSrc)}], { type: "text/javascript" }));
const spawn = () => {
  const w = new Worker(url);
  const queue = []; let waiting = null;
  w.onmessage = (e) => { if (waiting) { const r = waiting; waiting = null; r(e.data); } else queue.push(e.data); };
  w.next = () => queue.length ? Promise.resolve(queue.shift()) : new Promise((r) => { waiting = r; });
  w.ask = (msg) => { w.postMessage(msg); return w.next(); };
  return w;
};
window.run = async () => {
  const out = [];
  const expect = (ok, what) => out.push((ok ? "ok   " : "FAIL ") + what);
  const bytes = new Uint8Array(await (await fetch("/kernel.wasm")).arrayBuffer());
  const kmod = new WebAssembly.Module(bytes);
  const sigs = importSignatures(bytes);
  const fresh = async () => {
    const kmem = kernelMemory(sigs);
    const kernel = spawn();
    const pid = await kernel.ask({ op: "kernel", kmod, sigs, kmem });
    return { kmem, kernel, pid };
  };
  // 1. An unattached instance never poisons the kernel Worker's lock.
  let { kmem, kernel, pid } = await fresh();
  const unattached = spawn();
  await unattached.ask({ op: "instance", kmod, sigs, kmem });
  await kernel.ask({ op: "call", name: "kernel_direct_bkl_enter" });
  expect(await unattached.ask({ op: "call", name: "kernel_direct_poison_if_held", args: [0] }) === 0,
    "an unattached instance does not poison the kernel Worker's lock");
  await kernel.ask({ op: "call", name: "kernel_direct_bkl_exit" });
  // 2. The holding thread poisons; a sleeping waiter traps.
  const proc = spawn();
  await proc.ask({ op: "instance", kmod, sigs, kmem });
  await proc.ask({ op: "attach", kmem, pid });
  await proc.ask({ op: "call", name: "kernel_direct_bkl_enter" });
  const waiter = spawn();
  await waiter.ask({ op: "instance", kmod, sigs, kmem });
  await waiter.ask({ op: "block" });
  await new Promise((r) => setTimeout(r, 200));
  expect(await proc.ask({ op: "call", name: "kernel_direct_poison_if_held", args: [0] }) === 1, "the holding thread poisons the lock");
  const result = await Promise.race([waiter.next(), new Promise((r) => setTimeout(() => r("still waiting"), 5000))]);
  expect(result === "trapped", "a sleeping waiter traps instead of waiting forever (got " + result + ")");
  expect(await kernel.ask({ op: "traps", name: "kernel_direct_bkl_enter" }), "a later kernel Worker entry traps");
  // 3. A generation that ended holding the lock is caught by the holder word.
  ({ kmem, kernel, pid } = await fresh());
  const proc2 = spawn();
  await proc2.ask({ op: "instance", kmod, sigs, kmem });
  await proc2.ask({ op: "attach", kmem, pid });
  await proc2.ask({ op: "call", name: "kernel_direct_bkl_enter" });
  expect(await kernel.ask({ op: "call", name: "kernel_direct_lock_holder" }) === pid, "the holder word names the holding generation");
  expect(await kernel.ask({ op: "call", name: "kernel_direct_poison_if_holder", args: [pid + 1] }) === 0, "another generation's exit does not poison");
  expect(await kernel.ask({ op: "call", name: "kernel_direct_poison_if_holder", args: [pid] }) === 1, "the holding generation's exit poisons");
  expect(await kernel.ask({ op: "traps", name: "kernel_direct_bkl_enter" }), "the kernel Worker's next entry traps");
  return out;
};
</script>`;

const server = http.createServer((req, res) => {
  const headers = { "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp" };
  if (req.url === "/kernel.wasm") { res.writeHead(200, { ...headers, "Content-Type": "application/wasm" }); res.end(readFileSync(kpath)); return; }
  res.writeHead(200, { ...headers, "Content-Type": "text/html" }); res.end(page);
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const launchers = { chromium, firefox, webkit };
let failed = false;
for (const engine of engines) {
  const browser = await launchers[engine].launch();
  const p = await (await browser.newContext()).newPage();
  await p.goto(`http://127.0.0.1:${server.address().port}/`);
  const lines = await p.evaluate(() => window.run());
  for (const line of lines) console.log(`${engine.padEnd(8)} ${line}`);
  if (lines.some((l) => !l.startsWith("ok"))) failed = true;
  await browser.close();
}
server.close();
process.exit(failed ? 1 : 0);
