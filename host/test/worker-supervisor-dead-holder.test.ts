import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";

// The kernel Worker takes the kernel lock blocking. When a process Worker
// holding the lock ends while the kernel Worker sleeps waiting for it, the
// Worker supervisor (host/src/supervisor/supervisor.ts), which owns the Worker
// and never takes the lock, sees the exit, poisons the lock for that
// Worker, and the kernel Worker's wait ends in a trap: the computer fails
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
  it("fails the computer naming the process while the kernel Worker waits for the lock", async () => {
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

  // A grouped Worker is created before its launch names its kernel lock
  // owner, which reaches the supervisor in a message of its own (`attach`).
  // Without it this computer hangs, so the run is bounded here.
  it("fails the computer for a program in a shared-memory group too", async () => {
    const grouped = compileSdkFixture(fixture, ["-pthread"], { forkInstrument: true });
    const previous = process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK;
    process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK = "1";
    let host: NodeComputer | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const path = `${grouped.programPath}.grouped.wasm`;
      execFileSync(fileURLToPath(new URL("../../sdk/bin/wasm32-kandelo-shared-memory", import.meta.url)),
        [grouped.programPath, "-o", path], { stdio: "pipe" });
      const image = KandeloImageFs.create();
      image.mkdir("/tmp", 0o1777);
      const rootfsImage = await image.saveImage();
      image.reset();
      host = new NodeComputer({ maxProgramMemoryBytes: 128 * 1024 * 1024 }, { kernelMaxPages: 1024, memoryGroups: TEST_MEMORY_GROUPS });
      await host.start({ from: rootfsImage });
      let pid: number | undefined;
      const outcome = await Promise.race([
        internals(host).spawn(Uint8Array.from(readFileSync(path)).buffer, ["direct-exit-holding-lock"], {
          memoryGroup: memoryGroupOfPages(2048, { maximumProcesses: 1, maximumTasks: 4 }),
          stdin: new Uint8Array(),
        }).then(({ pid: started, exit }) => { pid = started; return exit; }).then((status) => `exited ${status}`, (error: Error) => error.message),
        new Promise<string>((resolve) => { timer = setTimeout(() => resolve("the computer hung"), 60_000); }),
      ]);
      expect(pid).toBeDefined();
      expect(outcome).toContain(`process ${pid}'s Worker`);
      expect(outcome).toMatch(/the kernel lock is poisoned/);
    } finally {
      clearTimeout(timer);
      if (previous === undefined) delete process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK;
      else process.env.KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK = previous;
      await host?.destroy().catch(() => {});
      grouped.cleanup();
    }
  }, 180_000);
});
