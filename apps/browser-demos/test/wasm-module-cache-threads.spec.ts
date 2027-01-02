import { expect, test } from "../playwright-test";
import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import type { HostDiagnostic } from "../../../host/src/shared/host-diagnostic";
import type { WasmModuleCacheStats } from "../../../host/src/kernel/wasm-module-cache";

// The kernel worker compiles a program once and shares the module with every
// thread of every process running those bytes. This
// runs that path in a real browser: a shell starts three concurrent
// test-pthread processes, each of which creates and joins one thread.

const __dirname = dirname(fileURLToPath(import.meta.url));
const dashPath = resolveBinary("programs/dash.wasm");
const pthreadPath = resolve(__dirname, "../../../examples/test-pthread.wasm");

type TestResult = {
  exitCode: number;
  stdout: string;
  stderr: string;
  combined: string;
  hostDiagnostics: HostDiagnostic[];
  wasmModuleCacheStats?: WasmModuleCacheStats;
};

type TestRunnerWindow = Window & {
  __testRunnerReady: boolean;
  __runTest(
    wasmBytes: ArrayBuffer,
    argv: string[],
    timeoutMs: number,
    options: {
      dataFiles: { path: string; data: number[] }[];
      wasmModuleCacheStats: boolean;
    },
  ): Promise<TestResult>;
};

const SCRIPT = [
  "/usr/bin/test-pthread & a=$!",
  "/usr/bin/test-pthread & b=$!",
  "/usr/bin/test-pthread & c=$!",
  "wait $a || exit 11",
  "wait $b || exit 12",
  "wait $c || exit 13",
].join("\n");

test("the threads of processes running the same bytes share one module", async ({
  page,
}) => {
  const dashBytes = Array.from(await readFile(dashPath));
  const pthreadBytes = Array.from(await readFile(pthreadPath));

  await page.goto("/pages/test-runner/", { waitUntil: "domcontentloaded" });
  await page.waitForFunction(
    () => (window as unknown as TestRunnerWindow).__testRunnerReady === true,
  );

  const result = await page.evaluate(
    async ({ dashBytes, pthreadBytes, script }) =>
      (window as unknown as TestRunnerWindow).__runTest(
        new Uint8Array(dashBytes).buffer,
        ["dash", "-c", script],
        60_000,
        {
          dataFiles: [{ path: "/usr/bin/test-pthread", data: pthreadBytes }],
          wasmModuleCacheStats: true,
        },
      ),
    { dashBytes, pthreadBytes, script: SCRIPT },
  );

  expect(result.exitCode, result.combined).toBe(0);
  expect(result.stdout.match(/^PASS$/gm), result.combined).toHaveLength(3);

  const stats = result.wasmModuleCacheStats!;
  // dash and test-pthread: one compilation each. Forks inherit dash's module,
  // the second and third exec reuse the other one, and so do the threads.
  expect(stats).toMatchObject({ compiles: 2, compileFailures: 0 });
});
