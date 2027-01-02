import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { ABI_SYSCALLS } from "../../../host/src/generated/abi";
import type { DirectSyscallCount } from "../../../host/src/owner/process-answers";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

// The browser half of host/test/direct-syscall-glue.test.ts: an SDK program
// runs its eligible syscalls in its own Worker, and runs unchanged with
// BrowserComputer's `directSyscalls: false`.
const probe = new URL("../../../host/test/fixtures/direct-syscall-probe.c", import.meta.url);
const threadsProbe = new URL("../../../host/test/fixtures/direct-syscall-threads.c", import.meta.url);
const cputimeProbe = new URL("../../../host/test/fixtures/direct-syscall-cputime.c", import.meta.url);
const yieldProbe = new URL("../../../host/test/fixtures/direct-syscall-yield.c", import.meta.url);
const sysvProbe = new URL("../../../host/test/fixtures/direct-syscall-sysv.c", import.meta.url);
const locksProbe = new URL("../../../host/test/fixtures/direct-syscall-locks.c", import.meta.url);
const sleepProbe = new URL("../../../host/test/fixtures/direct-syscall-sleep.c", import.meta.url);
const streamProbe = new URL("../../../host/test/fixtures/direct-syscall-stream.c", import.meta.url);
const eventfdProbe = new URL("../../../host/test/fixtures/direct-syscall-eventfd.c", import.meta.url);
const pollProbe = new URL("../../../host/test/fixtures/direct-syscall-poll.c", import.meta.url);
const acceptProbe = new URL("../../../host/test/fixtures/direct-syscall-accept.c", import.meta.url);
const setupProbe = new URL("../../../host/test/fixtures/direct-syscall-setup.c", import.meta.url);
const peerClosedProbe = new URL("../../../host/test/fixtures/tcp-peer-closed.c", import.meta.url);

let fixture: ReturnType<typeof compileSdkFixture>;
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
let setups: ReturnType<typeof compileSdkFixture>;
let peersClosed: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(probe);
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
  setups = compileSdkFixture(setupProbe, ["-pthread"], { forkInstrument: true });
  peersClosed = compileSdkFixture(peerClosedProbe, ["-pthread"], { forkInstrument: true });
});
test.afterAll(() => {
  fixture?.cleanup();
  threads?.cleanup();
  cputime?.cleanup();
  yields?.cleanup();
  locks?.cleanup();
  sleeps?.cleanup();
  sysv?.cleanup();
  streams?.cleanup();
  eventfds?.cleanup();
  polls?.cleanup();
  accepts?.cleanup();
  setups?.cleanup();
  peersClosed?.cleanup();
});

function counted(counts: DirectSyscallCount[] | null, nr: number): DirectSyscallCount {
  return counts?.find(count => count.nr === nr) ?? { nr, direct: 0, fallback: 0 };
}

for (const program of ["single-threaded", "threaded", "cputime", "yield", "locks", "sleep", "sysv", "unix", "unix mixed", "tcp", "tcp mixed", "eventfd", "eventfd mixed", "poll", "poll mixed", "accept", "accept mixed", "setup", "closed peer"] as const)
for (const kind of ["on", "off"] as const) {
  test(`a ${program} program with direct syscalls ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    const programPath = { "single-threaded": fixture, threaded: threads, cputime, yield: yields, locks, sleep: sleeps, sysv, unix: streams, "unix mixed": streams, tcp: streams, "tcp mixed": streams,
      eventfd: eventfds, "eventfd mixed": eventfds, poll: polls, "poll mixed": polls, accept: accepts, "accept mixed": accepts, setup: setups, "closed peer": peersClosed }[program].programPath;
    image.writeFile("/bin/probe", readFileSync(programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__direct_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__direct_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, exitGroup, directSyscalls, argv }) => {
        const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
        const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
        const kernel = new BrowserComputer({
          onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
          onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
          onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
        }, {
          directSyscalls,
        });
        (globalThis as any).__directProbe = { kernel, state };
        await kernel.start({
          from: new Uint8Array(await (await fetch("/__direct_image")).arrayBuffer()),
          kernel: await (await fetch("/__direct_kernel")).arrayBuffer(),
        });
        const trace: { pid: number; nr: number; decoded?: string }[] = [];
        const unsubscribe = internals(kernel).subscribeSyscalls((event: { pid: number; nr: number; decoded?: string }) => {
          trace.push({ pid: event.pid, nr: event.nr, decoded: event.decoded });
        });
        const child = await kernel.spawn("/bin/probe", argv, { uid: 1000, gid: 1000 });
        const status = await child.exit;
        const counts = await internals(kernel).getDirectSyscallCounts();
        // The trace is FIFO and exit_group is the probe's last call: once it
        // arrives, every earlier record has too.
        const deadline = performance.now() + 10_000;
        while (!trace.some(event => event.pid === child.pid && event.nr === exitGroup)
          && performance.now() < deadline) {
          await new Promise(resolve => setTimeout(resolve, 50));
        }
        unsubscribe();
        await internals(kernel).terminateProcess(child.pid, 0);
        return { ...state, status, counts, trace: trace.filter(event => event.pid === child.pid) };
      }, { url: new URL(`/@fs${module}`, baseURL).href, exitGroup: ABI_SYSCALLS.ExitGroup, directSyscalls: kind === "on",
        argv: { tcp: ["probe", "direct", "tcp"], "tcp mixed": ["probe", "mixed", "tcp"] }[program as string]
          ?? (program.endsWith(" mixed") ? ["probe", "mixed"] : ["probe"]) });
      expect(result.status, JSON.stringify(result)).toBe(0);
      if (program === "cputime") {
        // A thread asleep in a blocking read, direct or on the channel, uses
        // no CPU time.
        const [, blocked, cpu] = /blocked_ms (\d+) cpu_ms (\d+)/.exec(result.stdout) ?? [];
        expect(Number(blocked), result.stdout).toBeGreaterThanOrEqual(300);
        expect(Number(cpu), result.stdout).toBeLessThan(100);
      } else if (program === "yield") {
        // sched_yield returns 0, a caught SIGALRM ends a loop of yields, and
        // threads spinning on sched_yield leave the kernel Worker its calls.
        expect(result.stdout).toMatch(/^ok\nyield_us [\d.]+\nspun_ms \d+\n$/);
      } else if (program === "sleep") {
        // Sleeps end at their deadline or with EINTR and `rem` for a caught
        // signal, whatever stops, ignored signals and mappings happen.
        expect(result.stdout).toMatch(/^ok\nsleep_us \d+\n$/);
      } else {
        expect(result.stdout).toBe("ok\n");
      }
      expect(result.stderr).toBe("");
      expect(result.diagnostics).toEqual([]);
      if (kind === "off") {
        // No Worker attached, so the kernel ran nothing directly.
        const counts = (result.counts ?? []) as DirectSyscallCount[];
        expect(counts.reduce((total, count) => total + count.direct, 0)).toBe(0);
      } else {
        const counts = result.counts as DirectSyscallCount[] | null;
        expect(counts, "the kernel reports its counters").not.toBeNull();
        // The sleep program forks and attaches a segment, so its later calls
        // rightly take the channel, as do all calls of the "mixed" programs'
        // children. libc's fork calls getpid, and the sysv probe forks while
        // attached.
        if (program !== "sleep" && program !== "sysv" && !program.endsWith(" mixed")) expect(counted(counts, ABI_SYSCALLS.Getpid)).toMatchObject({ fallback: 0 });
        if (program === "sysv") {
          // While attached, the pipe turns took the channel, where the
          // kernel Worker makes the two copies of the segment agree.
          expect(counted(counts, ABI_SYSCALLS.Read).direct, JSON.stringify(counts)).toBe(0);
          expect(counted(counts, ABI_SYSCALLS.Getpid).direct).toBeGreaterThanOrEqual(100);
        } else if (/^(unix|tcp)/.test(program)) {
          // Lockstep exchanges on stream sockets, both processes in
          // their Workers or one of them on the channel.
          for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write, ABI_SYSCALLS.Readv, ABI_SYSCALLS.Writev,
            ABI_SYSCALLS.Sendto, ABI_SYSCALLS.Recvfrom, ABI_SYSCALLS.Sendmsg, ABI_SYSCALLS.Recvmsg]) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(200);
            if (program.endsWith(" mixed")) {
              expect(counted(counts, nr).fallback, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(200);
            }
          }
        } else if (program === "eventfd" || program === "eventfd mixed") {
          for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(3000);
            if (program === "eventfd mixed") {
              expect(counted(counts, nr).fallback, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(2000);
            }
          }
        } else if (program === "poll" || program === "poll mixed") {
          for (const nr of [ABI_SYSCALLS.Poll, ABI_SYSCALLS.Ppoll, ABI_SYSCALLS.EpollPwait, ABI_SYSCALLS.Pselect6]) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(300);
            if (program === "poll mixed") {
              expect(counted(counts, nr).fallback, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(300);
            }
          }
        } else if (program === "accept" || program === "accept mixed") {
          for (const [nr, least] of [[ABI_SYSCALLS.Accept, 400], [ABI_SYSCALLS.Accept4, 200], [ABI_SYSCALLS.EpollCtl, 1], [ABI_SYSCALLS.Getsockopt, 1]] as const) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(least);
          }
        } else if (program === "closed peer") {
          // A TCP peer in the computer that closed (host/test/tcp-peer-closed.test.ts).
          for (const [nr, least] of [[ABI_SYSCALLS.Sendto, 50], [ABI_SYSCALLS.Recvfrom, 50], [ABI_SYSCALLS.Close, 50]] as const) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(least);
          }
        } else if (program === "setup") {
          for (const [nr, least] of [[ABI_SYSCALLS.Dup, 100], [ABI_SYSCALLS.Dup2, 100], [ABI_SYSCALLS.Sigaction, 300], [ABI_SYSCALLS.Statx, 100], [ABI_SYSCALLS.Prctl, 3], [ABI_SYSCALLS.Mmap, 400], [ABI_SYSCALLS.Munmap, 500]] as const) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(least);
          }
        } else if (program === "cputime") {
          expect(counted(counts, ABI_SYSCALLS.Read).direct, "the blocking read ran directly").toBeGreaterThanOrEqual(1);
        } else if (program === "yield") {
          expect(counted(counts, ABI_SYSCALLS.SchedYield), JSON.stringify(counts)).toMatchObject({ fallback: 0 });
          expect(counted(counts, ABI_SYSCALLS.SchedYield).direct).toBeGreaterThanOrEqual(1001);
        } else if (program === "locks") {
          // Record, OFD and flock locks on a tmpfs file, the blocking and the
          // interrupted waits included, and on its directory and a memfd, run
          // directly (host/test/fixtures/direct-syscall-locks.c).
          for (const [nr, least] of [[ABI_SYSCALLS.Fcntl, 22], [ABI_SYSCALLS.Flock, 10]] as const) {
            expect(counted(counts, nr), `syscall ${nr}: ${JSON.stringify(counts)}`).toMatchObject({ fallback: 0 });
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(least);
          }
        } else if (program === "sleep") {
          const slept = [ABI_SYSCALLS.Nanosleep, ABI_SYSCALLS.ClockNanosleep]
            .reduce((total, nr) => total + counted(counts, nr).direct, 0);
          expect(slept, JSON.stringify(counts)).toBeGreaterThanOrEqual(200);
        } else if (program === "threaded") {
          // Four pthread Workers call getpid 1000 times; the ping-pong makes
          // 400 reads and writes across threads.
          expect(counted(counts, ABI_SYSCALLS.Getpid).direct).toBeGreaterThanOrEqual(4001);
          for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(400);
          }
          // The condition-variable handoff's futex waits and wakes run directly.
          expect(counted(counts, ABI_SYSCALLS.Futex), JSON.stringify(counts)).toMatchObject({ fallback: 0 });
          expect(counted(counts, ABI_SYSCALLS.Futex).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(400);
        } else {
          expect(counted(counts, ABI_SYSCALLS.Getpid).direct).toBeGreaterThanOrEqual(101);
          for (const nr of [ABI_SYSCALLS.Read, ABI_SYSCALLS.Write]) {
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(50);
          }
          for (const nr of [ABI_SYSCALLS.Open, ABI_SYSCALLS.Llseek, ABI_SYSCALLS.Fstat, ABI_SYSCALLS.Close]) {
            expect(counted(counts, nr), `syscall ${nr}: ${JSON.stringify(counts)}`).toMatchObject({ fallback: 0 });
            expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(1);
          }
          // sigprocmask runs directly while no signal is pending; the calls
          // with a pending SIGUSR1 take the channel, which delivers it.
          const sigprocmask = counted(counts, ABI_SYSCALLS.Sigprocmask);
          expect(sigprocmask.direct, JSON.stringify(sigprocmask)).toBeGreaterThanOrEqual(102);
          expect(sigprocmask.fallback, JSON.stringify(sigprocmask)).toBeGreaterThanOrEqual(1);
          // Direct calls reach the kernel's syscall trace, decoded, once each.
          expect(result.trace.some(event => event.nr === ABI_SYSCALLS.ExitGroup)).toBe(true);
          expect(result.trace.filter(event => event.nr === ABI_SYSCALLS.Getpid))
            .toHaveLength(counted(counts, ABI_SYSCALLS.Getpid).direct);
          const decoded = result.trace.map(event => event.decoded ?? "");
          expect(decoded).toContainEqual(expect.stringMatching(/open\("\/tmp\/direct-probe"/));
          expect(decoded).toContainEqual(expect.stringMatching(/write\(\d+, 4, "ping"\)/));
        }
      }
    } finally {
      await page.evaluate(async () => { await (globalThis as any).__directProbe?.kernel.destroy(); });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}

// A program in a shared-memory group, through the same BrowserComputer (its
// Worker supervisor owns the grouped Workers), as
// host/test/grouped-in-thread-host.test.ts runs it on Node.
const groupedProbes = [{
  name: "in-thread", source: "grouped-sdk-in-thread.c", marker: "grouped-sdk-in-thread PASS",
  served: [[ABI_SYSCALLS.Getpid, 1000], [ABI_SYSCALLS.Write, 101], [ABI_SYSCALLS.Read, 100]],
}, {
  // The same calls while the group's own MAP_SHARED mappings are live.
  name: "shared-mapping", source: "grouped-sdk-shared-in-thread.c", marker: "grouped-sdk-shared-in-thread PASS",
  served: [[ABI_SYSCALLS.Getpid, 1000], [ABI_SYSCALLS.Write, 200]],
}] as const;
for (const probe of groupedProbes) for (const kind of ["on", "off"] as const) {
  test(`a grouped ${probe.name} program with direct syscalls ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(300_000);
    const compiled = compileSdkFixture(new URL(`../../../host/test/fixtures/${probe.source}`, import.meta.url),
      ["-pthread"], { forkInstrument: true });
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    try {
      const path = `${compiled.programPath}.grouped.wasm`;
      execFileSync(fileURLToPath(new URL("../../../sdk/bin/wasm32-kandelo-shared-memory", import.meta.url)),
        [compiled.programPath, "-o", path], { stdio: "pipe" });
      const image = KandeloImageFs.create();
      image.mkdir("/bin", 0o755);
      image.mkdir("/tmp", 0o1777);
      image.writeFile("/bin/probe", readFileSync(path), 0o755);
      const imageBytes = await image.saveImage();
      image.reset();
      await page.route("**/__direct_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
      await page.route("**/__direct_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
      await installBrowserMemoryBoundaryProbe(page);
      await page.goto(new URL("/trap-signal-test.html", baseURL).href);
      const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
      const result = await page.evaluate(async ({ url, directSyscalls }) => {
        const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
        const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
        const kernel = new BrowserComputer({
          maxProgramMemoryBytes: 128 * 1024 * 1024,
          onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
          onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
          onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
        }, {
          kernelMaxPages: 1024,
          directSyscalls,
        });
        try {
          await internals(kernel).start({
            from: await (await fetch("/__direct_image")).arrayBuffer(),
            kernel: await (await fetch("/__direct_kernel")).arrayBuffer(),
            transferImage: true,
          });
          const child = await internals(kernel).spawn("/bin/probe", ["probe"], {
            memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 4, maximumTasks: 8 } },
          });
          const status = await child.exit;
          return { ...state, status, counts: await internals(kernel).getDirectSyscallCounts() };
        } finally {
          await kernel.destroy();
        }
      }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls: kind === "on" });
      expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stderr: "", diagnostics: [] });
      expect(result.stdout).toContain(probe.marker);
      const counts = (result.counts ?? []) as DirectSyscallCount[];
      if (kind === "off") {
        expect(counts.reduce((total, count) => total + count.direct, 0)).toBe(0);
      } else {
        for (const [nr, least] of probe.served) {
          expect(counted(counts, nr).direct, `syscall ${nr}: ${JSON.stringify(counts)}`).toBeGreaterThanOrEqual(least);
        }
      }
    } finally {
      compiled.cleanup();
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}

// A server that waits for a peer outside the computer, through
// BrowserComputer.fetchInKernel, as host/test/direct-syscall-glue.test.ts does
// on Node.
for (const kind of ["on", "off"] as const) {
  test(`a server for outside connections with direct syscalls ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(300_000);
    const compiled = compileSdkFixture(new URL("../../../host/test/fixtures/direct-syscall-outside.c", import.meta.url),
      [], { forkInstrument: true });
    try {
      const image = KandeloImageFs.create();
      image.mkdir("/bin", 0o755);
      image.mkdir("/tmp", 0o1777);
      image.writeFile("/bin/probe", readFileSync(compiled.programPath), 0o755);
      const imageBytes = await image.saveImage();
      image.reset();
      await page.route("**/__direct_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
      await page.route("**/__direct_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
      await page.goto(new URL("/trap-signal-test.html", baseURL).href);
      const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
      const result = await page.evaluate(async ({ url, directSyscalls }) => {
        const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
        const state = { stdout: "", stderr: "", sizes: [] as number[] };
        const kernel = new BrowserComputer({
          maxProgramMemoryBytes: 128 * 1024 * 1024,
          onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
          onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
        }, {
          kernelMaxPages: 1024,
          directSyscalls,
        });
        try {
          await internals(kernel).start({
            from: await (await fetch("/__direct_image")).arrayBuffer(),
            kernel: await (await fetch("/__direct_kernel")).arrayBuffer(),
            transferImage: true,
          });
          const port = 18_641, requests = 8;
          const child = await kernel.spawn("/bin/probe", ["probe", `${port}`, `${requests}`]);
          for (let attempts = 0; state.sizes.length < requests; attempts++) {
            const request = { method: "GET", url: "/", headers: { Host: "guest" }, body: null };
            const response = await kernel.fetchInKernel(port, request, { timeoutMs: 20_000 }).catch((error: unknown) => {
              // The server may not have reached listen() yet.
              if (state.sizes.length > 0 || attempts > 100) throw new Error(`request ${state.sizes.length}: ${String(error)} ${state.stderr}`);
            });
            if (response) state.sizes.push(response.body.every((byte: number) => byte === 0x6b) ? response.body.length : -1);
            else await new Promise(resolve => setTimeout(resolve, 50));
          }
          const status = await child.exit;
          return { ...state, status, counts: await internals(kernel).getDirectSyscallCounts() };
        } finally {
          await kernel.destroy();
        }
      }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls: kind === "on" });
      expect(result, JSON.stringify(result)).toMatchObject({ status: 0, stderr: "", stdout: "ok\n" });
      expect(result.sizes).toEqual(Array.from({ length: 8 }, () => 300_000));
      const counts = (result.counts ?? []) as DirectSyscallCount[];
      for (const nr of [ABI_SYSCALLS.Poll, ABI_SYSCALLS.EpollPwait]) {
        // At least the wait for each connection.
        if (kind === "on") expect(counted(counts, nr).direct, JSON.stringify(counts)).toBeGreaterThanOrEqual(4);
        expect(counted(counts, nr).fallback, JSON.stringify(counts)).toBe(0);
      }
      const reads = counted(counts, ABI_SYSCALLS.Read).direct;
      if (kind === "on") expect(reads, JSON.stringify(counts)).toBeGreaterThanOrEqual(8);
      else expect(reads, JSON.stringify(counts)).toBe(0);
    } finally {
      compiled.cleanup();
    }
  });
}
