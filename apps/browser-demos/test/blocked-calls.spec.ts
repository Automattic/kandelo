import { readFileSync } from "node:fs";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { expect, test } from "../playwright-test";

// The browser half of host/test/blocked-calls.test.ts.
const source = new URL("../../../host/test/fixtures/blocked-calls.c", import.meta.url);
const expected = [...readFileSync(source, "utf8").matchAll(/^    \{ "([a-z0-9-]+)", /gm)].map((match) => `ok ${match[1]}`);
let program: ReturnType<typeof compileSdkFixture>;

test.beforeAll(() => {
  test.setTimeout(120_000);
  program = compileSdkFixture(source, [], { forkInstrument: true });
});
test.afterAll(() => program?.cleanup());

for (const [name, directSyscalls] of [["the kernel Worker", false], ["the program's Worker", true]] as const) {
  test(`calls that wait in the kernel, made through ${name}, end when they can`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
    await page.waitForFunction(() => window.__testRunnerReady);
    const result = await page.evaluate(({ bytes, directSyscalls }) =>
      window.__runTest(new Uint8Array(bytes).buffer, ["blocked-calls"], 90_000, { directSyscalls }),
    { bytes: [...readFileSync(program.programPath)], directSyscalls });
    expect(result.stdout.split("\n").filter(Boolean), JSON.stringify(result)).toEqual([...expected, "PASS"]);
    expect(result.exitCode).toBe(0);
  });
}
