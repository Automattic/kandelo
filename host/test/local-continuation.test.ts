/**
 * Guest-local continuations on the Node host. The programs, and what each
 * covers, are in support/local-continuation-fixtures.ts; the browser hosts run
 * them in apps/browser-demos/test/fork-on-demand-resume.spec.ts.
 *
 * In a memory group the program runs as its shared-memory translation, whose
 * resume map and continuation sites the translator rewrites.
 */
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import {
  CONTINUATION_CASES,
  buildContinuationProgram,
} from "./support/local-continuation-fixtures";

describe("SDK guest-local continuations", () => {
  it.each(
    CONTINUATION_CASES.flatMap((fixture) => [
      { ...fixture, grouped: false },
      { ...fixture, name: `${fixture.name}, in a memory group`, grouped: true },
    ].filter(({ grouped }) => !grouped || fixture.groupable !== false)),
  )("runs $name", async ({ source, cflags, stdout, grouped }) => {
    const program = buildContinuationProgram(source, cflags);
    try {
      const result = await runCentralizedProgram({
        programPath: program.programPath,
        argv: ["continuation"],
        useDefaultRootfs: false,
        grouped,
        timeout: 60_000,
      });
      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stdout).toBe(stdout);
    } finally {
      program.cleanup();
    }
  }, 300_000);
});
