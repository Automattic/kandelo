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
  // Format queries may kick the device. This fixture exercises linear GBM
  // admission with the kernel's display path and no renderer configured.
  const result = await runGbmFixture(page, baseURL, fixture.programPath, {
    expectedDiagnostics: [{ pid: 0, source: "kgpu", message: "kgpu: no renderer" }],
  });
  expect(result.status, result.stderr).toBe(0);
  expect(result.stdout.trim()).toBe("OK GBM modifier admission and public format queries");
  expect(result.stderr).toBe("");
});
