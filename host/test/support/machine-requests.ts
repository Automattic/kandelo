import { MACHINE_REQUEST_WIRE as WIRE, STRUCT_SIZE_WASM_STAT } from "../../src/generated/abi";
import type { CentralizedKernelWorker } from "../../src/kernel-worker";
import { encodeMachineRequest, MACHINE_REQUEST, readFileAnswer, readListing } from "../../src/machine-request";

/** What a request asks, for a test that stands in for the kernel. */
export function readMachineRequest(message: { record: Uint8Array }) {
  const { record } = message;
  const view = new DataView(record.buffer, record.byteOffset, record.byteLength);
  return {
    kind: view.getUint32(WIRE.kind, true),
    name: new TextDecoder().decode(record.subarray(WIRE.headerBytes)),
    values: Array.from({ length: WIRE.valueCount }, (_, index) => Number(view.getBigUint64(WIRE.values + 8 * index, true))),
  };
}

export function describeFile(mode: number, size: number): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(STRUCT_SIZE_WASM_STAT);
  const view = new DataView(bytes.buffer);
  view.setUint32(WIRE.description.st_mode, mode, true);
  view.setBigUint64(WIRE.description.st_size, BigInt(size), true);
  return bytes;
}

/** Ask a kernel Worker's class directly, without the page's side. */
function ask(worker: CentralizedKernelWorker, kind: number, path: string, values?: number[]): Promise<Uint8Array[]> {
  const all: Uint8Array[] = [];
  return new Promise((resolve, reject) => {
    worker.machineRequest(encodeMachineRequest(kind, path, values), (pieces, end) => {
      all.push(...pieces);
      if (end === 0) resolve(all);
      else if (end !== undefined) reject(new Error(`errno ${end}`));
    });
  });
}

export async function readMachineFile(worker: CentralizedKernelWorker, path: string) {
  return readFileAnswer(await ask(worker, MACHINE_REQUEST.readFile, path, [0, 1 << 20, 1]));
}

export async function listMachineDirectory(worker: CentralizedKernelWorker, path: string) {
  return readListing(await ask(worker, MACHINE_REQUEST.listDirectory, path));
}
