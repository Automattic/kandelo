import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it, vi } from "vitest";

import { tryResolveBinary } from "../src/shared/binary-resolver";
import { NodeComputer, internals } from "../src/owner/node/computer";
import type { OwnedJobRead } from "../src/kernel/owned-jobs";
import type { ProcessGenerationEvent } from "../src/shared/process-generation-observation";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "../..");
const kernelPath = tryResolveBinary("kernel.wasm");
const programs = {
  "/bin/spawn-smoke": join(repoRoot, "examples/spawn-smoke.wasm"),
  "/bin/echo": join(repoRoot, "examples/echo.wasm"),
  "/bin/block-forever": join(repoRoot, "examples/block-forever.wasm"),
};
const havePrograms = Object.values(programs).every((path) => existsSync(path));
const haveKernel = kernelPath !== null;

function asArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

async function createRootfs(): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  fs.mkdir("/tmp", 0o777);
  for (const [path, hostPath] of Object.entries(programs)) {
    const bytes = new Uint8Array(readFileSync(hostPath));
    fs.writeFile(path, bytes, 0o755);
  }
  return fs.saveImage();
}

async function bootedHost(onStdout?: (pid: number, bytes: Uint8Array) => void): Promise<NodeComputer> {
  const host = new NodeComputer({ onStdout });
  await host.start({
    from: await createRootfs(),
    kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))),
  });
  return host;
}

/** Poll one job until every member of its family has been observed to exit. */
async function awaitTermination(
  host: NodeComputer,
  jobId: string,
  timeoutMs = 20_000,
): Promise<Extract<OwnedJobRead, { expired: false }>> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const read = await internals(host).readOwnedJob(jobId, 0, 65536);
    if (read.expired) throw new Error(`job ${jobId} output expired`);
    if (read.terminationObserved) return read;
    if (Date.now() > deadline) {
      throw new Error(`job ${jobId} did not terminate: status ${read.status}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
}

function decode(read: Extract<OwnedJobRead, { expired: false }>, stream: "stdout" | "stderr"): string {
  const parts = read.chunks.filter((chunk) => chunk.stream === stream);
  const bytes = new Uint8Array(parts.reduce((sum, part) => sum + part.bytes.length, 0));
  let index = 0;
  for (const part of parts) {
    bytes.set(part.bytes, index);
    index += part.bytes.length;
  }
  return new TextDecoder().decode(bytes);
}

describe.skipIf(!haveKernel || !havePrograms)("NodeComputer owned jobs", () => {
  it("reports a reaped group leader's exit while another group member is alive", async () => {
    const fixture = compileSdkFixture(new URL("../../programs/reaped-group-leader.c", import.meta.url), [], { forkInstrument: true });
    const events: Array<{ kind: string; pid: number }> = [];
    const fs = KandeloImageFs.create();
    fs.mkdir("/bin", 0o755);
    fs.writeFile("/bin/reaped-leader", new Uint8Array(readFileSync(fixture.programPath)), 0o755);
    const host = new NodeComputer({}, { onProcessEvent: event => events.push(event) });
    try {
      await host.start({
        from: await fs.saveImage(),
        kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))),
      });
      await internals(host).spawn("/bin/reaped-leader", ["reaped-leader"], {
        ownedJob: { id: "group", timeoutMs: 0 },
      });
      let leader = 0;
      let member = 0;
      const output = async () => {
        const read = await internals(host).readOwnedJob("group", 0, 65536);
        if (read.expired) throw new Error("group fixture output expired");
        return decode(read, "stdout");
      };
      await vi.waitFor(async () => {
        const match = /LEADER=(\d+) MEMBER=(\d+)/.exec(await output());
        expect(match).not.toBeNull();
        leader = Number(match![1]);
        member = Number(match![2]);
      }, { timeout: 5000 });
      await host.signalProcess(leader, 15);
      await vi.waitFor(async () => expect(await output()).toContain(`LEADER_REAPED=${leader}`), { timeout: 5000 });
      // No further guest syscalls are needed to notice the already-reaped
      // leader, and the surviving member must not be killed to finish it.
      await vi.waitFor(() => expect(events.filter(event => event.kind === "exit" && event.pid === leader)).toHaveLength(1), { timeout: 2000 });
      expect((await internals(host).enumProcs()).some(process => process.pid === member)).toBe(true);
    } finally {
      await host.destroy();
      fixture.cleanup();
    }
  }, 30000);

  // A killed process's threads asleep in in-thread kernel calls wait on their
  // idle channels (crates/syscall-submit, `park_exited`); teardown must retire
  // those channels so each Worker returns and acknowledges its fence instead
  // of being terminated, and reports no failure for leaving that way.
  it("lets every thread asleep in the kernel acknowledge its fence when its job is cancelled", async () => {
    const fixture = compileSdkFixture(new URL("../../programs/threads-parked-at-kill.c", import.meta.url));
    const fs = KandeloImageFs.create();
    fs.mkdir("/bin", 0o755);
    fs.writeFile("/bin/parked", new Uint8Array(readFileSync(fixture.programPath)), 0o755);
    const events: ProcessGenerationEvent[] = [];
    const diagnostics: string[] = [];
    const host = new NodeComputer({
      onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message),
    }, {
      onProcessGenerationEvent: event => events.push(event),
    });
    try {
      await host.start({
        from: await fs.saveImage(),
        kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))),
      });
      await internals(host).spawn("/bin/parked", ["parked"], { ownedJob: { id: "parked", timeoutMs: 0 } });
      let pid = 0;
      await vi.waitFor(async () => {
        const read = await internals(host).readOwnedJob("parked", 0, 65536);
        if (read.expired) throw new Error("parked fixture output expired");
        expect(decode(read, "stdout")).toContain("PARKED 8");
        pid = read.pid;
      }, { timeout: 10_000 });
      // The pipe reads ran in the threads' own Workers, not on the channel.
      const directReads = (await internals(host).getDirectSyscallCounts())?.find(count => count.nr === ABI_SYSCALLS.Read)?.direct ?? 0;
      expect(directReads).toBeGreaterThanOrEqual(8);
      await internals(host).readOwnedJob("parked", 0, 1, true);
      const read = await awaitTermination(host, "parked");
      expect(read.status).toBe("cancelled");
      await vi.waitFor(() => expect(events.some(event => event.kind === "retired" && event.pid === pid)).toBe(true), { timeout: 10_000 });
      expect(events.find(event => event.kind === "retired" && event.pid === pid)).toMatchObject({
        leaseDisposition: "quiescent", mainFence: "acknowledged", threadFences: "acknowledged", threads: 8, acknowledgedThreads: 8,
      });
      expect(diagnostics).toEqual([]);
    } finally {
      await host.destroy();
      fixture.cleanup();
    }
  }, 60_000);

  it("starts concurrent jobs with their requested working directory", async () => {
    const host = await bootedHost();
    try {
      for (let round = 0; round < 3; round++) {
        const ids = Array.from({ length: 4 }, (_, index) => `cwd-${round}-${index}`);
        await Promise.all(ids.map(id => internals(host).spawn("/bin/echo", ["echo", id], {
          cwd: "/tmp", uid: 1000, gid: 1000,
          ownedJob: { id, timeoutMs: 30_000 },
        })));
        for (const id of ids) {
          const read = await awaitTermination(host, id);
          expect(read.status).toBe("completed");
          expect(read.exitCode).toBe(0);
          expect(decode(read, "stdout")).toContain(id);
          await internals(host).releaseOwnedJob(id);
        }
      }
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("records the output and exit status of a whole command family", async () => {
    const broadcast: Uint8Array[] = [];
    const host = await bootedHost((_pid, bytes) => broadcast.push(bytes));
    try {
      await internals(host).spawn("/bin/spawn-smoke", ["spawn-smoke"], {
        ownedJob: { id: "family", timeoutMs: 30_000 },
      });
      const read = await awaitTermination(host, "family");
      expect(read.status).toBe("completed");
      expect(read.exitCode).toBe(0);
      // The posix_spawn child is owned too, so its stdout joins the job's.
      expect(decode(read, "stdout")).toContain("spawned-ok");
      expect(decode(read, "stdout")).toContain("OK");
      expect(broadcast).toHaveLength(0);
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("cancels a family whose child would otherwise block forever", async () => {
    const host = await bootedHost();
    try {
      await internals(host).spawn(
        "/bin/spawn-smoke",
        ["spawn-smoke", "/bin/block-forever"],
        { ownedJob: { id: "blocked", timeoutMs: 30_000 } },
      );
      const cancelled = await internals(host).readOwnedJob("blocked", 0, 4096, true);
      expect(cancelled.expired).toBe(false);
      const read = await awaitTermination(host, "blocked");
      expect(read.status).toBe("cancelled");
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("owns and cancels an interactive PTY family with no deadline", async () => {
    const host = await bootedHost();
    try {
      await internals(host).spawn("/bin/spawn-smoke", ["spawn-smoke", "/bin/block-forever"], {
        pty: true, ownedJob: { id: "interactive", timeoutMs: 0 }, uid: 1000, gid: 1000,
      });
      const before = await internals(host).readOwnedJob("interactive", 0, 4096);
      expect(before).toMatchObject({ status: "running", terminationObserved: false });
      await internals(host).readOwnedJob("interactive", 0, 4096, true);
      const after = await awaitTermination(host, "interactive");
      expect(after.status).toBe("cancelled");
      await internals(host).releaseOwnedJob("interactive");
      await expect(internals(host).readOwnedJob("interactive")).rejects.toThrow("UNKNOWN_JOB");
    } finally { await host.destroy(); }
  }, 60_000);

  it("enforces the timeout even when nothing reads the job", async () => {
    const host = await bootedHost();
    try {
      await internals(host).spawn("/bin/block-forever", ["block-forever"], {
        ownedJob: { id: "slow", timeoutMs: 500 },
      });
      const read = await awaitTermination(host, "slow");
      expect(read.status).toBe("timed_out");
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("releases a finished job and refuses to release a live one", async () => {
    const host = await bootedHost();
    try {
      await internals(host).spawn("/bin/block-forever", ["block-forever"], {
        ownedJob: { id: "held", timeoutMs: 30_000 },
      });
      await expect(internals(host).releaseOwnedJob("held")).rejects.toThrow("JOB_RUNNING");
      await internals(host).readOwnedJob("held", 0, 4096, true);
      expect((await awaitTermination(host, "held")).status).toBe("cancelled");
      await internals(host).releaseOwnedJob("held");
      await expect(internals(host).readOwnedJob("held")).rejects.toThrow("UNKNOWN_JOB");
      // The slot and the identifier are both free again.
      await internals(host).spawn("/bin/spawn-smoke", ["spawn-smoke"], {
        ownedJob: { id: "held", timeoutMs: 30_000 },
      });
      const reused = await awaitTermination(host, "held");
      expect(reused.status).toBe("completed");
      expect(decode(reused, "stdout")).toContain("OK");
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("completes a job whose root is terminated from outside", async () => {
    const host = await bootedHost();
    try {
      const { pid } = await internals(host).spawn("/bin/block-forever", ["block-forever"], {
        ownedJob: { id: "terminated", timeoutMs: 30_000 },
      });
      await internals(host).terminateProcess(pid, 137);
      const read = await awaitTermination(host, "terminated");
      expect(read).toMatchObject({ status: "completed", exitCode: 137 });
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("keeps no job for a spawn that fails before its root launches", async () => {
    const host = await bootedHost();
    try {
      for (let index = 0; index < 65; index++) {
        await expect(internals(host).spawn("/bin/echo", ["echo"], {
          cwd: "/missing",
          ownedJob: { id: "refused", timeoutMs: 30_000 },
        })).rejects.toThrow("it cannot start in the directory /missing");
      }
      await expect(internals(host).readOwnedJob("refused")).rejects.toThrow("UNKNOWN_JOB");
      await internals(host).spawn("/bin/echo", ["echo", "launched"], {
        ownedJob: { id: "refused", timeoutMs: 30_000 },
      });
      const read = await awaitTermination(host, "refused");
      expect(read.status).toBe("completed");
      expect(decode(read, "stdout")).toContain("launched");
    } finally {
      await host.destroy();
    }
  }, 60_000);

  it("reports an unknown job rather than an empty one", async () => {
    const host = await bootedHost();
    try {
      await expect(internals(host).readOwnedJob("absent")).rejects.toThrow("UNKNOWN_JOB");
    } finally {
      await host.destroy();
    }
  }, 60_000);
});

describe.skipIf(!haveKernel || !havePrograms)("NodeComputer raw VFS surface", () => {
  it("lists a directory with the values the VFS holds", async () => {
    const host = await bootedHost();
    try {
      const entries = await host.readDirFromVfs("/bin");
      expect(entries).not.toBeNull();
      const echo = entries!.find((entry) => entry.name === "echo");
      expect(echo).toBeDefined();
      expect(echo!.mode & 0o777).toBe(0o755);
      expect(echo!.size).toBeGreaterThan(0);
      expect(await host.readDirFromVfs("/absent")).toBeNull();
    } finally {
      await host.destroy();
    }
  }, 60_000);
});
