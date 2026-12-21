/**
 * The kernel's compiled `kandelo.syscall-submit` modules, for tests that
 * start a process Worker (or `centralizedWorkerMain`) themselves instead of
 * through a kernel worker entry.
 *
 * WHY a booted kernel: the modules ship only inside kernel.wasm
 * (crates/kernel/build/syscall_submit.rs) and the kernel worker is the one
 * reader of it, so tests take it from the same place every host does.
 */
import { readFileSync } from "node:fs";
import { tryResolveBinary } from "../../src/binary-resolver";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../src/platform/node";
import type { SyscallSubmitModules } from "../../src/syscall-submit";

let cached: Promise<SyscallSubmitModules> | undefined;

export function kernelSyscallSubmitModules(): Promise<SyscallSubmitModules> {
  cached ??= (async () => {
    const kernelPath = tryResolveBinary("kernel.wasm");
    if (!kernelPath) throw new Error("kernel.wasm is not built; the syscall submit modules ship inside it");
    const bytes = readFileSync(kernelPath);
    const kernel = new CentralizedKernelWorker(
      { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true },
      new NodePlatformIO(),
      {},
    );
    await kernel.init(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength));
    return kernel.syscallSubmitModules();
  })();
  return cached;
}
