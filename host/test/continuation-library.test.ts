// Guest-local continuations (the SDK's fibers) that suspend while functions of
// dlopened side modules are on their stacks.
// Browser twin: apps/browser-demos/test/continuation-library.spec.ts.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import {
  buildContinuationLibraryFixture,
  CONTINUATION_LIBRARIES,
  CONTINUATION_LIBRARY_CASES,
  type ContinuationLibraryFixture,
} from "./continuation-library-fixture";

describe("a continuation suspends below side modules' functions", () => {
  let fixture: ContinuationLibraryFixture;
  beforeAll(() => {
    fixture = buildContinuationLibraryFixture();
  }, 300_000);
  afterAll(() => fixture?.cleanup());

  it.each(
    CONTINUATION_LIBRARY_CASES.flatMap((entry) =>
      [false, true]
        .filter((canFork) => canFork || !entry.forks)
        .flatMap((canFork) => [false, true]
          .filter((grouped) => !grouped || entry.groupable !== false)
          .map((grouped) => ({ ...entry, canFork, grouped }))),
    ),
  )("$name (program can fork: $canFork, memory group: $grouped)", async ({ mode, stdout, canFork, grouped }) => {
    const result = await runCentralizedProgram({
      programPath: canFork ? fixture.forkingPath : fixture.programPath,
      argv: ["continuation-through-library", ...CONTINUATION_LIBRARIES, ...(mode ? [mode] : [])],
      execPrograms: new Map(fixture.libraries),
      useDefaultRootfs: false,
      grouped,
      timeout: 60_000,
    });
    const diagnostics = result.hostDiagnostics.map(({ message }) => message).join("\n");
    expect(result.exitCode, `${result.stdout}\n${result.stderr}\n${diagnostics}`).toBe(0);
    expect(result.stdout).toBe(stdout);
  }, 120_000);

  it.each([false, true])("ends a process that resumes in a closed side module (program can fork: %s)", async (canFork) => {
    const result = await runCentralizedProgram({
      programPath: canFork ? fixture.forkingPath : fixture.programPath,
      argv: ["continuation-through-library", ...CONTINUATION_LIBRARIES, "closed"],
      execPrograms: new Map(fixture.libraries),
      useDefaultRootfs: false,
      timeout: 60_000,
    });
    expect(result.stdout).toBe("closed\n");
    // Stopped with a Wasm trap: 128 + SIGILL.
    expect(result.exitCode).toBe(132);
    expect(result.hostDiagnostics.map(({ message }) => message).join("\n"))
      .toContain("a fiber (guest-local continuation) resumed in a library that was closed");
  }, 120_000);
});
