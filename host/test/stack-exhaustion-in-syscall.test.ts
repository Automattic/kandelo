import { afterAll, beforeAll, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A system call runs on what its program left of the engine's stack, and a
// stack overflow cannot be caught. Inside the kernel lock it would stop the
// computer, so the kernel makes sure of its room before it takes the lock
// (docs/in-thread-kernel.md, "The engine's stack").
// apps/browser-demos/test/stack-exhaustion-in-syscall.spec.ts runs the same
// program in browsers.
const programs: Partial<Record<string, ReturnType<typeof compileSdkFixture>>> = {};

beforeAll(() => {
  for (const name of ["stack-exhaustion-in-syscall", "fork-from-deep-stack"]) {
    programs[name] = compileSdkFixture(
      new URL(`./fixtures/${name}.c`, import.meta.url), ["-pthread"], { forkInstrument: true });
  }
}, 600_000);

afterAll(() => { for (const program of Object.values(programs)) program?.cleanup(); });

it.each([
  ["a program that runs out of stack in a system call dies alone", "stack-exhaustion-in-syscall", false, true],
  ["a program that runs out of stack in a system call dies alone, in a memory group", "stack-exhaustion-in-syscall", true, true],
  ["a fork child can use as much stack as its parent", "fork-from-deep-stack", false, true],
  ["a fork child can use as much stack as its parent, in a memory group", "fork-from-deep-stack", true, true],
  // An in-thread call asks for room that hides what fork itself needs.
  ["a fork child can use as much stack as its parent, without in-thread calls", "fork-from-deep-stack", false, false],
  ["a fork child can use as much stack as its parent, in a memory group without in-thread calls", "fork-from-deep-stack", true, false],
] as const)("%s", async (_, name, grouped, directSyscalls) => {
  // Less stack only makes the recursion shorter.
  const previous = process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB;
  process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB = "1";
  try {
    const result = await runCentralizedProgram({ programPath: programs[name]!.programPath, timeout: 240_000, useDefaultRootfs: false, grouped, directSyscalls });
    expect(result.stdout, result.stderr).toBe("ok\n");
    expect(result.exitCode).toBe(0);
  } finally {
    if (previous === undefined) delete process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB;
    else process.env.KANDELO_NODE_WORKER_STACK_SIZE_MB = previous;
  }
}, 300_000);
