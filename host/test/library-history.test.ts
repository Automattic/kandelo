import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { buildLibraryHistoryFixture, LIBRARY_HISTORIES, LIBRARY_MODES } from "./library-history-fixture";

/** Browser twin: apps/browser-demos/test/library-history.spec.ts. */
describe("libraries that threads and fork children load and close at random", () => {
  let fixture: ReturnType<typeof buildLibraryHistoryFixture>;
  beforeAll(() => { fixture = buildLibraryHistoryFixture(); }, 600_000);
  afterAll(() => fixture?.cleanup());

  it.each(LIBRARY_HISTORIES)("seed %i, %i rounds", async (seed, rounds) => {
    const run = async () => {
      const { exitCode, stdout, stderr, hostDiagnostics } = await runCentralizedProgram({
        programPath: fixture.programPath,
        argv: ["library-history", `${seed}`, `${rounds}`],
        execPrograms: fixture.libraries,
        useDefaultRootfs: false,
        timeout: 120_000,
      });
      expect(exitCode, `${stdout}\n${stderr}\n${hostDiagnostics.map(({ message }) => message).join("\n")}`).toBe(0);
      expect(stdout).toMatch(new RegExp(`^${rounds} rounds, [0-9a-f]{8}\\n$`));
      return stdout;
    };
    // The threads run at other times, and get the same answers.
    expect(await run()).toBe(await run());
  }, 300_000);

  // A thread can go on for a moment after another one called exit().
  it.each(LIBRARY_MODES)("%s, %i times", async (mode, count, output) => {
    const { exitCode, stdout, stderr, hostDiagnostics } = await runCentralizedProgram({
      programPath: fixture.programPath,
      argv: ["library-history", mode, `${count}`],
      execPrograms: fixture.libraries,
      useDefaultRootfs: false,
      timeout: 120_000,
    });
    expect({ exitCode, stdout, stderr, hostDiagnostics }).toEqual({ exitCode: 0, stdout: output, stderr: "", hostDiagnostics: [] });
  }, 300_000);
});
