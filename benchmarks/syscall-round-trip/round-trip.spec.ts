import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { cpus, loadavg, release } from "node:os";
import { resolve } from "node:path";
import { Worker } from "node:worker_threads";
import { build } from "esbuild";
import { expect, test } from "../../apps/browser-demos/playwright-test";
import { phaseGlue, instrumentRuntime } from "./phase-instrumentation";

const repo = resolve(import.meta.dirname, "../..");
function positiveIntegerSetting(name: string, defaultValue: number): number {
  const value = Number(process.env[name] ?? defaultValue);
  if (!Number.isSafeInteger(value) || value < 1) throw Error(`${name} must be a positive integer`);
  return value;
}

const phaseMode = process.env.KANDELO_SYSCALL_PHASES === "1";
const rounds = positiveIntegerSetting("KANDELO_SYSCALL_ROUNDS", 3);
const phaseCount = positiveIntegerSetting("KANDELO_SYSCALL_PHASE_COUNT", 1000);
const iterations = positiveIntegerSetting("KANDELO_SYSCALL_ITERATIONS", 10000);
const browserBatch = positiveIntegerSetting("KANDELO_SYSCALL_BATCH", 1);
const nodeBatch = positiveIntegerSetting("KANDELO_SYSCALL_BATCH", 64);
const splitCapture = process.env.KANDELO_SYSCALL_SPLIT_CAPTURE === "1";
const plugins = phaseMode || splitCapture
  ? [instrumentRuntime({ phases: phaseMode, splitCapture })]
  : [];
let nodeKernelEntry: string;
let nodeProcessEntry: string;
const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
const projection = process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT
  ?? resolve(repo, "local-binaries/source-only-v1");
// KANDELO_SYSCALL_KERNEL selects another kernel (for example a `direct-entry`
// build for the in-thread kernel measurements); WASM_POSIX_GLUE_DIR, which the
// SDK reads, selects the matching libc glue for the guest.
const kernelPath = process.env.KANDELO_SYSCALL_KERNEL
  ? resolve(process.env.KANDELO_SYSCALL_KERNEL)
  : resolve(projection, "kernel.wasm");
const imageModulePath = resolve(projection, "kandelo_image_module32.wasm");
let directory: string;
let program: string;
let groupedProgram: string;
let server: Server;
let url: string;
let inputs: Record<string, string>;

test.beforeAll(async () => {
  const scratch = resolve(repo, ".scratch");
  mkdirSync(scratch, { recursive: true });
  directory = mkdtempSync(resolve(scratch, "syscall-round-trip-"));
  const linked = resolve(directory, "guest.linked.wasm");
  program = resolve(directory, "guest.wasm");
  groupedProgram = resolve(directory, "guest.grouped.wasm");
  const compile = (flags: string[]) => {
    execFileSync(resolve(repo, "sdk/bin/wasm32posix-cc"), [
      resolve(import.meta.dirname, "guest.c"), "-O2",
      `-DROUND_TRIP_ITERATIONS=${iterations}`, `-DROUND_TRIP_PHASE_COUNT=${phaseCount}`, ...flags, "-o", linked,
    ], { cwd: repo, stdio: "pipe" });
  };
  if (phaseMode) phaseGlue(resolve(repo, "libc/glue"), phaseCount, () => compile(["-DROUND_TRIP_PHASES"]));
  else compile([]);
  execFileSync(resolve(repo, "scripts/run-wasm-fork-instrument.sh"), [linked, "-o", program],
    { cwd: repo, stdio: "pipe" });
  execFileSync(resolve(repo, "sdk/bin/wasm32posix-shared-memory"), [program, "-o", groupedProgram],
    { cwd: repo, stdio: "pipe" });

  const routes = new Map<string, Uint8Array>([
    ["/kernel.wasm", readFileSync(kernelPath)],
    ["/image.wasm", readFileSync(imageModulePath)],
    ["/ordinary.wasm", readFileSync(program)],
    ["/grouped.wasm", readFileSync(groupedProgram)],
  ]);
  for (const [route, entry] of [
    ["/kernel.mjs", "benchmarks/syscall-round-trip/browser-worker.ts"],
    ["/process.mjs", "host/src/worker-entry-browser.ts"],
  ]) {
    const bundle = await build({ entryPoints: [resolve(repo, entry)], bundle: true,
      write: false, platform: "browser", format: "esm", target: "es2022",
      plugins });
    routes.set(route, bundle.outputFiles[0].contents);
  }
  inputs = Object.fromEntries([...routes].map(([route, bytes]) => [route, digest(bytes)]));
  nodeKernelEntry = resolve(directory, "kernel.mjs");
  nodeProcessEntry = resolve(directory, "process.mjs");
  for (const [entry, output] of [
    ["benchmarks/syscall-round-trip/node-worker.ts", nodeKernelEntry],
    ["host/src/worker-entry.ts", nodeProcessEntry],
  ]) {
    const bundle = await build({ entryPoints: [resolve(repo, entry)], bundle: true, write: false,
      platform: "node", format: "esm", target: "es2022", plugins });
    writeFileSync(output, bundle.outputFiles[0].contents);
    inputs[entry] = digest(bundle.outputFiles[0].contents);
  }
  server = createServer((request, response) => {
    response.setHeader("Cross-Origin-Opener-Policy", "same-origin");
    response.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
    if (request.url === "/") { response.end("<!doctype html>"); return; }
    const content = routes.get(request.url ?? "");
    if (!content) { response.statusCode = 404; response.end(); return; }
    response.setHeader("Content-Type", request.url?.endsWith(".mjs") ? "text/javascript" : "application/wasm");
    response.end(content);
  });
  await new Promise<void>(done => server.listen(0, "127.0.0.1", done));
  const address = server.address();
  if (!address || typeof address === "string") throw Error("Benchmark server has no port");
  url = `http://127.0.0.1:${address.port}/`;
});

test.afterAll(async () => {
  if (server) {
    await new Promise<void>(done => { server.close(() => done()); server.closeAllConnections(); });
  }
  if (directory) rmSync(directory, { recursive: true, force: true });
});

function report(result: Record<string, unknown>, context: Record<string, unknown>) {
  const { phaseRows, ...outcome } = result;
  expect(result.failure, JSON.stringify({ ...outcome, phaseRows: Array.isArray(phaseRows) ? phaseRows.length : undefined }))
    .toBeUndefined();
  expect(result.kernelExit).toBe(0);
  expect(result.processExit).toBe(0);
  expect(result.stderr).toBe("");
  if (phaseMode) {
    const parts = String(result.stdout).trim().split(/\s+/);
    expect(parts.shift()).toBe("phases");
    const [origin, begin, request, notified, woke, returned] = parts.map(Number);
    const allRows = result.phaseRows as { ready: { time: number; inRelistenTask: boolean };
      start: number; handler: number; end: number; notify: number; notifyEnd: number }[];
    expect(allRows.length).toBe(1001 + phaseCount);
    const rows = allRows.slice(1001);
    const mean = (phase: (row: typeof rows[number]) => number) =>
      rows.reduce((sum, row) => sum + phase(row) * 1000, 0) / rows.length;
    const kernelReady = mean(row => row.ready.time - origin / 1000);
    const kernelNotify = mean(row => row.notify - origin / 1000);
    const phases = {
      guestPublication: notified - begin,
      requestToKernel: kernelReady - notified,
      scheduling: mean(row => row.start - row.ready.time),
      hostDispatch: mean(row => row.handler - row.start),
      wasmHandler: mean(row => row.end - row.handler),
      hostCompletion: mean(row => row.notify - row.end),
      firstReplyNotify: mean(row => row.notifyEnd - row.notify),
      replyToGuest: woke - kernelNotify,
      guestReturn: returned - woke,
      combinedWorkerCrossings: kernelReady - notified + woke - kernelNotify,
      total: returned - begin,
      beforeRequestNotify: request - begin,
      pendingAtRelistenTask: rows.filter(row => row.ready.inRelistenTask).length,
    };
    expect(Object.values(phases).every(Number.isFinite)).toBe(true);
    console.log(JSON.stringify({ ...context, os: release(), cpu: cpus()[0]?.model,
      loadAfter: loadavg(), inputs, phases }));
    return;
  }
  const samples = { getpid: [] as number[], pread: [] as number[] };
  for (const line of String(result.stdout).trim().split("\n")) {
    const match = /^(getpid|pread) (\d+\.\d+)$/.exec(line);
    if (!match) throw Error(`Unexpected guest output: ${line}`);
    samples[match[1] as keyof typeof samples].push(Number(match[2]));
  }
  for (const values of Object.values(samples)) {
    expect(values).toHaveLength(5);
    expect(values.every(value => value > 0)).toBe(true);
  }
  console.log(JSON.stringify({ ...context, os: release(), cpu: cpus()[0]?.model,
    loadAfter: loadavg(), inputs, samples }));
}

test("guest syscall round trip in the browser", async ({ page, browser }, info) => {
  await page.goto(url);
  for (let round = 0; round < rounds; round++) {
    for (const grouped of round % 2 ? [true, false] : [false, true]) {
      const load = loadavg();
      const result = await page.evaluate(({ grouped, batchSize }) => new Promise<Record<string, unknown>>((done, fail) => {
        const worker = new Worker("/kernel.mjs", { type: "module" });
        worker.onmessage = event => { worker.terminate(); done(event.data); };
        worker.onerror = event => { worker.terminate(); fail(Error(event.message)); };
        worker.postMessage({ grouped, batchSize });
      }), { grouped, batchSize: browserBatch });
      report(result, { engine: info.project.name, version: browser.version(), round, grouped, load, batchSize: browserBatch });
    }
  }
});

test("guest syscall round trip on Node", async ({}, info) => {
  test.skip(info.project.name !== "chromium");
  for (let round = 0; round < rounds; round++) {
    for (const grouped of round % 2 ? [true, false] : [false, true]) {
      const load = loadavg();
      const workerData = { grouped, imageModulePath, kernelPath, ordinaryPath: program,
        programPath: grouped ? groupedProgram : program,
        processEntry: nodeProcessEntry, batchSize: nodeBatch };
      const worker = new Worker(nodeKernelEntry, { workerData });
      try {
        const result = await new Promise<Record<string, unknown>>((done, fail) => {
          worker.once("message", done);
          worker.once("error", fail);
          worker.once("exit", code => fail(Error(`Kernel Worker exited without a result (${code})`)));
        });
        report(result, { engine: "node", version: process.version, round, grouped, load, batchSize: nodeBatch });
      } finally {
        await worker.terminate();
      }
    }
  }
});
