import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { ABI_SYSCALLS } from "../src/generated/abi";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";

// grouped-sdk-execution.test.ts runs grouped programs on a fixture that
// creates their Workers itself. These run through NodeComputer, whose
// Worker supervisor owns the Workers, as applications do.
interface GroupedRun {
  status: number;
  stdout: string;
  stderr: string;
  served(nr: number): number;
  fellBack(nr: number): number;
}

async function runGrouped(source: string, directSyscalls: boolean, copyOnWrite = false): Promise<GroupedRun> {
  const fixture = compileSdkFixture(new URL(`./fixtures/${source}`, import.meta.url), ["-pthread"], { forkInstrument: true });
  let host: NodeComputer | undefined;
  try {
    const path = `${fixture.programPath}.grouped.wasm`;
    execFileSync(fileURLToPath(new URL("../../sdk/bin/wasm32posix-shared-memory", import.meta.url)),
      [fixture.programPath, "-o", path], { stdio: "pipe" });
    const image = KandeloImageFs.create();
    image.mkdir("/tmp", 0o1777);
    const rootfsImage = await image.saveImage();
    image.reset();
    let stdout = "", stderr = "";
    host = new NodeComputer({
      maxProgramMemoryBytes: 128 * 1024 * 1024,
      onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
    }, {
      kernelMaxPages: 1024,
      memoryGroups: TEST_MEMORY_GROUPS,
      directSyscalls,
    });
    await host.start({ from: rootfsImage });
    const status = await (await internals(host).spawn(Uint8Array.from(readFileSync(path)).buffer, [source], {
      memoryGroup: memoryGroupOfPages(2048, { maximumProcesses: 4, maximumTasks: 8, copyOnWrite }),
      stdin: new Uint8Array(),
    })).exit;
    const counts = await internals(host).getDirectSyscallCounts();
    const count = (nr: number) => counts?.find((entry) => entry.nr === nr);
    return { status, stdout, stderr,
      served: (nr) => count(nr)?.direct ?? 0, fellBack: (nr) => count(nr)?.fallback ?? 0 };
  } finally {
    await host?.destroy().catch(() => {});
    fixture.cleanup();
  }
}

describe("a program in a shared-memory group on NodeComputer", () => {
  it("runs its eligible syscalls in its own Workers", async () => {
    const run = await runGrouped("grouped-sdk-in-thread.c", true);
    expect(run).toMatchObject({ status: 0, stderr: "" });
    expect(run.stdout).toContain("grouped-sdk-in-thread PASS");
    expect(run.served(ABI_SYSCALLS.Getpid)).toBeGreaterThanOrEqual(1000);
    expect(run.served(ABI_SYSCALLS.Write)).toBeGreaterThanOrEqual(101);
    expect(run.served(ABI_SYSCALLS.Read)).toBeGreaterThanOrEqual(100);
    expect(run.fellBack(ABI_SYSCALLS.Read)).toBeGreaterThanOrEqual(1);
  }, 120_000);

  it("runs them while it uses its group's own shared mappings", async () => {
    const run = await runGrouped("grouped-sdk-shared-in-thread.c", true);
    expect(run).toMatchObject({ status: 0, stderr: "" });
    expect(run.stdout).toContain("grouped-sdk-shared-in-thread PASS");
    // Every getpid but the first comes after the mappings exist.
    expect(run.served(ABI_SYSCALLS.Getpid)).toBeGreaterThanOrEqual(1000);
    expect(run.fellBack(ABI_SYSCALLS.Getpid)).toBe(0);
    expect(run.served(ABI_SYSCALLS.Write)).toBeGreaterThanOrEqual(200);
    // The mapped file's bytes are in group storage, which only the channel reaches.
    expect(run.served(ABI_SYSCALLS.Pread)).toBe(0);
    expect(run.fellBack(ABI_SYSCALLS.Pread)).toBe(1);
  }, 120_000);

  it.each([[true, 1], [false, 0]])("after a fork, reads into the same page in the thread (pages shared: %s)", async (copyOnWrite, first) => {
    const run = await runGrouped("grouped-sdk-copy-on-write-in-thread.c", true, copyOnWrite);
    expect(run).toMatchObject({ status: 0, stderr: "" });
    expect(run.stdout).toContain("grouped-sdk-copy-on-write-in-thread PASS");
    // Only the kernel's Worker gives the program a page of its own.
    expect(run.fellBack(ABI_SYSCALLS.Pread)).toBe(first);
    expect(run.served(ABI_SYSCALLS.Pread)).toBe(100 - first);
  }, 120_000);

  it("runs the same program on the channel with direct syscalls off", async () => {
    const run = await runGrouped("grouped-sdk-in-thread.c", false);
    expect(run).toMatchObject({ status: 0, stderr: "" });
    expect(run.stdout).toContain("grouped-sdk-in-thread PASS");
    expect(run.served(ABI_SYSCALLS.Getpid)).toBe(0);
  }, 120_000);
});
