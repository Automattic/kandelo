import { describe, expect, it } from "vitest";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "./centralized-test-helper";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");

describe("*at() empty path guest ABI", () => {
  it("reports ENOENT for an empty name and lets readlinkat name dirfd", async () => {
    const result = await runCentralizedProgram({
      programPath: join(repoRoot, "examples/at_empty_path_test.wasm"),
      argv: ["at-empty-path-test"],
      timeout: 15_000,
      useDefaultRootfs: false,
    });

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("AT_EMPTY_PATH_PASS");
    expect(result.stderr).toBe("");
  });
});
