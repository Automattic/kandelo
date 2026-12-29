/**
 * The process's list of loaded libraries and of changes in its function table,
 * which the kernel keeps (`crates/runtime-core/src/libraries.rs`): this Worker
 * tells the kernel what it changed, and reads what others changed.
 *
 * WHY TypeScript: it turns the places of the Worker's instances (`dylink.ts`)
 * into the kernel's records and back, and only this realm can find a library's
 * compiled image.
 */
import { processDataView, readProcessBytes, writeProcessBytes, type ProcessMemorySource } from "./process-memory-views";
import type { KnownLibrary, LibraryChanges, LibraryPlace } from "./dylink";
import {
  EXTENSION_REQUEST_LIBRARIES,
  LIBRARIES_ANSWER as ANSWER, LIBRARIES_CHANGE as CHANGE, LIBRARIES_CHUNK_BYTES, LIBRARIES_HEADER as HEADER,
  LIBRARIES_LIBRARY as LIBRARY, LIBRARIES_OP as OP,
} from "../generated/abi";
import { digestOfModuleBytes, isImageOfEveryThread, libraryImageByTemplateId } from "./library-image";

const ENOSPC = 28;
/** The name begins with a zero byte, so no file has it. */
const NAME_PREFIX = "\0kandelo.loader/";
/** Such names in a text. */
export const LIBRARY_NAMES = /\0kandelo\.loader\/\d+\/\d+/g;

/** What the host calls a library: the address of libc's record of it, and libc's
 * number in there, because another library's record can come to that address. */
export const libraryName = (record: number, generation: number): string => `${NAME_PREFIX}${record}/${generation}`;
export const recordOfLibrary = (name: string): number => Number(name.slice(NAME_PREFIX.length).split("/")[0]);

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

/** What a Worker lacks. */
export interface LibraryList extends LibraryChanges {
  /** Counts every change of the list or the table. Zero before the first. */
  readonly generation: number;
  /** Where the whole table was saved, or 0, and in which generation. */
  readonly savedTable: number;
  readonly savedTableGeneration: number;
  /** What was changed after that, in order. */
  readonly tableChanges: readonly (TableChange & { readonly generation: number })[];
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

/** A library's bytes in the process's memory, for Workers without its image. */
interface Stored { readonly address: number; readonly bytes: number }

export class ProcessLibraries {
  /** The generation that this Worker has read or told. */
  #known = 0;
  /** By the library's number, if they are stored. */
  readonly #stored = new Map<number, Stored>();

  constructor(private readonly options: ProcessLibrariesOptions) {}

  /** Which change was the last. The caller holds the process's lock for
   * libraries while it uses the answer. */
  generation(): number {
    return this.options.published.read();
  }

  /** All libraries' numbers, and what is newer than generation `after`. */
  read(after = 0): LibraryList {
    const bytes = this.#copy(after), view = new DataView(bytes.buffer);
    const u32 = (at: number): number => view.getUint32(at, true);
    const u64 = (at: number): number => Number(view.getBigUint64(at, true));
    let at: number = HEADER.BYTES;
    const next = (length: number): number => (at += length) - length;
    const numbers = new Set(Array.from({ length: u32(HEADER.NUMBERS) }, () => u64(next(8))));
    for (const number of this.#stored.keys()) if (!numbers.has(number)) this.#stored.delete(number);
    const libraries = Array.from({ length: u32(HEADER.LIBRARIES) }, () => this.#library(view, next(LIBRARY.BYTES)));
    const tableChanges = Array.from({ length: u32(HEADER.CHANGES) }, () => {
      const change = next(u32(at + CHANGE.LENGTH));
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
    this.#known = u64(HEADER.GENERATION);
    return {
      generation: this.#known,
      savedTable: u64(HEADER.TABLE),
      savedTableGeneration: u64(HEADER.TABLE_GENERATION),
      numbers, libraries, tableChanges,
    };
  }

  /** Add a library that this Worker made from `bytes`, and return its number. */
  add(library: LibraryPlace, bytes: Readonly<Uint8Array>): number {
    const record = new Uint8Array(LIBRARY.BYTES), view = new DataView(record.buffer);
    // Another Worker may have no image of it. WHY one copy for each library, also
    // of one that is stored already: a second one of the same bytes is rare.
    const stored = isImageOfEveryThread(bytes) ? undefined
      : { address: this.options.allocate(bytes.length), bytes: bytes.length };
    if (stored) writeProcessBytes(this.options.memory, stored.address, bytes as Uint8Array);
    for (const [at, value] of [
      [LIBRARY.RECORD, recordOfLibrary(library.name)], [LIBRARY.RECORD_GENERATION, library.recordGeneration],
      [LIBRARY.MEMORY, library.memoryBase], [LIBRARY.TABLE, library.tableBase], [LIBRARY.TLS, library.tlsBase ?? 0],
      [LIBRARY.MAPPING, library.mapping?.address ?? 0], [LIBRARY.MAPPING_BYTES, library.mapping?.bytes ?? 0],
      [LIBRARY.STORED, stored?.address ?? 0], [LIBRARY.STORED_BYTES, stored?.bytes ?? 0],
    ] as const) view.setBigUint64(at, BigInt(value), true);
    record.set(digestOfModuleBytes(bytes), LIBRARY.IMAGE);
    try {
      this.#change(OP.ADD, record);
    } catch (error) {
      if (stored) this.options.deallocate(stored.address, stored.bytes);
      throw error;
    }
    if (stored) this.#stored.set(this.#known, stored);
    return this.#known;
  }

  /** Take a library away that this Worker has taken away. */
  remove(number: number): void {
    this.#change(OP.REMOVE, undefined, number);
    const stored = this.#stored.get(number);
    this.#stored.delete(number);
    if (stored) this.options.deallocate(stored.address, stored.bytes);
  }

  /** Whether the program changed the table by itself, as of the last change of
   * the list that this Worker told. */
  tableChanged = false;

  /** Add a change of the table. False when there are too many: then save the
   * whole table. */
  addTableChange(change: TableChange): boolean {
    const record = new Uint8Array(CHANGE.BYTES + change.runs.length * CHANGE.RUN_BYTES);
    if (record.length > LIBRARIES_CHUNK_BYTES) return false;
    const view = new DataView(record.buffer);
    view.setUint32(CHANGE.LENGTH, record.length, true);
    view.setUint32(CHANGE.ACTIVATION, change.activationId, true);
    view.setUint32(CHANGE.OWNER, change.ownerId, true);
    view.setBigUint64(CHANGE.START, BigInt(change.start), true);
    view.setBigUint64(CHANGE.TABLE_LENGTH, BigInt(change.tableLength), true);
    change.runs.forEach((run, index) => {
      const at = CHANGE.BYTES + index * CHANGE.RUN_BYTES;
      view.setBigUint64(at, BigInt(run.length), true);
      view.setUint32(at + 8, run.function?.activationId ?? 0, true);
      view.setUint32(at + 12, run.function ? run.function.ordinal + 1 : 0, true);
    });
    const errno = this.#ask(OP.CHANGE, record, 0);
    if (errno === ENOSPC) return false;
    if (errno !== 0) throw this.#failure(OP.CHANGE, errno);
    this.#publish(this.#answer(CHANGE.GENERATION));
    return true;
  }

  /** The whole table was saved at `address`. Returns where it was before, or 0. */
  tableSaved(address: number): number {
    this.#change(OP.SAVE, undefined, address);
    return this.#answer(ANSWER.TABLE);
  }

  #library(view: DataView, at: number): KnownLibrary {
    const field = (offset: number): number => Number(view.getBigUint64(at + offset, true));
    const number = field(LIBRARY.NUMBER), recordGeneration = field(LIBRARY.RECORD_GENERATION);
    const mapping = field(LIBRARY.MAPPING), stored = field(LIBRARY.STORED), storedBytes = field(LIBRARY.STORED_BYTES);
    const digest = new Uint8Array(view.buffer.slice(at + LIBRARY.IMAGE, at + LIBRARY.IMAGE + 32) as ArrayBuffer);
    const { memory } = this.options;
    if (stored) this.#stored.set(number, { address: stored, bytes: storedBytes });
    return {
      number, recordGeneration,
      name: libraryName(field(LIBRARY.RECORD), recordGeneration),
      memoryBase: field(LIBRARY.MEMORY),
      tableBase: field(LIBRARY.TABLE),
      tlsBase: field(LIBRARY.TLS) || undefined,
      mapping: mapping ? { address: mapping, bytes: field(LIBRARY.MAPPING_BYTES) } : undefined,
      // Looked up when it is needed: this Worker may have an instance already.
      get moduleBytes(): Uint8Array {
        const image = libraryImageByTemplateId(digest);
        if (image) return new Uint8Array(image.bytes);
        if (stored === 0) throw new Error("this Worker holds no image for a library of its process");
        return readProcessBytes(memory, stored, storedBytes).slice();
      },
    };
  }

  #copy(after: number): Uint8Array<ArrayBuffer> {
    const parts: Uint8Array[] = [];
    let length = 0;
    for (;;) {
      const { result, errno } = this.#request(OP.READ, LIBRARIES_CHUNK_BYTES, length, after);
      if (errno !== 0) throw this.#failure(OP.READ, errno);
      parts.push(new Uint8Array(readProcessBytes(this.options.memory, this.options.buffer, result)));
      length += result;
      if (result < LIBRARIES_CHUNK_BYTES) break;
    }
    const bytes = new Uint8Array(length);
    let at = 0;
    for (const part of parts) {
      bytes.set(part, at);
      at += part.length;
    }
    return bytes;
  }

  #change(op: number, record = new Uint8Array(ANSWER.BYTES), argument = 0): void {
    if (this.#known !== this.generation()) throw new Error("a thread has to catch up before it changes the libraries");
    const errno = this.#ask(op, record, argument);
    if (errno !== 0) throw this.#failure(op, errno);
    this.tableChanged = this.#answer(ANSWER.TABLE_CHANGED) !== 0;
    this.#publish(this.#answer(ANSWER.GENERATION));
  }

  /** The program's code may see the new generation only now that the list is
   * whole. */
  #publish(generation: number): void {
    this.#known = generation;
    this.options.published.write(generation);
  }

  #answer(at: number): number {
    return Number(processDataView(this.options.memory, this.options.buffer, at + 8).getBigUint64(at, true));
  }

  #ask(op: number, record: Uint8Array, argument: number): number {
    writeProcessBytes(this.options.memory, this.options.buffer, record);
    return this.#request(op, record.length, argument).errno;
  }

  #request(op: number, size: number, argument = 0, after = 0): { result: number; errno: number } {
    return this.options.request(EXTENSION_REQUEST_LIBRARIES, [this.options.buffer, size, op, argument, after]);
  }

  #failure(op: number, errno: number): Error {
    return new Error(`the kernel refused request ${op} for the process's libraries (errno ${errno})`);
  }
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
