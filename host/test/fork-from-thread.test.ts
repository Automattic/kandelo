/**
 * Tests fork() called from a pthread_create'd worker thread.
 *
 * The host runtime must (a) drive the wpk_fork state machine from the
 * thread worker so the save buffer contains the thread's frames +
 * saved __tls_base/__stack_pointer; (b) route the child Worker into
 * the thread function via `forkChildThreadFnPtr` so the rewind
 * actually reaches the fork() call site (`_start` isn't in the
 * thread's fork-path call chain); and (c) preserve that entry root and buffer
 * when the child forks again before exec.
 *
 * Without those, the child rewinds zero __tls_base/__stack_pointer
 * and crashes on its first shadow-stack frame — and the parent's
 * `waitpid` then deadlocks because the host never tells the kernel
 * the child died (see PR #465 for the orthogonal crash-reap fix).
 */
import { describe, it, expect } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { tryResolveBinary } from "../src/shared/binary-resolver";

const forkFromThreadBinary = tryResolveBinary("programs/fork-from-thread.wasm");
const hasFork = !!forkFromThreadBinary;
const concurrentForkBinary = tryResolveBinary(
  "programs/fork-from-concurrent-threads.wasm",
);
const hasConcurrentFork = !!concurrentForkBinary;
const busyThreadsBinary = tryResolveBinary("programs/fork-while-threads-run.wasm");
const cloneAndForkBinary = tryResolveBinary("programs/clone-and-fork.wasm");

describe("fork-from-non-main-thread", () => {
  it.skipIf(!hasFork)(
    "a pthread fork child can fork again from its inherited continuation",
    async () => {
      const result = await runCentralizedProgram({
        programPath: forkFromThreadBinary!,
        argv: ["fork-from-thread"],
        timeout: 15_000,
        // This fixture exercises worker/continuation ownership only and never
        // touches the VFS. Keep the pthread fork proof independent of the
        // separately versioned rootfs package rebuild.
        useDefaultRootfs: false,
      });

      expect(result.exitCode, `stderr=${result.stderr}\nstdout=${result.stdout}`).toBe(0);

      // Parent thread reached the fork-callable code path.
      expect(result.stdout).toContain("THREAD_STARTED");
      expect(result.stdout).toContain("PRE_FORK_THREAD");

      // Parent thread received a positive child pid.
      expect(result.stdout).toMatch(/PARENT_THREAD: child=\d+/);

      // Child resumed inside the thread function, took the pid==0 branch,
      // ran the post-fork code, and exited cleanly. This is the load-bearing
      // expectation: without correct fork-from-thread, the child traps in
      // _start before any thread code runs.
      expect(result.stdout).toContain("GRANDCHILD_THREAD: ok");
      expect(result.stdout).toMatch(/CHILD_THREAD: grandchild=\d+/);

      // Final PASS line — main thread joined the worker and waitpid()'d
      // the child to a normal exit.
      expect(result.stdout).toContain("PASS");
    },
    20_000,
  );

  it.skipIf(!hasConcurrentFork)(
    "concurrent pthread forks keep their continuation frames isolated",
    async () => {
      const result = await runCentralizedProgram({
        programPath: concurrentForkBinary!,
        argv: ["fork-from-concurrent-threads"],
        timeout: 60_000,
        useDefaultRootfs: false,
      });

      expect(result.exitCode, `stderr=${result.stderr}\nstdout=${result.stdout}`).toBe(0);
      expect(result.stdout).toContain("PASS: 16 concurrent fork pairs");
    },
    70_000,
  );

  it.skipIf(!busyThreadsBinary)("a child can use libc whatever the parent's other threads did", async () => {
    const result = await runCentralizedProgram({ programPath: busyThreadsBinary!, argv: ["fork-while-threads-run"], timeout: 60_000, useDefaultRootfs: false });
    expect(result.stdout).toBe("PASS\n");
    expect(result.exitCode, result.stderr).toBe(0);
  }, 70_000);

  it.skipIf(!cloneAndForkBinary)("a program with clone() can fork, too", async () => {
    const result = await runCentralizedProgram({ programPath: cloneAndForkBinary!, argv: ["clone-and-fork"], timeout: 15_000, useDefaultRootfs: false });
    expect(result.stdout).toBe("PASS\n");
    expect(result.exitCode).toBe(0);
  }, 20_000);
});
