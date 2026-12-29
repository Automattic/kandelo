import { expect, test } from "../playwright-test";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { WasmModuleCacheStats } from "../../../host/src/kernel/wasm-module-cache";

// Programs that open the same libraries share one compiled copy of each
// (host/src/kernel/shared-libraries.ts). host/test/loaded-libraries.test.ts has the
// Node half and the refusals.

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const out = mkdtempSync(join(tmpdir(), "kandelo-loaded-libraries-"));

test.beforeAll(() => {
  test.setTimeout(300_000);
  execFileSync("bash", [join(repoRoot, "host/test/fixtures/loaded-libraries/build.sh"), out], {
    cwd: repoRoot, stdio: "pipe",
  });
});
test.afterAll(() => rmSync(out, { recursive: true, force: true }));

type TestRunnerWindow = Window & {
  __testRunnerReady?: boolean;
  __runTest(wasm: ArrayBuffer, argv: string[], timeoutMs: number, options: object): Promise<{
    exitCode: number; stdout: string; stderr: string; hostDiagnostics: unknown[];
    wasmModuleCacheStats?: WasmModuleCacheStats;
  }>;
};

test("each thread's variables of a library go when the thread ends", async ({ page }) => {
  await page.goto("/pages/test-runner/");
  await page.waitForFunction(() => (window as unknown as TestRunnerWindow).__testRunnerReady === true);
  const bytes = (name: string) => [...readFileSync(join(out, name))];
  const result = await page.evaluate(({ program, library }) =>
    (window as unknown as TestRunnerWindow).__runTest(
      new Uint8Array(program).buffer, ["blocks"], 60_000,
      { dataFiles: [{ path: "/usr/lib/libcounter.so", data: library }] },
    ), { program: bytes("blocks.wasm"), library: bytes("libcounter.so") });
  expect(result).toMatchObject({
    exitCode: 0, stderr: "", hostDiagnostics: [], stdout: "pthread=1 clone=1 child=1 main=1\n",
  });
});

test("programs share the libraries they open", async ({ page }) => {
  await page.goto("/pages/test-runner/");
  await page.waitForFunction(() => (window as unknown as TestRunnerWindow).__testRunnerReady === true);
  const bytes = (name: string) => [...readFileSync(join(out, name))];
  const copies = 8;
  const result = await page.evaluate(({ program, dataFiles, copies }) =>
    (window as unknown as TestRunnerWindow).__runTest(
      new Uint8Array(program).buffer, ["opener", String(copies)], 60_000,
      { dataFiles, wasmModuleCacheStats: true },
    ), {
    program: bytes("opener.wasm"),
    copies,
    dataFiles: [
      { path: "/bin/opener", useWasmBytes: true },
      { path: "/usr/lib/libcounter.so", data: bytes("libcounter.so") },
      { path: "/usr/lib/libuser.so", data: bytes("libuser.so") },
    ],
  });
  expect(result).toMatchObject({
    exitCode: 0, stderr: "", hostDiagnostics: [],
    stdout: "program=1 thread=1 child=1 parent=1\n".repeat(copies) + "copies passed\n",
  });
  const { compiles, live } = result.wasmModuleCacheStats!.libraries!;
  expect(live).toBe(2);
  // The kernel worker checks a new library while the next program may already
  // start, so more than the first program can compile it, but not all eight.
  expect(compiles).toBeLessThan(copies);
});
