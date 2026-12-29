import { readFileSync } from "node:fs";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { expect, test } from "../playwright-test";

// Programs that capture their own stack need no Wasm memory of their own for
// it: Chromium can hold only about 120 at once. The Node half is in
// host/node/test/wasm-stack-capture.test.ts.
let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  test.setTimeout(120_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/stack-capture-many.c", import.meta.url),
    ["-Wl,--keep-section=name"], { forkInstrument: true, forkInstrumentArgs: ["--keep-names"] });
});
test.afterAll(() => fixture?.cleanup());

for (const [how, count] of [["after", 150], ["together", 20], ["threads", 40]] as const) {
  test(`${count} captures of a stack work (${how})`, async ({ page, baseURL }) => {
    test.setTimeout(180_000);
    await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
    await page.waitForFunction(() => window.__testRunnerReady);
    const result = await page.evaluate(({ program, argv }) =>
      window.__runTest(new Uint8Array(program).buffer, argv, 120_000),
    { program: [...readFileSync(fixture.programPath)], argv: ["stack-capture-many", how, `${count}`] });
    expect(result).toMatchObject({ exitCode: 0, stdout: `${how}: ${count} of ${count}\n` });
  });
}
