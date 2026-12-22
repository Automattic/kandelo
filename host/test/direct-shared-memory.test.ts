import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// A process with anonymous MAP_SHARED memory runs calls in its own Worker,
// which publishes and imports that memory itself (docs/in-thread-kernel.md).
// The fixture's two processes learn of each other's stores only through such
// calls. apps/browser-demos/test/direct-shared-memory.spec.ts runs it in
// browsers.
let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(new URL("./fixtures/direct-shared-memory.c", import.meta.url), [], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

describe("anonymous shared memory between processes", () => {
  it.each([true, false])("stays coherent with direct syscalls %s", async directSyscalls => {
    const result = await runCentralizedProgram({
      programPath: program.programPath, directSyscalls, captureDirectSyscallCounts: true, timeout: 60_000,
    });
    const context = JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics });
    expect(result.stderr, context).toBe("");
    expect(result.stdout, context).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    const counted = (nr: number) => result.directSyscallCounts?.find(count => count.nr === nr)?.direct ?? 0;
    for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write, ABI_SYSCALLS.Flock, ABI_SYSCALLS.Fcntl]) {
      const direct = counted(nr);
      if (directSyscalls) expect(direct, `syscall ${nr}: ${JSON.stringify(result.directSyscallCounts)}`).toBeGreaterThan(500);
      else expect(direct, `syscall ${nr}`).toBe(0);
    }
    const sleeps = counted(ABI_SYSCALLS.Nanosleep) + counted(ABI_SYSCALLS.ClockNanosleep);
    if (directSyscalls) expect(sleeps, JSON.stringify(result.directSyscallCounts)).toBeGreaterThan(0);
    else expect(sleeps).toBe(0);
    for (const nr of [ABI_SYSCALLS.Poll, ABI_SYSCALLS.EpollPwait, ABI_SYSCALLS.Recvfrom]) {
      if (directSyscalls) expect(counted(nr), `syscall ${nr}: ${JSON.stringify(result.directSyscallCounts)}`).toBeGreaterThan(0);
      else expect(counted(nr), `syscall ${nr}`).toBe(0);
    }
  }, 120_000);
});
