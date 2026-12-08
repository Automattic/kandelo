import { expect, test } from "../playwright-test";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { runGbmFixture } from "./support/gbm-fixture";

test.use({ serviceWorkers: "block" });

let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/gbm-import-lifetime.c", import.meta.url), ["-lgbm", "-ldrm"]);
});
test.afterAll(() => fixture?.cleanup());

test("grouped GBM guest retains shared GEM handles until the final import retires", async ({ page, baseURL }) => {
  test.setTimeout(90_000);
  const result = await runGbmFixture(page, baseURL, fixture.programPath);
  expect(result.status, result.stderr).toBe(0);
  expect(result.stdout.trim()).toBe("OK GBM reimport retains shared GEM handles");
  expect(result.stderr).toBe("");
});
