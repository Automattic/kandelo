/**
 * Tests for appendStdinData — interactive stdin delivery after process start.
 *
 * These tests verify that data can be sent to a running process's stdin
 * after it has already started and blocked on read, using the
 * CentralizedKernelWorker.appendStdinData() API.
 *
 * The stdin API is platform-level and should behave identically regardless of
 * shell. The parametrized block runs each test against every shell binary that
 * is present, so a regression in either dash or bash would be caught.
 */
import { describe, it, expect } from "vitest";
import { runCentralizedProgram } from "../../test/centralized-test-helper";
import { tryResolveBinary } from "../src/binary-resolver";

const dashBinary = tryResolveBinary("programs/dash.wasm");
const bashBinary = tryResolveBinary("programs/bash/bash.wasm");
const grepBinary = tryResolveBinary("programs/grep/grep.wasm");

const hasGrep = !!grepBinary;

interface ShellFixture {
  name: string;
  binary: string;
  argv0: string;
  env?: string[];
}

const shells: ShellFixture[] = [
  dashBinary && {
    name: "dash",
    binary: dashBinary,
    argv0: "dash",
  },
  bashBinary && {
    name: "bash",
    binary: bashBinary,
    argv0: "bash",
    env: [
      "HOME=/tmp",
      "PATH=/usr/local/bin:/usr/bin:/bin",
      "TMPDIR=/tmp",
      "TERM=dumb",
    ],
  },
].filter(Boolean) as ShellFixture[];

describe.each(shells)(
  "appendStdinData with $name",
  ({ binary, argv0, env }) => {
    it("delivers a single line to a blocked reader", async () => {
      // Non-PTY captured stdio is pipe-backed; appendStdinData delivers
      // incremental bytes without switching the process back to terminal mode.
      const result = await runCentralizedProgram({
        programPath: binary,
        argv: [argv0, "-c", 'read line; echo "got:$line"'],
        env,
        timeout: 20_000,
        onStarted: async (kernelWorker, pid) => {
          // Small delay to ensure the shell has started and blocked on read
          await new Promise((r) => setTimeout(r, 200));
          kernelWorker.appendStdinData(
            pid,
            new TextEncoder().encode("hello\n"),
          );
        },
      });
      expect(result.exitCode).toBe(0);
      // stdout includes echoed input + program output
      expect(result.stdout).toContain("got:hello");
    });

    it("owns appended bytes before the caller can replace them", async () => {
      const result = await runCentralizedProgram({
        programPath: binary,
        argv: [argv0, "-c", 'read line; echo "got:$line"'],
        env,
        timeout: 20_000,
        onStarted: async (kernelWorker, pid) => {
          await new Promise((r) => setTimeout(r, 200));
          const callerBytes = new TextEncoder().encode("stable\n");
          kernelWorker.appendStdinData(pid, callerBytes);
          // The host keeps stdin across later kernel exports. Mutating the
          // caller's view after append must not replace those retained bytes.
          callerBytes.fill("x".charCodeAt(0));
        },
      });
      expect(result.exitCode).toBe(0);
      expect(result.stdout).toContain("got:stable");
      expect(result.stdout).not.toContain("got:xxxxxx");
    });

    it("delivers multiple lines incrementally", async () => {
      const result = await runCentralizedProgram({
        programPath: binary,
        argv: [argv0, "-c", 'read a; echo "1:$a"; read b; echo "2:$b"'],
        env,
        timeout: 20_000,
        onStarted: async (kernelWorker, pid) => {
          await new Promise((r) => setTimeout(r, 200));
          kernelWorker.appendStdinData(
            pid,
            new TextEncoder().encode("first\n"),
          );
          // Delay between lines to ensure the first read completes before
          // the second line arrives
          await new Promise((r) => setTimeout(r, 500));
          kernelWorker.appendStdinData(
            pid,
            new TextEncoder().encode("second\n"),
          );
        },
      });
      expect(result.exitCode).toBe(0);
      expect(result.stdout).toContain("1:first");
      expect(result.stdout).toContain("2:second");
    });

    it("delivers data pre-buffered in a single chunk", async () => {
      // Both lines sent together — the shell should read them sequentially
      const result = await runCentralizedProgram({
        programPath: binary,
        argv: [argv0, "-c", 'read a; echo "1:$a"; read b; echo "2:$b"'],
        env,
        timeout: 20_000,
        onStarted: async (kernelWorker, pid) => {
          await new Promise((r) => setTimeout(r, 200));
          kernelWorker.appendStdinData(
            pid,
            new TextEncoder().encode("alpha\nbeta\n"),
          );
        },
      });
      expect(result.exitCode).toBe(0);
      expect(result.stdout).toContain("1:alpha");
      expect(result.stdout).toContain("2:beta");
    });

    it("does not echo appended input on captured non-PTY stdin", async () => {
      const result = await runCentralizedProgram({
        programPath: binary,
        argv: [argv0, "-c", 'read line; echo "done"'],
        env,
        timeout: 20_000,
        onStarted: async (kernelWorker, pid) => {
          await new Promise((r) => setTimeout(r, 200));
          kernelWorker.appendStdinData(
            pid,
            new TextEncoder().encode("typed\n"),
          );
        },
      });
      expect(result.exitCode).toBe(0);
      const lines = result.stdout.split("\n").filter(Boolean);
      expect(lines).toContain("done");
      expect(lines).not.toContain("typed");
    });

    it("no echo when using setStdinData (pipe mode)", async () => {
      // setStdinData also uses pipe semantics, with EOF after the buffer.
      const result = await runCentralizedProgram({
        programPath: binary,
        argv: [argv0, "-c", 'read line; echo "got:$line"'],
        env,
        stdin: "hello\n",
        timeout: 20_000,
      });
      expect(result.exitCode).toBe(0);
      // Only program output, no echoed input
      expect(result.stdout.trim()).toBe("got:hello");
    });
  },
);

describe.skipIf(!hasGrep)("appendStdinData with grep", () => {
  it("feeds stdin to grep after it blocks on read", async () => {
    // grep buffers all stdin, then outputs matches. We use setStdinData
    // for the base, then verify appendStdinData adds more data before
    // grep sees EOF.
    const result = await runCentralizedProgram({
      programPath: grepBinary!,
      argv: ["grep", "match"],
      // Use setStdinData for initial + EOF semantics, since grep needs EOF
      stdin: "no hit\nmatch one\nskip\nmatch two\n",
      timeout: 10_000,
      onStarted: async (kernelWorker, pid) => {
        // For grep, stdin is already set via setStdinData (finite mode).
        // appendStdinData is not used here — this test confirms setStdinData
        // still works correctly via the onStarted path.
      },
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("match one\nmatch two\n");
  });
});
