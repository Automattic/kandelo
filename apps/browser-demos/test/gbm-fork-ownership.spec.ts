import { expect, test } from "../playwright-test";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { runGbmFixture } from "./support/gbm-fixture";

test.use({ serviceWorkers: "block" });

let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../../programs/gbm_fork_ownership.c", import.meta.url), ["-lgbm", "-ldrm"], {
    forkInstrument: true,
  });
});
test.afterAll(() => fixture?.cleanup());

// The memory64 refusal is covered at buffer creation. Only a memory32
// group can exercise ownership of an allocated display buffer.
for (const [mode, expected] of [
  ["inherited", "OK inherited GBM storage and custody"],
  ["mapping-replacement", "OK exact GBM mapping replacement custody"],
  ["mapping-partial", "OK exact GBM mapping replacement custody"],
  ["mapping-middle", "OK exact GBM mapping replacement custody"],
  ["mapping-same-bo", "OK exact GBM mapping replacement custody"],
  ["waitpid", "OK GBM child publication through waitpid"],
  ["waitid", "OK GBM child publication through waitid"],
]) {
  test(`grouped GBM guest preserves exact custody through ${mode}`, async ({ page, baseURL }) => {
    test.setTimeout(90_000);
    const result = await runGbmFixture(page, baseURL, fixture.programPath, { args: [mode] });
    expect(result.status, result.stderr).toBe(0);
    expect(result.stdout.trim()).toBe(expected);
    expect(result.stderr).toBe("");
  });
}
