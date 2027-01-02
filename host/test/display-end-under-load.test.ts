import { afterAll, beforeAll, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { groupedFixture, runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const SIGTERM = 15;
const PATH = "/bin/display-end-under-load";
let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/display-end-under-load.c", import.meta.url), [], { forkInstrument: true });
  groupedFixture(readFileSync(program.programPath));
}, 120_000);
afterAll(() => program?.cleanup());

it("tells the GPU worker itself of a picture that ended while programs make system calls", async () => {
  // Each program's Worker says there which host import it lacked.
  const said = vi.spyOn(process.stderr, "write");
  try {
    const result = await runCentralizedProgram({
      programPath: program.programPath, argv: [PATH, PATH, "20"], execPrograms: new Map([[PATH, program.programPath]]),
      grouped: true, timeout: 60_000,
      onOutput: (text, computer) => {
        for (const [, pid] of text.matchAll(/^ready (\d+)$/gm)) void computer.signalProcess(Number(pid), SIGTERM);
      },
    });
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(result.stdout).toContain("ended 20 of 20");
    const lines = said.mock.calls.map(([chunk]) => typeof chunk === "string" ? chunk : Buffer.from(chunk).toString());
    expect(lines.filter((line) => line.includes("which only the kernel Worker serves"))).toEqual([]);
  } finally {
    said.mockRestore();
  }
}, 100_000);
