import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// The kernel Worker takes the kernel lock blocking. When a process Worker
// holding the lock ends while the kernel Worker sleeps waiting for it, the
// Worker supervisor (host/src/worker-supervisor.ts), which owns the Worker
// and never takes the lock, sees the exit, poisons the lock for that
// Worker, and the kernel Worker's wait ends in a trap: the machine fails
// with a message naming the dead Worker's process instead of hanging
// (docs/in-thread-kernel.md "The Worker supervisor").
//
// The fixture's process Worker ends itself outright (process.exit, no trap
// handler) inside a direct clock_gettime, with the lock held, once the
// kernel Worker is asleep on the lock serving the program's other thread
// (KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK, a test-only fault boundary in
// host/src/direct/direct-kernel-instance.ts).
const fixture = new URL("./fixtures/direct-exit-holding-lock.c", import.meta.url);
let program: ReturnType<typeof compileSdkFixture>;

beforeAll(() => {
  program = compileSdkFixture(fixture, ["-pthread"]);
}, 600_000);

afterAll(() => program?.cleanup());

describe("a Worker that dies holding the kernel lock", () => {
  it("fails the machine naming the process while the kernel Worker waits for the lock", async () => {
    const previous = process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK;
    process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK = "1";
    let failure: unknown;
    let pid: number | undefined;
    try {
      await runCentralizedProgram({
        programPath: program.programPath,
        timeout: 60_000,
        onStarted: (_stdin, started) => { pid = started; },
      });
    } catch (error) {
      failure = error;
    } finally {
      if (previous === undefined) delete process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK;
      else process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK = previous;
    }
    expect(failure, "the run fails instead of completing").toBeInstanceOf(Error);
    const message = (failure as Error).message;
    expect(message).not.toMatch(/timed out|timeout/i);
    expect(message).toMatch(/the kernel lock is poisoned/);
    expect(pid).toBeDefined();
    expect(message).toContain(`process ${pid}'s Worker`);
  }, 120_000);
});
