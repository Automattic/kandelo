/**
 * The kernel's compiled `kandelo.syscall-submit` modules and fork resume
 * generator, for tests that start a process Worker (or
 * `centralizedWorkerMain`) themselves instead of through a kernel worker
 * entry.
 *
 * WHY a booted kernel: the modules ship only inside kernel.wasm
 * (crates/kernel/build/syscall_submit.rs, build/fork_resume.rs) and the
 * kernel worker is their one reader, so tests take them from the same place
 * every host does.
 */
import { readFileSync } from "node:fs";
import { tryResolveBinary } from "../../src/binary-resolver";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../src/platform/node";
import type { SyscallSubmitModules } from "../../src/syscall-submit";

let kernel: Promise<CentralizedKernelWorker> | undefined;

function bootedKernel(): Promise<CentralizedKernelWorker> {
  kernel ??= (async () => {
    const kernelPath = tryResolveBinary("kernel.wasm");
    if (!kernelPath) throw new Error("kernel.wasm is not built; the syscall submit modules ship inside it");
    const bytes = readFileSync(kernelPath);
    const booted = new CentralizedKernelWorker(
      { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true },
      new NodePlatformIO(),
      {},
    );
    await booted.init(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength));
    return booted;
  })();
  return kernel;
}

export async function kernelSyscallSubmitModules(): Promise<SyscallSubmitModules> {
  return (await bootedKernel()).syscallSubmitModules();
}

/** The kernel's compiled fork resume generator, which also ships inside it. */
export async function kernelForkResumeModule(): Promise<WebAssembly.Module> {
  return (await bootedKernel()).forkResumeModule();
}
