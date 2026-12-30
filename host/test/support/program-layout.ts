import { readFileSync } from "node:fs";
import { resolveBinary } from "../../src/shared/binary-resolver";
import { KernelDriver } from "../../src/kernel/driver";
import type { ProcessLayout } from "../../src/kernel/process-layout";
import { NodePlatformIO } from "../../src/vfs/host-directories";
import { layOutProgram } from "./test-process";

/** The memory the kernel gives a program when it starts, in bytes. */
export async function initialAddressSpaceBytes(programPath: string): Promise<number> {
  return (await programLayout(readFileSync(programPath))).initialPages * 65_536;
}

async function programLayout(program: Uint8Array): Promise<ProcessLayout> {
  const worker = new KernelDriver(
    {},
    new NodePlatformIO(),
  );
  const kernel = readFileSync(resolveBinary("kernel.wasm"));
  await worker.init(kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength));
  return layOutProgram(worker, worker.createProcess(), program);
}
