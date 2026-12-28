import { readFileSync } from "node:fs";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { compileWasiFixture } from "../../../host/test/support/compile-wasi-fixture";
import { expect, test } from "../playwright-test";

// The browser half of host/test/wasi.test.ts.
const fixture = (name: string) => new URL(`../../../host/test/fixtures/${name}`, import.meta.url);
let calls: ReturnType<typeof compileWasiFixture>;
let parent: ReturnType<typeof compileSdkFixture>;

test.beforeAll(() => {
  test.setTimeout(120_000);
  calls = compileWasiFixture(fixture("wasi-calls.c"));
  parent = compileSdkFixture(fixture("wasi-parent.c"));
});
test.afterAll(() => {
  calls?.cleanup();
  parent?.cleanup();
});

for (const [name, directSyscalls] of [["the kernel Worker", false], ["the program's Worker", true]] as const) {
  test(`a WASI program can make every call, served in ${name}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
    await page.waitForFunction(() => window.__testRunnerReady);
    const run = (program: string, argv: string[]) => page.evaluate(({ program, calls, argv, directSyscalls }) =>
      window.__runTest(new Uint8Array(program).buffer, argv, 60_000, {
        directSyscalls,
        dataFiles: [{ path: "/bin/wasi-calls", data: calls }],
      }),
    { program: [...readFileSync(program)], calls: [...readFileSync(calls.programPath)], argv, directSyscalls });
    expect(await run(calls.programPath, ["wasi-calls"])).toMatchObject({ exitCode: 0, stdout: "PASS\n" });
    expect(await run(parent.programPath, ["wasi-parent", "/bin/wasi-calls"]))
      .toMatchObject({ exitCode: 23, stdout: "PASS\n" });
  });
}
