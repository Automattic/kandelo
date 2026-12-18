import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { ABI_SYSCALLS } from "../src/generated/abi";
import type { DirectSyscallCount } from "../src/kernel-protocol-shared";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { directEntryKernel } from "./support/direct-entry-kernel";

// A program built with `--kandelo-direct-syscalls` offers each eligible
// syscall to the in-thread kernel (docs/in-thread-kernel.md) before the
// channel. This runs one through the normal SDK, libc glue, Node host and a
// direct-entry kernel, and checks the kernel's own counters: the calls the
// program makes ran in its Worker, and the results are the ones the channel
// path gives. On an ordinary kernel the same program must run unchanged.
// apps/browser-demos/test/direct-syscall-glue.spec.ts runs it in browsers.
const probe = new URL("./fixtures/direct-syscall-probe.c", import.meta.url);
const threadsProbe = new URL("./fixtures/direct-syscall-threads.c", import.meta.url);
const cputimeProbe = new URL("./fixtures/direct-syscall-cputime.c", import.meta.url);

let directKernel: Uint8Array;
let direct: ReturnType<typeof compileSdkFixture>;
let plain: ReturnType<typeof compileSdkFixture>;
let threads: ReturnType<typeof compileSdkFixture>;
let cputime: ReturnType<typeof compileSdkFixture>;
let execWhileThreadRuns: ReturnType<typeof compileSdkFixture>;
let execChild: ReturnType<typeof compileSdkFixture>;

function counted(counts: DirectSyscallCount[] | null | undefined, nr: number): DirectSyscallCount {
  return counts?.find(count => count.nr === nr) ?? { nr, direct: 0, fallback: 0 };
}

beforeAll(() => {
  directKernel = directEntryKernel();
  direct = compileSdkFixture(probe, ["--kandelo-direct-syscalls"]);
  plain = compileSdkFixture(probe);
  threads = compileSdkFixture(threadsProbe, ["-pthread", "--kandelo-direct-syscalls"]);
  cputime = compileSdkFixture(cputimeProbe, ["-pthread", "--kandelo-direct-syscalls"]);
  const program = (name: string) => compileSdkFixture(
    new URL(`../../programs/${name}.c`, import.meta.url),
    ["-pthread", "--kandelo-direct-syscalls"],
    { forkInstrument: true },
  );
  execWhileThreadRuns = program("exec-while-thread-runs");
  execChild = program("exec-child");
}, 600_000);

afterAll(() => {
  direct?.cleanup();
  plain?.cleanup();
  threads?.cleanup();
  cputime?.cleanup();
  execWhileThreadRuns?.cleanup();
  execChild?.cleanup();
});

describe("libc's direct syscall glue", () => {
  it("imports the direct entry only when built with --kandelo-direct-syscalls", () => {
    const imports = (path: string) => WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(path)))
      .filter(entry => entry.module === "kernel" && entry.name === "kernel_direct_syscall");
    expect(imports(direct.programPath)).toHaveLength(1);
    expect(imports(plain.programPath)).toHaveLength(0);
  });

  it("runs eligible syscalls in the process Worker on a direct-entry kernel", async () => {
    const result = await runCentralizedProgram({
      programPath: direct.programPath,
      kernelWasmBytes: directKernel,
      captureDirectSyscallCounts: true,
    });
    expect(result.stderr).toBe("");
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics })).toBe("ok\n");
    expect(result.exitCode).toBe(0);

    const counts = result.directSyscallCounts;
    expect(counts, "a direct-entry kernel reports its counters").not.toBeNull();
    // Every syscall the probe repeats ran directly, and none fell back.
    expect(counted(counts, ABI_SYSCALLS.Getpid)).toMatchObject({ fallback: 0 });
    expect(counted(counts, ABI_SYSCALLS.Getpid).direct).toBeGreaterThanOrEqual(101);
    for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
      expect(counted(counts, nr).direct, `syscall ${nr}`).toBeGreaterThanOrEqual(50);
    }
    // A tmpfs file's open, lseek (musl's _llseek on wasm32), fstat and close
    // run directly too.
    for (const nr of [ABI_SYSCALLS.Open, ABI_SYSCALLS.Llseek, ABI_SYSCALLS.Fstat, ABI_SYSCALLS.Close]) {
      expect(counted(counts, nr), `syscall ${nr}`).toMatchObject({ fallback: 0 });
      expect(counted(counts, nr).direct, `syscall ${nr}`).toBeGreaterThanOrEqual(1);
    }
    // Nothing outside the offered list reached the direct entry.
    expect(counted(counts, ABI_SYSCALLS.Pipe)).toEqual({ nr: ABI_SYSCALLS.Pipe, direct: 0, fallback: 0 });
  });

  it("puts direct calls in the kernel's syscall trace beside channel calls", async () => {
    const result = await runCentralizedProgram({
      programPath: direct.programPath,
      kernelWasmBytes: directKernel,
      captureDirectSyscallCounts: true,
      captureSyscallTrace: true,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
    const trace = result.syscallTrace ?? [];
    const exit = trace.find(event => event.nr === ABI_SYSCALLS.ExitGroup);
    expect(exit, "the program's exit_group, a channel call, is traced").toBeDefined();
    const mine = trace.filter(event => event.pid === exit!.pid);
    // Every getpid ran directly, and each appears in the trace once.
    const getpid = counted(result.directSyscallCounts, ABI_SYSCALLS.Getpid);
    expect(getpid.direct).toBeGreaterThanOrEqual(101);
    expect(mine.filter(event => event.nr === ABI_SYSCALLS.Getpid)).toHaveLength(getpid.direct);
    // The kernel decodes direct calls' guest pointers as it does channel calls'.
    const decoded = mine.map(event => event.decoded ?? "");
    expect(decoded).toContainEqual(expect.stringMatching(/open\("\/tmp\/direct-probe"/));
    expect(decoded).toContainEqual(expect.stringMatching(/write\(\d+, 4, "ping"\)/));
    // pipe is not offered to the direct entry; it reaches the trace through the channel.
    expect(mine.some(event => event.nr === ABI_SYSCALLS.Pipe || event.nr === ABI_SYSCALLS.Pipe2)).toBe(true);
    // Records are in the order the calls ran.
    for (let i = 1; i < mine.length; i++) expect(mine[i].t).toBeGreaterThanOrEqual(mine[i - 1].t);
  });

  it("keeps every call on the channel while the syscall log is on", async () => {
    // KERNEL_SYSCALL_LOG makes the Node kernel Worker log each channel call;
    // a direct call would be missing from that log.
    const previous = process.env.KERNEL_SYSCALL_LOG;
    process.env.KERNEL_SYSCALL_LOG = "1";
    try {
      const result = await runCentralizedProgram({
        programPath: direct.programPath,
        kernelWasmBytes: directKernel,
        captureDirectSyscallCounts: true,
      });
      expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr.slice(-2000) })).toBe("ok\n");
      expect(result.exitCode).toBe(0);
      expect((result.directSyscallCounts ?? []).filter(count => count.direct > 0)).toEqual([]);
    } finally {
      if (previous === undefined) delete process.env.KERNEL_SYSCALL_LOG;
      else process.env.KERNEL_SYSCALL_LOG = previous;
    }
  });

  it("runs the same program unchanged on an ordinary kernel", async () => {
    const result = await runCentralizedProgram({
      programPath: direct.programPath,
      captureDirectSyscallCounts: true,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    expect(result.directSyscallCounts).toBeNull();
  });

  it("leaves a program without the glue on the channel path", async () => {
    const result = await runCentralizedProgram({
      programPath: plain.programPath,
      kernelWasmBytes: directKernel,
      captureDirectSyscallCounts: true,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    expect(result.directSyscallCounts ?? []).toEqual([]);
  });

  it("runs pthread Workers' eligible syscalls in their own kernel instances", async () => {
    const result = await runCentralizedProgram({
      programPath: threads.programPath,
      kernelWasmBytes: directKernel,
      captureDirectSyscallCounts: true,
      timeout: 60_000,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    const counts = result.directSyscallCounts;
    // The main thread calls getpid once; four threads call it 1000 times.
    expect(counted(counts, ABI_SYSCALLS.Getpid)).toMatchObject({ fallback: 0 });
    expect(counted(counts, ABI_SYSCALLS.Getpid).direct).toBeGreaterThanOrEqual(4001);
    // 200 round trips, each a read and a write on both sides.
    for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
      expect(counted(counts, nr).direct, `syscall ${nr}`).toBeGreaterThanOrEqual(400);
    }
    // The condition-variable handoff waits on and wakes a futex in every
    // round; the timed wait and the cancelled wait add more. All of them,
    // waits included, run directly.
    expect(counted(counts, ABI_SYSCALLS.Futex), JSON.stringify(counts)).toMatchObject({ fallback: 0 });
    expect(counted(counts, ABI_SYSCALLS.Futex).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(400);
  });

  it("runs the threaded program unchanged on an ordinary kernel", async () => {
    const result = await runCentralizedProgram({ programPath: threads.programPath, timeout: 60_000 });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
  });

  // A thread asleep in a direct read uses no CPU time, as on the channel,
  // where a parked call counts as neither user nor system time.
  for (const kind of ["direct-entry", "ordinary"] as const) {
    it(`leaves a blocking read out of the thread's CPU time on a ${kind} kernel`, async () => {
      const result = await runCentralizedProgram({
        programPath: cputime.programPath,
        ...(kind === "direct-entry" ? { kernelWasmBytes: directKernel } : {}),
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      expect(result.exitCode, JSON.stringify({ stdout: result.stdout, stderr: result.stderr })).toBe(0);
      const [, blocked, cpu] = /blocked_ms (\d+) cpu_ms (\d+)/.exec(result.stdout) ?? [];
      expect(Number(blocked), result.stdout).toBeGreaterThanOrEqual(300);
      expect(Number(cpu), result.stdout).toBeLessThan(100);
      if (kind === "direct-entry") {
        expect(counted(result.directSyscallCounts, ABI_SYSCALLS.Read).direct, "the read ran directly").toBeGreaterThanOrEqual(1);
      }
    });
  }

  // exec-while-thread-runs.test.ts with every thread making direct calls: a
  // thread of the image exec replaced must still reach the channel, where
  // the retirement marker ends it, instead of being answered directly.
  it("retires a pthread of an image exec replaced at its next direct call", async () => {
    const result = await runCentralizedProgram({
      programPath: execWhileThreadRuns.programPath,
      argv: ["exec-while-thread-runs"],
      execPrograms: new Map([["/bin/exec-child", execChild.programPath]]),
      useDefaultRootfs: false,
      timeout: 60_000,
      kernelWasmBytes: directKernel,
    });
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(Number(/slowest_ms=(\d+)/.exec(result.stdout)?.[1])).toBeLessThan(2_500);
  }, 90_000);
});
