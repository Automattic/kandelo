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
 * The generator runs once per kernel in its own Worker
 * (`program/fork-resume-service.ts`); this Worker waits for it as for a syscall, and
 * only when its own cache of compiled modules misses. This file only moves
 * frames and bytes, compiles and instantiates.
 */
import { retirementImports } from "./retirement-checks";
import {
  WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX,
  WPK_FORK_RESUME_FUNCTIONS_EXPORT,
  WPK_FORK_RESUME_GENERATED_BASE_IMPORT,
  WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT,
  WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT,
  WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT,
  WPK_FORK_RESUME_GENERATED_HOST_TAG_IMPORT,
  WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
  WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE,
  WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
  WPK_FORK_RESUME_HEADER_MAX_PAYLOAD_OFFSET,
  WPK_FORK_RESUME_HEADER_SECTION,
  WPK_FORK_RESUME_HEADER_SIZE,
  WPK_FORK_RESUME_HEADER_VERSION,
  WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET,
  WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET_64,
  WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET,
} from "../generated/abi";
import { FORK_RESUME_CONTINUATION_SITES_TABLE } from "../generated/program-extensions";
import { processDataView, type ProcessMemorySource } from "./process-memory-views";
import { forkResumeShapeKey, type ForkResumeClientStack } from "./fork-resume-service";
import { instantiateOnProcessMemory } from "./instance-memory-size";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";
import { wasmModuleImports } from "./wasm-module-reflection";

/**
 * One program instance whose frames a resume may cross: the main program
 * or a side module the process loaded.
 */
export interface ForkResumeProgram {
  /**
   * Names the program's bytes, in this kernel's generator and in stack
   * shapes: {@link forkResumeProgramKey} of its template ID, which is
   * derived from its content. Two programs with the same key have the same
   * bytes, in every Worker of the kernel, so a module for a stack shape
   * serves every process whose stack has that shape. Two instances of one
   * program have one key but are distinct programs of a stack.
   */
  readonly key: string;
  /** The program's exact bytes, which the generator reads. */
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

/** The key naming a program's bytes, from its fork template ID. */
export function forkResumeProgramKey(templateId: Uint8Array): string {
  return Array.from(templateId, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** One frame's site: its program and the ordinals from its header. */
export interface ForkResumeSite {
  readonly program: ForkResumeProgram;
  /** Activation ordinal, from the payload header. */
  readonly ordinal: number;
  /** Call ordinal within the activation, from the payload header. */
  readonly call: number;
}

/** One saved frame: its site and where its payload is. */
export interface ForkResumeFrame extends ForkResumeSite {
  readonly payload: number;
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
    return saved.map(({ activation, payload, ordinal, call }) => ({
      program: this.#program(activation, label),
      payload,
      ordinal,
      call,
    }));
  }

  /**
   * The sites of `saved`, a captured stack's frames before any is taken,
   * each with the program that saved it.
   */
  sites(saved: readonly Omit<ForkResumeSavedFrame, "payload">[], label: string): ForkResumeSite[] {
    return saved.map(({ activation, ordinal, call }) => ({
      program: this.#program(activation, label),
      ordinal,
      call,
    }));
  }

  #program(activation: number, label: string): ForkResumeProgram {
    const program = this.#programs.get(activation);
    if (program === undefined) {
      throw new Error(`${label}: activation ${activation} saved a frame but has no on-demand program`);
    }
    return program;
  }
}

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

/**
 * The programs of a stack in the order its generated module numbers them:
 * by first appearance, outermost frame first.
 */
export function forkResumeStackPrograms(frames: readonly ForkResumeSite[]): ForkResumeProgram[] {
  const programs: ForkResumeProgram[] = [];
  for (const { program } of frames) {
    if (!programs.includes(program)) programs.push(program);
  }
  return programs;
}

/** What the generator needs to generate for `frames`: their programs and sites. */
export function forkResumeStack(frames: readonly ForkResumeSite[]): ForkResumeClientStack {
  const programs = forkResumeStackPrograms(frames);
  return {
    programs,
    sites: frames.map(({ program, ordinal, call }) => ({ program: programs.indexOf(program), ordinal, call })),
  };
}

/**
 * A stack's shape: its programs' keys by first appearance and its sites,
 * outermost first, each naming its program by that order.
 * Generated code depends only on these and the programs' bytes
 * (crates/fork-resume reads nothing else from a frame when generating), so
 * one module resumes every stack of a shape; payload addresses reach it at
 * instantiation. Keys derive from content, so a shape means the same in
 * every Worker of the kernel.
 */
export function forkResumeStackShape(frames: readonly ForkResumeSite[]): string {
  const stack = forkResumeStack(frames);
  return forkResumeShapeKey(stack.programs.map(({ key }) => key), stack.sites);
}

/** The program keys of a stack shape. */
function shapeKeys(shape: string): string[] {
  return shape.slice(0, shape.indexOf("|")).split(",");
}

/** The kernel's generator, as far as {@link ForkResumeCode} uses it. */
export interface ForkResumeSource {
  /** The module bytes that resume `stack`, or the place of the first site of
   * each part the generator cuts it into; waits for them. */
  generate(stack: ForkResumeClientStack, label: string): Uint8Array<ArrayBuffer> | readonly number[];
  /** Ask for `stack`'s module without waiting for it. */
  prepare?(stack: ForkResumeClientStack, label: string): void;
}

/**
 * What resumes a stack shape: a compiled module, or the places where the
 * generator cuts the stack into parts, each a shape of its own.
 */
export type ForkResumeShapeCode = WebAssembly.Module | readonly number[];

/** A stack shape and what resumes it. */
export type ForkResumeModuleEntry = readonly [shape: string, code: ForkResumeShapeCode];

/** Whether `value` can come from a Worker as {@link ForkResumeShapeCode}. */
export function isForkResumeShapeCode(value: unknown): value is ForkResumeShapeCode {
  if (value instanceof WebAssembly.Module) return true;
  return Array.isArray(value) && value.length > 1 && value[0] === 0
    && value.every((start, index) => Number.isSafeInteger(start) && (index === 0 || start > value[index - 1]));
}

/**
 * What resumes each stack shape of one program, keeping the
 * {@link ForkResumeModuleCache.LIMIT} most recently used modules, because
 * WebKit charges compiled code against the page's budget, and the
 * {@link ForkResumeModuleCache.CUTS} most recently used cuts, which are a few
 * numbers each. Dropping a module is always safe: an engine keeps an
 * instance's code alive while it is on a stack.
 */
export class ForkResumeModuleCache {
  static readonly LIMIT = 32;
  static readonly CUTS = 64;
  /** Both least recently used first. */
  readonly #modules = new Map<string, WebAssembly.Module>();
  readonly #cuts = new Map<string, readonly number[]>();

  constructor(entries: Iterable<ForkResumeModuleEntry> = []) {
    for (const [shape, code] of entries) this.set(shape, code);
  }

  /** What resumes `shape`, now the most recently used. */
  get(shape: string): ForkResumeShapeCode | undefined {
    const code = this.#modules.get(shape) ?? this.#cuts.get(shape);
    if (code !== undefined) this.set(shape, code);
    return code;
  }

  set(shape: string, code: ForkResumeShapeCode): void {
    const use = <Code>(map: Map<string, Code>, code: Code, limit: number): void => {
      map.delete(shape);
      if (map.size >= limit) map.delete(map.keys().next().value!);
      map.set(shape, code);
    };
    if (code instanceof WebAssembly.Module) use(this.#modules, code, ForkResumeModuleCache.LIMIT);
    else use(this.#cuts, code, ForkResumeModuleCache.CUTS);
  }

  /** Everything cached, each kind least recently used first. */
  entries(): ForkResumeModuleEntry[] {
    return [...this.#cuts, ...this.#modules];
  }

  /** Drop what resumes every shape that includes a frame of program `key`. */
  forget(key: string): void {
    for (const map of [this.#modules, this.#cuts]) {
      for (const shape of [...map.keys()]) {
        if (shapeKeys(shape).includes(key)) map.delete(shape);
      }
    }
  }

  /** How many modules it holds. */
  get size(): number {
    return this.#modules.size;
  }
}

/** Consecutive frames of a saved stack and the module that resumes them. */
export interface ForkResumePart {
  readonly module: WebAssembly.Module;
  readonly frames: readonly ForkResumeFrame[];
}

/**
 * One process's resume code in one Worker.
 *
 * A program that forks from the same place again, as a shell's loop of
 * subshells does, resumes the same shape each time, so the module is
 * generated and compiled once. Reusing it also lets an engine tier the
 * continuations up across forks instead of starting from new code each time.
 * The generator cuts a stack at the frames of large functions, such as an
 * interpreter's loop, so that their code is reused by other stacks too.
 * The Worker starts with the modules the kernel worker has collected for
 * the program (a fork child gets what its parent compiled), and reports
 * each module it compiles itself with `compiled`. Only a miss asks the
 * kernel's generator, so a Worker whose resumes all hit never connects to it.
 */
export class ForkResumeCode {
  readonly #source: ForkResumeSource;
  readonly #compiled: ((shape: string, code: ForkResumeShapeCode) => void) | undefined;
  readonly #modules: ForkResumeModuleCache;

  constructor(
    source: ForkResumeSource,
    seed: Iterable<ForkResumeModuleEntry> = [],
    compiled?: (shape: string, code: ForkResumeShapeCode) => void,
  ) {
    this.#source = source;
    this.#compiled = compiled;
    this.#modules = new ForkResumeModuleCache(seed);
  }

  /**
   * The modules resuming `frames`, outermost first, each compiled for its
   * shape if not cached. The entry of each is what the one before it calls.
   */
  parts(frames: readonly ForkResumeFrame[], label: string): ForkResumePart[] {
    const code = this.#compile(forkResumeStack(frames), label);
    if (code instanceof WebAssembly.Module) return [{ module: code, frames }];
    return code.map((start, index) => {
      const own = frames.slice(start, code[index + 1]);
      return { module: this.#module(forkResumeStack(own), label), frames: own };
    });
  }

  /** The module holding one function per site of `program`'s continuations. */
  continuationSites(
    program: ForkResumeProgram,
    sites: readonly { readonly ordinal: number; readonly call: number }[],
    label: string,
  ): WebAssembly.Module {
    return this.#module({
      programs: [program],
      sites: sites.map(({ ordinal, call }) => ({ program: 0, ordinal, call })),
      continuationSites: true,
    }, label);
  }

  /** The module of a stack the generator does not cut. */
  #module(stack: ForkResumeClientStack, label: string): WebAssembly.Module {
    const code = this.#compile(stack, label);
    if (code instanceof WebAssembly.Module) return code;
    throw new Error(`${label}: the fork resume generator cut part of a stack again`);
  }

  #compile(stack: ForkResumeClientStack, label: string): ForkResumeShapeCode {
    const shape = forkResumeShapeKey(
      stack.programs.map(({ key }) => key),
      stack.sites,
      stack.continuationSites,
    );
    const cached = this.#modules.get(shape);
    if (cached !== undefined) return cached;
    const generated = this.#source.generate(stack, label);
    const code = generated instanceof Uint8Array ? new WebAssembly.Module(generated) : generated;
    this.#modules.set(shape, code);
    this.#compiled?.(shape, code);
    return code;
  }

  /**
   * A forking parent's captured stack, before its fork syscall: unless this
   * Worker has its modules, ask the generator to start on them, so that they
   * are ready, or nearly, when this parent and its child resume.
   */
  prepare(sites: readonly ForkResumeSite[], label: string): void {
    if (sites.length === 0) return;
    const code = this.#modules.get(forkResumeStackShape(sites));
    if (code === undefined) this.#source.prepare?.(forkResumeStack(sites), label);
    if (!Array.isArray(code)) return;
    code.forEach((start, index) => {
      const own = sites.slice(start, code[index + 1]);
      if (this.#modules.get(forkResumeStackShape(own)) === undefined) {
        this.#source.prepare?.(forkResumeStack(own), label);
      }
    });
  }

  /**
   * Forget program `key`, a side module the process closed: drop the
   * modules for stacks that cross it.
   */
  forget(key: string): void {
    this.#modules.forget(key);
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

/**
 * Create an instance of generated code. It has no start function and `create`
 * only links it, so `create` may run again.
 *
 * Code copied from a program that addresses memory imports the program's
 * memory, which the process's other threads may grow meanwhile and later.
 */
function instantiateResumeCode(
  memory: ProcessMemorySource,
  ptrWidth: 4 | 8,
  module: WebAssembly.Module,
  create: () => WebAssembly.Instance,
): WebAssembly.Instance {
  if (!wasmModuleImports(module).some((entry) => entry.kind === "memory")) return create();
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
  // A group's memory has its whole extent from the start on affected engines.
  const instance = memory instanceof WebAssembly.Memory
    ? instantiateOnProcessMemory(memory, ptrWidth, create)
    : create();
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
  noteProcessMemoryInstance(instance);
  return instance;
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
  const cursors = new Map<ForkResumeProgram, WebAssembly.Global>();
  for (const program of forkResumeStackPrograms(frames)) {
    // The continuations follow each program's node links, not this list, so
    // the program's frames here must be exactly the chain they will walk.
    const own = frames.filter((frame) => frame.program === program);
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
    cursors.set(program, wide
      ? new WebAssembly.Global({ value: "i64", mutable: true }, BigInt(outermost))
      : new WebAssembly.Global({ value: "i32", mutable: true }, outermost));
  }
  // Each part calls the next one inward as its leaf.
  return options.code.parts(frames, label)
    .reduceRight<() => unknown>((leaf, part) => instantiatePart(options, part, cursors, leaf), options.leaf);
}

/** The entry of `part`, whose innermost frame's in-flight call returns what `leaf` does. */
function instantiatePart(
  { label, memory, ptrWidth }: OnDemandResumeOptions,
  { module, frames }: ForkResumePart,
  cursors: ReadonlyMap<ForkResumeProgram, WebAssembly.Global>,
  leaf: () => unknown,
): () => unknown {
  const programs = forkResumeStackPrograms(frames);
  const known = new Set(programs.map((_, index) => programModuleName(index)));
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Checked code
  // also imports its channel.
  const retirement = retirementImports();
  for (const entry of wasmModuleImports(module)) {
    if (entry.module !== WPK_FORK_RESUME_GENERATED_RESUME_MODULE && !known.has(entry.module)
      && !Object.hasOwn(retirement, entry.module)) {
      throw new Error(`${label}: generated resume code imports ${entry.module}.${entry.name}`);
    }
  }
  const resume: Record<string, WebAssembly.ImportValue> = {
    [WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT]: new WebAssembly.Global({ value: "i32", mutable: true }, 0),
    [WPK_FORK_RESUME_GENERATED_LEAF_IMPORT]: leaf as WebAssembly.ImportValue,
    [WPK_FORK_RESUME_GENERATED_HOST_TAG_IMPORT]: hostExceptionTag(),
  };
  const imports: WebAssembly.Imports = {
    ...retirement,
    [WPK_FORK_RESUME_GENERATED_RESUME_MODULE]: resume,
  };
  programs.forEach((program, index) => {
    const name = programModuleName(index);
    imports[name] = programImports(program, module, name, label);
    resume[`${WPK_FORK_RESUME_GENERATED_CURSOR_IMPORT}.${index}`] = cursors.get(program)!;
  });
  const instance = instantiateResumeCode(memory, ptrWidth, module,
    () => new WebAssembly.Instance(module, imports));
  const entry = instance.exports[WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT];
  if (typeof entry !== "function") {
    throw new Error(`${label}: generated resume code exports no ${WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT}`);
  }
  return entry as () => unknown;
}

export interface ContinuationSitesOptions {
  readonly label: string;
  readonly code: ForkResumeCode | undefined;
  /** The process's main program and side modules. */
  readonly programs: ForkResumePrograms;
  readonly memory: ProcessMemorySource;
  readonly ptrWidth: 4 | 8;
  /** The import's arguments. */
  readonly activation: number;
  readonly sites: number;
  readonly count: number;
}

/**
 * The continuation sites import of `kandelo.continuation-resume.v3`, and of
 * its predecessors v2, v1 and `kandelo.fork-resume.v1`: put resume code for
 * `count` saved call sites of one module instance in new slots of the main
 * program's site table, and return the first. The module's resume map says
 * which kind of code it expects. The program keeps the slots, so it asks once
 * per site and instance; resuming then runs no host code.
 */
export function resolveContinuationSites(options: ContinuationSitesOptions): number {
  const { label, code } = options;
  const main = options.programs.get(0);
  if (!code || !main) {
    throw new Error(`${label}: continuation sites requested before the program started`);
  }
  const program = options.programs.get(options.activation >>> 0);
  if (!program) {
    throw new Error(`${label}: a fiber (guest-local continuation) resumed in a library that was closed`);
  }
  // Only the main program links the continuations, so it has the table.
  const table = main.instance.exports[FORK_RESUME_CONTINUATION_SITES_TABLE];
  if (!(table instanceof WebAssembly.Table)) {
    throw new Error(`${label}: on-demand program exports no ${FORK_RESUME_CONTINUATION_SITES_TABLE} table`);
  }
  const view = processDataView(options.memory);
  const address = options.sites >>> 0;
  const sites = Array.from({ length: options.count >>> 0 }, (_, index) => ({
    ordinal: view.getUint32(address + index * 8, true),
    call: view.getUint32(address + index * 8 + 4, true),
  }));
  const module = code.continuationSites(program, sites, label);
  const name = programModuleName(0);
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Checked code
  // also imports its channel.
  const retirement = retirementImports();
  for (const entry of wasmModuleImports(module)) {
    if (entry.module !== WPK_FORK_RESUME_GENERATED_RESUME_MODULE && entry.module !== name
      && !Object.hasOwn(retirement, entry.module)) {
      throw new Error(`${label}: generated resume code imports ${entry.module}.${entry.name}`);
    }
  }
  const base = table.grow(sites.length);
  const imports: WebAssembly.Imports = {
    ...retirement,
    [name]: programImports(program, module, name, label),
    [WPK_FORK_RESUME_GENERATED_RESUME_MODULE]: {
      [WPK_FORK_RESUME_GENERATED_BASE_IMPORT]: new WebAssembly.Global({ value: "i32" }, base),
      [WPK_FORK_RESUME_GENERATED_HOST_TAG_IMPORT]: hostExceptionTag(),
    },
  };
  // The module's element segment fills the new slots; creating the instance
  // again would fill the same slots.
  instantiateResumeCode(options.memory, options.ptrWidth, module, () => new WebAssembly.Instance(module, imports));
  return base;
}

/**
 * The tag generated code recognizes this host's own exceptions by, so that
 * one that ends a process does not first run the saved callers of a
 * guest-local continuation. In an engine without `WebAssembly.JSTag` it is a
 * tag nothing throws, and those callers do run.
 */
function hostExceptionTag(): WebAssembly.ImportValue {
  const tag = (WebAssembly as { JSTag?: WebAssembly.Tag }).JSTag
    ?? new WebAssembly.Tag({ parameters: ["externref"] });
  // TypeScript's `ImportValue` does not list tags.
  return tag as unknown as WebAssembly.ImportValue;
}

/** The module generated code imports program `index`'s entities from. */
function programModuleName(index: number): string {
  return `${WPK_FORK_RESUME_GENERATED_PROGRAM_MODULE}.${index}`;
}
