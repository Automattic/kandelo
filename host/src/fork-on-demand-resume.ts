/**
 * Resume an on-demand fork program (`wasm-fork-instrument --resume
 * on-demand`) from its saved frames.
 *
 * Such a program keeps fork capture and has no in-body replay. To continue
 * from a saved stack, in the child after fork or in the parent after its own
 * unwind, the Worker asks the kernel's generator (crates/fork-resume, run as
 * Wasm) for a module that resumes that stack, instantiates it against the
 * program, and calls its entry. Each continuation restores its frame and
 * calls the next directly; the innermost calls the leaf, which returns the
 * fork result. From then on the program runs in the generated code as
 * ordinary calls. See docs/plans/2026-12-18-on-demand-fork-resume-design.md.
 *
 * The generator does not copy the program. It reads it through `fr_read`:
 * the sections before the code, once, to index it, and then only the
 * bodies of the functions on each saved stack, which the resume map
 * locates. Its memory and its indexing time therefore do not grow with the
 * program's code, which can be hundreds of megabytes.
 *
 * WHY the generator is Rust run as Wasm: it reads the resume map the
 * instrumenter writes, so it must be the code that matches it, and it runs
 * synchronously in this Worker at the moment of resume. This file only
 * moves bytes, compiles and instantiates.
 */
import {
  WPK_FORK_CAPABILITIES_SECTION,
  WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX,
  WPK_FORK_RESUME_FUNCTIONS_EXPORT,
  WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT,
  WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT,
  WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT,
  WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
  WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE,
  WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
  WPK_FORK_RESUME_MODULE_EXPORT_ERROR,
  WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH,
  WPK_FORK_RESUME_MODULE_EXPORT_GENERATE,
  WPK_FORK_RESUME_MODULE_EXPORT_LOAD,
  WPK_FORK_RESUME_HEADER_MAX_PAYLOAD_OFFSET,
  WPK_FORK_RESUME_HEADER_SECTION,
  WPK_FORK_RESUME_HEADER_SIZE,
  WPK_FORK_RESUME_HEADER_VERSION,
  WPK_FORK_RESUME_MAP_SECTION,
  WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT,
  WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS,
  WPK_FORK_RESUME_MODULE_EXPORT_SITES,
  WPK_FORK_RESUME_MODULE_EXPORT_VERSION,
  WPK_FORK_RESUME_MODULE_IMPORT_READ,
  WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
  WPK_FORK_RESUME_MODULE_MEMORY_MODULE,
  WPK_FORK_RESUME_MODULE_MEMORY_NAME,
  WPK_FORK_RESUME_MODULE_VERSION,
  WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET,
  WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET_64,
  WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET,
} from "./generated/abi";
import { processDataView, type ProcessMemorySource } from "./process-memory-views";
import { forkResumeGeneratorMaxPages } from "./runtime-memory-profile";
import { wasmModuleImports } from "./wasm-module-reflection";

const WASM_PAGE = 65536;

/**
 * One program instance whose frames a resume may cross: the main program
 * or a side module the process loaded.
 */
export interface ForkResumeProgram {
  /**
   * Names the program's bytes in stack shapes. Two programs with the same
   * key must have the same bytes.
   */
  readonly key: string;
  /**
   * Whether the key names the same bytes in every Worker of the program, so
   * modules for stacks of only such programs may seed other Workers. The
   * main program's does; a side module's key is unique to its Worker.
   */
  readonly shared: boolean;
  /** The compiled program, for its custom sections. */
  readonly module: WebAssembly.Module;
  /** The exact bytes compiled into `module`, which the generator reads. */
  readonly bytes: Uint8Array;
  readonly instance: WebAssembly.Instance;
}

/** One saved frame as the process continuation hands it over. */
export interface ForkResumeSavedFrame {
  /** The activation (program instance) that saved the frame. */
  readonly activation: number;
  readonly payload: number;
  /** Activation ordinal, from the payload header. */
  readonly ordinal: number;
  /** Call ordinal within the activation, from the payload header. */
  readonly call: number;
}

/** One saved frame: its program, where its payload is, and its site. */
export interface ForkResumeFrame {
  readonly program: ForkResumeProgram;
  readonly payload: number;
  /** Activation ordinal, from the payload header. */
  readonly ordinal: number;
  /** Call ordinal within the activation, from the payload header. */
  readonly call: number;
}

/**
 * The on-demand programs of one Worker by activation: the main program at
 * activation 0 and each side module while it is loaded.
 */
export class ForkResumePrograms {
  readonly #programs = new Map<number, ForkResumeProgram>();

  add(activation: number, program: ForkResumeProgram, label: string): void {
    if (this.#programs.has(activation)) {
      throw new Error(`${label}: activation ${activation} already has an on-demand program`);
    }
    this.#programs.set(activation, program);
  }

  get(activation: number): ForkResumeProgram | undefined {
    return this.#programs.get(activation);
  }

  /** Remove activation `activation`'s program, returning it. */
  remove(activation: number): ForkResumeProgram | undefined {
    const program = this.#programs.get(activation);
    this.#programs.delete(activation);
    return program;
  }

  /** `saved`, each frame with the program that saved it. */
  frames(saved: readonly ForkResumeSavedFrame[], label: string): ForkResumeFrame[] {
    return saved.map(({ activation, payload, ordinal, call }) => {
      const program = this.#programs.get(activation);
      if (program === undefined) {
        throw new Error(`${label}: activation ${activation} saved a frame but has no on-demand program`);
      }
      return { program, payload, ordinal, call };
    });
  }
}

type GeneratorExports = {
  [WPK_FORK_RESUME_MODULE_EXPORT_VERSION]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS]: (capabilities: number, header: number, map: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_LOAD]: (length: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SITES]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_GENERATE]: (count: number) => number;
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

/**
 * The largest frame payload an on-demand program saves, from its resume
 * header. Frame storage keeps room for one such frame in every capture, so
 * a capture that runs out can still save the frame it ran out at and
 * resume in place. The header is a few bytes, so reading it does not copy
 * the resume map; the generator checks the value against the map.
 */
export function forkResumeLargestPayload(programModule: WebAssembly.Module, label: string): number {
  const header = customSection(programModule, WPK_FORK_RESUME_HEADER_SECTION, label);
  if (header.byteLength !== WPK_FORK_RESUME_HEADER_SIZE) {
    throw new Error(`${label}: resume header has ${header.byteLength} bytes, not ${WPK_FORK_RESUME_HEADER_SIZE}`);
  }
  const view = new DataView(header.buffer, header.byteOffset, header.byteLength);
  const version = view.getUint16(4, true);
  if (version !== WPK_FORK_RESUME_HEADER_VERSION) {
    throw new Error(`${label}: resume header version ${version} is not ${WPK_FORK_RESUME_HEADER_VERSION}`);
  }
  return view.getUint32(WPK_FORK_RESUME_HEADER_MAX_PAYLOAD_OFFSET, true);
}

/** The generator module instance and the programs it has indexed. */
class GeneratorInstance {
  readonly exports: GeneratorExports;
  readonly memory: WebAssembly.Memory;
  readonly maximum: number;
  /** Loaded programs by key; the value is the generator's program number. */
  readonly loaded = new Map<string, number>();
  /** The bytes of each loaded program, by program number. */
  readonly bytes: Uint8Array[] = [];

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
}

/**
 * The kernel's resume generator in this Worker, with the programs it has
 * indexed. A Worker creates it on its first resume that misses its
 * {@link ForkResumeCode} cache and keeps it, so a later miss reuses its
 * index of each program. It indexes a program the first time a stack
 * reaches one of its frames.
 *
 * The generator's memory maximum covers the resume maps of the programs it
 * holds (`forkResumeGeneratorMaxPages`). A maximum is fixed when the memory
 * is created, so when a stack reaches a program whose map would not fit,
 * the generator is replaced by one sized for every program so far, which
 * indexes them again.
 */
export class ForkResumeGenerator implements ForkResumeSource {
  readonly #module: WebAssembly.Module;
  #instance: GeneratorInstance | undefined;

  private constructor(module: WebAssembly.Module) {
    this.#module = module;
  }

  /**
   * The generator built from `module` (the kernel's `forkResumeModule()`),
   * indexing `program` at once. Every program it reads, this one and any
   * side module a later stack reaches, must keep its bytes unchanged for
   * the generator's lifetime.
   */
  static load(module: WebAssembly.Module, program: ForkResumeProgram, label: string): ForkResumeGenerator {
    const generator = new ForkResumeGenerator(module);
    generator.#ensure([program], label);
    return generator;
  }

  /**
   * Run `call`, naming a generator trap. The generator traps when it runs
   * out of memory, so the message says how much of its maximum it used.
   */
  static #run<T>(instance: GeneratorInstance, label: string, what: string, call: () => T): T {
    try {
      return call();
    } catch (error) {
      if (!(error instanceof WebAssembly.RuntimeError)) throw error;
      const pages = instance.memory.buffer.byteLength / WASM_PAGE;
      throw new Error(
        `${label}: fork resume generator trapped ${what} (${error.message}) ` +
          `with ${pages} of its ${instance.maximum} memory pages in use`,
      );
    }
  }

  static #error(instance: GeneratorInstance): string {
    const exports = instance.exports;
    return new TextDecoder().decode(new Uint8Array(
      instance.memory.buffer,
      exports[WPK_FORK_RESUME_MODULE_EXPORT_ERROR](),
      exports[WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH](),
    ));
  }

  /** Index `program`, whose resume map is `map`, in `instance`. */
  static #index(
    instance: GeneratorInstance,
    program: ForkResumeProgram,
    map: Uint8Array,
    label: string,
  ): void {
    const capabilities = customSection(program.module, WPK_FORK_CAPABILITIES_SECTION, label);
    const header = customSection(program.module, WPK_FORK_RESUME_HEADER_SECTION, label);
    const exports = instance.exports;
    const at = exports[WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS](
      capabilities.byteLength,
      header.byteLength,
      map.byteLength,
    );
    if (at === 0) {
      throw new Error(`${label}: fork resume generator cannot hold a ${map.byteLength}-byte resume map`);
    }
    let offset = at;
    for (const section of [capabilities, header, map]) {
      new Uint8Array(instance.memory.buffer, offset, section.byteLength).set(section);
      offset += section.byteLength;
    }
    const number = instance.bytes.length;
    instance.bytes.push(program.bytes);
    const loaded = ForkResumeGenerator.#run(
      instance,
      label,
      `indexing program ${program.key}`,
      () => exports[WPK_FORK_RESUME_MODULE_EXPORT_LOAD](program.bytes.byteLength),
    );
    if (loaded < 0) {
      instance.bytes.pop();
      throw new Error(
        `${label}: fork resume generator rejected program ${program.key}: ${ForkResumeGenerator.#error(instance)}`,
      );
    }
    instance.loaded.set(program.key, number);
  }

  /**
   * Every program indexed and not forgotten, in load order, with its resume
   * map's length, so sizing a replacement copies no map.
   */
  readonly #held: { readonly program: ForkResumeProgram; readonly mapLength: number }[] = [];

  /**
   * Make sure every program in `programs` is indexed, replacing the
   * generator with a larger one if their maps would not fit.
   */
  #ensure(programs: readonly ForkResumeProgram[], label: string): GeneratorInstance {
    const missing = programs
      .filter((program, index) =>
        !this.#held.some((held) => held.program.key === program.key)
        && programs.findIndex(({ key }) => key === program.key) === index)
      .map((program) => ({
        program,
        map: customSection(program.module, WPK_FORK_RESUME_MAP_SECTION, label),
      }));
    if (this.#instance !== undefined && missing.length === 0) return this.#instance;
    const mapBytes = this.#held.reduce((total, held) => total + held.mapLength, 0)
      + missing.reduce((total, { map }) => total + map.byteLength, 0);
    const maximum = forkResumeGeneratorMaxPages(mapBytes);
    if (this.#instance === undefined || maximum > this.#instance.maximum) {
      // Drop the old instance, its memory and its reservation first.
      this.#instance = undefined;
      const replacement = new GeneratorInstance(this.#module, maximum, label);
      for (const { program } of this.#held) {
        const map = customSection(program.module, WPK_FORK_RESUME_MAP_SECTION, label);
        ForkResumeGenerator.#index(replacement, program, map, label);
      }
      this.#instance = replacement;
    }
    for (const { program, map } of missing) {
      ForkResumeGenerator.#index(this.#instance, program, map, label);
      this.#held.push({ program, mapLength: map.byteLength });
    }
    return this.#instance;
  }

  /**
   * Stop holding the program with `key`, a side module the process closed:
   * its bytes and instance are released, and a stack that reaches a program
   * with that key again indexes it afresh.
   */
  forget(key: string): void {
    const held = this.#held.findIndex(({ program }) => program.key === key);
    if (held >= 0) this.#held.splice(held, 1);
    const instance = this.#instance;
    const number = instance?.loaded.get(key);
    if (instance !== undefined && number !== undefined) {
      instance.loaded.delete(key);
      instance.bytes[number] = new Uint8Array(0);
    }
  }

  /** Generate the module that resumes `frames`, outermost first. */
  generate(frames: readonly ForkResumeFrame[], label: string): Uint8Array<ArrayBuffer> {
    const instance = this.#ensure(forkResumeStackPrograms(frames), label);
    const exports = instance.exports;
    const sites = exports[WPK_FORK_RESUME_MODULE_EXPORT_SITES](frames.length);
    if (sites === 0) {
      throw new Error(`${label}: fork resume generator cannot take ${frames.length} frames`);
    }
    const view = new DataView(instance.memory.buffer);
    frames.forEach((frame, index) => {
      view.setUint32(sites + index * 12, instance.loaded.get(frame.program.key)!, true);
      view.setUint32(sites + index * 12 + 4, frame.ordinal, true);
      view.setUint32(sites + index * 12 + 8, frame.call, true);
    });
    const length = ForkResumeGenerator.#run(
      instance,
      label,
      `generating code for ${frames.length} frames`,
      () => exports[WPK_FORK_RESUME_MODULE_EXPORT_GENERATE](frames.length),
    );
    if (length < 0) {
      throw new Error(`${label}: generating fork resume code failed: ${ForkResumeGenerator.#error(instance)}`);
    }
    // Generation may have grown the memory, so view it afresh.
    const at = exports[WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]();
    return new Uint8Array(instance.memory.buffer, at, length).slice();
  }
}

/**
 * The programs of a stack in the order its generated module numbers them:
 * by first appearance, outermost frame first.
 */
export function forkResumeStackPrograms(frames: readonly ForkResumeFrame[]): ForkResumeProgram[] {
  const programs: ForkResumeProgram[] = [];
  for (const { program } of frames) {
    if (!programs.some(({ key }) => key === program.key)) programs.push(program);
  }
  return programs;
}

/**
 * A stack's shape: its sites with their programs, outermost first.
 * Generated code depends only on these and the programs' bytes
 * (crates/fork-resume reads nothing else from a frame when generating), so
 * one module resumes every stack of a shape; payload addresses reach it at
 * instantiation.
 */
export function forkResumeStackShape(frames: readonly ForkResumeFrame[]): string {
  return frames.map((frame) => `${frame.program.key}:${frame.ordinal}.${frame.call}`).join(" ");
}

/** The generator, as far as {@link ForkResumeCode} uses it. */
export interface ForkResumeSource {
  generate(frames: readonly ForkResumeFrame[], label: string): Uint8Array<ArrayBuffer>;
  forget?(key: string): void;
}

/** A compiled resume module and the stack shape it resumes. */
export type ForkResumeModuleEntry = readonly [shape: string, module: WebAssembly.Module];

/**
 * Compiled resume modules of one program by stack shape, keeping the
 * {@link ForkResumeModuleCache.LIMIT} most recently used, because WebKit
 * charges compiled code against the page's budget. Dropping a module is
 * always safe: an engine keeps an instance's code alive while it is on a
 * stack.
 */
export class ForkResumeModuleCache {
  static readonly LIMIT = 16;
  /** Least recently used first. */
  readonly #modules = new Map<string, WebAssembly.Module>();

  constructor(entries: Iterable<ForkResumeModuleEntry> = []) {
    for (const [shape, module] of entries) this.set(shape, module);
  }

  /** The module for `shape`, now the most recently used. */
  get(shape: string): WebAssembly.Module | undefined {
    const module = this.#modules.get(shape);
    if (module !== undefined) {
      this.#modules.delete(shape);
      this.#modules.set(shape, module);
    }
    return module;
  }

  set(shape: string, module: WebAssembly.Module): void {
    this.#modules.delete(shape);
    if (this.#modules.size >= ForkResumeModuleCache.LIMIT) {
      this.#modules.delete(this.#modules.keys().next().value!);
    }
    this.#modules.set(shape, module);
  }

  /** Every cached module, least recently used first. */
  entries(): ForkResumeModuleEntry[] {
    return [...this.#modules];
  }

  /** Drop every module whose shape includes a frame of program `key`. */
  forget(key: string): void {
    for (const shape of [...this.#modules.keys()]) {
      if (shape.split(" ").some((site) => site.slice(0, site.lastIndexOf(":")) === key)) {
        this.#modules.delete(shape);
      }
    }
  }

  get size(): number {
    return this.#modules.size;
  }
}

/**
 * One process's resume code in one Worker.
 *
 * A program that forks from the same place again, as a shell's loop of
 * subshells does, resumes the same shape each time, so the module is
 * generated and compiled once. Reusing it also lets an engine tier the
 * continuations up across forks instead of starting from new code each time.
 * The Worker starts with the modules the kernel worker has collected for
 * the program (a fork child gets what its parent compiled), and reports
 * each module it compiles itself with `compiled`. The generator is loaded on
 * the first miss, so a Worker whose resumes all hit never instantiates it or
 * reserves its memory.
 */
export class ForkResumeCode {
  readonly #load: () => ForkResumeSource;
  readonly #compiled: ((shape: string, module: WebAssembly.Module) => void) | undefined;
  #generator: ForkResumeSource | undefined;
  readonly #modules: ForkResumeModuleCache;

  constructor(
    load: () => ForkResumeSource,
    seed: Iterable<ForkResumeModuleEntry> = [],
    compiled?: (shape: string, module: WebAssembly.Module) => void,
  ) {
    this.#load = load;
    this.#compiled = compiled;
    this.#modules = new ForkResumeModuleCache(seed);
  }

  /** The module resuming `frames`, compiled for its shape if not cached. */
  module(frames: readonly ForkResumeFrame[], label: string): WebAssembly.Module {
    const shape = forkResumeStackShape(frames);
    const cached = this.#modules.get(shape);
    if (cached !== undefined) return cached;
    this.#generator ??= this.#load();
    const module = new WebAssembly.Module(this.#generator.generate(frames, label));
    this.#modules.set(shape, module);
    // Only a shape every Worker of the program reads the same way is shared.
    if (frames.every(({ program }) => program.shared)) this.#compiled?.(shape, module);
    return module;
  }

  /**
   * Forget program `key`, a side module the process closed: drop the
   * modules for stacks that cross it and the generator's hold on it.
   */
  forget(key: string): void {
    this.#modules.forget(key);
    this.#generator?.forget?.(key);
  }

  /** Whether the generator has been loaded. */
  get loaded(): boolean {
    return this.#generator !== undefined;
  }

  get size(): number {
    return this.#modules.size;
  }
}

export interface OnDemandResumeOptions {
  readonly label: string;
  readonly code: ForkResumeCode;
  readonly memory: ProcessMemorySource;
  /** The process memory's pointer width, which sets the node layout. */
  readonly ptrWidth: 4 | 8;
  /**
   * The saved stack, outermost frame first, each frame with the program
   * instance that saved it. A program's payloads are in linked frame nodes
   * whose previous node holds that program's next frame, as its committed
   * chain links them; the continuations walk those links. The nodes may be
   * released when `leaf` is called: by then every continuation has read its
   * payload.
   */
  readonly frames: readonly ForkResumeFrame[];
  /** Returns the result of the innermost frame's in-flight call. */
  readonly leaf: () => unknown;
}

/**
 * Resume the program from `frames`. Returns what the outermost frame's
 * function returns, after the program has run to that point; throws what
 * escapes it, such as the unwind of a later fork.
 */
export function resumeOnDemand(options: OnDemandResumeOptions): unknown {
  return prepareOnDemandResume(options)();
}

/** What generated code imports from `program`: its exports and its functions. */
function programImports(
  program: ForkResumeProgram,
  module: WebAssembly.Module,
  moduleName: string,
  label: string,
): Record<string, WebAssembly.ImportValue> {
  const exports = program.instance.exports;
  const functions = exports[WPK_FORK_RESUME_FUNCTIONS_EXPORT];
  if (!(functions instanceof WebAssembly.Table)) {
    throw new Error(`${label}: on-demand program ${program.key} exports no ${WPK_FORK_RESUME_FUNCTIONS_EXPORT} table`);
  }
  const imports: Record<string, WebAssembly.ImportValue> = {};
  for (const entry of wasmModuleImports(module)) {
    if (entry.module !== moduleName) continue;
    if (entry.name.startsWith(WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX)) {
      // The name holds the function's slot in the table, which lists only
      // the functions generated code can call.
      const slot = Number(entry.name.slice(WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX.length));
      const value = Number.isSafeInteger(slot) && slot < functions.length ? functions.get(slot) : null;
      if (typeof value !== "function") {
        throw new Error(`${label}: on-demand program ${program.key} has no function ${entry.name}`);
      }
      imports[entry.name] = value;
    } else {
      const value = exports[entry.name];
      if (value === undefined) {
        throw new Error(`${label}: on-demand program ${program.key} does not export ${entry.name}`);
      }
      imports[entry.name] = value as WebAssembly.ImportValue;
    }
  }
  return imports;
}

/**
 * The generated function that resumes the program from `frames`, ready to
 * call: from JavaScript, or from the program through its in-place table
 * when a capture ends at a frame (frame storage ran out, or a fork sink).
 */
export function prepareOnDemandResume(options: OnDemandResumeOptions): () => unknown {
  const { label, frames } = options;
  if (frames.length === 0) throw new Error(`${label}: no frames to resume`);
  const module = options.code.module(frames, label);
  const programs = forkResumeStackPrograms(frames);
  const known = new Set(programs.map((_, index) => programModuleName(index)));
  for (const entry of wasmModuleImports(module)) {
    if (entry.module !== WPK_FORK_RESUME_GENERATED_RESUME_MODULE && !known.has(entry.module)) {
      throw new Error(`${label}: generated resume code imports ${entry.module}.${entry.name}`);
    }
  }
  const view = processDataView(options.memory);
  const wide = options.ptrWidth === 8;
  const payloadOffset = wide ? WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET_64 : WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET;
  const readPointer = (address: number): number => {
    if (!wide) return view.getUint32(address, true);
    const value = view.getBigUint64(address, true);
    if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new Error(`${label}: frame node link 0x${value.toString(16)} is out of range`);
    }
    return Number(value);
  };
  const resume: Record<string, WebAssembly.ImportValue> = {};
  const imports: WebAssembly.Imports = { [WPK_FORK_RESUME_GENERATED_RESUME_MODULE]: resume };
  programs.forEach((program, index) => {
    const name = programModuleName(index);
    imports[name] = programImports(program, module, name, label);
    // The continuations follow each program's node links, not this list, so
    // the program's frames here must be exactly the chain they will walk.
    const own = frames.filter((frame) => frame.program.key === program.key);
    own.forEach((frame, position) => {
      const node = frame.payload - payloadOffset;
      const previous = readPointer(node + WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET);
      const next = own[position + 1];
      const expected = next ? next.payload - payloadOffset : 0;
      if (previous !== expected) {
        throw new Error(
          `${label}: program ${program.key} frame ${position} links to node 0x${previous.toString(16)}, `
          + `not 0x${expected.toString(16)}`,
        );
      }
    });
    // Each continuation takes its payload from its program's cursor node
    // and moves that cursor to the next node inward. It is a pointer of
    // the memory's width.
    const outermost = own[0]!.payload - payloadOffset;
    resume[`${WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT}.${index}`] = wide
      ? new WebAssembly.Global({ value: "i64", mutable: true }, BigInt(outermost))
      : new WebAssembly.Global({ value: "i32", mutable: true }, outermost);
  });
  resume[WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT] = new WebAssembly.Global({ value: "i32", mutable: true }, 0);
  resume[WPK_FORK_RESUME_GENERATED_LEAF_IMPORT] = options.leaf as WebAssembly.ImportValue;
  const instance = new WebAssembly.Instance(module, imports);
  const entry = instance.exports[WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT];
  if (typeof entry !== "function") {
    throw new Error(`${label}: generated resume code exports no ${WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT}`);
  }

  return entry as () => unknown;
}

/** The module generated code imports program `index`'s entities from. */
function programModuleName(index: number): string {
  return `${WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE}.${index}`;
}
