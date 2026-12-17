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

let directKernel: Uint8Array;
let direct: ReturnType<typeof compileSdkFixture>;
let plain: ReturnType<typeof compileSdkFixture>;

function counted(counts: DirectSyscallCount[] | null | undefined, nr: number): DirectSyscallCount {
  return counts?.find(count => count.nr === nr) ?? { nr, direct: 0, fallback: 0 };
}

beforeAll(() => {
  directKernel = directEntryKernel();
  direct = compileSdkFixture(probe, ["--kandelo-direct-syscalls"]);
  plain = compileSdkFixture(probe);
}, 600_000);

afterAll(() => {
  direct?.cleanup();
  plain?.cleanup();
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
});
