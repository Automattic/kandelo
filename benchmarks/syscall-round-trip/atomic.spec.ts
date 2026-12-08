import { createServer } from "node:http";
import { readFileSync } from "node:fs";
import { cpus, loadavg, release } from "node:os";
import { Worker } from "node:worker_threads";
import { test, expect } from "../../apps/browser-demos/playwright-test";

const source = new URL("./atomic-worker.mjs", import.meta.url);
const count = 11_000;
const modes = ["sync", "async", "async-bounded", "task"] as const;
function summarize(raw: Float64Array) {
  const columns = [[], [], [], []] as number[][];
  let waited = 0;
  let negative = 0;
  for (let offset = 6000; offset < raw.length; offset += 6) {
    const [request, wake, native, dispatch, response, returned] = raw.subarray(offset, offset + 6);
    if (!(request && wake && dispatch && response && returned)) throw Error("Missing phase stamp");
    waited += native;
    const row = [wake - request, dispatch - wake, returned - response, returned - request];
    if (row.some(duration => duration < 0)) negative++;
    row.forEach((duration, index) => columns[index].push(duration * 1000));
  }
  return { nativeWaits: waited, clockInversions: negative,
    phases: columns.map(values => {
      values.sort((a, b) => a - b);
      return [values.reduce((sum, value) => sum + value, 0) / values.length,
        values[Math.floor(values.length * 0.5)], values[Math.floor(values.length * 0.95)]];
    }) };
}

test("isolated worker handshake", async ({ browser, page }, info) => {
  const server = createServer((request, response) => {
    response.setHeader("Cross-Origin-Opener-Policy", "same-origin");
    response.setHeader("Cross-Origin-Embedder-Policy", "require-corp");
    if (request.url === "/worker.mjs") {
      response.setHeader("Content-Type", "text/javascript");
      response.end(readFileSync(source));
    } else response.end("<!doctype html>");
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw Error("Missing address");
    await page.goto("http://127.0.0.1:" + address.port);
    for (let round = 0; round < 3; round++) {
      for (const mode of round === 1 ? [...modes].reverse() : modes) {
        const load = loadavg();
        const result = await page.evaluate(async ({ count, mode }) => {
          if (!crossOriginIsolated) throw Error("Page lacks isolation");
          const buffer = new SharedArrayBuffer(8 + count * 6 * 8);
          const responder = new Worker("/worker.mjs", { type: "module" });
          let caller: Worker | undefined;
          const completed = (worker: Worker, onReady?: () => void) => new Promise<void>((resolve, reject) => {
            worker.onerror = event => reject(Error(event.message));
            worker.onmessage = ({ data }) => {
              if (data === "ready") onReady?.();
              else if (data === "done") resolve();
              else reject(Error(data.error));
            };
          });
          try {
            let callerDone: Promise<void> | undefined;
            const responderDone = completed(responder, () => {
              caller = new Worker("/worker.mjs", { type: "module" });
              callerDone = completed(caller);
              caller.postMessage({ buffer, count, mode, side: "caller" });
            });
            responder.postMessage({ buffer, count, mode, side: "responder" });
            await responderDone;
            await callerDone;
            return Array.from(new Float64Array(buffer, 8));
          } finally {
            responder.terminate();
            caller?.terminate();
          }
        }, { count, mode });
        const timing = summarize(Float64Array.from(result));
        expect(timing.phases[3][0]).toBeGreaterThan(0);
        console.log(JSON.stringify({ cpu: cpus()[0]?.model, os: release(), engine: info.project.name, version: browser.version(), mode,
          round, load, loadAfter: loadavg(), ...timing }));
      }
    }
  } finally { server.close(); }
});

test("isolated Node worker handshake", async ({}, info) => {
  test.skip(info.project.name !== "chromium");
  for (let round = 0; round < 3; round++) {
    for (const mode of round === 1 ? [...modes].reverse() : modes) {
      const buffer = new SharedArrayBuffer(8 + count * 6 * 8);
      const load = loadavg();
      const responder = new Worker(source, { workerData: { buffer, count, mode, side: "responder" } });
      let caller: Worker | undefined;
      const completed = (worker: Worker, onReady?: () => void) => new Promise<void>((resolve, reject) => {
        worker.on("error", reject);
        worker.on("message", data => data === "ready" ? onReady?.() : resolve());
        worker.on("exit", code => {
          if (code !== 0) reject(Error("Worker exit " + code));
        });
      });
      try {
        let callerDone: Promise<void> | undefined;
        await completed(responder, () => {
          caller = new Worker(source, { workerData: { buffer, count, mode, side: "caller" } });
          callerDone = completed(caller);
        });
        await callerDone;
        const result = summarize(new Float64Array(buffer, 8));
        expect(result.phases[3][0]).toBeGreaterThan(0);
        console.log(JSON.stringify({ cpu: cpus()[0]?.model, os: release(), engine: "node", version: process.version, mode,
          round, load, loadAfter: loadavg(), ...result }));
      } finally {
        await responder.terminate();
        await caller?.terminate();
      }
    }
  }
});
