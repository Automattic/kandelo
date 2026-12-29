/**
 * The open files of host directories, in memory that every Worker of the
 * machine shares. A program's in-thread kernel uses it to read, write and
 * close a file itself (direct/host-lookup-imports.ts).
 *
 * WHY it can: the descriptors of a Node process belong to the process, so any
 * of its Workers may use one that another opened. Which descriptor a handle
 * of the kernel's means is all that they have to share.
 *
 * A Worker adds or removes a file only in a kernel call, which holds the
 * kernel lock. The kernel closes a file once, after its last descriptor and
 * mapping are gone.
 */

import { HOST_FILES_END, HOST_FILES_OF_PROGRAMS, HOST_FILES_OF_WORKER } from "../../../src/generated/abi";

/** More files than this and the kernel Worker opens and serves the rest. */
const CAPACITY = 16_384;
/** The word before the first file: where to look for a free place. */
const NEXT = 0;
const HEADER = 1;
/** Words of a file: its state, and the index of its mount. */
const STRIDE = 2;

// The state is 0 for a free place, or these and the descriptor.
const OPEN = 1;
/** A program's Worker opened it; see `HOST_FILES_OF_PROGRAMS`. */
const OF_PROGRAM = 2;
const DESCRIPTOR_SHIFT = 2;

export interface OpenHostFile {
  fd: number;
  /** Index of its mount among the machine's host directories. */
  mount: number;
}

export class HostFileTable {
  private readonly words: Int32Array;

  constructor(
    readonly memory = new SharedArrayBuffer((HEADER + CAPACITY * STRIDE) * Int32Array.BYTES_PER_ELEMENT),
  ) {
    this.words = new Int32Array(memory);
  }

  /** The handle of a file that was just opened, or undefined if there is no room. */
  add(fd: number, mount: number, ofProgram: boolean): number | undefined {
    const place = this.room;
    if (place === undefined || fd >= 1 << (31 - DESCRIPTOR_SHIFT)) return undefined;
    const word = HEADER + place * STRIDE;
    Atomics.store(this.words, word + 1, mount);
    Atomics.store(this.words, word, (fd << DESCRIPTOR_SHIFT) | OPEN | (ofProgram ? OF_PROGRAM : 0));
    Atomics.store(this.words, NEXT, (place + 1) % CAPACITY);
    return (ofProgram ? HOST_FILES_OF_PROGRAMS : HOST_FILES_OF_WORKER) + place;
  }

  /**
   * A place for one more file, or undefined. It stays free for the kernel
   * call that asks, since only calls take places.
   */
  get room(): number | undefined {
    const start = Atomics.load(this.words, NEXT);
    for (let step = 0; step < CAPACITY; step++) {
      const place = (start + step) % CAPACITY;
      if (Atomics.load(this.words, HEADER + place * STRIDE) === 0) return place;
    }
    return undefined;
  }

  get(handle: number): OpenHostFile | undefined {
    const word = this.word(handle);
    if (word === undefined) return undefined;
    return { fd: Atomics.load(this.words, word) >> DESCRIPTOR_SHIFT, mount: Atomics.load(this.words, word + 1) };
  }

  /** The kernel closed `handle`. Returns the descriptor for the caller to close. */
  close(handle: number): number | undefined {
    const word = this.word(handle);
    return word === undefined ? undefined : Atomics.exchange(this.words, word, 0) >> DESCRIPTOR_SHIFT;
  }

  /** Every descriptor that a program's Worker opened and nothing closed. */
  *ofPrograms(): Generator<number> {
    for (let word = HEADER; word < this.words.length; word += STRIDE) {
      const state = Atomics.exchange(this.words, word, 0);
      if ((state & OF_PROGRAM) !== 0) yield state >> DESCRIPTOR_SHIFT;
    }
  }

  private word(handle: number): number | undefined {
    if (!(handle >= HOST_FILES_OF_PROGRAMS && handle < HOST_FILES_END)) return undefined;
    const ofProgram = handle < HOST_FILES_OF_WORKER;
    const word = HEADER + (handle - (ofProgram ? HOST_FILES_OF_PROGRAMS : HOST_FILES_OF_WORKER)) * STRIDE;
    const state = Atomics.load(this.words, word);
    return (state & OPEN) !== 0 && ((state & OF_PROGRAM) !== 0) === ofProgram ? word : undefined;
  }
}
