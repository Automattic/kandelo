// Browser memory runs: for each engine, path and process count, boot
// BrowserKernel in a fresh browser, sample the browser process tree's RSS when
// the kernel is booted (idle) and when all processes are alive (live).
// Usage: node run.mjs <bundle-dir> <reps> <engines,comma> <procs...>
import { chromium, firefox, webkit } from "playwright";
import { readFileSync, existsSync } from "node:fs";
import { execFileSync } from "node:child_process";
import http from "node:http";
import { resolve } from "node:path";
import { loadavg } from "node:os";

const [bundle, repsArg, enginesArg, ...countArgs] = process.argv.slice(2);
const OUT = ".scratch/in-thread-kernel";
const files = {
  "/kernel-channel.wasm": process.env.BASELINE_KERNEL ?? "local-binaries/source-only-v1/kernel.wasm",
  "/kernel-direct.wasm": process.env.DIRECT_KERNEL ?? `${OUT}/kernel-direct.wasm`,
  "/sysbench-channel.wasm": `${OUT}/sysbench.channel.wasm`,
  // DIRECT_PROGRAM=<wasm> runs another program on the direct kernel, e.g.
  // the stock-glue sysbench, whose processes never attach a kernel instance.
  "/sysbench-direct.wasm": process.env.DIRECT_PROGRAM ?? `${OUT}/sysbench.direct.wasm`,
  "/image32.wasm": "local-binaries/kandelo_image_module32.wasm",
  "/image32-positioned.wasm": "local-binaries/kandelo_image_module_positioned32.wasm",
};
const server = http.createServer((req, res) => {
  const url = req.url.split("?")[0];
  const headers = { "Cross-Origin-Opener-Policy": "same-origin", "Cross-Origin-Embedder-Policy": "require-corp", "Cross-Origin-Resource-Policy": "same-origin" };
  if (url === "/") { res.writeHead(200, { ...headers, "Content-Type": "text/html" }); res.end('<!doctype html><script type="module" src="/page.mjs"></script>'); return; }
  const path = files[url] ?? resolve(bundle, "." + url);
  if (!existsSync(path)) { res.writeHead(404, headers); res.end(); return; }
  res.writeHead(200, { ...headers, "Content-Type": url.endsWith(".wasm") ? "application/wasm" : "text/javascript" });
  res.end(readFileSync(path));
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}/`;

// WebKit's WebContent and networking processes are XPC services on macOS,
// not children of the browser process: count every process of the
// Playwright WebKit build instead.
function webkitRssMiB() {
  const rows = execFileSync("ps", ["-axo", "rss=,command="], { encoding: "utf8" }).trim().split("\n");
  let kb = 0;
  for (const row of rows) { const m = /^\s*(\d+)\s+(.*)$/.exec(row); if (m && /ms-playwright\/webkit-/.test(m[2])) kb += Number(m[1]); }
  return +(kb / 1024).toFixed(1);
}
function treeRssMiB(root, engine) {
  if (engine === "webkit") return webkitRssMiB();
  const rows = execFileSync("ps", ["-axo", "pid=,ppid=,rss="], { encoding: "utf8" }).trim().split("\n").map((l) => l.trim().split(/\s+/).map(Number));
  const kids = new Map();
  for (const [pid, ppid] of rows) (kids.get(ppid) ?? kids.set(ppid, []).get(ppid)).push(pid);
  const rss = new Map(rows.map(([pid, , kb]) => [pid, kb]));
  let total = 0; const stack = [root];
  while (stack.length) { const p = stack.pop(); total += rss.get(p) ?? 0; stack.push(...(kids.get(p) ?? [])); }
  return +(total / 1024).toFixed(1);
}
const engines = { chromium, firefox, webkit };
const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
const results = [];
for (let rep = 0; rep < Number(repsArg); rep++) {
  for (const engine of enginesArg.split(",")) {
    for (const procs of countArgs.map(Number)) {
      for (const path of rep % 2 ? ["direct", "channel"] : ["channel", "direct"]) {
        const srv = await engines[engine].launchServer();
        const browser = await engines[engine].connect(srv.wsEndpoint());
        const page = await (await browser.newContext()).newPage();
        const errors = [];
        page.on("pageerror", (e) => errors.push(e.message));
        try {
          await page.goto(base);
          await page.waitForFunction(() => typeof window.hold === "function", null, { timeout: 30000 });
          const run = page.evaluate((o) => window.hold(o), {
            kernelUrl: `/kernel-${path}.wasm`, programUrl: `/sysbench-${path}.wasm`, procs, calls: Number(process.env.CALLS ?? 2000), seconds: 6 + Math.ceil(procs / 10),
          });
          await page.waitForFunction(() => window.kernelReady === true, null, { timeout: 120000 });
          await new Promise((r) => setTimeout(r, 1500));
          const idle = treeRssMiB(srv.process().pid, engine);
          await page.evaluate(() => { window.go = true; });
          // A run that wedges (for example under a browser memory limit)
          // must not stall the rest of the matrix.
          const r = await Promise.race([run, new Promise((_, reject) =>
            setTimeout(() => reject(new Error("hold timed out")), 120000 + procs * 3000))]);
          const live = Math.max(treeRssMiB(srv.process().pid, engine), treeRssMiB(srv.process().pid, engine));
          const row = { engine, path, procs, idle, live, perProcess: +((live - idle) / (procs + 1)).toFixed(2), ua: r.uaMemory, load: loadavg()[0] };
          results.push(row);
          process.stderr.write(JSON.stringify(row) + "\n");
        } catch (e) {
          process.stderr.write(`${engine} ${path} n=${procs} FAILED: ${String(e.message).slice(0, 300)} ${errors.join(" | ").slice(0, 300)}\n`);
        }
        await browser.close().catch(() => {}); await srv.close().catch(() => {});
      }
    }
  }
}
server.close();
let md = "| Engine | Processes | Path | Idle tree RSS | Live tree RSS | Per process |\n|---|---:|---|---:|---:|---:|\n";
for (const e of enginesArg.split(",")) for (const n of countArgs.map(Number)) for (const p of ["channel", "direct"]) {
  const rs = results.filter((r) => r.engine === e && r.procs === n && r.path === p);
  if (!rs.length) { md += `| ${e} | ${n} | ${p} | failed | | |\n`; continue; }
  md += `| ${e} | ${n} | ${p} | ${median(rs.map((r) => r.idle))} MiB | ${median(rs.map((r) => r.live))} MiB | ${median(rs.map((r) => r.perProcess))} MiB |\n`;
}
console.log(md);
console.log(JSON.stringify(results));
