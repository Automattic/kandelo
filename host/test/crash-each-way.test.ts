import { afterAll, beforeAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { crashEachWayOutput } from "./support/crash-each-way";

// apps/browser-demos/test/crash-each-way.spec.ts runs the same program in
// browsers, whose engines word their traps differently.
let program: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  program = compileSdkFixture(
    new URL("./fixtures/crash-each-way.c", import.meta.url), ["-pthread", "-O1"], { forkInstrument: true });
}, 600_000);

afterAll(() => program?.cleanup());

it.each([false, true])("every crash ends its program, also in a thread (in a memory group: %s)", async (grouped) => {
  const result = await runCentralizedProgram({
    programPath: program.programPath, timeout: 120_000, useDefaultRootfs: false, grouped,
  });
  expect(result.stdout, result.stderr).toBe(crashEachWayOutput(grouped));
  expect(result.exitCode).toBe(0);
}, 150_000);
