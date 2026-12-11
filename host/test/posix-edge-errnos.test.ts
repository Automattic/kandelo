import { describe, expect, it } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "./centralized-test-helper";
import { ensureWasm64ExampleFixture } from "./wasm64-example-fixture";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");

// Errnos that gnulib's configure probes, run on Kandelo, found wrong.
describe("POSIX edge-case errnos", () => {
  it.each([".wasm", ".wasm64.wasm"])("match POSIX (%s)", async (suffix) => {
    if (suffix === ".wasm64.wasm") {
      ensureWasm64ExampleFixture("posix_edge_errnos_test.c");
    }
    const result = await runCentralizedProgram({
      programPath: join(repoRoot, `examples/posix_edge_errnos_test${suffix}`),
      argv: ["posix-edge-errnos-test"],
      timeout: 15_000,
      useDefaultRootfs: false,
    });

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("POSIX_EDGE_ERRNOS_PASS");
    expect(result.stderr).toBe("");
  });
});
