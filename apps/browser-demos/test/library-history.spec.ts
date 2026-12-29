import { readFileSync } from "node:fs";
import { buildLibraryHistoryFixture, LIBRARY_HISTORIES, LIBRARY_MODES } from "../../../host/test/library-history-fixture";
import { expect, test } from "../playwright-test";

// The browser half of host/test/library-history.test.ts.
let fixture: ReturnType<typeof buildLibraryHistoryFixture>;
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = buildLibraryHistoryFixture();
});
test.afterAll(() => fixture?.cleanup());

const runs = [
  ...LIBRARY_HISTORIES.map(([seed, rounds]) => [`${seed}`, `${rounds}`, new RegExp(`^${rounds} rounds, [0-9a-f]{8}\n$`)] as const),
  ...LIBRARY_MODES.map(([mode, count, output]) => [mode, `${count}`, new RegExp(`^${output}$`)] as const),
];
for (const [seed, rounds, output] of runs) {
  test(`threads and fork children load and close libraries (${seed}, ${rounds})`, async ({ page, baseURL }) => {
    test.setTimeout(300_000);
    await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
    await page.waitForFunction(() => window.__testRunnerReady);
    const result = await page.evaluate(({ program, argv, dataFiles }) =>
      window.__runTest(new Uint8Array(program).buffer, argv, 240_000, { dataFiles }),
    {
      program: [...readFileSync(fixture.programPath)],
      argv: ["library-history", seed, rounds],
      dataFiles: [...fixture.libraries].map(([path, file]) => ({ path, data: [...readFileSync(file)] })),
    });
    expect(result.exitCode, `${result.stdout}\n${result.stderr}`).toBe(0);
    expect(result.stdout).toMatch(output);
  });
}
