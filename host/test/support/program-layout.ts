import { readFileSync } from "node:fs";
import { resolveBinary } from "../../node/src/binary-resolver";
import { CAPTURED_STDIO, CentralizedKernelWorker } from "../../src/kernel-worker";
import type { ProcessLayout } from "../../src/process-layout";
import { NodePlatformIO } from "../../node/src/vfs/host-directories";
import { layOutProgram } from "./test-process";

/** The memory the kernel gives a program when it starts, in bytes. */
export async function initialAddressSpaceBytes(programPath: string): Promise<number> {
  return (await programLayout(readFileSync(programPath))).initialPages * 65_536;
}

async function programLayout(program: Uint8Array): Promise<ProcessLayout> {
  const worker = new CentralizedKernelWorker(
    { maxWorkers: 1, dataBufferSize: 65_536, useSharedMemory: true },
    new NodePlatformIO(),
  );
  const kernel = readFileSync(resolveBinary("kernel.wasm"));
  await worker.init(kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength));
  return layOutProgram(worker, worker.createProcess(CAPTURED_STDIO), program);
}
