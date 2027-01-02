/**
 * /proc/<pid>/task lists a process's threads, each with its own name, state
 * and signal mask, and a thread can be named from another one, which libc does
 * through its `comm`. (`TaskFile` in crates/runtime-core/src/procfs.rs.)
 */
import { expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

it("shows and names the threads of a process", async () => {
  const fixture = compileSdkFixture(new URL("./fixtures/proc-task.c", import.meta.url), []);
  try {
    const { stdout, stderr, exitCode } = await runCentralizedProgram({
      programPath: fixture.programPath,
      argv: ["proc-task"],
      timeout: 20_000,
      useDefaultRootfs: false,
    });
    expect(stderr).toBe("");
    expect(stdout.split("\n").sort()).toEqual([
      "thread-self is the thread",
      "running: 2 threads, 2 known",
      "set 0",
      "get 0 'a worker'",
      "leader 'proc-task'",
      "Name:\ta worker",
      "State:\tS (sleeping)",
      "Threads:\t2",
      "SigBlk:\t0000000000000200",
      "joined: 1 threads, 1 known",
      "",
    ].sort());
    expect(exitCode).toBe(0);
  } finally {
    fixture.cleanup();
  }
}, 90_000);
