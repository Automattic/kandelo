/**
 * The kernel's fork resume generator (crates/fork-resume, run as Wasm) and
 * the programs it holds, as the kernel's generator Worker runs it
 * (`fork-resume-service.ts`).
 *
 * The generator does not copy a program. It reads it through `fr_read`:
 * the sections before the code, once, to index it, and then only the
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
  WPK_FORK_CAPABILITIES_SECTION,
  WPK_FORK_RESUME_HEADER_SECTION,
  WPK_FORK_RESUME_MAP_SECTION,
  WPK_FORK_RESUME_MODULE_EXPORT_ERROR,
  WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH,
  WPK_FORK_RESUME_MODULE_EXPORT_GENERATE,
  WPK_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES,
  WPK_FORK_RESUME_MODULE_EXPORT_LOAD,
  WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT,
  WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS,
  WPK_FORK_RESUME_MODULE_EXPORT_SITES,
  WPK_FORK_RESUME_MODULE_EXPORT_STACK,
  WPK_FORK_RESUME_MODULE_EXPORT_UNLOAD,
  WPK_FORK_RESUME_MODULE_EXPORT_VERSION,
  WPK_FORK_RESUME_MODULE_IMPORT_READ,
  WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
  WPK_FORK_RESUME_MODULE_MAX_PAGES,
  WPK_FORK_RESUME_MODULE_MEMORY_MODULE,
  WPK_FORK_RESUME_MODULE_MEMORY_NAME,
  WPK_FORK_RESUME_MODULE_VERSION,
} from "./generated/abi.ts";
import {
  FORK_RESUME_GENERATOR_BASE_BYTES,
  forkResumeGeneratorMaxPages,
} from "./fork-resume-budget.ts";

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
  [WPK_FORK_RESUME_MODULE_EXPORT_VERSION]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS]: (capabilities: number, header: number, map: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_LOAD]: (program: number, length: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_UNLOAD]: (program: number) => void;
  [WPK_FORK_RESUME_MODULE_EXPORT_STACK]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SITES]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_GENERATE]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_ERROR]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH]: () => number;
};

/** The parts of a program the generator takes at once, as views of its bytes. */
interface Sections {
  /** Empty for a program that cannot fork; the generator then requires its
   * map to name guest-local continuations. */
  readonly capabilities: Uint8Array;
  readonly header: Uint8Array;
  readonly map: Uint8Array;
}

/** Find the generator's custom sections in a program's bytes, which compiled. */
function programSections(bytes: Uint8Array, label: string): Sections {
  let at = 8;
  const length = (): number => {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = bytes[at++]!;
      value += (byte & 0x7f) * 2 ** shift;
      if (byte < 0x80) return value;
    }
  };
  const names = [WPK_FORK_CAPABILITIES_SECTION, WPK_FORK_RESUME_HEADER_SECTION, WPK_FORK_RESUME_MAP_SECTION];
  const encoded = names.map((name) => new TextEncoder().encode(name));
  const found: Uint8Array[][] = names.map(() => []);
  while (at < bytes.byteLength) {
    const id = bytes[at++];
    const size = length();
    const end = at + size;
    if (id === 0) {
      const nameLength = length();
      const name = bytes.subarray(at, at + nameLength);
      const index = encoded.findIndex((candidate) =>
        candidate.byteLength === nameLength && candidate.every((byte, place) => byte === name[place]));
      if (index >= 0) found[index]!.push(bytes.subarray(at + nameLength, end));
    }
    at = end;
  }
  const one = (index: number): Uint8Array => {
    if (found[index]!.length !== 1) {
      throw new Error(`${label}: on-demand program has ${found[index]!.length} ${names[index]} sections, expected one`);
    }
    return found[index]![0]!;
  };
  // A program without the generator's sections is reported by its map.
  const map = one(2);
  return { capabilities: found[0]!.length === 0 ? new Uint8Array() : one(0), header: one(1), map };
}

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
      initial: WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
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
      [WPK_FORK_RESUME_MODULE_MEMORY_MODULE]: {
        [WPK_FORK_RESUME_MODULE_MEMORY_NAME]: this.memory,
        [WPK_FORK_RESUME_MODULE_IMPORT_READ]: read,
      },
    });
    this.exports = instance.exports as unknown as GeneratorExports;
    const version = this.exports[WPK_FORK_RESUME_MODULE_EXPORT_VERSION]();
    if (version !== WPK_FORK_RESUME_MODULE_VERSION) {
      throw new Error(
        `${label}: fork resume generator interface ${version} is not ${WPK_FORK_RESUME_MODULE_VERSION}`,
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
      this.exports[WPK_FORK_RESUME_MODULE_EXPORT_ERROR](),
      this.exports[WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH](),
    ));
  }

  /** Index `program`, whose custom sections are `sections`. */
  index(program: ForkResumeGeneratorProgram, sections: Sections, label: string): void {
    const { capabilities, header, map } = sections;
    const at = this.exports[WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS](
      capabilities.byteLength,
      header.byteLength,
      map.byteLength,
    );
    if (at === 0) {
      throw new Error(`${label}: fork resume generator cannot hold a ${map.byteLength}-byte resume map`);
    }
    let offset = at;
    for (const section of [capabilities, header, map]) {
      new Uint8Array(this.memory.buffer, offset, section.byteLength).set(section);
      offset += section.byteLength;
    }
    const free = this.#bytes.indexOf(undefined);
    const number = free === -1 ? this.#bytes.length : free;
    this.#bytes[number] = program.bytes;
    const loaded = this.run(
      label,
      `indexing program ${program.key}`,
      () => this.exports[WPK_FORK_RESUME_MODULE_EXPORT_LOAD](number, program.bytes.byteLength),
    );
    if (loaded < 0) {
      this.#bytes[number] = undefined;
      throw new Error(`${label}: fork resume generator rejected program ${program.key}: ${this.error()}`);
    }
    this.loaded.set(program.key, number);
  }

  /** Forget the program with `key` and free its index. */
  unload(key: string): void {
    const number = this.loaded.get(key);
    if (number === undefined) return;
    this.loaded.delete(key);
    this.#bytes[number] = undefined;
    this.exports[WPK_FORK_RESUME_MODULE_EXPORT_UNLOAD](number);
  }
}

/** A program the generator holds, indexed or not yet. */
interface Held {
  readonly program: ForkResumeGeneratorProgram;
  readonly sections: Sections;
}

/**
 * The kernel's one generator and the programs it holds, least recently used
 * first.
 *
 * A program is indexed the first time a stack reaches one of its frames.
 * The generator's memory maximum covers the resume maps of the programs it
 * has indexed (`forkResumeGeneratorMaxPages`), up to
 * `WPK_FORK_RESUME_MODULE_MAX_PAGES`. A maximum is fixed when the memory is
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
  add(program: ForkResumeGeneratorProgram, label: string): void {
    if (this.#held.has(program.key)) return;
    const sections = programSections(program.bytes, label);
    const mapLength = sections.map.byteLength;
    if (FORK_RESUME_GENERATOR_BASE_BYTES + 4 * mapLength > WPK_FORK_RESUME_MODULE_MAX_PAGES * WASM_PAGE) {
      throw new Error(
        `${label}: program ${program.key}'s ${mapLength}-byte resume map does not fit the `
        + `generator's ${WPK_FORK_RESUME_MODULE_MAX_PAGES}-page memory`,
      );
    }
    this.#held.set(program.key, { program, sections });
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
    const current = this.#instance;
    const missing = [...keys].filter((key) => current?.loaded.get(key) === undefined);
    if (current !== undefined && missing.length === 0) return current;
    const indexed = (key: string) => keys.has(key) || current?.loaded.has(key) === true;
    const mapBytes = () => [...this.#held]
      .reduce((total, [key, held]) => total + (indexed(key) ? held.sections.map.byteLength : 0), 0);
    // Drop the least recently used indexed programs the stack does not
    // cross until the rest fit under the cap.
    for (const key of [...this.#held.keys()]) {
      if (FORK_RESUME_GENERATOR_BASE_BYTES + 4 * mapBytes() <= WPK_FORK_RESUME_MODULE_MAX_PAGES * WASM_PAGE) break;
      if (!keys.has(key) && indexed(key)) this.#drop(key);
    }
    const maximum = forkResumeGeneratorMaxPages(mapBytes());
    let instance = this.#instance;
    if (instance === undefined || maximum > instance.maximum) {
      const kept = [...this.#held.values()].filter(({ program }) => indexed(program.key));
      // Drop the old instance, its memory and its reservation first.
      this.#instance = undefined;
      instance = new GeneratorInstance(this.#module, maximum, label);
      for (const { program, sections } of kept) instance.index(program, sections, label);
      this.#instance = instance;
    } else {
      for (const key of missing) {
        const { program, sections } = this.#held.get(key)!;
        instance.index(program, sections, label);
      }
    }
    return instance;
  }

  /**
   * Generate the module that resumes `sites`, outermost first, whose
   * programs are `stack` in the order the sites first reach them. One key
   * may appear twice in `stack`: two instances of the same bytes.
   * `continuationSites` instead generates one function per site for the site
   * table of `stack`'s one program.
   */
  generate(
    stack: readonly string[],
    sites: readonly ForkResumeGeneratorSite[],
    label: string,
    continuationSites = false,
  ): Uint8Array<ArrayBuffer> {
    const instance = this.#ensure(new Set(stack), label);
    const exports = instance.exports;
    const programs = exports[WPK_FORK_RESUME_MODULE_EXPORT_STACK](stack.length);
    const at = exports[WPK_FORK_RESUME_MODULE_EXPORT_SITES](sites.length);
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
    const length = instance.run(
      label,
      `generating code for ${sites.length} frames`,
      () => exports[
        continuationSites
          ? WPK_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES
          : WPK_FORK_RESUME_MODULE_EXPORT_GENERATE
      ](sites.length),
    );
    if (length < 0) {
      throw new Error(`${label}: generating fork resume code failed: ${instance.error()}`);
    }
    // Generation may have grown the memory, so view it afresh.
    const output = exports[WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]();
    return new Uint8Array(instance.memory.buffer, output, length).slice();
  }
}
