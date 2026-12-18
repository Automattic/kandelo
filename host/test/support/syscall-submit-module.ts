/**
 * The kernel's compiled `kandelo.syscall-submit.v1` module, for tests that
 * start a process Worker (or `centralizedWorkerMain`) themselves instead of
 * through a kernel worker entry.
 *
 * WHY a booted kernel: the module ships only inside kernel.wasm
 * (crates/kernel/build/syscall_submit.rs) and the kernel worker is the one
 * reader of it, so tests take it from the same place every host does.
 */
import { readFileSync } from "node:fs";
import { tryResolveBinary } from "../../src/binary-resolver";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../src/platform/node";

let cached: Promise<WebAssembly.Module> | undefined;

export function kernelSyscallSubmitModule(): Promise<WebAssembly.Module> {
  cached ??= (async () => {
    const kernelPath = tryResolveBinary("kernel.wasm");
    if (!kernelPath) throw new Error("kernel.wasm is not built; the syscall submit module ships inside it");
    const bytes = readFileSync(kernelPath);
    const kernel = new CentralizedKernelWorker(
      { maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true },
      new NodePlatformIO(),
      {},
    );
    await kernel.init(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength));
    return kernel.syscallSubmitModule();
  })();
  return cached;
}
