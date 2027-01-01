import { afterAll, beforeAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/malloc-threads.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 120_000);
afterAll(() => program?.cleanup());

it("threads share memory that malloc gave to any of them, and give it back", async () => {
  const { exitCode, stdout } = await runCentralizedProgram({
    programPath: program.programPath,
    argv: ["malloc-threads", "20000"],
    timeout: 60_000,
  });
  expect(stdout.split("\n").filter(Boolean)).toEqual(["mix ok", "fork ok", "exit ok", "all ok"]);
  expect(exitCode).toBe(0);
}, 90_000);
