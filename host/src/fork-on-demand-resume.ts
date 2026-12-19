/**
 * Resume an on-demand fork program (`wasm-fork-instrument --resume
 * on-demand`) from its saved frames.
 *
 * Such a program keeps fork capture and has no in-body replay. To continue
 * from a saved stack, in the child after fork or in the parent after its own
 * unwind, the Worker asks the kernel's generator (crates/fork-resume, run as
 * Wasm) for one continuation per saved frame, links them into a resume
 * table, and calls the outermost. Each continuation restores its frame and
 * calls the next; the innermost calls the leaf, which returns the fork
 * result. From then on the program runs in the generated code as ordinary
 * calls. See docs/plans/2026-12-18-on-demand-fork-resume-design.md.
 *
 * WHY the generator is Rust run as Wasm: it reads the resume map the
 * instrumenter writes, so it must be the code that matches it, and it runs
 * synchronously in this Worker at the moment of resume. This file only
 * moves bytes, compiles, instantiates and fills the table.
 */
import {
  WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX,
  WPK_FORK_RESUME_FUNCTIONS_EXPORT,
  WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
  WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE,
  WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
  WPK_FORK_RESUME_GENERATED_TABLE_IMPORT,
  WPK_FORK_RESUME_MODULE_EXPORT_ERROR,
  WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH,
  WPK_FORK_RESUME_MODULE_EXPORT_GENERATE,
  WPK_FORK_RESUME_MODULE_EXPORT_LOAD,
  WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT,
  WPK_FORK_RESUME_MODULE_EXPORT_PROGRAM,
  WPK_FORK_RESUME_MODULE_EXPORT_SITES,
  WPK_FORK_RESUME_MODULE_EXPORT_VERSION,
  WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
  WPK_FORK_RESUME_MODULE_MAX_PAGES,
  WPK_FORK_RESUME_MODULE_MEMORY_MODULE,
  WPK_FORK_RESUME_MODULE_MEMORY_NAME,
  WPK_FORK_RESUME_MODULE_VERSION,
} from "./generated/abi";
import { processDataView, type ProcessMemorySource } from "./process-memory-views";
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

/** A generated module and the export behind each resume-table slot. */
export interface ForkResumeModuleBytes {
  readonly bytes: Uint8Array<ArrayBuffer>;
  readonly slots: readonly string[];
}

type GeneratorExports = {
  [WPK_FORK_RESUME_MODULE_EXPORT_VERSION]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_PROGRAM]: (length: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_LOAD]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_SITES]: (count: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_GENERATE]: (count: number, leaf: number) => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_ERROR]: () => number;
  [WPK_FORK_RESUME_MODULE_EXPORT_ERROR_LENGTH]: () => number;
};

/**
 * The generator loaded with one program. A Worker creates it on its first
 * resume and keeps it: later forks of the same program reuse the parse.
 */
export class ForkResumeGenerator {
  readonly #exports: GeneratorExports;
  readonly #memory: WebAssembly.Memory;

  private constructor(exports: GeneratorExports, memory: WebAssembly.Memory) {
    this.#exports = exports;
    this.#memory = memory;
  }

  /**
   * Instantiate `module` (the kernel's `forkResumeModule()`) and load
   * `program`, the exact bytes the Worker instantiated.
   */
  static load(
    module: WebAssembly.Module,
    program: Uint8Array,
    label: string,
  ): ForkResumeGenerator {
    // The program, its parse and the largest generated module must fit. The
    // generator's memory is private and released with the Worker; its
    // maximum is what an engine may reserve up front, so size it from the
    // program instead of taking the module's declared ceiling.
    const needed = Math.ceil((program.byteLength * 3 + 64 * 1024 * 1024) / WASM_PAGE);
    const maximum = Math.min(
      WPK_FORK_RESUME_MODULE_MAX_PAGES,
      Math.max(WPK_FORK_RESUME_MODULE_INITIAL_PAGES, needed),
    );
    const memory = new WebAssembly.Memory({
      initial: WPK_FORK_RESUME_MODULE_INITIAL_PAGES,
      maximum,
    });
    const instance = new WebAssembly.Instance(module, {
      [WPK_FORK_RESUME_MODULE_MEMORY_MODULE]: {
        [WPK_FORK_RESUME_MODULE_MEMORY_NAME]: memory,
      },
    });
    const exports = instance.exports as unknown as GeneratorExports;
    const version = exports[WPK_FORK_RESUME_MODULE_EXPORT_VERSION]();
    if (version !== WPK_FORK_RESUME_MODULE_VERSION) {
      throw new Error(
        `${label}: fork resume generator interface ${version} is not ${WPK_FORK_RESUME_MODULE_VERSION}`,
      );
    }
    const generator = new ForkResumeGenerator(exports, memory);
    const at = exports[WPK_FORK_RESUME_MODULE_EXPORT_PROGRAM](program.byteLength);
    if (at === 0) {
      throw new Error(
        `${label}: fork resume generator cannot hold a ${program.byteLength}-byte program`,
      );
    }
    new Uint8Array(memory.buffer, at, program.byteLength).set(program);
    if (exports[WPK_FORK_RESUME_MODULE_EXPORT_LOAD]() < 0) {
      throw new Error(`${label}: fork resume generator rejected the program: ${generator.#error()}`);
    }
    return generator;
  }

  /**
   * Generate the continuations for `frames`, outermost first, and the leaf
   * thunk after the innermost.
   */
  generate(frames: readonly ForkResumeFrame[], label: string): ForkResumeModuleBytes {
    const exports = this.#exports;
    const sites = exports[WPK_FORK_RESUME_MODULE_EXPORT_SITES](frames.length);
    if (sites === 0) {
      throw new Error(`${label}: fork resume generator cannot take ${frames.length} frames`);
    }
    let view = new DataView(this.#memory.buffer);
    frames.forEach((frame, index) => {
      view.setUint32(sites + index * 8, frame.ordinal, true);
      view.setUint32(sites + index * 8 + 4, frame.call, true);
    });
    const length = exports[WPK_FORK_RESUME_MODULE_EXPORT_GENERATE](frames.length, 1);
    if (length < 0) {
      throw new Error(`${label}: generating fork resume code failed: ${this.#error()}`);
    }
    // Generation may have grown the memory.
    view = new DataView(this.#memory.buffer);
    let at = exports[WPK_FORK_RESUME_MODULE_EXPORT_OUTPUT]();
    const end = at + length;
    const take = (): Uint8Array<ArrayBuffer> => {
      const size = view.getUint32(at, true);
      if (size > end - at - 4) throw new Error(`${label}: malformed fork resume generator output`);
      const bytes = new Uint8Array(this.#memory.buffer, at + 4, size).slice();
      at += 4 + size;
      return bytes;
    };
    const bytes = take();
    const decoder = new TextDecoder();
    const slots: string[] = [];
    while (at < end) slots.push(decoder.decode(take()));
    if (slots.length !== frames.length + 1) {
      throw new Error(
        `${label}: fork resume generator returned ${slots.length} slots for ${frames.length} frames`,
      );
    }
    return { bytes, slots };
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

export interface OnDemandResumeOptions {
  readonly label: string;
  readonly generator: ForkResumeGenerator;
  /** The program instance whose frames these are. */
  readonly program: WebAssembly.Instance;
  readonly memory: ProcessMemorySource;
  /** The saved stack, outermost frame first. */
  readonly frames: readonly ForkResumeFrame[];
  /**
   * Guest address of `4 * frames.length` bytes for the frame array the
   * continuations read. It may be released when `leaf` is called: by then
   * every continuation has read its payload.
   */
  readonly frameArray: number;
  /** Returns the result of the innermost frame's in-flight call. */
  readonly leaf: () => unknown;
}

/**
 * Resume the program from `frames`. Returns what the outermost frame's
 * function returns, after the program has run to that point; throws what
 * escapes it, such as the unwind of a later fork.
 */
export function resumeOnDemand(options: OnDemandResumeOptions): unknown {
  const { label, program, frames } = options;
  const generated = options.generator.generate(frames, label);
  const module = new WebAssembly.Module(generated.bytes);
  const table = new WebAssembly.Table({
    element: "anyfunc",
    initial: generated.slots.length,
  });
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
  const instance = new WebAssembly.Instance(module, {
    [WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE]: programImports,
    [WPK_FORK_RESUME_GENERATED_RESUME_MODULE]: {
      [WPK_FORK_RESUME_GENERATED_TABLE_IMPORT]: table,
      [WPK_FORK_RESUME_GENERATED_LEAF_IMPORT]: options.leaf,
    },
  });
  generated.slots.forEach((name, depth) => {
    const continuation = instance.exports[name];
    if (typeof continuation !== "function") {
      throw new Error(`${label}: generated resume code does not export ${name}`);
    }
    table.set(depth, continuation);
  });

  const view = processDataView(options.memory);
  frames.forEach((frame, depth) => {
    view.setUint32(options.frameArray + depth * 4, frame.payload, true);
  });
  const outermost = table.get(0) as (frames: number, depth: number) => unknown;
  return outermost(options.frameArray, 0);
}
