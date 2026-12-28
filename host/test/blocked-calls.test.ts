import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

/** Each case hangs if the kernel misses the change that its call waits for. */
const source = new URL("./fixtures/blocked-calls.c", import.meta.url);
const expected = [...readFileSync(source, "utf8").matchAll(/^    \{ "([a-z0-9-]+)", /gm)].map((match) => `ok ${match[1]}`);

describe("calls that wait in the kernel", () => {
  let program: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => { program = compileSdkFixture(source, [], { forkInstrument: true }); }, 120_000);
  afterAll(() => program?.cleanup());

  it.each([["the kernel Worker", false], ["the program's Worker", true]])("made through %s, end when they can", async (_name, directSyscalls) => {
    const { exitCode, stdout, stderr } = await runCentralizedProgram({
      programPath: program.programPath,
      argv: ["blocked-calls"],
      directSyscalls,
      timeout: 60_000,
    });
    expect(stdout.split("\n").filter(Boolean), stderr).toEqual([...expected, "PASS"]);
    expect(exitCode).toBe(0);
  }, 90_000);
});
