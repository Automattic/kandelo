import { readFileSync } from "node:fs";
import { expect, test } from "../playwright-test";
import {
  buildRustSpawnDemo,
  RUST_SPAWN_DEMO_GUEST_PATH,
  type RustSpawnDemo,
} from "../../../host/test/fixtures/rust-spawn-demo";

// Browser twin of host/test/rust-std-spawn.test.ts: Rust std launches
// commands with posix_spawn, keeps fork only for what posix_spawn cannot
// express, and std built with `--cfg kandelo_spawn_only` refuses those.
let demo: RustSpawnDemo | undefined;

test.beforeAll(() => {
  test.setTimeout(1_800_000);
  demo = buildRustSpawnDemo();
});

test.afterAll(() => {
  demo?.cleanup();
});

for (const mode of ["fork-fallback", "spawn-only"] as const) {
  test(`Rust Command spawns through posix_spawn (${mode})`, async ({ page }) => {
    test.setTimeout(120_000);
    await page.goto("/pages/test-runner/");
    await page.waitForFunction(
      () => (window as typeof window & { __testRunnerReady?: boolean }).__testRunnerReady === true,
      undefined,
      { timeout: 30_000 },
    );
    const path = mode === "fork-fallback" ? demo!.forkFallback : demo!.spawnOnly;
    const program = Array.from(readFileSync(path));
    const result = await page.evaluate(
      async ({ program, guest, mode }) => {
        return await (window as typeof window & {
          __runTest: (
            wasmBytes: ArrayBuffer,
            argv: string[],
            timeoutMs: number,
            options: { dataFiles: { path: string; useWasmBytes: boolean }[] },
          ) => Promise<{ exitCode: number; stdout: string; stderr: string }>;
        }).__runTest(new Uint8Array(program).buffer, [guest, mode], 60_000, {
          dataFiles: [{ path: guest, useWasmBytes: true }],
        });
      },
      { program, guest: RUST_SPAWN_DEMO_GUEST_PATH, mode },
    );
    const dump = `exit=${result.exitCode}\nstdout=${result.stdout}\nstderr=${result.stderr}`;
    expect(result.exitCode, dump).toBe(0);
    expect(result.stdout, dump).toContain(`SPAWN DEMO OK (${mode})`);
    expect(result.stdout, dump).not.toContain("FAIL");
  });
}
