import { expect, test } from "../playwright-test";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { runGbmFixture } from "./support/gbm-fixture";

test.use({ serviceWorkers: "block" });

let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/gbm-modifiers.c", import.meta.url), ["-lgbm", "-ldrm"]);
});
test.afterAll(() => fixture?.cleanup());

test("grouped GBM guest rejects bad modifiers and reports its actual linear formats", async ({ page, baseURL }) => {
  test.setTimeout(90_000);
  const result = await runGbmFixture(page, baseURL, fixture.programPath);
  expect(result.status, result.stderr).toBe(0);
  expect(result.stdout.trim()).toBe("OK GBM modifier admission and public format queries");
  expect(result.stderr).toBe("");
  // Linear GBM admission works on the kernel's display path alone: this
  // computer has no renderer, so its device is down and never had a worker,
  // though format queries may kick it.
  expect(result.gpu).toMatchObject({ state: "down", workersStarted: 0 });
});
