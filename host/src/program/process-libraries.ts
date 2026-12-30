/**
 * The process's list of loaded libraries and of changes in its function table,
 * which the kernel keeps (`crates/runtime-core/src/libraries.rs`): this Worker
 * tells the kernel what it changed, and reads what others changed.
 *
 * WHY TypeScript: it turns the objects of the JavaScript linker into the
 * kernel's records and back, and only this realm can find a library's compiled
 * image. It goes as the linker's own state moves to Rust.
 */
import { processDataView, readProcessBytes, writeProcessBytes, type ProcessMemorySource } from "./process-memory-views";
import type { DylinkForkLibraryState, DylinkForkState, DylinkForkTransactionState } from "./dylink";
import {
  EXTENSION_REQUEST_LIBRARIES,
  LIBRARIES_CHUNK_BYTES, LIBRARIES_CHANGE as CHANGE, LIBRARIES_HEADER as HEADER, LIBRARIES_KIND as KIND,
  LIBRARIES_LIBRARY as LIBRARY, LIBRARIES_OP as OP, LIBRARIES_OPENING as OPENING,
} from "../generated/abi";
import { digestOfModuleBytes, isImageOfEveryThread, libraryImageByTemplateId } from "./library-image";

const ENOSPC = 28;
/** In the kernel's order, from 1. */
const STAGES = ["bootstrap", "relocations", "constructors"] as const;
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });
const padded = (bytes: number): number => Math.ceil(bytes / 8) * 8;

export interface TableChange {
  readonly activationId: number;
  readonly ownerId: number;
  readonly start: number;
  readonly tableLength: number;
  readonly runs: readonly {
    readonly length: number;
    /** Null for empty slots. */
    readonly function: Readonly<{ activationId: number; ordinal: number }> | null;
  }[];
}

export interface LibraryList extends DylinkForkState {
  /** Counts every change of the list or the table. Zero before the first. */
  readonly generation: number;
  /** Where the whole table was saved, or 0, and in which generation. */
  readonly savedTable: number;
  readonly savedTableGeneration: number;
  /** What was changed after that, in order. */
  readonly tableChanges: readonly (TableChange & { readonly generation: number })[];
}

/** What a Worker has to know of a list it has just told. */
export interface PublishedLibraries {
  readonly generation: number;
  /** The program changed the table by itself before. */
  readonly tableChanged: boolean;
}

export interface ProcessLibrariesOptions {
  readonly memory: ProcessMemorySource;
  /** Where in it this thread has `LIBRARIES_CHUNK_BYTES` for its requests. */
  readonly buffer: number;
  request(number: number, args: readonly (number | bigint)[]): { result: number; errno: number };
  allocate(bytes: number): number;
  deallocate(address: number, bytes: number): void;
  /** The word that the program's own code reads to see that there is something
   * new. */
  readonly published: { read(): number; write(generation: number): void };
}

interface Stored { readonly address: number; readonly bytes: number }

/** A record while it is written. */
class RecordWriter {
  readonly bytes: Uint8Array<ArrayBuffer>;
  readonly view: DataView;
  constructor(kind: number, fixed: number, more: readonly Uint8Array[]) {
    this.bytes = new Uint8Array(more.reduce((length, part) => length + part.length, fixed));
    this.view = new DataView(this.bytes.buffer);
    this.u32(0, this.bytes.length);
    this.u32(4, kind);
    for (const part of more) {
      this.bytes.set(part, fixed);
      fixed += part.length;
    }
  }
  u32(at: number, value: number): void { this.view.setUint32(at, value, true); }
  u64(at: number, value: number): void { this.view.setBigUint64(at, BigInt(value), true); }
}

function joined(parts: readonly Uint8Array[], length: number): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(length);
  let at = 0;
  for (const part of parts) {
    bytes.set(part, at);
    at += part.length;
  }
  return bytes;
}

const digestText = (digest: Uint8Array): string => digest.join();

export class ProcessLibraries {
  /** Where other Workers find bytes that they may have no image of, by digest,
   * as of a generation. */
  #stored: { generation: number; readonly bytes: ReadonlyMap<string, Stored> } = { generation: 0, bytes: new Map() };

  constructor(private readonly options: ProcessLibrariesOptions) {}

  /** Which change was the last. The caller holds the process's lock for
   * libraries while it uses the answer. */
  generation(): number {
    return this.options.published.read();
  }

  /** The list, with the table changes later than generation `after`. */
  read(after = 0): LibraryList {
    const { view, bytes } = this.#copy(after);
    const u32 = (at: number): number => view.getUint32(at, true);
    const u64 = (at: number): number => Number(view.getBigUint64(at, true));
    const libraries: DylinkForkLibraryState[] = [];
    const transactions: DylinkForkTransactionState[] = [];
    let at: number = HEADER.BYTES;
    const text = (from: number, length: number): string => decoder.decode(bytes.slice(from, from + length));
    for (let count = u32(HEADER.RECORDS); count > 0; count--, at += u32(at)) {
      if (u32(at + 4) === KIND.OPENING) {
        transactions.push(this.#withBytes({
          token: u32(at + OPENING.TOKEN),
          name: text(at + OPENING.BYTES, u32(at + OPENING.NAME_BYTES)),
          globalVisibility: (u32(at + OPENING.FLAGS) & LIBRARY.FLAG_GLOBAL) !== 0,
        }, bytes.slice(at + OPENING.IMAGE, at + OPENING.IMAGE + 32), u64(at + OPENING.STORED), u64(at + OPENING.STORED_BYTES)));
        continue;
      }
      const nameBytes = u32(at + LIBRARY.NAME_BYTES), providerBytes = u32(at + LIBRARY.PROVIDERS_BYTES);
      const names = at + LIBRARY.BYTES, mappings = names + padded(nameBytes + providerBytes);
      const providers: string[] = [];
      for (let from = names + nameBytes; from < names + nameBytes + providerBytes; from += 4 + u32(from)) {
        providers.push(text(from + 4, u32(from)));
      }
      const flags = u32(at + LIBRARY.FLAGS), opening = u32(at + LIBRARY.OPENING);
      const or = (value: number): number | undefined => value || undefined;
      libraries.push(this.#withBytes({
        name: text(names, nameBytes),
        memoryBase: u64(at + LIBRARY.MEMORY),
        tableBase: u64(at + LIBRARY.TABLE),
        tlsBase: or(u64(at + LIBRARY.TLS)),
        activationId: or(u32(at + LIBRARY.ACTIVATION)),
        globalVisibility: (flags & LIBRARY.FLAG_GLOBAL) !== 0,
        committedGlobalRoot: (flags & LIBRARY.FLAG_GLOBAL_ROOT) !== 0 || undefined,
        providerDependencies: providers,
        allocations: Array.from({ length: u32(at + LIBRARY.MAPPINGS) }, (_, index) => {
          const [address, size, mappingAddress, mappingSize] = [0, 8, 16, 24].map((field) => u64(mappings + index * 32 + field));
          return { address: address!, size: size!, mappingAddress: mappingAddress!, mappingSize: mappingSize! };
        }),
        handle: or(u32(at + LIBRARY.HANDLE)),
        refCount: or(u32(at + LIBRARY.REFERENCES)),
        initialization: opening === 0 ? undefined : {
          transactionToken: opening,
          stage: STAGES[u32(at + LIBRARY.STAGE) - 1]!,
          tableIndex: u64(at + LIBRARY.ENTRY),
        },
      }, bytes.slice(at + LIBRARY.IMAGE, at + LIBRARY.IMAGE + 32), u64(at + LIBRARY.STORED), u64(at + LIBRARY.STORED_BYTES)));
    }
    const tableChanges = Array.from({ length: u32(HEADER.CHANGES) }, () => {
      const change = at;
      at += u32(at);
      return {
        generation: u64(change + CHANGE.GENERATION),
        activationId: u32(change + CHANGE.ACTIVATION),
        ownerId: u32(change + CHANGE.OWNER),
        start: u64(change + CHANGE.START),
        tableLength: u64(change + CHANGE.TABLE_LENGTH),
        runs: Array.from({ length: (at - change - CHANGE.BYTES) / CHANGE.RUN_BYTES }, (_, index) => {
          const run = change + CHANGE.BYTES + index * CHANGE.RUN_BYTES;
          const ordinal = u32(run + 12);
          return {
            length: u64(run),
            function: ordinal === 0 ? null : { activationId: u32(run + 8), ordinal: ordinal - 1 },
          };
        }),
      };
    });
    return {
      generation: u64(HEADER.GENERATION),
      nextHandle: u64(HEADER.NEXT_HANDLE),
      savedTable: u64(HEADER.TABLE),
      savedTableGeneration: u64(HEADER.TABLE_GENERATION),
      libraries, transactions, tableChanges,
    };
  }

  /** Make `state` the process's list. The caller holds its lock. */
  sync(state: DylinkForkState): PublishedLibraries {
    if (this.#stored.generation !== this.generation()) this.#copy(Number.MAX_SAFE_INTEGER);
    const before = this.#stored.bytes;
    const kept = new Map<string, Stored>();
    try {
      return this.#tell(state, before, kept);
    } catch (error) {
      // Unless the kernel has it, the process keeps its old list, and nobody
      // else knows of what was stored for the new one.
      if (this.#stored.bytes !== kept) {
        for (const [key, { address, bytes }] of kept) if (!before.has(key)) this.options.deallocate(address, bytes);
      }
      throw error;
    }
  }

  #tell(state: DylinkForkState, before: ReadonlyMap<string, Stored>, kept: Map<string, Stored>): PublishedLibraries {
    const store = (moduleBytes: Readonly<Uint8Array>): { digest: Uint8Array; address: number; bytes: number } => {
      const digest = digestOfModuleBytes(moduleBytes);
      if (isImageOfEveryThread(moduleBytes)) return { digest, address: 0, bytes: 0 };
      const key = digestText(digest);
      let stored = kept.get(key) ?? before.get(key);
      if (stored === undefined) {
        const address = this.options.allocate(moduleBytes.length);
        writeProcessBytes(this.options.memory, address, moduleBytes as Uint8Array);
        stored = { address, bytes: moduleBytes.length };
      }
      kept.set(key, stored);
      return { digest, ...stored };
    };
    let batch: Uint8Array[] = [], length = 0, told = 0;
    for (const record of [
      ...state.libraries.map((library) => libraryRecord(library, store(library.moduleBytes))),
      ...(state.transactions ?? []).map((opening) => openingRecord(opening, store(opening.moduleBytes))),
    ]) {
      if (length + record.length > LIBRARIES_CHUNK_BYTES) {
        this.#send(OP.PUT, joined(batch, length), 0, told);
        told += batch.length;
        [batch, length] = [[], 0];
      }
      batch.push(record);
      length += record.length;
    }
    // Nearly always all of it is in this one request. The answer needs 16 bytes.
    this.#send(OP.COMMIT, joined(batch, Math.max(length, 16)), state.nextHandle, told);
    this.#publish();
    const answer = processDataView(this.options.memory, this.options.buffer, 16);
    const [generation, changed] = [0, 8].map((at) => Number(answer.getBigUint64(at, true)));
    this.#stored = { generation: generation!, bytes: kept };
    for (const [key, { address, bytes }] of before) if (!kept.has(key)) this.options.deallocate(address, bytes);
    return { generation: generation!, tableChanged: changed !== 0 };
  }

  /** Add a change of the table. False when there are too many: then save the
   * whole table. */
  addTableChange(change: TableChange): boolean {
    const runs = new Uint8Array(change.runs.length * CHANGE.RUN_BYTES);
    const view = new DataView(runs.buffer);
    change.runs.forEach((run, index) => {
      const at = index * CHANGE.RUN_BYTES;
      view.setBigUint64(at, BigInt(run.length), true);
      view.setUint32(at + 8, run.function?.activationId ?? 0, true);
      view.setUint32(at + 12, run.function ? run.function.ordinal + 1 : 0, true);
    });
    const record = new RecordWriter(KIND.CHANGE, CHANGE.BYTES, [runs]);
    record.u32(CHANGE.ACTIVATION, change.activationId);
    record.u32(CHANGE.OWNER, change.ownerId);
    record.u64(CHANGE.START, change.start);
    record.u64(CHANGE.TABLE_LENGTH, change.tableLength);
    if (record.bytes.length > LIBRARIES_CHUNK_BYTES) return false;
    const errno = this.#ask(OP.CHANGE, record.bytes);
    if (errno === ENOSPC) return false;
    if (errno !== 0) throw this.#failure(OP.CHANGE, errno);
    this.#publish(CHANGE.GENERATION);
    return true;
  }

  /** The whole table was saved at `address`. Returns where it was before, or 0. */
  tableSaved(address: number): number {
    this.#send(OP.SAVE, new Uint8Array(16), address);
    this.#publish();
    return Number(processDataView(this.options.memory, this.options.buffer, 16).getBigUint64(8, true));
  }

  #learnStored(view: DataView, bytes: Uint8Array): void {
    const stored = new Map<string, Stored>();
    let at: number = HEADER.BYTES;
    for (let count = view.getUint32(HEADER.RECORDS, true); count > 0; count--, at += view.getUint32(at, true)) {
      const fields = view.getUint32(at + 4, true) === KIND.OPENING ? OPENING : LIBRARY;
      const address = Number(view.getBigUint64(at + fields.STORED, true));
      if (address === 0) continue;
      stored.set(digestText(bytes.subarray(at + fields.IMAGE, at + fields.IMAGE + 32)), {
        address, bytes: Number(view.getBigUint64(at + fields.STORED_BYTES, true)),
      });
    }
    this.#stored = { generation: Number(view.getBigUint64(HEADER.GENERATION, true)), bytes: stored };
  }

  #copy(after: number): { view: DataView; bytes: Uint8Array<ArrayBuffer> } {
    const parts: Uint8Array[] = [];
    let length = 0;
    for (;;) {
      const { result, errno } = this.#request(OP.READ, LIBRARIES_CHUNK_BYTES, length, after);
      if (errno !== 0) throw this.#failure(OP.READ, errno);
      parts.push(new Uint8Array(readProcessBytes(this.options.memory, this.options.buffer, result)));
      length += result;
      if (result < LIBRARIES_CHUNK_BYTES) break;
    }
    const bytes = joined(parts, length), view = new DataView(bytes.buffer);
    this.#learnStored(view, bytes);
    return { view, bytes };
  }

  /** The program's code may see the new generation only now that the list is
   * whole. */
  #publish(at = 0): void {
    const generation = Number(processDataView(this.options.memory, this.options.buffer, at + 8).getBigUint64(at, true));
    // A change of the table by this Worker moves no library's bytes.
    if (this.#stored.generation === this.generation()) this.#stored.generation = generation;
    this.options.published.write(generation);
  }

  #send(op: number, record: Uint8Array, argument = 0, after = 0): void {
    const errno = this.#ask(op, record, argument, after);
    if (errno !== 0) throw this.#failure(op, errno);
  }

  #ask(op: number, record: Uint8Array, argument = 0, after = 0): number {
    if (record.length > LIBRARIES_CHUNK_BYTES) throw new RangeError("a library has too many names or mappings");
    writeProcessBytes(this.options.memory, this.options.buffer, record);
    return this.#request(op, record.length, argument, after).errno;
  }

  #request(op: number, size: number, argument = 0, after = 0): { result: number; errno: number } {
    return this.options.request(EXTENSION_REQUEST_LIBRARIES, [this.options.buffer, size, op, argument, after]);
  }

  #failure(op: number, errno: number): Error {
    return new Error(`the kernel refused request ${op} for the process's libraries (errno ${errno})`);
  }

  /** A library's bytes are looked up when they are needed: most Workers already
   * have an instance of it. */
  #withBytes<State>(state: State, digest: Uint8Array<ArrayBuffer>, stored: number, storedBytes: number): State & {
    readonly digest: Uint8Array; readonly moduleBytes: Uint8Array;
  } {
    const { memory } = this.options;
    return Object.defineProperty({ ...state, digest }, "moduleBytes", {
      enumerable: true,
      get(): Uint8Array {
        const image = libraryImageByTemplateId(digest);
        if (image) return new Uint8Array(image.bytes);
        if (stored === 0) throw new Error("this Worker holds no image for a library of its process");
        return readProcessBytes(memory, stored, storedBytes).slice();
      },
    }) as State & { digest: Uint8Array; moduleBytes: Uint8Array };
  }
}

type StoredBytes = Readonly<{ digest: Uint8Array; address: number; bytes: number }>;

function libraryRecord(state: DylinkForkLibraryState, stored: StoredBytes): Uint8Array<ArrayBuffer> {
  const name = encoder.encode(state.name);
  const providers = Uint8Array.from((state.providerDependencies ?? []).flatMap((provider) => {
    const bytes = encoder.encode(provider);
    return [...new Uint8Array(Uint32Array.of(bytes.length).buffer), ...bytes];
  }));
  const names = new Uint8Array(padded(name.length + providers.length));
  names.set(name);
  names.set(providers, name.length);
  const allocations = state.allocations ?? [];
  const mappings = new BigUint64Array(allocations.flatMap((allocation) =>
    [allocation.address, allocation.size, allocation.mappingAddress, allocation.mappingSize].map(BigInt)));
  const record = new RecordWriter(KIND.LIBRARY, LIBRARY.BYTES, [names, new Uint8Array(mappings.buffer)]);
  record.u32(LIBRARY.NAME_BYTES, name.length);
  record.u32(LIBRARY.PROVIDERS_BYTES, providers.length);
  record.u32(LIBRARY.MAPPINGS, allocations.length);
  record.u32(LIBRARY.FLAGS, (state.globalVisibility ? LIBRARY.FLAG_GLOBAL : 0)
    | (state.committedGlobalRoot ? LIBRARY.FLAG_GLOBAL_ROOT : 0));
  record.u32(LIBRARY.ACTIVATION, state.activationId ?? 0);
  record.u32(LIBRARY.HANDLE, state.handle ?? 0);
  record.u32(LIBRARY.REFERENCES, state.refCount ?? 0);
  if (state.initialization) {
    record.u32(LIBRARY.OPENING, state.initialization.transactionToken);
    record.u32(LIBRARY.STAGE, STAGES.indexOf(state.initialization.stage) + 1);
    record.u64(LIBRARY.ENTRY, state.initialization.tableIndex);
  }
  record.u64(LIBRARY.MEMORY, state.memoryBase);
  record.u64(LIBRARY.TABLE, state.tableBase);
  record.u64(LIBRARY.TLS, state.tlsBase ?? 0);
  record.u64(LIBRARY.STORED, stored.address);
  record.u64(LIBRARY.STORED_BYTES, stored.bytes);
  record.bytes.set(stored.digest, LIBRARY.IMAGE);
  return record.bytes;
}

function openingRecord(state: DylinkForkTransactionState, stored: StoredBytes): Uint8Array<ArrayBuffer> {
  const name = encoder.encode(state.name);
  const names = new Uint8Array(padded(name.length));
  names.set(name);
  const record = new RecordWriter(KIND.OPENING, OPENING.BYTES, [names]);
  record.u32(OPENING.NAME_BYTES, name.length);
  record.u32(OPENING.TOKEN, state.token);
  record.u32(OPENING.FLAGS, state.globalVisibility ? LIBRARY.FLAG_GLOBAL : 0);
  record.u64(OPENING.STORED, stored.address);
  record.u64(OPENING.STORED_BYTES, stored.bytes);
  record.bytes.set(stored.digest, OPENING.IMAGE);
  return record.bytes;
}

/**
 * How far this Worker has caught up. `materialize` makes the missing instances
 * and applies the changes of the table; no function object crosses a Worker.
 */
export class LibraryReplica {
  #generation = 0;

  constructor(
    private readonly libraries: ProcessLibraries,
    private readonly materialize: (list: LibraryList, before: number) => void,
  ) {}

  generation(): number {
    return this.#generation;
  }

  /** This Worker made the change itself. */
  adopt(generation: number): void {
    if (generation < this.#generation) throw new RangeError(`cannot go back to generation ${generation} of the libraries`);
    this.#generation = generation;
  }

  reconcile(): boolean {
    const published = this.libraries.generation();
    if (published === this.#generation) return false;
    const list = this.libraries.read(this.#generation);
    if (list.generation !== published || published < this.#generation) {
      throw new Error(`the libraries have generation ${list.generation} and not ${published}, after ${this.#generation}`);
    }
    this.materialize(list, this.#generation);
    // Only now, when each function is in its place.
    this.#generation = published;
    return true;
  }
}
