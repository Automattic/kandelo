import { COMPUTER_REQUEST_WIRE as WIRE, STRUCT_SIZE_WASM_STAT } from "../../src/generated/abi";
import type { KernelDriver } from "../../src/kernel/driver";
import { AnswerReader, halves, isGone, joinPieces, COMPUTER_REQUEST, readFileAnswer, readListing } from "../../src/shared/request-record";

/** What a request asks, for a test that stands in for the kernel. */
export function readComputerRequest(message: { record: Uint8Array }) {
  const { record } = message;
  const body = WIRE.headerBytes + new DataView(record.buffer, record.byteOffset).getUint32(WIRE.nameLength, true);
  const view = new DataView(record.buffer, record.byteOffset, record.byteLength);
  return {
    kind: view.getUint32(WIRE.kind, true),
    name: new TextDecoder().decode(record.subarray(WIRE.headerBytes, body)),
    body: record.subarray(body),
    values: Array.from({ length: WIRE.valueCount }, (_, index) => Number(view.getBigUint64(WIRE.values + 8 * index, true))),
  };
}

/** Changes as the kernel tells of them. */
export function describeChanges(changes: readonly { kind: "modify" | "delete"; path: string }[]): Uint8Array<ArrayBuffer> {
  return new Uint8Array(changes.flatMap(({ kind, path }) => {
    const name = new TextEncoder().encode(path);
    const length = new Uint8Array(4);
    new DataView(length.buffer).setUint32(0, name.length, true);
    return [kind === "delete" ? WIRE.removed : WIRE.changed, ...length, ...name];
  }));
}

export function describeFile(mode: number, size: number): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(STRUCT_SIZE_WASM_STAT);
  const view = new DataView(bytes.buffer);
  view.setUint32(WIRE.description.st_mode, mode, true);
  view.setBigUint64(WIRE.description.st_size, BigInt(size), true);
  return bytes;
}

export async function readComputerFile(worker: KernelDriver, path: string) {
  return readFileAnswer(await worker.requests.ask(COMPUTER_REQUEST.readFile, path, [0, 1 << 20, 1]));
}

export async function listComputerDirectory(worker: KernelDriver, path: string) {
  return readListing(await worker.requests.ask(COMPUTER_REQUEST.listDirectory, path));
}

export async function writeComputerFile(worker: KernelDriver, path: string, data: Uint8Array, mode = 0o644) {
  await worker.requests.ask(COMPUTER_REQUEST.writeFile, path, [mode, data.byteLength], data);
}

/** The size of the kernel's own memory in pages of 64 KiB. */
export async function kernelMemoryPages(worker: KernelDriver): Promise<number> {
  return new AnswerReader(joinPieces(await worker.requests.ask(COMPUTER_REQUEST.kernelMemory, ""))).number() / 65_536;
}

export async function forkCount(worker: KernelDriver, pid: number): Promise<bigint> {
  return BigInt(new AnswerReader(joinPieces(await worker.requests.ask(COMPUTER_REQUEST.forkCount, "", [pid]))).number());
}

/** Give a program standard input, and with `last` its end. Resolves once the
 * program's pipe has taken all of it. */
export async function giveInput(worker: KernelDriver, pid: number, data: Uint8Array, last = false) {
  await worker.requests.ask(COMPUTER_REQUEST.giveInput, "", [pid, data.byteLength, last ? 1 : 0], data);
}

export async function reportInput(worker: KernelDriver, records: Uint8Array) {
  await worker.requests.ask(COMPUTER_REQUEST.reportInput, "", [records.byteLength], records);
}

/** Report the first CRTC's display, in device pixels. */
export async function reportDisplay(worker: KernelDriver, width: number, height: number) {
  await worker.requests.ask(COMPUTER_REQUEST.reportDisplay, "", [1, halves(width * 256, height * 256)]);
}

/** Resolves false if there is no such process. */
export function signalProcess(worker: KernelDriver, pid: number, signum: number): Promise<boolean> {
  return worker.requests.ask(COMPUTER_REQUEST.signal, "", [pid, signum]).then(() => true, (error: unknown) => {
    if (isGone(error)) return false;
    throw error;
  });
}
