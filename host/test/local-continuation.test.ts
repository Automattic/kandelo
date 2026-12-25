/**
 * Guest-local continuations on the Node host. The programs, and what each
 * covers, are in support/local-continuation-fixtures.ts; the browser hosts run
 * them in apps/browser-demos/test/fork-on-demand-resume.spec.ts.
 *
 * Each is instrumented both ways a fork-capable program can resume: by
 * replaying its own code, and by code generated on demand. In a memory group
 * the program runs as its shared-memory translation, whose resume map and
 * continuation sites the translator rewrites.
 */
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { FORK_ON_DEMAND_ARGS } from "./support/fork-side-module-fixtures";
import {
  CONTINUATION_CASES,
  FROZEN_CONTINUATION_PROGRAMS,
  buildContinuationProgram,
  frozenContinuationProgram,
} from "./support/local-continuation-fixtures";

const modes = [
  { mode: "replay", args: ["--resume", "replay"] },
  { mode: "on-demand", args: FORK_ON_DEMAND_ARGS },
] as const;

describe.each(modes)("SDK guest-local continuations, $mode resume", ({ mode, args }) => {
  it.each(
    CONTINUATION_CASES.filter(({ refusesReplay }) => !(mode === "replay" && refusesReplay)).flatMap((fixture) => [
      { ...fixture, grouped: false },
      { ...fixture, name: `${fixture.name}, in a memory group`, grouped: true },
    ].filter(({ grouped }) => !grouped || fixture.groupable !== false)),
  )("runs $name", async ({ source, cflags, stdout, grouped }) => {
    const program = buildContinuationProgram(source, args, cflags);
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

describe("guest-local continuations of a program built before one-function resume", () => {
  it.each(
    FROZEN_CONTINUATION_PROGRAMS.flatMap((frozen) => [{ frozen, grouped: false }, { frozen, grouped: true }]),
  )("runs a $frozen.name program, in a memory group: $grouped", async ({ frozen, grouped }) => {
    const result = await runCentralizedProgram({
      programPath: frozenContinuationProgram(frozen, grouped),
      argv: ["continuation"],
      useDefaultRootfs: false,
      grouped,
      timeout: 60_000,
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(result.stdout).toBe(frozen.stdout);
  }, 300_000);
});
