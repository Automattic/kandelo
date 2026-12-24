import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import {
  buildContinuationLibraryFixture,
  CONTINUATION_LIBRARIES,
  CONTINUATION_LIBRARY_CASES,
  type ContinuationLibraryFixture,
} from "../../../host/test/continuation-library-fixture";

// Browser twin of host/test/continuation-library.test.ts: guest-local
// continuations (the SDK's fibers) that suspend while functions of dlopened
// side modules are on their stacks.
let fixture: ContinuationLibraryFixture | undefined;

test.beforeAll(() => {
  test.setTimeout(300_000);
  fixture = buildContinuationLibraryFixture();
});

test.afterAll(() => {
  fixture?.cleanup();
});

async function run(page: import("@playwright/test").Page, canFork: boolean, mode?: string) {
  await page.goto("/pages/test-runner/?minimal=1");
  await page.waitForFunction(
    () => (window as typeof window & { __testRunnerReady?: boolean }).__testRunnerReady === true,
    undefined,
    { timeout: 30_000 },
  );
  const libraries = [...fixture!.libraries].map(([path, host]) => ({
    path,
    data: Array.from(readFileSync(host)),
  }));
  const program = Array.from(readFileSync(canFork ? fixture!.forkingPath : fixture!.programPath));
  const argv = ["continuation-through-library", ...CONTINUATION_LIBRARIES, ...(mode ? [mode] : [])];
  const result = await page.evaluate(async ({ program, libraries, argv }) => {
    return await (window as typeof window & {
      __runTest: (
        wasmBytes: ArrayBuffer,
        argv: string[],
        timeoutMs: number,
        options: { dataFiles: { path: string; data: number[] }[] },
      ) => Promise<{
        exitCode: number;
        stdout: string;
        stderr: string;
        hostDiagnostics: { message: string }[];
      }>;
    }).__runTest(new Uint8Array(program).buffer, argv, 60_000, { dataFiles: libraries });
  }, { program, libraries, argv });
  return { ...result, diagnostics: result.hostDiagnostics.map(({ message }) => message).join("\n") };
}

for (const { name, mode, forks, stdout } of CONTINUATION_LIBRARY_CASES) {
  for (const canFork of forks ? [true] : [false, true]) {
    test(`a continuation suspends below side modules' functions ${name} (program can fork: ${canFork})`, async ({ page }) => {
      const result = await run(page, canFork, mode);
      expect(result.exitCode, `${result.stdout}\n${result.stderr}\n${result.diagnostics}`).toBe(0);
      expect(result.stdout).toBe(stdout);
    });
  }
}

test("a process that resumes a continuation in a closed side module ends", async ({ page }) => {
  const result = await run(page, true, "closed");
  expect(result.stdout).toBe("closed\n");
  // Stopped with a Wasm trap: 128 + SIGILL.
  expect(result.exitCode).toBe(132);
  expect(result.diagnostics)
    .toContain("a fiber (guest-local continuation) resumed in a library that was closed");
});
