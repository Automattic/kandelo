/**
 * Browser peer of host/node/test/signal-handler-exception.test.ts: an exception
 * that leaves a caught signal handler retires the handler frame (depth,
 * alternate-stack use, shadow-stack window) and keeps the handler's mask,
 * as on Linux. The wasm32 program is fork-instrumented; the raw wasm64
 * fixture covers the trampoline's memory64 encoding.
 */
import { expect, test } from "../playwright-test";
import { runFetchedWasmProgram } from "./run-fetched-wasm-program";
import { buildProgramsFixture, requireBuiltFixtures } from "./support/program-fixtures";

const programs = {
  wasm32: buildProgramsFixture("programs/wasm32/signal_handler_exception.wasm"),
  wasm64: buildProgramsFixture("test-fixtures/wasm64/signal_handler_exception.raw.wasm"),
};
const cases = [
  ...(["regular", "alternate", "nested", "overflow", "fork"] as const).map(
    (mode) => ({ arch: "wasm32" as const, mode }),
  ),
  ...(["regular", "alternate", "nested", "overflow"] as const).map(
    (mode) => ({ arch: "wasm64" as const, mode }),
  ),
];

test.beforeAll(() => requireBuiltFixtures(Object.values(programs)));

for (const { arch, mode } of cases) {
  test(`${arch} ${mode}: handler frame retired before the exception continues`, async ({
    page,
    baseURL,
  }) => {
    test.setTimeout(120_000);
    await page.goto("/pages/test-runner/?minimal=1");
    await page.waitForFunction(() => (window as any).__testRunnerReady === true);
    const result = await page.evaluate(runFetchedWasmProgram, {
      programUrl: new URL(`/@fs/${programs[arch]}`, baseURL).href,
      argv: ["signal_handler_exception", mode],
      timeoutMs: 60_000,
    });
    const diagnostic = `${result.stdout}\n${result.stderr}`;
    expect(result.exitCode, diagnostic).toBe(0);
    expect(result.stdout, diagnostic).toContain(`PASS ${mode}`);
    expect(result.stderr, diagnostic).toBe("");
    expect(result.hostDiagnostics, diagnostic).toEqual([]);
  });
}
