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
  WPK_FORK_RESUME_MODULE_EXPORT_VERSION,
  WPK_FORK_RESUME_MODULE_IMPORT_READ,
  WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
  WPK_FORK_RESUME_MODULE_MAX_PAGES,
  WPK_FORK_RESUME_MODULE_MEMORY_MODULE,
  WPK_FORK_RESUME_MODULE_MEMORY_NAME,
  WPK_FORK_RESUME_MODULE_VERSION,
} from "./generated/abi.ts";
import {
  forkResumeGeneratorBytes,
  forkResumeGeneratorMaxPages,
} from "./fork-resume-budget.ts";

const WASM_PAGE = 65536;

/** A program the generator can index: its compiled module, for its custom
 * sections, and the exact bytes compiled into it, which it reads. */
export interface ForkResumeGeneratorProgram {
  /** Names the program's bytes; two programs with one key have the same bytes. */
  readonly key: string;
  readonly module: WebAssembly.Module;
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
  [WPK_FORK_RESUME_MODULE_EXPORT_LOAD]: (length: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_STACK]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SITES]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_GENERATE]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_GENERATE_SITES]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_ERROR]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH]: () => number;
};

/** The one custom section `name` of `module`. */
function customSection(module: WebAssembly.Module, name: string, label: string): Uint8Array {
  const sections = WebAssembly.Module.customSections(module, name);
  if (sections.length !== 1) {
    throw new Error(`${label}: on-demand program has ${sections.length} ${name} sections, expected one`);
  }
  return new Uint8Array(sections[0]!);
}

/** The generator module instance and the programs it has indexed. */
class GeneratorInstance {
  readonly exports: GeneratorExports;
  readonly memory: WebAssembly.Memory;
  readonly maximum: number;
  /** Indexed programs by key; the value is the generator's program number. */
  readonly loaded = new Map<string, number>();
  /** The bytes of each indexed program, by program number. */
  readonly bytes: Uint8Array[] = [];
  /** The resume maps it has indexed, in bytes, dropped programs' included:
   * their indexes stay in its memory. */
  #mapBytes = 0;
  /** A call trapped, which can leave its state half changed. */
  trapped = false;

  constructor(module: WebAssembly.Module, maximum: number, label: string) {
    this.maximum = maximum;
    this.memory = new WebAssembly.Memory({
      initial: WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
      maximum,
    });
    const read = (program: number, offset: number, length: number, destination: number): number => {
      const bytes = this.bytes[program >>> 0];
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

  /** Whether resume maps of `mapBytes` more bytes fit in its memory. */
  fits(mapBytes: number): boolean {
    return forkResumeGeneratorBytes(this.#mapBytes + mapBytes) <= this.maximum * WASM_PAGE;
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

  /** Index `program`, whose resume map is `map`. */
  index(program: ForkResumeGeneratorProgram, map: Uint8Array, label: string): void {
    // A program that cannot fork has no fork capabilities. The generator
    // then requires its map to name guest-local continuations.
    const capabilities = WebAssembly.Module.customSections(program.module, WPK_FORK_CAPABILITIES_SECTION).length === 0
      ? new Uint8Array()
      : customSection(program.module, WPK_FORK_CAPABILITIES_SECTION, label);
    const header = customSection(program.module, WPK_FORK_RESUME_HEADER_SECTION, label);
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
    const number = this.bytes.length;
    this.bytes.push(program.bytes);
    this.#mapBytes += map.byteLength;
    const loaded = this.run(
      label,
      `indexing program ${program.key}`,
      () => this.exports[WPK_FORK_RESUME_MODULE_EXPORT_LOAD](program.bytes.byteLength),
    );
    if (loaded < 0) {
      this.bytes.pop();
      throw new Error(`${label}: fork resume generator rejected program ${program.key}: ${this.error()}`);
    }
    this.loaded.set(program.key, number);
  }
}

/** A program the generator holds, indexed or not yet. */
interface Held {
  readonly program: ForkResumeGeneratorProgram;
  readonly mapLength: number;
}

/**
 * The kernel's one generator and the programs it holds, least recently used
 * first.
 *
 * A program is indexed the first time a stack reaches one of its frames.
 * The generator's memory maximum covers the resume maps of the programs it
 * has indexed (`forkResumeGeneratorMaxPages`), up to
 * `WPK_FORK_RESUME_MODULE_MAX_PAGES`. A maximum is fixed when the memory is
 * created, and a dropped program's index stays in it. So when a stack
 * reaches a program whose map would not fit beside every index so far, the
 * generator is replaced by one for that program and the others it holds,
 * which indexes them again. The new maximum is for twice their maps, so a
 * machine that keeps starting new programs, as a build does, replaces the
 * generator only after indexing as much again. A generator that trapped is
 * also replaced. When the programs would pass the cap together, or the
 * generator holds more than {@link ForkResumeGenerator.PROGRAMS} programs,
 * it drops the least recently used ones the stack does not cross. It keeps
 * a program's bytes only while it holds the program; a dropped one is asked
 * for again when a stack reaches it.
 */
export class ForkResumeGenerator {
  /** At most this many programs held at once. */
  static readonly PROGRAMS = 16;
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
    const mapLength = customSection(program.module, WPK_FORK_RESUME_MAP_SECTION, label).byteLength;
    if (forkResumeGeneratorBytes(mapLength) > WPK_FORK_RESUME_MODULE_MAX_PAGES * WASM_PAGE) {
      throw new Error(
        `${label}: program ${program.key}'s ${mapLength}-byte resume map does not fit the `
        + `generator's ${WPK_FORK_RESUME_MODULE_MAX_PAGES}-page memory`,
      );
    }
    this.#held.set(program.key, { program, mapLength });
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
    const instance = this.#instance;
    const number = instance?.loaded.get(key);
    if (instance !== undefined && number !== undefined) {
      // Its index stays in the generator's memory until the next
      // replacement, but nothing reaches it: drop the bytes now.
      instance.loaded.delete(key);
      instance.bytes[number] = new Uint8Array(0);
    }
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
    if (this.#instance?.trapped) this.#instance = undefined;
    const current = this.#instance;
    const missing = [...keys].filter((key) => current?.loaded.get(key) === undefined);
    if (current !== undefined && missing.length === 0) return current;
    const indexed = (key: string) => keys.has(key) || current?.loaded.has(key) === true;
    const mapBytes = () => [...this.#held]
      .reduce((total, [key, held]) => total + (indexed(key) ? held.mapLength : 0), 0);
    // Drop the least recently used indexed programs the stack does not
    // cross until the rest fit under the cap.
    for (const key of [...this.#held.keys()]) {
      if (forkResumeGeneratorBytes(mapBytes()) <= WPK_FORK_RESUME_MODULE_MAX_PAGES * WASM_PAGE) break;
      if (!keys.has(key) && indexed(key)) this.#drop(key);
    }
    let instance = this.#instance;
    const missingBytes = missing.reduce((total, key) => total + this.#held.get(key)!.mapLength, 0);
    if (instance === undefined || !instance.fits(missingBytes)) {
      const kept = [...this.#held.values()].filter(({ program }) => indexed(program.key));
      // Drop the old instance, its memory and its reservation first.
      this.#instance = undefined;
      instance = new GeneratorInstance(this.#module, forkResumeGeneratorMaxPages(2 * mapBytes()), label);
      for (const { program } of kept) {
        instance.index(program, customSection(program.module, WPK_FORK_RESUME_MAP_SECTION, label), label);
      }
      this.#instance = instance;
    } else {
      for (const key of missing) {
        const { program } = this.#held.get(key)!;
        instance.index(program, customSection(program.module, WPK_FORK_RESUME_MAP_SECTION, label), label);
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
