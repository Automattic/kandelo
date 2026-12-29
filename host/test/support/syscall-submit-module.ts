/**
 * The kernel's compiled `kandelo.syscall-submit` modules, fork resume
 * generator, retirement checks rewriter, network gateway and reader of Wasm
 * files, for tests that start a process Worker (or `centralizedWorkerMain`)
 * themselves instead of through a kernel worker entry.
 *
 * WHY a booted kernel: the modules ship only inside kernel.wasm
 * (crates/kernel/build/program_module.rs, build/private_module.rs) and the
 * kernel worker is their one reader, so tests take them from the same place
 * every host does.
 */
import { readFileSync } from "node:fs";
import { tryResolveBinary } from "../../node/src/binary-resolver";
import { CentralizedKernelWorker } from "../../src/kernel-worker";
import { NodePlatformIO } from "../../node/src/vfs/host-directories";
import type { WasmReader } from "../../src/program-facts";
import type { SyscallSubmitModules } from "../../src/syscall-submit";

let kernel: Promise<CentralizedKernelWorker> | undefined;

function bootedKernel(): Promise<CentralizedKernelWorker> {
  kernel ??= (async () => {
    const kernelPath = tryResolveBinary("kernel.wasm");
    if (!kernelPath) throw new Error("kernel.wasm is not built; the syscall submit modules ship inside it");
    const bytes = readFileSync(kernelPath);
    const booted = new CentralizedKernelWorker(
      {
        maxWorkers: 1, dataBufferSize: 65536, useSharedMemory: true,
        // Tests take the module; nothing launches through this Worker.
        retirementChecksWorker: () => ({
          postMessage() {}, onMessage() {}, onFailure() {}, terminate() {},
        }),
      },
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

/** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
 * The kernel's compiled retirement checks rewriter, which only a kernel
 * configured for an engine that needs it hands out. */
export async function kernelRetirementChecksModule(): Promise<WebAssembly.Module> {
  return (await bootedKernel()).retirementChecksModule()!;
}

/** The kernel's compiled fork resume generator, which also ships inside it. */
export async function kernelForkResumeModule(): Promise<WebAssembly.Module> {
  return (await bootedKernel()).forkResumeModule();
}

/** The kernel's compiled network gateway (crates/kandelo-net). */
export async function kernelNetGatewayModule(): Promise<WebAssembly.Module> {
  return (await bootedKernel()).netGatewayModule();
}

/** The kernel's reader of Wasm files (crates/wasm-artifact). */
export async function kernelWasmReader(): Promise<WasmReader> {
  return (await bootedKernel()).wasmReader();
}
