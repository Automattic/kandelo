import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
const program = join(repoRoot, "examples/thread_name_test.wasm");

describe.skipIf(!existsSync(program))("thread name guest", () => {
  it("names each thread on its own and keeps the leader's name as the process's", async () => {
    const result = await runCentralizedProgram({
      programPath: program,
      argv: ["thread_name_test"],
      timeout: 10_000,
    });

    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(result.stdout).toContain("PASS thread names are per thread");
    expect(result.stderr).toBe("");
  });
});
