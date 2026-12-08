import { expect, test } from "../playwright-test";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { runGbmFixture } from "./support/gbm-fixture";

test.use({ serviceWorkers: "block" });

for (const arch of ["wasm32", "wasm64"] as const) {
  const grouped = arch === "wasm32";
  test.describe(arch, () => {
    let fixture: ReturnType<typeof compileSdkFixture>;
    test.beforeAll(() => {
      fixture = compileSdkFixture(new URL("../../../host/test/fixtures/gbm-file-aliases.c", import.meta.url), ["-lgbm", "-ldrm"], { arch });
    });
    test.afterAll(() => fixture?.cleanup());

    test(grouped ? "grouped GBM device aliases retain GEM names after peer retirement" : "memory64 GBM guest is refused display storage", async ({ page, baseURL }) => {
      test.setTimeout(90_000);
      const result = await runGbmFixture(page, baseURL, fixture.programPath, { grouped });
      if (grouped) {
        expect(result.status, result.stderr).toBe(0);
        expect(result.stdout.trim()).toBe("OK GBM file aliases retain shared GEM names and independent files stay separate");
        expect(result.stderr).toBe("");
      } else {
        expect(result.status, result.stderr).toBe(1);
        expect(result.stdout).toBe("");
        expect(result.stderr).toMatch(/^line \d+: original errno=95$/m);
      }
    });
  });
}
