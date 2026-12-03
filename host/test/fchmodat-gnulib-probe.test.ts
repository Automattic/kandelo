import { describe, expect, it } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "./centralized-test-helper";
import { ensureWasm64ExampleFixture } from "./wasm64-example-fixture";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");

// sdk/config.site seeds gl_cv_func_fchmodat_works=yes for both targets. This
// runs gnulib's own probe on Kandelo so the seed stays a measured answer.
describe("gnulib fchmodat probe (config.site seed)", () => {
  it.each([".wasm", ".wasm64.wasm"])("passes on Kandelo (%s)", async (suffix) => {
    if (suffix === ".wasm64.wasm") {
      ensureWasm64ExampleFixture("fchmodat_gnulib_probe_test.c");
    }
    const result = await runCentralizedProgram({
      programPath: join(repoRoot, `examples/fchmodat_gnulib_probe_test${suffix}`),
      argv: ["fchmodat-gnulib-probe-test"],
      timeout: 15_000,
      useDefaultRootfs: false,
    });

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("FCHMODAT_GNULIB_PROBE_PASS");
    expect(result.stderr).toBe("");
  });
});
