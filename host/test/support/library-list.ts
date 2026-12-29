import {
  LIBRARIES_ANSWER as ANSWER, LIBRARIES_CHANGE as CHANGE, LIBRARIES_CHUNK_BYTES, LIBRARIES_HEADER as HEADER,
  LIBRARIES_LIBRARY as LIBRARY, LIBRARIES_OP as OP,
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
  let generation = 0, table = 0, tableGeneration = 0;
  let libraries: Uint8Array[] = [], changes: Uint8Array[] = [];
  const field = (record: Uint8Array, at: number): number => Number(new DataView(record.buffer).getBigUint64(at, true));
  const long = (...values: number[]): Uint8Array => new Uint8Array(BigUint64Array.from(values, BigInt).buffer);
  return (buffer: number, size: number, op: number, argument: number, after: number): number => {
    const record = readProcessBytes(memory, buffer, size).slice();
    if (op === OP.READ) {
      const newer = libraries.filter((library) => field(library, LIBRARY.NUMBER) > after);
      const later = changes.filter((change) => field(change, CHANGE.GENERATION) > after);
      const header = new Uint8Array(HEADER.BYTES), counts = new DataView(header.buffer);
      header.set(long(generation, table, tableGeneration));
      counts.setUint32(HEADER.NUMBERS, libraries.length, true);
      counts.setUint32(HEADER.LIBRARIES, newer.length, true);
      counts.setUint32(HEADER.CHANGES, later.length, true);
      const all = Buffer.concat([header, long(...libraries.map((library) => field(library, LIBRARY.NUMBER))), ...newer, ...later]);
      const part = new Uint8Array(all.subarray(argument, argument + size));
      writeProcessBytes(memory, buffer, part);
      return part.length;
    }
    const before = table;
    if (op === OP.ADD) {
      record.set(long(++generation), LIBRARY.NUMBER);
      libraries.push(record);
    } else if (op === OP.REMOVE) {
      const others = libraries.filter((library) => field(library, LIBRARY.NUMBER) !== argument);
      if (others.length === libraries.length) return -22;
      [libraries, generation] = [others, generation + 1];
    } else if (op === OP.CHANGE) {
      if (changes.length === MAX_CHANGES) return -28;
      record.set(long(++generation), CHANGE.GENERATION);
      changes.push(record);
      writeProcessBytes(memory, buffer, record);
      return 0;
    } else if (op === OP.SAVE) {
      [table, changes, tableGeneration] = [argument, [], ++generation];
    } else return -22;
    const answer = new Uint8Array(ANSWER.BYTES);
    answer.set(long(generation), ANSWER.GENERATION);
    answer.set(long(before), ANSWER.TABLE);
    answer.set(long(table !== 0 || changes.length > 0 ? 1 : 0), ANSWER.TABLE_CHANGED);
    writeProcessBytes(memory, buffer, answer);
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
