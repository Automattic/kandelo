/**
 * The kernel's fork resume generator (crates/fork-resume, run as Wasm) and
 * the programs it holds, as the kernel's generator Worker runs it
 * (`program/fork-resume-service.ts`).
 *
 * The generator does not copy a program. It reads it through `fr_read`:
 * its own sections and those before the code, once, to index it, and then only the
 * bodies of the functions on each saved stack, which the resume map
 * locates. Its memory and its indexing time therefore do not grow with the
 * program's code, which can be hundreds of megabytes. Main programs reach
 * it as the kernel's shared program images, so holding one copies nothing.
 *
 * WHY the generator is Rust run as Wasm: it reads the resume map the
 * instrumenter writes, so it must be the code that matches it. This file
 * only moves bytes into it and out of it.
 */
import {
  KANDELO_FORK_RESUME_MODULE_EXPORT_ERROR,
  KANDELO_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH,
  KANDELO_FORK_RESUME_MODULE_EXPORT_GENERATE,
  KANDELO_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES,
  KANDELO_FORK_RESUME_MODULE_EXPORT_LOAD,
  KANDELO_FORK_RESUME_MODULE_EXPORT_MAP_LENGTH,
  KANDELO_FORK_RESUME_MODULE_EXPORT_OUTPUT,
  KANDELO_FORK_RESUME_MODULE_EXPORT_SITES,
  KANDELO_FORK_RESUME_MODULE_EXPORT_SPLIT,
  KANDELO_FORK_RESUME_MODULE_EXPORT_STACK,
  KANDELO_FORK_RESUME_MODULE_EXPORT_UNLOAD,
  KANDELO_FORK_RESUME_MODULE_EXPORT_VERSION,
  KANDELO_FORK_RESUME_MODULE_IMPORT_READ,
  KANDELO_FORK_RESUME_MODULE_INITIAL_PAGES,
  KANDELO_FORK_RESUME_MODULE_MEMORY_MODULE,
  KANDELO_FORK_RESUME_MODULE_MEMORY_NAME,
  KANDELO_FORK_RESUME_MODULE_VERSION,
  KANDELO_FORK_RESUME_MAP_MAX_BYTES,
} from "../generated/abi.ts";
import {
  forkResumeGeneratorMaxPages,
} from "../shared/fork-resume-budget.ts";

const WASM_PAGE = 65536;

/** A program the generator can index.
 *
 * WHY not its `WebAssembly.Module`, which could read the custom sections:
 * whoever holds a module holds its compiled code. The generator keeps
 * programs after their processes end, and the code of three versions of
 * Rust's compiler was over 1 GB. */
export interface ForkResumeGeneratorProgram {
  /** Names the program's bytes; two programs with one key have the same bytes. */
  readonly key: string;
  readonly bytes: Uint8Array;
}

/** One site of a saved stack: its program's place in the stack's program
 * list, and the activation and call ordinals from its frame header. */
export interface ForkResumeGeneratorSite {
  readonly program: number;
  readonly ordinal: number;
  readonly call: number;
}

type GeneratorExports = {
  [KANDELO_FORK_RESUME_MODULE_EXPORT_VERSION]: () => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_MAP_LENGTH]: (program: number, length: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_LOAD]: (program: number, length: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_UNLOAD]: (program: number) => void;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_STACK]: (count: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_SITES]: (count: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_SPLIT]: (count: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_GENERATE]: (count: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES]: (count: number) => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_OUTPUT]: () => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_ERROR]: () => number;
  [KANDELO_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH]: () => number;
};

/** The generator module instance and the programs it has indexed. */
class GeneratorInstance {
  readonly exports: GeneratorExports;
  readonly memory: WebAssembly.Memory;
  readonly maximum: number;
  /** Indexed programs by key; the value is the generator's program number. */
  readonly loaded = new Map<string, number>();
  /** The bytes of each indexed program, by program number; a hole's number is free. */
  readonly #bytes: (Uint8Array | undefined)[] = [];
  /** A call trapped, which can leave its state half changed. */
  trapped = false;

  constructor(module: WebAssembly.Module, maximum: number, label: string) {
    this.maximum = maximum;
    this.memory = new WebAssembly.Memory({
      initial: KANDELO_FORK_RESUME_MODULE_INITIAL_PAGES,
      maximum,
    });
    const read = (program: number, offset: number, length: number, destination: number): number => {
      const bytes = this.#bytes[program >>> 0];
      offset >>>= 0;
      length >>>= 0;
      destination >>>= 0;
      if (bytes === undefined || offset + length > bytes.byteLength) return 1;
      if (destination + length > this.memory.buffer.byteLength) return 2;
      new Uint8Array(this.memory.buffer, destination, length)
        .set(bytes.subarray(offset, offset + length));
      return 0;
    };
    const instance = new WebAssembly.Instance(module, {
      [KANDELO_FORK_RESUME_MODULE_MEMORY_MODULE]: {
        [KANDELO_FORK_RESUME_MODULE_MEMORY_NAME]: this.memory,
        [KANDELO_FORK_RESUME_MODULE_IMPORT_READ]: read,
      },
    });
    this.exports = instance.exports as unknown as GeneratorExports;
    const version = this.exports[KANDELO_FORK_RESUME_MODULE_EXPORT_VERSION]();
    if (version !== KANDELO_FORK_RESUME_MODULE_VERSION) {
      throw new Error(
        `${label}: fork resume generator interface ${version} is not ${KANDELO_FORK_RESUME_MODULE_VERSION}`,
      );
    }
  }

  /**
   * Run `call`, naming a generator trap. The generator traps when it runs
   * out of memory, so the message says how much of its maximum it used.
   */
  run<T>(label: string, what: string, call: () => T): T {
    try {
      return call();
    } catch (error) {
      if (!(error instanceof WebAssembly.RuntimeError)) throw error;
      this.trapped = true;
      const pages = this.memory.buffer.byteLength / WASM_PAGE;
      throw new Error(
        `${label}: fork resume generator trapped ${what} (${error.message}) ` +
          `with ${pages} of its ${this.maximum} memory pages in use`,
      );
    }
  }

  error(): string {
    return new TextDecoder().decode(new Uint8Array(
      this.memory.buffer,
      this.exports[KANDELO_FORK_RESUME_MODULE_EXPORT_ERROR](),
      this.exports[KANDELO_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH](),
    ));
  }

  /** Let the generator read `program` while it runs `call`, under a number
   * the program keeps when the result is not negative and `keep` is set. */
  #read(
    program: ForkResumeGeneratorProgram,
    label: string,
    what: string,
    keep: boolean,
    call: (number: number, length: number) => number,
  ): { readonly number: number; readonly result: number } {
    const free = this.#bytes.indexOf(undefined);
    const number = free === -1 ? this.#bytes.length : free;
    this.#bytes[number] = program.bytes;
    const result = this.run(label, `${what} program ${program.key}`, () => call(number, program.bytes.byteLength));
    if (result < 0 || !keep) this.#bytes[number] = undefined;
    if (result < 0) {
      throw new Error(`${label}: fork resume generator rejected program ${program.key}: ${this.error()}`);
    }
    return { number, result };
  }

  /** The length of `program`'s resume map. */
  mapLength(program: ForkResumeGeneratorProgram, label: string): number {
    return this.#read(program, label, "measuring", false,
      this.exports[KANDELO_FORK_RESUME_MODULE_EXPORT_MAP_LENGTH]).result;
  }

  /** Index `program`. */
  index(program: ForkResumeGeneratorProgram, label: string): void {
    this.loaded.set(program.key, this.#read(program, label, "indexing", true,
      this.exports[KANDELO_FORK_RESUME_MODULE_EXPORT_LOAD]).number);
  }

  /** Forget the program with `key` and free its index. */
  unload(key: string): void {
    const number = this.loaded.get(key);
    if (number === undefined) return;
    this.loaded.delete(key);
    this.#bytes[number] = undefined;
    this.exports[KANDELO_FORK_RESUME_MODULE_EXPORT_UNLOAD](number);
  }
}

/** A program the generator holds, indexed or not yet. */
interface Held {
  readonly program: ForkResumeGeneratorProgram;
  /** Its resume map's length, once a stack has reached it. */
  mapLength?: number;
}

/**
 * The kernel's one generator and the programs it holds, least recently used
 * first.
 *
 * A program is indexed the first time a stack reaches one of its frames.
 * The generator's memory maximum covers the resume maps of the programs it
 * has indexed (`forkResumeGeneratorMaxPages`), up to
 * `KANDELO_FORK_RESUME_MODULE_MAX_PAGES`. A maximum is fixed when the memory is
 * created, so when a stack reaches a program whose map would not fit, the
 * generator is replaced by one sized for it and the other programs it holds,
 * which indexes them again. When they would pass the cap together, or the
 * generator holds more than {@link ForkResumeGenerator.PROGRAMS} programs or
 * {@link ForkResumeGenerator.PROGRAM_BYTES} of them, it drops the least
 * recently used ones the stack does not cross, which frees their indexes. It keeps a program's bytes only while it holds the
 * program; a dropped one is asked for again when a stack reaches it. A
 * generator that trapped is also replaced, and indexes what each later stack
 * needs.
 */
export class ForkResumeGenerator {
  /** At most this many programs held at once. */
  static readonly PROGRAMS = 16;
  /** Beyond this many bytes of programs, it keeps only those of the last
   * stack. Rust's and LLVM's libraries are 120 to 220 MB each. */
  static readonly PROGRAM_BYTES = 256 * 1024 * 1024;
  readonly #module: WebAssembly.Module;
  #instance: GeneratorInstance | undefined;
  /** Least recently used first. */
  readonly #held = new Map<string, Held>();

  /** The generator built from `module` (the kernel's embedded generator). */
  constructor(module: WebAssembly.Module) {
    this.#module = module;
  }

  /** Whether the generator holds the program with `key`. */
  has(key: string): boolean {
    return this.#held.has(key);
  }

  /**
   * Hold `program`, which a stack may reach. Its bytes must not change
   * while the generator holds it. Holding a program does not index it.
   */
  add(program: ForkResumeGeneratorProgram): void {
    if (this.#held.has(program.key)) return;
    this.#held.set(program.key, { program });
    this.#trim(new Set([program.key]));
  }

  /** The generator's current memory maximum in pages, or 0 before its first use. */
  get maximumPages(): number {
    return this.#instance?.maximum ?? 0;
  }

  /** How many programs it holds. */
  get size(): number {
    return this.#held.size;
  }

  /** Drop the least recently used programs not in `keep` beyond the count limit. */
  #trim(keep: ReadonlySet<string>): void {
    for (const key of [...this.#held.keys()]) {
      if (this.#held.size <= ForkResumeGenerator.PROGRAMS) break;
      if (!keep.has(key)) this.#drop(key);
    }
  }

  #drop(key: string): void {
    this.#held.delete(key);
    this.#instance?.unload(key);
  }

  /**
   * Make sure every program in `keys` is indexed, replacing the generator
   * with a larger one if their maps would not fit.
   */
  #ensure(keys: ReadonlySet<string>, label: string): GeneratorInstance {
    for (const key of keys) {
      const held = this.#held.get(key);
      if (held === undefined) throw new Error(`${label}: fork resume generator does not hold program ${key}`);
      // Now the most recently used.
      this.#held.delete(key);
      this.#held.set(key, held);
    }
    // Only now is the whole stack known: `add` hears of one program at a time.
    let bytes = [...this.#held.values()].reduce((total, { program }) => total + program.bytes.byteLength, 0);
    for (const [key, { program }] of [...this.#held]) {
      if (bytes <= ForkResumeGenerator.PROGRAM_BYTES) break;
      if (keys.has(key)) continue;
      this.#drop(key);
      bytes -= program.bytes.byteLength;
    }
    if (this.#instance?.trapped) this.#instance = undefined;
    const current = this.#instance ??= new GeneratorInstance(this.#module, forkResumeGeneratorMaxPages(0), label);
    const missing = [...keys].filter((key) => !current.loaded.has(key));
    if (missing.length === 0) return current;
    for (const key of missing) {
      const held = this.#held.get(key)!;
      held.mapLength ??= current.mapLength(held.program, label);
    }
    const indexed = (key: string) => keys.has(key) || current.loaded.has(key);
    const mapBytes = () => [...this.#held]
      .reduce((total, [key, held]) => total + (indexed(key) ? held.mapLength! : 0), 0);
    // Drop the least recently used indexed programs the stack does not
    // cross until the rest fit under the cap.
    for (const key of [...this.#held.keys()]) {
      if (mapBytes() <= KANDELO_FORK_RESUME_MAP_MAX_BYTES) break;
      if (!keys.has(key) && indexed(key)) this.#drop(key);
    }
    const maximum = forkResumeGeneratorMaxPages(mapBytes());
    let instance = current;
    if (maximum > instance.maximum) {
      const kept = [...this.#held.values()].filter(({ program }) => indexed(program.key));
      // Drop the old instance, its memory and its reservation first.
      this.#instance = undefined;
      instance = new GeneratorInstance(this.#module, maximum, label);
      for (const { program } of kept) instance.index(program, label);
      this.#instance = instance;
    } else {
      for (const key of missing) instance.index(this.#held.get(key)!.program, label);
    }
    return instance;
  }

  /**
   * Generate the module that resumes `sites`, outermost first, whose
   * programs are `stack` in the order the sites first reach them. One key
   * may appear twice in `stack`: two instances of the same bytes. If the
   * generator cuts the stack into parts instead, this returns the place of
   * each part's first site, and each part is generated as a stack of its own.
   * `continuationSites` instead generates one function per site for the site
   * table of `stack`'s one program.
   */
  generate(
    stack: readonly string[],
    sites: readonly ForkResumeGeneratorSite[],
    label: string,
    continuationSites = false,
  ): Uint8Array<ArrayBuffer> | readonly number[] {
    const instance = this.#ensure(new Set(stack), label);
    const exports = instance.exports;
    const programs = exports[KANDELO_FORK_RESUME_MODULE_EXPORT_STACK](stack.length);
    const at = exports[KANDELO_FORK_RESUME_MODULE_EXPORT_SITES](sites.length);
    if (programs === 0 || at === 0) {
      throw new Error(`${label}: fork resume generator cannot take ${sites.length} frames`);
    }
    const view = new DataView(instance.memory.buffer);
    stack.forEach((key, index) => {
      view.setUint32(programs + index * 4, instance.loaded.get(key)!, true);
    });
    sites.forEach((site, index) => {
      view.setUint32(at + index * 12, site.program, true);
      view.setUint32(at + index * 12 + 4, site.ordinal, true);
      view.setUint32(at + index * 12 + 8, site.call, true);
    });
    // What `work` left at `fr_output`, `size` bytes for each it counts. It
    // may have grown the memory, so this views it afresh.
    const run = (work: (count: number) => number, size: number): ArrayBuffer => {
      const count = instance.run(label, `generating code for ${sites.length} frames`, () => work(sites.length));
      if (count < 0) {
        throw new Error(`${label}: generating fork resume code failed: ${instance.error()}`);
      }
      const output = exports[KANDELO_FORK_RESUME_MODULE_EXPORT_OUTPUT]();
      return (instance.memory.buffer as ArrayBuffer).slice(output, output + count * size);
    };
    if (!continuationSites) {
      const starts = new Uint32Array(run(exports[KANDELO_FORK_RESUME_MODULE_EXPORT_SPLIT], 4));
      if (starts.length > 1) return [...starts];
    }
    return new Uint8Array(run(exports[
      continuationSites
        ? KANDELO_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES
        : KANDELO_FORK_RESUME_MODULE_EXPORT_GENERATE
    ], 1));
  }
}
