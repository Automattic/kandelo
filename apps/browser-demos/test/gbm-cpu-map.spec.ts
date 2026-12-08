import { expect, test } from "../playwright-test";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { runGbmFixture } from "./support/gbm-fixture";

test.use({ serviceWorkers: "block" });

let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/gbm-cpu-map.c", import.meta.url), ["-lgbm", "-ldrm"]);
});
test.afterAll(() => fixture?.cleanup());

test("grouped GBM guest retains overlapping CPU views and validates mapping regions", async ({ page, baseURL }) => {
  test.setTimeout(90_000);
  const result = await runGbmFixture(page, baseURL, fixture.programPath);
  expect(result.status, result.stderr).toBe(0);
  expect(result.stdout.trim()).toBe("OK GBM CPU regions and retained mapping leases");
  expect(result.stderr).toBe("");
});
