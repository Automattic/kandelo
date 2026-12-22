import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import {
  buildNoForkDlopenFixture,
  NO_FORK_DLOPEN_FORKS,
  NO_FORK_DLOPEN_FORKS_RAW,
  NO_FORK_DLOPEN_INSTRUMENTED,
  NO_FORK_DLOPEN_PLAIN,
  type NoForkDlopenFixture,
} from "../../../host/test/no-fork-dlopen-fixture";

// Browser twin of host/test/dlopen-no-fork-main-e2e.test.ts: a main program
// that can dlopen without fork makes no function resumable, so the browser
// host must load plain and instrumented side modules, refuse ones that fork,
// and let each pthread Worker call a module another thread mapped.
const refused = (library: string): string =>
  `refused: ${library}: this program cannot fork, so it cannot load a library that imports env.fork`;
let fixture: NoForkDlopenFixture | undefined;

test.beforeAll(() => {
  test.setTimeout(300_000);
  fixture = buildNoForkDlopenFixture();
});

test.afterAll(() => {
  fixture?.cleanup();
});

async function run(
  page: import("@playwright/test").Page,
  programPath: string,
  argv: string[],
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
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
  const program = Array.from(readFileSync(programPath));
  return page.evaluate(async ({ program, libraries, argv }) => {
    return await (window as typeof window & {
      __runTest: (
        wasmBytes: ArrayBuffer,
        argv: string[],
        timeoutMs: number,
        options: { dataFiles: { path: string; data: number[] }[] },
      ) => Promise<{ exitCode: number; stdout: string; stderr: string }>;
    }).__runTest(new Uint8Array(program).buffer, argv, 30_000, { dataFiles: libraries });
  }, { program, libraries, argv });
}

test("a main program without fork loads plain and instrumented side modules and refuses forking ones", async ({ page }) => {
  const result = await run(page, fixture!.programPath, [
    "no-fork-dlopen-main",
    NO_FORK_DLOPEN_PLAIN,
    NO_FORK_DLOPEN_INSTRUMENTED,
    NO_FORK_DLOPEN_FORKS,
    NO_FORK_DLOPEN_FORKS_RAW,
  ]);
  expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
  const lines = result.stdout.trimEnd().split("\n");
  expect(lines).toHaveLength(4);
  expect(lines[0]).toBe(`${NO_FORK_DLOPEN_PLAIN} value 42`);
  expect(lines[1]).toBe(`${NO_FORK_DLOPEN_INSTRUMENTED} value 42`);
  expect(lines[2]).toContain(`${NO_FORK_DLOPEN_FORKS} ${refused(NO_FORK_DLOPEN_FORKS)}`);
  expect(lines[3]).toContain(`${NO_FORK_DLOPEN_FORKS_RAW} ${refused(NO_FORK_DLOPEN_FORKS_RAW)}`);
});

for (const [mode, library, expected] of [
  ["late", NO_FORK_DLOPEN_INSTRUMENTED, "late value 42"],
  ["early", NO_FORK_DLOPEN_INSTRUMENTED, "early value 42"],
  ["peer", NO_FORK_DLOPEN_INSTRUMENTED, "peer value 42"],
  ["late", NO_FORK_DLOPEN_PLAIN, "late value 42"],
  ["late", NO_FORK_DLOPEN_FORKS, `late ${refused(NO_FORK_DLOPEN_FORKS)}`],
] as const) {
  test(`threads call a side module across Workers without fork (${mode}, ${library})`, async ({ page }) => {
    const result = await run(page, fixture!.threadsPath, ["no-fork-dlopen-threads", mode, library]);
    expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain(expected);
  });
}

for (const library of [NO_FORK_DLOPEN_PLAIN, NO_FORK_DLOPEN_INSTRUMENTED]) {
  test(`continuations on two threads call a side module around a suspend (${library})`, async ({ page }) => {
    const result = await run(page, fixture!.continuationPath, ["no-fork-dlopen-continuation", library]);
    expect(result.exitCode, `stdout:\n${result.stdout}\nstderr:\n${result.stderr}`).toBe(0);
    expect(result.stdout).toBe("main 42 106\nthread 42 106\n");
  });
}

test("an uninstrumented threaded program refuses to map modules", async ({ page }) => {
  const result = await run(page, fixture!.threadsRawPath, [
    "no-fork-dlopen-threads",
    "late",
    NO_FORK_DLOPEN_PLAIN,
  ]);
  expect(result.exitCode, `stderr:\n${result.stderr}`).toBe(0);
  expect(result.stdout).toContain(
    `late refused: threaded program needs wasm-fork-instrument table barriers to load ${NO_FORK_DLOPEN_PLAIN}`,
  );
});
