import { readFileSync } from "node:fs";
import { expect, test } from "../playwright-test";
import {
  buildRustStackerDemo,
  RUST_STACKER_DEMO_GUEST_PATH,
  type RustStackerDemo,
} from "../../../host/test/fixtures/rust-stacker-demo";

// Browser twin of host/test/rust-sdk-crates.test.ts: a program whose
// registry libc and psm the SDK replaced with its Kandelo ports grows its
// stack through stacker.
let demo: RustStackerDemo | undefined;

test.beforeAll(() => {
  test.setTimeout(1_800_000);
  demo = buildRustStackerDemo();
});

test.afterAll(() => {
  demo?.cleanup();
});

test("Rust stacker grows the stack through the SDK's psm port", async ({ page }) => {
  test.setTimeout(180_000);
  await page.goto("/pages/test-runner/");
  await page.waitForFunction(
    () => (window as typeof window & { __testRunnerReady?: boolean }).__testRunnerReady === true,
    undefined,
    { timeout: 30_000 },
  );
  const program = Array.from(readFileSync(demo!.program));
  const result = await page.evaluate(
    async ({ program, guest }) => {
      return await (window as typeof window & {
        __runTest: (
          wasmBytes: ArrayBuffer,
          argv: string[],
          timeoutMs: number,
        ) => Promise<{ exitCode: number; stdout: string; stderr: string }>;
      }).__runTest(new Uint8Array(program).buffer, [guest], 120_000);
    },
    { program, guest: RUST_STACKER_DEMO_GUEST_PATH },
  );
  const dump = `exit=${result.exitCode}\nstdout=${result.stdout}\nstderr=${result.stderr}`;
  expect(result.exitCode, dump).toBe(0);
  expect(result.stdout, dump).toContain("grow=7 depth(300)=18");
  expect(result.stdout, dump).toContain("STACKER DEMO OK");
});
