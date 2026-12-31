import {
  LIBRARIES_CHANGE as CHANGE, LIBRARIES_CHUNK_BYTES, LIBRARIES_HEADER as HEADER, LIBRARIES_OP as OP,
} from "../../src/generated/abi";
import { ProcessLibraries } from "../../src/program/process-libraries";
import { readProcessBytes, writeProcessBytes, type ProcessMemorySource } from "../../src/program/process-memory-views";

const MAX_CHANGES = 256;

/**
 * A stand-in for the list in the kernel (`crates/runtime-core/src/libraries.rs`,
 * which has its own tests): it answers a process's requests with a size or a
 * negative error number.
 */
export function libraryListAnswers(memory: ProcessMemorySource) {
  let generation = 0n, nextHandle = 2n, table = 0n, tableGeneration = 0n;
  let records: Uint8Array[] = [], changes: Uint8Array[] = [], told: Uint8Array[] = [];
  return (buffer: number, size: number, op: number, argument: number, after: number): number => {
    const record = readProcessBytes(memory, buffer, size).slice();
    const written = record.slice(), view = new DataView(written.buffer);
    if (op === OP.READ) {
      const later = changes.filter((change) => new DataView(change.buffer).getBigUint64(CHANGE.GENERATION, true) > BigInt(after));
      const header = new DataView(new ArrayBuffer(HEADER.BYTES));
      header.setBigUint64(HEADER.GENERATION, generation, true);
      header.setBigUint64(HEADER.NEXT_HANDLE, nextHandle, true);
      header.setBigUint64(HEADER.TABLE, table, true);
      header.setBigUint64(HEADER.TABLE_GENERATION, tableGeneration, true);
      header.setUint32(HEADER.RECORDS, records.length, true);
      header.setUint32(HEADER.CHANGES, later.length, true);
      const all = Buffer.concat([new Uint8Array(header.buffer), ...records, ...later]).subarray(argument, argument + size);
      writeProcessBytes(memory, buffer, new Uint8Array(all));
      return all.length;
    }
    if (op === OP.PUT || op === OP.COMMIT) {
      if (after === 0) told = [];
      if (after !== told.length) return -22;
      for (let at = 0, length: number; at < size && (length = view.getUint32(at, true)) !== 0; at += length) {
        told.push(record.slice(at, at + length));
      }
    }
    if (op === OP.PUT) return 0;
    if (op === OP.COMMIT) {
      [records, nextHandle] = [told, BigInt(argument)];
      view.setBigUint64(0, ++generation, true);
      view.setBigUint64(8, table !== 0n || changes.length > 0 ? 1n : 0n, true);
    } else if (op === OP.CHANGE) {
      if (changes.length === MAX_CHANGES) return -28;
      view.setBigUint64(CHANGE.GENERATION, ++generation, true);
      changes.push(written);
    } else if (op === OP.SAVE) {
      view.setBigUint64(0, tableGeneration = ++generation, true);
      view.setBigUint64(8, table, true);
      [table, changes] = [BigInt(argument), []];
    } else return -22;
    writeProcessBytes(memory, buffer, written);
    return 0;
  };
}

/** Lists over that stand-in, for tests of what a Worker does with them. `worker`
 * gives another Worker of the same process. */
export function libraryListFixture(memory = new WebAssembly.Memory({ initial: 8 })) {
  const answer = libraryListAnswers(memory);
  const allocated = new Map<number, number>();
  const requests: number[] = [];
  /** An error number with which the kernel answers instead. */
  const refusal = { errno: 0 };
  let published = 0, next = 4 * 65536;
  let workers = 0;
  const worker = (): ProcessLibraries => new ProcessLibraries({
    memory,
    buffer: 65536 + workers++ * LIBRARIES_CHUNK_BYTES,
    request: (_number, args) => {
      const [buffer, size, op, argument, after] = args.map(Number);
      requests.push(op!);
      const result = refusal.errno ? -refusal.errno : answer(buffer!, size!, op!, argument!, after!);
      return result < 0 ? { result: -1, errno: -result } : { result, errno: 0 };
    },
    allocate: (bytes) => {
      const address = next;
      next += Math.ceil(bytes / 8) * 8;
      allocated.set(address, bytes);
      return address;
    },
    deallocate: (address, bytes) => {
      if (allocated.get(address) !== bytes) throw new Error(`no mapping of ${bytes} bytes at ${address}`);
      allocated.delete(address);
    },
    published: { read: () => published, write: (value) => { published = value; } },
  });
  return { memory, worker, allocated, requests, refusal };
}
