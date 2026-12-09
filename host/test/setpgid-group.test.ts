import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const program = join(repoRoot, "examples/setpgid_group_test.wasm");

describe.skipIf(!existsSync(program))("setpgid process groups", () => {
  it("joins only a group that exists in the caller's session", async () => {
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["setpgid_group_test"],
      useDefaultRootfs: false,
      timeout: 30_000,
    });

    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toContain("PASS setpgid group");
    expect(result.stderr).toBe("");
  });
});
