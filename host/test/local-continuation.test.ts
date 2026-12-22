/**
 * Guest-local continuations on the Node host. The programs, and what each
 * covers, are in support/local-continuation-fixtures.ts; the browser hosts run
 * them in apps/browser-demos/test/fork-on-demand-resume.spec.ts.
 *
 * Each is instrumented both ways a fork-capable program can resume: by
 * replaying its own code, and by code generated on demand.
 */
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { FORK_ON_DEMAND_ARGS } from "./support/fork-side-module-fixtures";
import { CONTINUATION_CASES, buildContinuationProgram } from "./support/local-continuation-fixtures";

const modes = [
  { mode: "replay", args: [] },
  { mode: "on-demand", args: FORK_ON_DEMAND_ARGS },
] as const;

describe.each(modes)("SDK guest-local continuations, $mode resume", ({ args }) => {
  it.each(CONTINUATION_CASES)("runs $name", async ({ source, stdout }) => {
    const program = buildContinuationProgram(source, args);
    try {
      const result = await runCentralizedProgram({
        programPath: program.programPath,
        argv: ["continuation"],
        useDefaultRootfs: false,
        timeout: 60_000,
      });
      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toBe(stdout);
    } finally {
      program.cleanup();
    }
  }, 300_000);
});
