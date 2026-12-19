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
  WPK_FORK_RESUME_MAP_MAX_PAYLOAD_OFFSET,
  WPK_FORK_RESUME_MAP_SECTION,
  WPK_FORK_RESUME_MAP_VERSION,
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
  WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET,
} from "./generated/abi";
import { processDataView, type ProcessMemorySource } from "./process-memory-views";
import { forkResumeGeneratorMaxPages } from "./runtime-memory-profile";
import { wasmModuleImports } from "./wasm-module-reflection";

const WASM_PAGE = 65536;

/** One saved frame: where its payload is, and the site it stopped at. */
export interface ForkResumeFrame {
  readonly payload: number;
  /** Activation ordinal, from the payload header. */
  readonly ordinal: number;
  /** Call ordinal within the activation, from the payload header. */
  readonly call: number;
}

type GeneratorExports = {
  [WPK_FORK_RESUME_MODULE_EXPORT_VERSION]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS]: (capabilities: number, map: number) => number;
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
 * map's header. Frame storage keeps room for one such frame in every
 * capture, so a capture that runs out can still save the frame it ran out
 * at and resume in place.
 */
export function forkResumeLargestPayload(programModule: WebAssembly.Module, label: string): number {
  const map = customSection(programModule, WPK_FORK_RESUME_MAP_SECTION, label);
  const view = new DataView(map.buffer, map.byteOffset, map.byteLength);
  if (map.byteLength < WPK_FORK_RESUME_MAP_MAX_PAYLOAD_OFFSET + 4) {
    throw new Error(`${label}: resume map is too short for its header`);
  }
  const version = view.getUint16(4, true);
  if (version !== WPK_FORK_RESUME_MAP_VERSION) {
    throw new Error(`${label}: resume map version ${version} is not ${WPK_FORK_RESUME_MAP_VERSION}`);
  }
  return view.getUint32(WPK_FORK_RESUME_MAP_MAX_PAYLOAD_OFFSET, true);
}

/**
 * The generator loaded with one program. A Worker creates it on its first
 * resume that misses its {@link ForkResumeCode} cache and keeps it, so a
 * later miss in the same Worker reuses its index of the program.
 */
export class ForkResumeGenerator {
  readonly #exports: GeneratorExports;
  readonly #memory: WebAssembly.Memory;
  readonly #maximum: number;

  private constructor(exports: GeneratorExports, memory: WebAssembly.Memory, maximum: number) {
    this.#exports = exports;
    this.#memory = memory;
    this.#maximum = maximum;
  }

  /**
   * Run `call`, naming a generator trap. The generator traps when it runs
   * out of memory, so the message says how much of its maximum it used.
   */
  #run<T>(label: string, what: string, call: () => T): T {
    try {
      return call();
    } catch (error) {
      if (!(error instanceof WebAssembly.RuntimeError)) throw error;
      const pages = this.#memory.buffer.byteLength / WASM_PAGE;
      throw new Error(
        `${label}: fork resume generator trapped ${what} (${error.message}) ` +
          `with ${pages} of its ${this.#maximum} memory pages in use`,
      );
    }
  }

  /**
   * Instantiate `module` (the kernel's `forkResumeModule()`) and index
   * `program`, the exact bytes the Worker compiled into `programModule`.
   * The generator reads `program` whenever it generates, so it must stay
   * unchanged for the generator's lifetime.
   */
  static load(
    module: WebAssembly.Module,
    programModule: WebAssembly.Module,
    program: Uint8Array,
    label: string,
  ): ForkResumeGenerator {
    const capabilities = customSection(programModule, WPK_FORK_CAPABILITIES_SECTION, label);
    const map = customSection(programModule, WPK_FORK_RESUME_MAP_SECTION, label);
    // The generator's memory is private and released with the Worker; its
    // maximum is what an engine may reserve up front, so size it from what
    // the generator keeps instead of taking the module's declared ceiling.
    // The host's memory budget accounts for it (runtime-memory-profile.ts).
    const maximum = forkResumeGeneratorMaxPages(map.byteLength);
    const memory = new WebAssembly.Memory({
      initial: WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
      maximum,
    });
    const read = (offset: number, length: number, destination: number): number => {
      offset >>>= 0;
      length >>>= 0;
      destination >>>= 0;
      if (offset + length > program.byteLength) return 1;
      if (destination + length > memory.buffer.byteLength) return 2;
      new Uint8Array(memory.buffer, destination, length)
        .set(program.subarray(offset, offset + length));
      return 0;
    };
    const instance = new WebAssembly.Instance(module, {
      [WPK_FORK_RESUME_MODULE_MEMORY_MODULE]: {
        [WPK_FORK_RESUME_MODULE_MEMORY_NAME]: memory,
        [WPK_FORK_RESUME_MODULE_IMPORT_READ]: read,
      },
    });
    const exports = instance.exports as unknown as GeneratorExports;
    const version = exports[WPK_FORK_RESUME_MODULE_EXPORT_VERSION]();
    if (version !== WPK_FORK_RESUME_MODULE_VERSION) {
      throw new Error(
        `${label}: fork resume generator interface ${version} is not ${WPK_FORK_RESUME_MODULE_VERSION}`,
      );
    }
    const generator = new ForkResumeGenerator(exports, memory, maximum);
    const at = exports[WPK_FORK_RESUME_MODULE_EXPORT_SECTIONS](capabilities.byteLength, map.byteLength);
    if (at === 0) {
      throw new Error(`${label}: fork resume generator cannot hold a ${map.byteLength}-byte resume map`);
    }
    new Uint8Array(memory.buffer, at, capabilities.byteLength).set(capabilities);
    new Uint8Array(memory.buffer, at + capabilities.byteLength, map.byteLength).set(map);
    const loaded = generator.#run(
      label,
      "indexing the program",
      () => exports[WPK_FORK_RESUME_MODULE_EXPORT_LOAD](program.byteLength),
    );
    if (loaded < 0) {
      throw new Error(`${label}: fork resume generator rejected the program: ${generator.#error()}`);
    }
    return generator;
  }

  /** Generate the module that resumes `frames`, outermost first. */
  generate(frames: readonly ForkResumeFrame[], label: string): Uint8Array<ArrayBuffer> {
    const exports = this.#exports;
    const sites = exports[WPK_FORK_RESUME_MODULE_EXPORT_SITES](frames.length);
    if (sites === 0) {
      throw new Error(`${label}: fork resume generator cannot take ${frames.length} frames`);
    }
    const view = new DataView(this.#memory.buffer);
    frames.forEach((frame, index) => {
      view.setUint32(sites + index * 8, frame.ordinal, true);
      view.setUint32(sites + index * 8 + 4, frame.call, true);
    });
    const length = this.#run(
      label,
      `generating code for ${frames.length} frames`,
      () => exports[WPK_FORK_RESUME_MODULE_EXPORT_GENERATE](frames.length),
    );
    if (length < 0) {
      throw new Error(`${label}: generating fork resume code failed: ${this.#error()}`);
    }
    // Generation may have grown the memory, so view it afresh.
    const at = exports[WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]();
    return new Uint8Array(this.#memory.buffer, at, length).slice();
  }

  #error(): string {
    const exports = this.#exports;
    return new TextDecoder().decode(new Uint8Array(
      this.#memory.buffer,
      exports[WPK_FORK_RESUME_MODULE_EXPORT_ERROR](),
      exports[WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH](),
    ));
  }
}

/**
 * A stack's shape: its sites, outermost first. Generated code depends only
 * on these and the program (crates/fork-resume reads nothing else from a
 * frame when generating), so one module resumes every stack of a shape;
 * payload addresses reach it at instantiation.
 */
export function forkResumeStackShape(frames: readonly ForkResumeFrame[]): string {
  return frames.map((frame) => `${frame.ordinal}.${frame.call}`).join(" ");
}

/** The generator, as far as {@link ForkResumeCode} uses it. */
export interface ForkResumeSource {
  generate(frames: readonly ForkResumeFrame[], label: string): Uint8Array<ArrayBuffer>;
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

  get size(): number {
    return this.#modules.size;
  }
}

/**
 * One program's resume code in one Worker.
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
    this.#compiled?.(shape, module);
    return module;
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
  /** The program instance whose frames these are. */
  readonly program: WebAssembly.Instance;
  readonly memory: ProcessMemorySource;
  /**
   * The saved stack, outermost frame first. Each payload is in a linked
   * frame node whose previous node holds the next frame's, as the committed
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

/**
 * The generated function that resumes the program from `frames`, ready to
 * call: from JavaScript, or from the program through its in-place table
 * when a capture runs out of frame storage.
 */
export function prepareOnDemandResume(options: OnDemandResumeOptions): () => unknown {
  const { label, program, frames } = options;
  if (frames.length === 0) throw new Error(`${label}: no frames to resume`);
  const module = options.code.module(frames, label);
  const exports = program.exports;
  const functions = exports[WPK_FORK_RESUME_FUNCTIONS_EXPORT];
  if (!(functions instanceof WebAssembly.Table)) {
    throw new Error(`${label}: on-demand program exports no ${WPK_FORK_RESUME_FUNCTIONS_EXPORT} table`);
  }
  const programImports: Record<string, WebAssembly.ImportValue> = {};
  for (const entry of wasmModuleImports(module)) {
    if (entry.module === WPK_FORK_RESUME_GENERATED_RESUME_MODULE) continue;
    if (entry.module !== WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE) {
      throw new Error(`${label}: generated resume code imports ${entry.module}.${entry.name}`);
    }
    if (entry.name.startsWith(WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX)) {
      const index = Number(entry.name.slice(WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX.length));
      const value = Number.isSafeInteger(index) ? functions.get(index) : null;
      if (typeof value !== "function") {
        throw new Error(`${label}: on-demand program has no function ${entry.name}`);
      }
      programImports[entry.name] = value;
    } else {
      const value = exports[entry.name];
      if (value === undefined) throw new Error(`${label}: on-demand program does not export ${entry.name}`);
      programImports[entry.name] = value as WebAssembly.ImportValue;
    }
  }
  // The continuations follow the nodes' links, not this list, so the list
  // must be exactly the chain they will walk.
  const view = processDataView(options.memory);
  frames.forEach((frame, depth) => {
    const node = frame.payload - WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET;
    const previous = view.getUint32(node + WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET, true);
    const next = frames[depth + 1];
    const expected = next ? next.payload - WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET : 0;
    if (previous !== expected) {
      throw new Error(
        `${label}: frame ${depth} links to node 0x${previous.toString(16)}, `
        + `not 0x${expected.toString(16)}`,
      );
    }
  });
  // Each continuation takes its payload from the cursor's node and moves the
  // cursor to the next node inward.
  const cursor = new WebAssembly.Global(
    { value: "i32", mutable: true },
    frames[0]!.payload - WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET,
  );
  const depth = new WebAssembly.Global({ value: "i32", mutable: true }, 0);
  const instance = new WebAssembly.Instance(module, {
    [WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE]: programImports,
    [WPK_FORK_RESUME_GENERATED_RESUME_MODULE]: {
      [WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT]: cursor,
      [WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT]: depth,
      [WPK_FORK_RESUME_GENERATED_LEAF_IMPORT]: options.leaf,
    },
  });
  const entry = instance.exports[WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT];
  if (typeof entry !== "function") {
    throw new Error(`${label}: generated resume code exports no ${WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT}`);
  }

  return entry as () => unknown;
}
