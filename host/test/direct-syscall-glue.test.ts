import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { ABI_SYSCALLS } from "../src/generated/abi";
import {
  SYSCALL_SUBMIT2_IMPORT,
  SYSCALL_SUBMIT2_MODULE,
  SYSCALL_SUBMIT_MODULE,
} from "../src/generated/program-extensions";
import type { DirectSyscallCount } from "../src/owner/process-answers";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// Every SDK program hands its requests to `kandelo.syscall-submit.v2`, and the
// host's submit module offers each eligible syscall to the Worker's in-thread
// kernel (docs/in-thread-kernel.md) before the channel. This runs a program
// through the normal SDK, libc glue, Node host and shipped kernel, and checks
// the kernel's own counters: the calls the program makes ran in its Worker,
// and the results are the ones the channel path gives. With the host's
// `directSyscalls: false` the same program runs unchanged on the channel.
// apps/browser-demos/test/direct-syscall-glue.spec.ts runs it in browsers.
const probe = new URL("./fixtures/direct-syscall-probe.c", import.meta.url);
const threadsProbe = new URL("./fixtures/direct-syscall-threads.c", import.meta.url);
const cputimeProbe = new URL("./fixtures/direct-syscall-cputime.c", import.meta.url);
const yieldProbe = new URL("./fixtures/direct-syscall-yield.c", import.meta.url);
const sysvProbe = new URL("./fixtures/direct-syscall-sysv.c", import.meta.url);
const locksProbe = new URL("./fixtures/direct-syscall-locks.c", import.meta.url);
const sleepProbe = new URL("./fixtures/direct-syscall-sleep.c", import.meta.url);
const streamProbe = new URL("./fixtures/direct-syscall-stream.c", import.meta.url);
const eventfdProbe = new URL("./fixtures/direct-syscall-eventfd.c", import.meta.url);
const pollProbe = new URL("./fixtures/direct-syscall-poll.c", import.meta.url);
const acceptProbe = new URL("./fixtures/direct-syscall-accept.c", import.meta.url);
const badAddressProbe = new URL("./fixtures/direct-syscall-bad-address.c", import.meta.url);
const setupProbe = new URL("./fixtures/direct-syscall-setup.c", import.meta.url);

let direct: ReturnType<typeof compileSdkFixture>;
let threads: ReturnType<typeof compileSdkFixture>;
let cputime: ReturnType<typeof compileSdkFixture>;
let yields: ReturnType<typeof compileSdkFixture>;
let locks: ReturnType<typeof compileSdkFixture>;
let sleeps: ReturnType<typeof compileSdkFixture>;
let sysv: ReturnType<typeof compileSdkFixture>;
let streams: ReturnType<typeof compileSdkFixture>;
let eventfds: ReturnType<typeof compileSdkFixture>;
let polls: ReturnType<typeof compileSdkFixture>;
let accepts: ReturnType<typeof compileSdkFixture>;
let badAddresses: ReturnType<typeof compileSdkFixture>;
let setups: ReturnType<typeof compileSdkFixture>;
let execWhileThreadRuns: ReturnType<typeof compileSdkFixture>;
let execChild: ReturnType<typeof compileSdkFixture>;

function counted(counts: DirectSyscallCount[] | null | undefined, nr: number): DirectSyscallCount {
  return counts?.find(count => count.nr === nr) ?? { nr, direct: 0, fallback: 0 };
}

/**
 * The probes kill a process whose thread is asleep in one such call. If its
 * parent has already collected it when the thread wakes, that call falls back
 * too, to the channel where the host ends the thread.
 */
function expectFallbacks(counts: Parameters<typeof counted>[0], nr: number, expected: number, context: string): void {
  const { fallback } = counted(counts, nr);
  expect([expected, expected + 1], `syscall ${nr}: ${context}`).toContain(fallback);
}

beforeAll(() => {
  direct = compileSdkFixture(probe);
  threads = compileSdkFixture(threadsProbe, ["-pthread"]);
  cputime = compileSdkFixture(cputimeProbe, ["-pthread"]);
  yields = compileSdkFixture(yieldProbe, ["-pthread"]);
  locks = compileSdkFixture(locksProbe, ["-pthread"]);
  sleeps = compileSdkFixture(sleepProbe, ["-pthread"], { forkInstrument: true });
  sysv = compileSdkFixture(sysvProbe, [], { forkInstrument: true });
  streams = compileSdkFixture(streamProbe, ["-pthread"], { forkInstrument: true });
  eventfds = compileSdkFixture(eventfdProbe, ["-pthread"], { forkInstrument: true });
  polls = compileSdkFixture(pollProbe, ["-pthread"], { forkInstrument: true });
  accepts = compileSdkFixture(acceptProbe, ["-pthread"], { forkInstrument: true });
  badAddresses = compileSdkFixture(badAddressProbe);
  setups = compileSdkFixture(setupProbe, ["-pthread"], { forkInstrument: true });
  const program = (name: string) => compileSdkFixture(
    new URL(`../../programs/${name}.c`, import.meta.url),
    ["-pthread"],
    { forkInstrument: true },
  );
  execWhileThreadRuns = program("exec-while-thread-runs");
  execChild = program("exec-child");
}, 600_000);

afterAll(() => {
  direct?.cleanup();
  threads?.cleanup();
  cputime?.cleanup();
  yields?.cleanup();
  badAddresses?.cleanup();
  locks?.cleanup();
  sleeps?.cleanup();
  sysv?.cleanup();
  streams?.cleanup();
  eventfds?.cleanup();
  polls?.cleanup();
  accepts?.cleanup();
  setups?.cleanup();
  execWhileThreadRuns?.cleanup();
  execChild?.cleanup();
});

describe("the in-thread kernel behind kandelo.syscall-submit.v2", () => {
  it("leaves the transport to the host: the program imports submit, not the kernel entry", () => {
    const imports = WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(direct.programPath)));
    expect(imports.filter(entry => entry.module === SYSCALL_SUBMIT2_MODULE))
      .toEqual([{ module: SYSCALL_SUBMIT2_MODULE, name: SYSCALL_SUBMIT2_IMPORT, kind: "function" }]);
    expect(imports.filter(entry => entry.module === SYSCALL_SUBMIT_MODULE)).toEqual([]);
    expect(imports.filter(entry => entry.module === "kernel"
      && (entry.name === "kernel_direct_syscall" || entry.name === "kernel_heap_safepoint"))).toEqual([]);
  });

  it("runs eligible syscalls in the process Worker", async () => {
    const result = await runCentralizedProgram({
      programPath: direct.programPath,
      captureDirectSyscallCounts: true,
    });
    expect(result.stderr).toBe("");
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics })).toBe("ok\n");
    expect(result.exitCode).toBe(0);

    const counts = result.directSyscallCounts;
    expect(counts, "the kernel reports its counters").not.toBeNull();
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
    // sigprocmask runs directly while no signal is pending, and the calls
    // with a pending SIGUSR1 go to the channel, which delivers it.
    const sigprocmask = counted(counts, ABI_SYSCALLS.Sigprocmask);
    expect(sigprocmask.direct, JSON.stringify(sigprocmask)).toBeGreaterThanOrEqual(102);
    expect(sigprocmask.fallback, JSON.stringify(sigprocmask)).toBeGreaterThanOrEqual(1);
    // Nothing outside the offered list reached the direct entry.
    expect(counted(counts, ABI_SYSCALLS.ExitGroup)).toEqual({ nr: ABI_SYSCALLS.ExitGroup, direct: 0, fallback: 0 });
  });

  for (const directSyscalls of [true, false]) {
    it(`keeps an attached SysV segment coherent with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
      const result = await runCentralizedProgram({
        programPath: sysv.programPath, captureDirectSyscallCounts: true, directSyscalls,
      });
      expect(result, JSON.stringify(result)).toMatchObject({ exitCode: 0, stdout: "ok\n", stderr: "" });
      // While attached, the pipe turns take the channel, where the kernel
      // Worker makes the processes' copies of the segment agree.
      expect(counted(result.directSyscallCounts, ABI_SYSCALLS.Read).direct).toBe(0);
      if (directSyscalls) expect(counted(result.directSyscallCounts, ABI_SYSCALLS.Getpid).direct).toBeGreaterThanOrEqual(100);
    });
  }

  it.each([true, false])("answers EFAULT to an address outside of the memory, direct syscalls %s", async (directSyscalls) => {
    const result = await runCentralizedProgram({ programPath: badAddresses.programPath, directSyscalls });
    expect(result, JSON.stringify(result)).toMatchObject({ exitCode: 0, stdout: "ok\n", stderr: "" });
  });

  it("puts direct calls in the kernel's syscall trace beside channel calls", async () => {
    const result = await runCentralizedProgram({
      programPath: direct.programPath,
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

  it("runs the same program unchanged with direct syscalls off", async () => {
    const result = await runCentralizedProgram({
      programPath: direct.programPath,
      directSyscalls: false,
      captureDirectSyscallCounts: true,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    // No Worker attached, so the kernel ran nothing directly.
    expect((result.directSyscallCounts ?? []).filter(count => count.direct > 0)).toEqual([]);
  });

  it("runs pthread Workers' eligible syscalls in their own kernel instances", async () => {
    const result = await runCentralizedProgram({
      programPath: threads.programPath,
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

  it("runs the threaded program unchanged with direct syscalls off", async () => {
    const result = await runCentralizedProgram({
      programPath: threads.programPath,
      directSyscalls: false,
      captureDirectSyscallCounts: true,
      timeout: 60_000,
    });
    expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr })).toBe("ok\n");
    expect(result.exitCode).toBe(0);
    expect((result.directSyscallCounts ?? []).filter(count => count.direct > 0)).toEqual([]);
  });

  // A thread asleep in a direct read uses no CPU time, as on the channel,
  // where a parked call counts as neither user nor system time.
  for (const directSyscalls of [true, false]) {
    it(`leaves a blocking read out of the thread's CPU time with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
      const result = await runCentralizedProgram({
        programPath: cputime.programPath,
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      expect(result.exitCode, JSON.stringify({ stdout: result.stdout, stderr: result.stderr })).toBe(0);
      const [, blocked, cpu] = /blocked_ms (\d+) cpu_ms (\d+)/.exec(result.stdout) ?? [];
      expect(Number(blocked), result.stdout).toBeGreaterThanOrEqual(300);
      expect(Number(cpu), result.stdout).toBeLessThan(100);
      if (directSyscalls) {
        expect(counted(result.directSyscallCounts, ABI_SYSCALLS.Read).direct, "the read ran directly").toBeGreaterThanOrEqual(1);
      }
    });
  }

  // sched_yield runs directly, a caught signal still reaches a thread that
  // only yields, and threads spinning on sched_yield leave the kernel lock to
  // the kernel Worker's channel calls (getrlimit).
  for (const directSyscalls of [true, false]) {
    it(`runs sched_yield ${directSyscalls ? "in the Worker" : "on the channel"} with signals and spinning threads`, async () => {
      const result = await runCentralizedProgram({
        programPath: yields.programPath,
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stdout: result.stdout, stderr: result.stderr, diagnostics: result.hostDiagnostics });
      expect(result.exitCode, context).toBe(0);
      expect(result.stdout, context).toMatch(/^ok\nyield_us [\d.]+\nspun_ms \d+\n$/);
      expect(result.stderr).toBe("");
      const yieldCount = counted(result.directSyscallCounts, ABI_SYSCALLS.SchedYield);
      if (directSyscalls) {
        expect(yieldCount, JSON.stringify(result.directSyscallCounts)).toMatchObject({ fallback: 0 });
        expect(yieldCount.direct).toBeGreaterThanOrEqual(1001);
        // getrlimit is not offered to the direct entry; the kernel Worker ran it.
        expect(counted(result.directSyscallCounts, ABI_SYSCALLS.Prlimit64).direct).toBe(0);
      } else {
        expect(yieldCount.direct).toBe(0);
      }
    });
  }

  // A thread that never leaves the direct path must still end with its
  // process, whether main returns or a signal's default action ends it.
  for (const how of ["exit", "kill"] as const) {
    it(`ends a process whose thread spins on sched_yield when ${how === "exit" ? "main returns" : "SIGTERM's default action runs"}`, async () => {
      const result = await runCentralizedProgram({
        programPath: yields.programPath,
        argv: ["direct-syscall-yield", how],
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stdout: result.stdout, stderr: result.stderr, diagnostics: result.hostDiagnostics });
      expect(result.exitCode, context).toBe(how === "exit" ? 0 : 128 + 15);
      expect(counted(result.directSyscallCounts, ABI_SYSCALLS.SchedYield).direct, context).toBeGreaterThanOrEqual(1);
    });
  }

  // Record, OFD and flock(2) locks (host/test/fixtures/direct-syscall-locks.c)
  // run in the Worker on a tmpfs file, and all but the waits on a rootfs file:
  // those that succeed or
  // conflict at once, a SEEK_END range, a blocking request that sleeps in
  // the thread until another description's lock is released, and one a
  // signal interrupts, which must release its descriptor binding (the
  // probe's next blocking read on the same thread would fail with EBUSY
  // otherwise). The probe also locks its directory and a memfd.
  const lockCalls = { fcntl: 22, flock: 10 };
  const expectDirectExcept = (waits: number, counts: DirectSyscallCount[] | null | undefined) => {
    expect(counted(counts, ABI_SYSCALLS.Fcntl), JSON.stringify(counts)).toMatchObject({ fallback: waits });
    expect(counted(counts, ABI_SYSCALLS.Fcntl).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(lockCalls.fcntl - waits);
    expect(counted(counts, ABI_SYSCALLS.Flock), JSON.stringify(counts)).toMatchObject({ fallback: 0 });
    expect(counted(counts, ABI_SYSCALLS.Flock).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(lockCalls.flock);
  };
  for (const [place, directory] of [["a tmpfs", "/tmp"], ["a rootfs", "/"]] as const) {
    for (const directSyscalls of place === "a tmpfs" ? [true, false] : [true]) {
      it(`runs advisory locks on ${place} file with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
        const result = await runCentralizedProgram({
          programPath: locks.programPath,
          argv: ["direct-syscall-locks", directory],
          directSyscalls,
          captureDirectSyscallCounts: true,
          timeout: 60_000,
        });
        expect(result.stderr).toBe("");
        expect(result.stdout, JSON.stringify({ exitCode: result.exitCode, diagnostics: result.hostDiagnostics })).toBe("ok\n");
        expect(result.exitCode).toBe(0);
        const counts = result.directSyscallCounts;
        if (directSyscalls) {
          // The two waits on a rootfs file could end in the last close of a
          // deleted file, whose blocks can be listed in the image.
          expectDirectExcept(place === "a rootfs" ? 2 : 0, counts);
        } else {
          expect((counts ?? []).filter(count => count.direct > 0)).toEqual([]);
        }
      });
    }
  }

  // On a host directory the lock table is still the kernel's, so the same
  // calls run in the Worker, except a blocking request that conflicts: the
  // kernel Worker opened the file, to create it, and the wait could end in
  // the file's last close. The two waits take the channel.
  it("runs advisory locks on a host-directory file in the Worker", async () => {
    const hostPath = mkdtempSync(join(tmpdir(), "kandelo-direct-locks-"));
    const fs = KandeloImageFs.create();
    fs.mkdir("/bin", 0o755);
    fs.writeFile("/bin/direct-syscall-locks", readFileSync(locks.programPath), 0o755);
    fs.mkdir("/tmp", 0o1777);
    let stdout = "";
    let stderr = "";
    const host = new NodeComputer({
      extraMounts: [{ mountPoint: "/tmp", hostPath }],
      onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
      onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
    });
    try {
      await host.start({ from: await fs.saveImage() });
      const { exit } = await host.spawn("/bin/direct-syscall-locks", ["direct-syscall-locks", "/tmp"]);
      expect(await exit, stderr).toBe(0);
      expect(stdout, stderr).toBe("ok\n");
      const counts = await internals(host).getDirectSyscallCounts();
      expect(counted(counts, ABI_SYSCALLS.Fcntl), JSON.stringify(counts)).toMatchObject({ fallback: 0 });
      expect(counted(counts, ABI_SYSCALLS.Fcntl).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(lockCalls.fcntl);
      expect(counted(counts, ABI_SYSCALLS.Flock), JSON.stringify(counts)).toMatchObject({ fallback: 0 });
      expect(counted(counts, ABI_SYSCALLS.Flock).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(lockCalls.flock);
    } finally {
      await host.destroy();
      rmSync(hostPath, { recursive: true, force: true });
    }
  });

  // A sleep runs directly and ends as it does on the channel: at its
  // deadline, or with EINTR and `rem` for a caught signal, but not for an
  // ignored one, a stop, or a shared mapping made meanwhile.
  for (const directSyscalls of [true, false]) {
    it(`runs nanosleep ${directSyscalls ? "in the Worker" : "on the channel"} through signals, stops and shared mappings`, async () => {
      const result = await runCentralizedProgram({
        programPath: sleeps.programPath,
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stdout: result.stdout, stderr: result.stderr, diagnostics: result.hostDiagnostics, counts: result.directSyscallCounts });
      expect(result.exitCode, context).toBe(0);
      expect(result.stdout, context).toMatch(/^ok\nsleep_us \d+\n$/);
      expect(result.stderr).toBe("");
      const direct = [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep]
        .reduce((total, nr) => total + counted(result.directSyscallCounts, nr).direct, 0);
      if (directSyscalls) expect(direct, context).toBeGreaterThanOrEqual(200);
      else expect(direct, context).toBe(0);
    }, 90_000);
  }

  // A thread in a minute-long direct sleep ends with its process, and with
  // the image exec replaces.
  for (const how of ["exit", "exec"] as const) {
    it(`ends a thread asleep in nanosleep when its process calls ${how}`, async () => {
      const started = performance.now();
      const result = await runCentralizedProgram({
        programPath: sleeps.programPath,
        argv: ["direct-syscall-sleep", how],
        execPrograms: new Map([["/bin/exec-child", execChild.programPath]]),
        useDefaultRootfs: false,
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stdout: result.stdout, stderr: result.stderr, diagnostics: result.hostDiagnostics });
      // exec-child exits with 42.
      expect(result.exitCode, context).toBe(how === "exit" ? 0 : 42);
      expect(performance.now() - started, context).toBeLessThan(30_000);
    }, 90_000);
  }

  // Transfers on connected stream sockets, Unix ones and TCP within the
  // computer. In "mixed" the second
  // process of every exchange is on the channel, so each wakeup crosses from
  // one path to the other; the exchanges are lockstep, so a lost one hangs
  // the program. The probe also covers signals, SO_RCVTIMEO, cancellation,
  // another thread closing or shutting down the socket, and SCM_RIGHTS or a
  // TCP reset.
  for (const family of ["unix", "tcp"] as const) for (const [mode, directSyscalls] of [["direct", true], ["mixed", true], ["direct", false]] as const) {
    const where = !directSyscalls ? "on the channel" : mode === "mixed" ? "in the Worker and on the channel" : "in the Worker";
    it(`transfers data on ${family === "unix" ? "Unix" : "local TCP"} stream sockets ${where}`, async () => {
      const result = await runCentralizedProgram({
        programPath: streams.programPath,
        argv: ["direct-syscall-stream", mode, family],
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 120_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics, counts: result.directSyscallCounts });
      expect(result.stderr, context).toBe("");
      expect(result.stdout, context).toBe("ok\n");
      expect(result.exitCode).toBe(0);
      const counts = result.directSyscallCounts;
      if (!directSyscalls) {
        expect((counts ?? []).filter(count => count.direct > 0)).toEqual([]);
        return;
      }
      const transfers = [
        ABI_SYSCALLS.Read, ABI_SYSCALLS.Write, ABI_SYSCALLS.Readv, ABI_SYSCALLS.Writev,
        ABI_SYSCALLS.Sendto, ABI_SYSCALLS.Recvfrom, ABI_SYSCALLS.Sendmsg, ABI_SYSCALLS.Recvmsg,
      ];
      for (const nr of transfers) {
        // 1000 lockstep rounds use five call forms on each side.
        expect(counted(counts, nr).direct, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(200);
      }
      if (mode === "mixed") {
        for (const nr of transfers) {
          expect(counted(counts, nr).fallback, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(200);
        }
      } else {
        // What the direct path leaves to the channel: a receive with an
        // address; and for
        // Unix sockets the four sends that pass a descriptor, and the
        // receives and the last close of a socket that would meet one.
        const fellBack = (nr: number) => counted(counts, nr).fallback;
        expectFallbacks(counts, ABI_SYSCALLS.Recvfrom, 1, context);
        const rights = family === "unix";
        expect(fellBack(ABI_SYSCALLS.Sendmsg), context).toBe(rights ? 4 : 0);
        expect(fellBack(ABI_SYSCALLS.Recvmsg), context).toBe(rights ? 3 : 0);
        expect(fellBack(ABI_SYSCALLS.Read), context).toBe(rights ? 1 : 0);
        // Closing a listener also uses the channel, as the timeout check does
        // once and each TCP pair does.
        if (rights) expect(fellBack(ABI_SYSCALLS.Close), context).toBe(2);
        // printf writes "ok" with writev to standard output, a host descriptor.
        expect(fellBack(ABI_SYSCALLS.Writev), context).toBe(1);
        for (const nr of [ABI_SYSCALLS.Write, ABI_SYSCALLS.Readv, ABI_SYSCALLS.Sendto]) {
          expect(fellBack(nr), `syscall ${nr}: ${context}`).toBe(0);
        }
      }
    }, 150_000);
  }

  // accept, and the calls that set up sockets and epoll sets, in the same
  // three arrangements.
  for (const [mode, directSyscalls] of [["direct", true], ["mixed", true], ["direct", false]] as const) {
    const where = !directSyscalls ? "on the channel" : mode === "mixed" ? "in the Worker and on the channel" : "in the Worker";
    it(`accepts connections and sets up sockets ${where}`, async () => {
      const result = await runCentralizedProgram({
        programPath: accepts.programPath,
        argv: ["direct-syscall-accept", mode],
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 120_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics, counts: result.directSyscallCounts });
      expect(result.stderr, context).toBe("");
      expect(result.stdout, context).toBe("ok\n");
      expect(result.exitCode).toBe(0);
      const counts = result.directSyscallCounts;
      if (!directSyscalls) {
        expect((counts ?? []).filter(count => count.direct > 0)).toEqual([]);
        return;
      }
      // 200 connections of each family, half with accept4, and 200 more
      // among threads.
      expect(counted(counts, ABI_SYSCALLS.Accept).direct, context).toBeGreaterThanOrEqual(400);
      expect(counted(counts, ABI_SYSCALLS.Accept4).direct, context).toBeGreaterThanOrEqual(200);
      // One on a connected socket and one on a closed descriptor.
      if (mode === "direct") expectFallbacks(counts, ABI_SYSCALLS.Accept, 2, context);
      for (const nr of [ABI_SYSCALLS.Getpeername, ABI_SYSCALLS.Fcntl, ABI_SYSCALLS.EpollCtl, ABI_SYSCALLS.EpollCreate1,
        ABI_SYSCALLS.Setsockopt, ABI_SYSCALLS.Getsockopt, ABI_SYSCALLS.Shutdown]) {
        expect(counted(counts, nr).direct, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(1);
      }
    }, 150_000);
  }

  // What a program does as it starts, and a shell before each command.
  for (const directSyscalls of [true, false]) {
    it(`sets up descriptors, signals, names and memory ${directSyscalls ? "in the Worker" : "on the channel"}`, async () => {
      const result = await runCentralizedProgram({
        programPath: setups.programPath,
        argv: ["direct-syscall-setup"],
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 60_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics, counts: result.directSyscallCounts });
      expect(result.stderr, context).toBe("");
      expect(result.stdout, context).toBe("ok\n");
      expect(result.exitCode).toBe(0);
      const counts = result.directSyscallCounts;
      if (!directSyscalls) {
        expect((counts ?? []).filter(count => count.direct > 0)).toEqual([]);
        return;
      }
      for (const [name, least] of Object.entries({ Dup: 100, Dup2: 100, Dup3: 100, Fcntl: 800, Close: 300, Sigaction: 300,
        Statx: 100, Fstat: 100, Pipe: 4, Pipe2: 1, Prctl: 3, Ioctl: 700, Gettid: 1, Getpgid: 1, Getsid: 1, Umask: 3, Uname: 1, Getcwd: 2,
        SetTidAddress: 1, Getuid: 1, Geteuid: 1, Getgid: 1, Getegid: 1,
        Mmap: 400, Munmap: 500, Brk: 3, Mprotect: 1 })) {
        expect(counted(counts, ABI_SYSCALLS[name as keyof typeof ABI_SYSCALLS]).direct, `${name}: ${context}`).toBeGreaterThanOrEqual(least);
      }
      expectFallbacks(counts, ABI_SYSCALLS.Dup2, 0, context);
    }, 90_000);
  }

  // A server that waits for connections, bytes and room from outside the
  // computer: the host fills and drains the kernel pipes it waits on.
  for (const directSyscalls of [true, false]) {
    it(`waits for a peer outside the computer with direct syscalls ${directSyscalls ? "on" : "off"}`, async () => {
      const program = compileSdkFixture(new URL("./fixtures/direct-syscall-outside.c", import.meta.url), [], { forkInstrument: true });
      let stdout = "", stderr = "";
      const host = new NodeComputer({
        onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
        onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
      }, {
        directSyscalls,
      });
      try {
        await host.start({ from: "host" });
        const port = 18_641, requests = 8;
        const exit = host.spawn(Uint8Array.from(readFileSync(program.programPath)).buffer, ["outside", `${port}`, `${requests}`]).then(({ exit }) => exit);
        for (let served = 0, attempts = 0; served < requests; attempts++) {
          const request = { method: "GET", url: "/", headers: { Host: "guest" }, body: null };
          const response = await host.fetchInKernel(port, request, { timeoutMs: 20_000 }).catch((error: unknown) => {
            // The server may not have reached listen() yet.
            if (served > 0 || attempts > 100) throw new Error(`request ${served}: ${stderr}`, { cause: error });
          });
          if (!response) { await new Promise((resolve) => setTimeout(resolve, 50)); continue; }
          expect(response.status).toBe(200);
          expect(response.body.length).toBe(300_000);
          expect(response.body.every((byte) => byte === 0x6b)).toBe(true);
          served++;
        }
        expect(await exit, stderr).toBe(0);
        expect({ stdout, stderr }).toEqual({ stdout: "ok\n", stderr: "" });
        const counts = await internals(host).getDirectSyscallCounts();
        const context = JSON.stringify(counts);
        for (const nr of [ABI_SYSCALLS.Poll, ABI_SYSCALLS.EpollPwait]) {
          // At least the wait for each connection.
          if (directSyscalls) expect(counted(counts, nr).direct, context).toBeGreaterThanOrEqual(4);
          expect(counted(counts, nr).fallback, context).toBe(0);
        }
        const reads = counted(counts, ABI_SYSCALLS.Read);
        if (directSyscalls) expect(reads.direct, context).toBeGreaterThanOrEqual(requests);
        else expect(reads.direct, context).toBe(0);
      } finally {
        await host.destroy().catch(() => {});
        program.cleanup();
      }
    }, 120_000);
  }

  // eventfd reads and writes, in the same three arrangements: lockstep
  // exchanges, a writer waiting on a full counter, several threads on one
  // semaphore, and what ends a waiting read.
  for (const [mode, directSyscalls] of [["direct", true], ["mixed", true], ["direct", false]] as const) {
    const where = !directSyscalls ? "on the channel" : mode === "mixed" ? "in the Worker and on the channel" : "in the Worker";
    it(`reads and writes eventfds ${where}`, async () => {
      const result = await runCentralizedProgram({
        programPath: eventfds.programPath,
        argv: ["direct-syscall-eventfd", mode],
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 120_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics, counts: result.directSyscallCounts });
      expect(result.stderr, context).toBe("");
      expect(result.stdout, context).toBe("ok\n");
      expect(result.exitCode).toBe(0);
      const counts = result.directSyscallCounts;
      if (!directSyscalls) {
        expect((counts ?? []).filter(count => count.direct > 0)).toEqual([]);
        return;
      }
      // Both processes make about 3000 reads or writes, and four threads of
      // the first another 1000 of each.
      for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
        expect(counted(counts, nr).direct, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(mode === "mixed" ? 3000 : 4000);
        if (mode === "mixed") expect(counted(counts, nr).fallback, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(2000);
      }
      if (mode === "direct") {
        // The last read names a closed descriptor, which the channel refuses.
        expect(counted(counts, ABI_SYSCALLS.Read).fallback, context).toBe(1);
        expect(counted(counts, ABI_SYSCALLS.Write).fallback, context).toBe(0);
        expect(counted(counts, ABI_SYSCALLS.Close).fallback, context).toBe(0);
      }
    }, 150_000);
  }

  // poll, ppoll, epoll_wait and select on pipes, eventfds, Unix sockets and TCP
  // within the computer, in the
  // same three arrangements, with timeouts, signals, cancellation, stopped
  // processes, descriptors closed by another thread, and sets that hold a
  // UDP socket, whose every wait must take the channel.
  for (const [mode, directSyscalls] of [["direct", true], ["mixed", true], ["direct", false]] as const) {
    const where = !directSyscalls ? "on the channel" : mode === "mixed" ? "in the Worker and on the channel" : "in the Worker";
    it(`waits for readiness ${where}`, async () => {
      const result = await runCentralizedProgram({
        programPath: polls.programPath,
        argv: ["direct-syscall-poll", mode],
        directSyscalls,
        captureDirectSyscallCounts: true,
        timeout: 120_000,
      });
      const context = JSON.stringify({ exitCode: result.exitCode, stderr: result.stderr, diagnostics: result.hostDiagnostics, counts: result.directSyscallCounts });
      expect(result.stderr, context).toBe("");
      expect(result.stdout, context).toBe("ok\n");
      expect(result.exitCode).toBe(0);
      const counts = result.directSyscallCounts;
      if (!directSyscalls) {
        expect((counts ?? []).filter(count => count.direct > 0)).toEqual([]);
        return;
      }
      const sides = mode === "mixed" ? 1 : 2;
      for (const nr of [ABI_SYSCALLS.Poll, ABI_SYSCALLS.Ppoll, ABI_SYSCALLS.EpollPwait, ABI_SYSCALLS.Pselect6]) {
        // A quarter of 1200 lockstep waits on each side.
        expect(counted(counts, nr).direct, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(300 * sides);
        if (mode === "mixed") expect(counted(counts, nr).fallback, `syscall ${nr}: ${context}`).toBeGreaterThanOrEqual(300);
      }
      if (mode === "direct") {
        // Two calls on a set with a UDP socket, and a wait in the
        // process that is stopped. A UDP socket also joins a sleeping
        // epoll_wait, which moves to the channel.
        expectFallbacks(counts, ABI_SYSCALLS.Poll, 3, context);
        expectFallbacks(counts, ABI_SYSCALLS.Ppoll, 1, context);
        expectFallbacks(counts, ABI_SYSCALLS.EpollPwait, 4, context);
        // One on the set with a UDP socket, one stopped, one with an invalid
        // count, and one with sets larger than the thread's scratch.
        expectFallbacks(counts, ABI_SYSCALLS.Pselect6, 4, context);
      }
    }, 150_000);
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
    });
    expect(result.stderr).toBe("");
    expect(result.exitCode).toBe(0);
    expect(Number(/slowest_ms=(\d+)/.exec(result.stdout)?.[1])).toBeLessThan(2_500);
  }, 90_000);
});
