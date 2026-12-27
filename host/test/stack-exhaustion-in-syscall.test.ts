import { afterAll, beforeAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A system call runs on what its program left of the engine's stack, and a
// stack overflow cannot be caught. Inside the kernel lock it would stop the
// machine, so the kernel makes sure of its room before it takes the lock
// (docs/in-thread-kernel.md, "The engine's stack").
// apps/browser-demos/test/stack-exhaustion-in-syscall.spec.ts runs the same
// program in browsers.
let program: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  program = compileSdkFixture(
    new URL("./fixtures/stack-exhaustion-in-syscall.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);

afterAll(() => program?.cleanup());

it.each([false, true])("a program that runs out of stack in a system call dies alone (in a memory group: %s)", async (grouped) => {
  // Less stack only makes the recursion shorter.
  const previous = process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB;
  process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB = "1";
  try {
    const result = await runCentralizedProgram({ programPath: program.programPath, timeout: 240_000, useDefaultRootfs: false, grouped });
    expect(result.stdout, result.stderr).toBe("ok\n");
    expect(result.exitCode).toBe(0);
  } finally {
    if (previous === undefined) delete process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB;
    else process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB = previous;
  }
}, 300_000);
