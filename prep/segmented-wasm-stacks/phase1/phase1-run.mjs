// Usage: node phase1-run.mjs <outdir> [node|chrome|webkit|firefox]...
// Runs the identical forkex.wasm + phase1-core.js suite on each host and writes
// <outdir>/<host>.json.
// WHY JS: prep-only prototype driver. It runs Node worker_threads and drives
// browsers through Playwright, which only JavaScript reaches. Delete with
// the rest of prep/ before merging.
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { createHash } from "node:crypto";
import { Worker } from "node:worker_threads";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import os from "node:os";

const here = dirname(fileURLToPath(import.meta.url));
const coreSrc = readFileSync(join(here, "phase1-core.js"), "utf8");
const wasm = readFileSync(join(here, "forkex.wasm"));
const [outDir, ...hostsArg] = process.argv.slice(2);
const hosts = hostsArg.length ? hostsArg : ["node", "chrome", "webkit", "firefox"];
mkdirSync(outDir, { recursive: true });

const meta = {
  wasmSha256: createHash("sha256").update(wasm).digest("hex"),
  coreSha256: createHash("sha256").update(coreSrc).digest("hex"),
  arch: os.arch(), platform: os.platform(), osRelease: os.release(), cpu: os.cpus()[0]?.model,
};

// Kandelo's Node host runs guest processes in worker_threads with
// stackSizeMb 32 (host/src/worker-adapter.ts DEFAULT_NODE_WORKER_STACK_SIZE_MB).
const NODE_STACK_MB = 32;

async function runNode() {
  const suite = new Function(`${coreSrc}; return { runSuite, SUITE_CFG };`)();
  const workerSrc = `${coreSrc}
const { parentPort } = require("node:worker_threads");
parentPort.on("message", async (m) => {
  try { parentPort.postMessage({ ok: true, v: await workerHandle(m) }); }
  catch (e) { parentPort.postMessage({ ok: false, e: String(e && e.stack || e) }); }
});`;
  const spawn = () => {
    const w = new Worker(workerSrc, { eval: true, resourceLimits: { stackSizeMb: NODE_STACK_MB } });
    return {
      call: (msg) => new Promise((res, rej) => {
        w.once("message", (r) => (r.ok ? res(r.v) : rej(new Error(r.e))));
        w.once("error", rej);
        w.once("exit", (c) => rej(new Error(`worker exit ${c}`)));
        w.postMessage(msg);
      }),
      terminate: () => w.terminate(),
    };
  };
  const ab = wasm.buffer.slice(wasm.byteOffset, wasm.byteOffset + wasm.byteLength);
  const result = await suite.runSuite(spawn, ab, suite.SUITE_CFG);
  return {
    host: "node", ...meta,
    engine: { node: process.version, v8: process.versions.v8, workerStackSizeMb: NODE_STACK_MB },
    result,
  };
}

async function runBrowser(name) {
  const pw = await import("playwright");
  const type = name === "chrome" ? pw.chromium : pw[name];
  const browser = await type.launch(name === "chrome" ? { channel: "chrome" } : {});
  try {
    const page = await (await browser.newContext()).newPage();
    const origin = "https://kandelo-stack.test";
    const coi = {
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp",
    };
    const pageSrc = `<!doctype html><meta charset=utf-8><title>seg</title>
<script>${coreSrc}
window.runSuiteBrowser = async () => {
  const bytes = await (await fetch("/forkex.wasm")).arrayBuffer();
  const workerSrc = ${JSON.stringify(coreSrc)} + ${JSON.stringify(`
self.onmessage = async (e) => {
  try { self.postMessage({ ok: true, v: await workerHandle(e.data) }); }
  catch (err) { self.postMessage({ ok: false, e: String(err && err.stack || err) }); }
};`)};
  const url = URL.createObjectURL(new Blob([workerSrc], { type: "text/javascript" }));
  const spawn = () => {
    const w = new Worker(url);
    return {
      call: (msg) => new Promise((res, rej) => {
        w.onmessage = (ev) => (ev.data.ok ? res(ev.data.v) : rej(new Error(ev.data.e)));
        w.onerror = (ev) => { ev.preventDefault?.(); rej(new Error("worker error: " + ev.message)); };
        w.postMessage(msg);
      }),
      terminate: () => w.terminate(),
    };
  };
  return { result: await runSuite(spawn, bytes, SUITE_CFG), userAgent: navigator.userAgent };
};
</script>`;
    await page.route(`${origin}/**`, (route) => {
      const u = new URL(route.request().url());
      if (u.pathname === "/forkex.wasm") {
        return route.fulfill({ status: 200, body: wasm, headers: { "content-type": "application/wasm", ...coi } });
      }
      return route.fulfill({ status: 200, body: pageSrc, headers: { "content-type": "text/html", ...coi } });
    });
    page.on("console", (m) => console.log(`[${name} page]`, m.text().slice(0, 300)));
    page.on("pageerror", (e) => console.log(`[${name} pageerror]`, String(e).slice(0, 300)));
    await page.goto(`${origin}/`);
    page.setDefaultTimeout(0);
    const r = await page.evaluate(() => window.runSuiteBrowser());
    return {
      host: name, ...meta,
      engine: { browser: name, playwright: (await import("playwright/package.json", { with: { type: "json" } })).default.version, version: browser.version(), userAgent: r.userAgent, context: "dedicated Worker (Blob URL), headless" },
      result: r.result,
    };
  } finally {
    await browser.close();
  }
}

for (const h of hosts) {
  const t0 = Date.now();
  let rec;
  try {
    rec = h === "node" ? await runNode() : await runBrowser(h);
  } catch (e) {
    rec = { host: h, ...meta, unavailable: String(e && e.stack || e) };
  }
  rec.wallSeconds = (Date.now() - t0) / 1000;
  writeFileSync(join(outDir, `${h}.json`), JSON.stringify(rec, null, 2));
  const r = rec.result;
  if (rec.unavailable) { console.log(h, `UNAVAILABLE: ${rec.unavailable.split("\n")[0]}`); continue; }
  console.log(h, `sweep cases=${r.sweep.cases} modelChecks=${r.sweep.modelChecks} failures=${r.sweep.failCount}`, `plainAtBigN=${JSON.stringify(r.plainProbe.got)}`, `fnv=${r.env.wasmFnv1a}`);
  for (const b of r.big) console.log(`  ${b.name}: ${b.fails.length ? "FAIL " + b.fails.join("; ") : "ok"}${b.info ? ` parent ${b.info.parentMs.toFixed(0)} ms, child ${b.info.childMs?.toFixed(0) ?? "-"} ms, segments ${b.info.segments}, rewinds ${b.info.rewinds}` : ""}`);
}
