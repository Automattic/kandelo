import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "../..");
// Only the wasm32 build is fork-instrumented, so the memory64 build leaves
// out the fork/wait4 section.
const programs = [
  ["wasm32", join(repoRoot, "examples/cpu_time_test.wasm")],
  ["wasm64", join(repoRoot, "examples/cpu_time_test.wasm64.wasm")],
] as const;

describe("CPU-time accounting guest", () => {
  it.each(programs.filter(([, program]) => existsSync(program)))(
    "%s counts computing, not sleeping, through getrusage, times and the CPU clocks",
    async (_arch, program) => {
      const result = await runCentralizedProgram({
        programPath: program,
        argv: ["cpu_time_test"],
        useDefaultRootfs: false,
        timeout: 30_000,
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toContain("PASS cpu time");
      expect(result.stderr).toBe("");
    },
  );
});
