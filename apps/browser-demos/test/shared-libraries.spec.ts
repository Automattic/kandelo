import { expect, test } from "../playwright-test";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { WasmModuleCacheStats } from "../../../host/src/wasm-module-cache";

// Programs linked against the same libraries share one compiled copy of each
// (host/src/shared-libraries.ts). host/test/shared-libraries.test.ts has the
// Node half and the failures.

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const out = mkdtempSync(join(tmpdir(), "kandelo-shared-libraries-"));

test.beforeAll(() => {
  test.setTimeout(300_000);
  execFileSync("bash", [join(repoRoot, "host/test/fixtures/shared-libraries/build.sh"), out], {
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

test("programs linked against shared libraries share them", async ({ page }) => {
  await page.goto("/pages/test-runner/");
  await page.waitForFunction(() => (window as unknown as TestRunnerWindow).__testRunnerReady === true);
  const bytes = (name: string) => [...readFileSync(join(out, name))];
  const result = await page.evaluate(({ program, dataFiles }) =>
    (window as unknown as TestRunnerWindow).__runTest(
      new Uint8Array(program).buffer, ["program-a"], 60_000, { dataFiles, wasmModuleCacheStats: true },
    ), {
    program: bytes("program-a.wasm"),
    dataFiles: [
      { path: "/bin/program-b", data: bytes("program-b.wasm") },
      { path: "/usr/lib/libbase.so.1", data: bytes("libbase.so.1") },
      { path: "/usr/lib/libtop.so.1", data: bytes("libtop.so.1") },
    ],
  });
  expect(result).toMatchObject({ exitCode: 0, stderr: "", hostDiagnostics: [] });
  expect(result.stdout).toContain("program-b from-a: counter=5 calls=0 hook=-4 compute=30 events=base,top\n");
  expect(result.stdout).toContain("program-a passed\n");
  expect(result.wasmModuleCacheStats!.libraries).toEqual({ compiles: 2, live: 2 });
});
