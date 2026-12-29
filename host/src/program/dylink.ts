import type { TrapImportFailure } from "./process-import-failure";
/**
 * A process's shared libraries in one Worker: this makes an instance of each,
 * at the place that the process has for it, and takes it away again.
 *
 * libc (libc/glue/dlopen.c) finds a library, decides what each of its imports is
 * bound to, runs its constructors and says when it goes. The kernel knows which
 * libraries a process has, and where (`process-libraries.ts`). Every Worker of
 * the process has instances and a function table of its own.
 *
 * WHY TypeScript: instances, import objects, tables, globals and tags belong to
 * the engine, and only JavaScript can make them. The names of the imports are
 * those of the WebAssembly tool conventions:
 * https://github.com/WebAssembly/tool-conventions/blob/main/DynamicLinking.md
 */

import { GroupProcessAddressSpace } from "./process-address-space";
import { compileGuestModule, retirementImports } from "./retirement-checks";
import { fillProcessBytes, processDataView, processMemoryByteLength, type ProcessMemorySource } from "./process-memory-views";
import {
  FORK_TABLES_MODULE,
  LOADER_FORK_STAND_IN,
  LOADER_PROGRAM_EXPORTS,
  RESERVED_MODULE_PREFIX,
  MEMORY_GROUP_GROWTH_IMPORT,
  MEMORY_GROUP_GROWTH_MODULE,
  MEMORY_GROUP_IMPORT,
  MEMORY_GROUP_MODULE,
} from "../generated/program-extensions";
import { LIBRARY_ROLES, type LibraryContract, type LibraryRole } from "./program-facts";
import { WPK_FORK_EXPORT_MODULE_BOOTSTRAP, WPK_FORK_EXPORT_MODULE_TABLE_BASELINE } from "../generated/abi";
import type { WasmFunctionImportType } from "../shared/constants";
import {
  FORK_UNWIND_TAG_IMPORT_MODULE,
  FORK_UNWIND_TAG_IMPORT_NAME,
  requireForkUnwindTag,
} from "./fork-unwind-transport";
import {
  libraryFacts, libraryImageOf, registerLibraryImageReflection, releaseLibraryFacts,
} from "./library-image";
import {
  libraryRefusal, registerLibraryReflection, withoutStart,
  type LibraryBinding, type LibraryFacts,
} from "./library-facts";
import { wasmModuleImports } from "./wasm-module-reflection";
import { instancesCanMissGrows, instantiateOnProcessMemory } from "./instance-memory-size";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";

// The SDK's stack guard shares the executable's Wasm globals and trampoline,
// just as a side module shares its stack pointer.
export const SIDE_STACK_GUARD_IMPORTS: ReadonlySet<string> = new Set([
  "__stack_limit",
  "__stack_base",
  "__stack_check_suspend",
  "__kandelo_stack_overflow",
]);

/** Where a process has a library. All Workers of the process have it there. */
export interface LibraryPlace {
  /** libc's record of it, and libc's number in that record (`loader_v3`). */
  readonly name: string;
  readonly recordGeneration: number;
  readonly memoryBase: number;
  /** The mapping that its memory is in, unless it has none. */
  readonly mapping?: LibraryMapping;
  readonly tableBase: number;
  /** The thread-local block of the thread that loaded it. */
  readonly tlsBase?: number;
}

export interface LibraryMapping {
  readonly address: number;
  readonly bytes: number;
}

export interface LoadedLibrary extends LibraryPlace {
  /** The kernel's number for it, once the kernel knows it. */
  number?: number;
  readonly instance: WebAssembly.Instance;
  readonly tableSize: number;
  /** The libraries that it needs or binds something of. */
  readonly dependencies: ReadonlySet<string>;
  /** Release its activation, once. */
  readonly release?: () => void;
}

/** A library that the process has and this Worker may lack. */
export interface KnownLibrary extends LibraryPlace {
  readonly number: number;
  readonly moduleBytes: Readonly<Uint8Array>;
}

export interface LibraryChanges {
  /** The numbers of all libraries of the process. */
  readonly numbers: ReadonlySet<number>;
  /** Those that are new since this Worker last looked, in the order in which the
   * process loaded them. */
  readonly libraries: readonly KnownLibrary[];
}

/** How a Worker takes over a library that the process already has. */
export interface CatchUpOptions {
  /** A `vfork` child runs on its parent's memory, and may write nothing there. */
  readonly memoryOwnership?: "copied" | "borrowed";
  /** Whose thread-local block the instance uses. `"inherit"`, for a fork child:
   * that of the list, since the child's memory has a copy of it. `"fresh"`: a new
   * one, for a thread. */
  readonly threadLocalStorage?: "inherit" | "fresh";
}

export interface GroupedSideModuleBinding {
  readonly memory: WebAssembly.Memory;
  readonly root: number;
  readonly scratch: number;
  readonly replica: number;
  /** Production omits this and reads the installed content-addressed variant. */
  readonly resolveVariant?: (name: string, ordinaryBytes: Uint8Array) => Uint8Array;
}

interface ResolvedGroupedSideModule extends GroupedSideModuleBinding {
  readonly growPrivate: (delta: number) => number;
  readonly resolveVariant: (name: string, ordinaryBytes: Uint8Array) => Uint8Array;
}

/** Variant bytes `resolveVariant` returned in this realm: the loader's own
 *  later steps see them again and must pass them through. */
const resolvedGroupedVariants = new WeakSet<Uint8Array>();

const factsOfBytes = new WeakMap<Uint8Array, LibraryFacts>();

/** Keep what a reader said of these bytes for the loader, until it has loaded
 * them. */
export function rememberLibraryFacts(bytes: Uint8Array, facts: LibraryFacts): void {
  factsOfBytes.set(bytes, facts);
}

/** What the library in these bytes says of itself. Throws for any other file. */
function factsOf(bytes: Uint8Array, options: LibraryOptions): LibraryFacts {
  const image = libraryImageOf(bytes);
  if (image) return libraryFacts(image);
  let facts = factsOfBytes.get(bytes);
  if (!facts) factsOfBytes.set(bytes, facts = options.readLibrary(bytes));
  return facts;
}

/** The facts before anything is loaded, with the library's name in the error. */
function describe(name: string, bytes: Uint8Array, options: LibraryOptions): LibraryFacts {
  try {
    return factsOf(bytes, options);
  } catch (error) {
    throw new Error(`${name}: ${error instanceof Error ? error.message : String(error)}`, { cause: error });
  }
}

function groupedSideModuleBytes(
  name: string,
  wasmBytes: Uint8Array,
  options: LibraryOptions,
  replay: boolean,
): Uint8Array {
  if (!(options.memory instanceof GroupProcessAddressSpace)) return wasmBytes;
  const binding = requireGroupedSideModuleBinding(options, name);
  // The kernel worker had the kernel admit a shared image's translation.
  if (resolvedGroupedVariants.has(wasmBytes) || libraryImageOf(wasmBytes)) return wasmBytes;
  // The process-owned loader names a mapping by its guest record; the
  // library's path is what an error should name.
  const path = options.path(name);
  // A memory-group process runs only translated code. The variant is the
  // one the kernel admitted as the translation of the exact bytes dlopen
  // read (resolveVariant; runtime_core::side_module_variant); a library
  // without one fails here, before the loader allocates anything. Bytes
  // that already declare grouped memory pass only when the loader replays
  // the process's own archived libraries: a fork child, and a thread's
  // Worker materializing the libraries another thread loaded. The archive
  // is host-held state that holds the variant the kernel admitted at the
  // original dlopen. A fresh dlopen of such bytes names no library the
  // kernel could check them against.
  if (factsOf(wasmBytes, options).grouped) {
    if (replay) {
      resolvedGroupedVariants.add(wasmBytes);
      return wasmBytes;
    }
    throw new Error(
      `grouped dlopen refuses a module that is already translated; dlopen the library: ${path}`,
    );
  }
  const variant = binding.resolveVariant(path, wasmBytes);
  if (!factsOf(variant, options).grouped) {
    throw new Error(`${path}: grouped side module is missing its memory declaration`);
  }
  resolvedGroupedVariants.add(variant);
  return variant;
}

function bindGroupedSideModule(
  name: string,
  instance: WebAssembly.Instance,
  binding: ResolvedGroupedSideModule,
  replay: boolean,
): void {
  const root = instance.exports.__vm_root;
  const scratch = instance.exports.__vm_scratch;
  const replica = instance.exports.__vm_replica;
  const sideInit = instance.exports.__vm_side_initialize;
  if (
    !(root instanceof WebAssembly.Global) || typeof root.value !== "number"
    || !(scratch instanceof WebAssembly.Global) || typeof scratch.value !== "number"
    || !(replica instanceof WebAssembly.Global) || typeof replica.value !== "number"
    || typeof sideInit !== "function"
  ) {
    throw new Error(`${name}: grouped side module is missing its replica binding`);
  }
  root.value = binding.root;
  scratch.value = binding.scratch;
  replica.value = binding.replica;
  // Replay already holds the parent's initialized bytes. Calling the original
  // start again would rewrite passive data and TLS over that snapshot.
  if (!replay) (sideInit as () => void)();
}

type WasmAddress = number | bigint;

interface AddressedTable {
  readonly length: WasmAddress;
  grow(delta: WasmAddress): WasmAddress;
  get(index: WasmAddress): Function | null;
  set(index: WasmAddress, value: Function | null): void;
}

function wasmAddress(value: number, ptrWidth: 4 | 8, context: string): WasmAddress {
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new RangeError(`${context}: address is not an exact non-negative integer`);
  }
  return ptrWidth === 8 ? BigInt(value) : value;
}

function tableAddress(
  table: WebAssembly.Table,
  value: number,
  context: string,
): WasmAddress {
  const rawLength = (table as unknown as AddressedTable).length;
  const tableWidth = typeof rawLength === "bigint" ? 8 : 4;
  return wasmAddress(value, tableWidth, context);
}

export function tableLength(table: WebAssembly.Table): number {
  const rawLength = (table as unknown as AddressedTable).length;
  const length = Number(rawLength);
  if (!Number.isSafeInteger(length)) {
    throw new RangeError("dynamic-linker table length exceeds JavaScript's exact integer range");
  }
  return length;
}

/**
 * Grow the process table by `delta` null entries.
 *
 * WHY report the old end: a fork child's table starts shorter than the
 * parent's. The child grows it when it restores the page that spans the old
 * end, so each growth has to mark that page as changed, as growth by Wasm
 * code does. Without it the child writes a later page past its table's end.
 */
function growTable(
  { table, onTableMutation }: Pick<LibraryOptions, "table" | "onTableMutation">,
  delta: number,
): void {
  const end = tableLength(table);
  const addressed = table as unknown as AddressedTable;
  addressed.grow(tableAddress(table, delta, "dynamic-linker table growth"));
  if (delta > 0) onTableMutation?.(table, end, 1);
}

export function getTableEntry(
  table: WebAssembly.Table,
  index: number,
): Function | null {
  return (table as unknown as AddressedTable).get(
    tableAddress(table, index, "dynamic-linker table index"),
  );
}

function setTableEntry(
  table: WebAssembly.Table,
  index: number,
  value: Function | null,
): void {
  (table as unknown as AddressedTable).set(
    tableAddress(table, index, "dynamic-linker table index"),
    value,
  );
}

export interface DylinkForkActivationRequest {
  readonly name: string;
  /** The path to name the module by in a message for the user. */
  readonly displayName: string;
  readonly module: WebAssembly.Module;
  readonly moduleBytes: Uint8Array;
  readonly savedFrames: LibraryFacts["savedFrames"];
  /** The library's number for `fork`, in every Worker of the process. */
  readonly activationId: number;
  /** The process has the library already, and only this Worker lacks it. */
  readonly known: boolean;
}

/**
 * One pre-instantiation reservation from the process activation coordinator.
 *
 * `env` owns every fork/frame/module/reference/exception/GC import, including
 * `fork` itself. The loader only binds those values; it does not keep a
 * module-local continuation or infer which activation is currently active.
 */
export interface PreparedDylinkForkActivation {
  readonly activationId: number;
  readonly env: Readonly<Record<string, WebAssembly.ImportValue>>;
  /**
   * This activation's imports of the owner's `activationExtensions`, merged
   * over the loader's program extension imports.
   */
  readonly extensionImports?: WebAssembly.Imports;
  /**
   * Whether `fork` then restores the function table from what the parent saved.
   * Later libraries bind this one's functions through its table slots before
   * that, so the loader fills them first.
   */
  readonly restoresTable: boolean;
  /**
   * Wrap the loader's final lazy import object immediately before
   * instantiation. Imported-global/table ownership observes the engine's exact
   * property reads, including duplicate `(module, name)` declarations. Each
   * result serves one instantiation; when the loader has to create the
   * instance again (program/instance-memory-size.ts), it wraps the imports again,
   * which abandons what the earlier result observed.
   */
  wrapImports(imports: WebAssembly.Imports): WebAssembly.Imports;
  register(instance: WebAssembly.Instance): void;
  unregister(): void;
}

export interface DylinkForkActivationOwner {
  /**
   * What the program does with the fork instrumentation of a library
   * (`crates/wasm-artifact/src/loading.rs`), and not `none`. In a `nonForking`
   * program, `env.fork` is the program's `LOADER_FORK_STAND_IN`, which fails
   * with `ENOSYS`.
   */
  readonly role: LibraryRole;
  /**
   * Whether the main program suspends guest-local continuations
   * (`suspendsContinuations`), so a side module's functions can be on the
   * stack of one that suspends.
   */
  readonly suspendsContinuations?: boolean;
  /**
   * Required program extensions the owner serves to every activation, such
   * as `kandelo.fork-tables.v1`. Merged into the loader's extension imports.
   */
  readonly programExtensionImports?: WebAssembly.Imports;
  /**
   * Program extensions the owner serves each activation its own imports of,
   * through `PreparedDylinkForkActivation.extensionImports`, such as
   * `kandelo.fork-resume.v1`, whose frame storage is per activation.
   */
  readonly activationExtensions?: readonly string[];
  prepare(request: DylinkForkActivationRequest): PreparedDylinkForkActivation;
}

export interface GuestLocalFunctionBinding {
  readonly exportName: string;
  readonly address: number;
}

export interface GuestModuleBindings {
  /** Function bindings by import module, then name: `env`, and
   * each provided module such as N-API's `napi`. */
  readonly functions: ReadonlyMap<string, ReadonlyMap<string, Function>>;
  readonly localFunctions: ReadonlyMap<string, ReadonlyMap<string, GuestLocalFunctionBinding>>;
  readonly globals: ReadonlyMap<string, { address: number; relative: boolean }>;
  /** The libraries that it binds functions or data of. */
  readonly providers: ReadonlySet<string>;
}

export interface LibraryOptions {
  onImportFailure?: TrapImportFailure;
  programExtensionImports?: WebAssembly.Imports;
  /** The names of the libraries that a library needs, of which it says itself
   * that there are `count`. All are loaded. */
  dependencies: (name: string, count: number) => string[];
  /** The path to name it by in an error. */
  path: (name: string) => string;
  /** Read a library that is no `LibraryImage`. Throws for any other file. */
  readLibrary: (bytes: Uint8Array) => LibraryFacts;
  /** What libc bound its imports to. `known`: another thread loaded it, or the
   * parent of this process. */
  bindings: (
    name: string, rows: readonly LibraryBinding[], known: boolean, weakImports: ReadonlySet<string>,
  ) => GuestModuleBindings;
  /** The program's memory. In a memory group, a library's translated variant is
   * loaded, through `groupedSideModule`. */
  memory: ProcessMemorySource;
  groupedSideModule?: ResolvedGroupedSideModule;
  /** The function table of the program in this Worker. */
  table: WebAssembly.Table;
  stackPointer: WebAssembly.Global;
  /** The program's exports: its stack guard, and its stand-in for `fork`. */
  programExports: WebAssembly.Exports;
  /** Map memory in the process. `address` is a multiple of `align` in it. */
  map: (bytes: number, align: number) => { address: number; mapping: LibraryMapping };
  unmap: (mapping: LibraryMapping) => void;
  /** Where libc's list of the calling thread's blocks starts (`addThreadBlock`).
   * 0 in a `vfork` child, which has only its parent's. */
  threadBlocks: () => number;
  /** The tags of the process, which the program and all its libraries share. */
  longjmpTag?: WebAssembly.Tag;
  cppExceptionTag?: WebAssembly.Tag;
  forkUnwindTag?: WebAssembly.Tag;
  ptrWidth: 4 | 8;
  /** Who has the fork state of every library of the process. */
  forkActivationOwner?: DylinkForkActivationOwner;
  /** Why there is none, for an error. */
  forkActivationOwnerUnavailableReason?: string;
  /** Slots of the function table changed that no code of the program wrote. */
  onTableMutation?: (table: WebAssembly.Table, firstIndex: number, length: number) => void;
  /**
   * Route the exact final function import through the process Worker owner.
   * This runs at Proxy property resolution so duplicate declarations and
   * activation-owned exception identities are not collapsed eagerly.
   *
   * A function that the program or another library defines is not routed.
   * WHY: routing puts a JavaScript function in the way, to handle what host
   * code can throw. Libraries call each other all the time, a GTK program
   * binds about 8,000 such imports, and every thread of it binds them again.
   * The host functions which that code calls were routed when its own module
   * was instantiated. All imports of a library are routed after all if one of
   * them has another type than its definition; see `create` below.
   */
  routeFunctionImport?: (
    imported: WasmFunctionImportType,
    localImplementation: CallableFunction,
  ) => CallableFunction;
  /**
   * The main program's contract with its libraries
   * (`crates/wasm-artifact/src/loading.rs`). Checked for each library, before
   * any of its code can run.
   */
  libraryContract?: LibraryContract | null;
}

let funcrefProbe: WebAssembly.Table | undefined;

/**
 * Whether `value` is a function of a Wasm instance, which another instance
 * calls without entering JavaScript.
 *
 * WHY a table: the JavaScript API has no direct question for it, but a
 * funcref table takes these functions and refuses every other.
 */
function isWasmFunction(value: unknown): value is Function {
  if (typeof value !== "function") return false;
  funcrefProbe ??= new WebAssembly.Table({ element: "anyfunc", initial: 1 });
  try {
    funcrefProbe.set(0, value as never);
  } catch {
    return false;
  }
  funcrefProbe.set(0, null);
  return true;
}

type TagConstructor = new (
  descriptor: { parameters: Array<"i32" | "i64"> },
) => WebAssembly.Tag;

function tagConstructor(): TagConstructor | undefined {
  return (WebAssembly as typeof WebAssembly & { Tag?: TagConstructor }).Tag;
}

/** Create the exception tag used by one process and all of its side modules. */
export function createLongjmpTag(ptrWidth: 4 | 8): WebAssembly.Tag | undefined {
  if (ptrWidth !== 4 && ptrWidth !== 8) {
    throw new TypeError(`invalid process pointer width ${String(ptrWidth)}`);
  }
  const Tag = tagConstructor();
  return Tag
    ? new Tag({ parameters: [ptrWidth === 8 ? "i64" : "i32"] })
    : undefined;
}

/** Create the process-owned C++ exception tag for the target pointer width. */
export function createCppExceptionTag(ptrWidth: 4 | 8): WebAssembly.Tag | undefined {
  if (ptrWidth !== 4 && ptrWidth !== 8) {
    throw new TypeError(`invalid process pointer width ${String(ptrWidth)}`);
  }
  const Tag = tagConstructor();
  return Tag
    ? new Tag({ parameters: [ptrWidth === 8 ? "i64" : "i32"] })
    : undefined;
}

/** Reject lookalike values before handing an exception-tag import to Wasm. */
export function requireLongjmpTag(value: unknown, context: string): WebAssembly.Tag {
  const Tag = tagConstructor();
  if (!Tag) {
    throw new Error(`${context}: this WebAssembly runtime does not support exception tags`);
  }
  if (!(value instanceof Tag)) {
    throw new TypeError(`${context}: __c_longjmp must be an actual WebAssembly.Tag`);
  }
  return value;
}

/** Reject lookalike values before handing the C++ tag import to Wasm. */
export function requireCppExceptionTag(value: unknown, context: string): WebAssembly.Tag {
  const Tag = tagConstructor();
  if (!Tag) {
    throw new Error(`${context}: this WebAssembly runtime does not support exception tags`);
  }
  if (!(value instanceof Tag)) {
    throw new TypeError(`${context}: __cpp_exception must be an actual WebAssembly.Tag`);
  }
  return value;
}

/** A grouped process loads side modules only through its replica binding,
 * which the process Worker supplies. Without one nothing is allocated. */
function requireGroupedSideModuleBinding(
  options: LibraryOptions,
  name: string,
): ResolvedGroupedSideModule {
  if (options.groupedSideModule === undefined) {
    throw new Error(`${name}: this grouped loader has no side-module binding`);
  }
  return options.groupedSideModule;
}

/** Keep metadata/main-symbol operations available without handing a physical
 * group backing to a side module that lacks the grouped binding. */
function requireNativeDylinkMemory(options: LibraryOptions, name: string): ProcessMemorySource {
  if (options.memory instanceof GroupProcessAddressSpace) requireGroupedSideModuleBinding(options, name);
  return options.memory;
}

function forkActivationUnavailableMessage(
  name: string,
  options: LibraryOptions,
): string {
  return `${name}: fork activation cannot be coordinated: ` +
    (options.forkActivationOwnerUnavailableReason
      ?? "a library that can fork requires a process activation owner");
}

/*
 * Functions that live as long as a library. WHY they are created here and not
 * in `loadLibrary`: a closure keeps the variables of the
 * function it is created in. For LLVM's libraries, that function's import and
 * export lists are hundreds of megabytes in every thread of a program. A
 * bundler that moves a function into its only caller undoes this, so the app's
 * build does not (`terserOptions` in apps/browser-demos/vite.config.ts).
 */

/** Release a prepared activation the first time it is called. */
function releaseOnce(activation: PreparedDylinkForkActivation): () => void {
  let released = false;
  return () => {
    if (released) return;
    // WHY: registration may have partially succeeded before throwing. The
    // owner's teardown is the only authority that can release the activation
    // ID, resume catalog, typed roots, and continuation binding atomically.
    released = true;
    activation.unregister();
  };
}

/** A library whose imports are bound before its instance exists. */
interface SelfInstance {
  readonly name: string;
  readonly onImportFailure: LibraryOptions["onImportFailure"];
  instance?: WebAssembly.Instance;
}

/**
 * A function a library imports and exports itself. An interposable definition
 * may satisfy an import on its own instance, but the engine requires a
 * callable during instantiation, before exports exist.
 */
function selfFunction(self: SelfInstance, exportName: string) {
  return (...args: unknown[]): unknown => {
    const fn = self.instance?.exports[exportName];
    if (typeof fn !== "function") {
      const error = new Error(`${self.name}: self import env.${exportName} is unavailable`);
      if (self.onImportFailure) return self.onImportFailure(error);
      throw error;
    }
    return fn(...args);
  };
}

/** Call whatever function the table slot holds at the time. */
function tableSlotFunction(table: WebAssembly.Table, index: number) {
  return (...args: unknown[]): unknown => getTableEntry(table, index)!(...args);
}

/** A library to load: the place of one that the process has, or only its name. */
type Wanted = Pick<LibraryPlace, "name" | "recordGeneration"> & {
  readonly place?: LibraryPlace;
  /** Compiled from exactly these bytes. */
  readonly compiled?: WebAssembly.Module;
};

/**
 * Make this Worker's instance of a library.
 *
 * Without a `place` the library is new in the process: this finds it one, fills
 * its memory and relocates it. All that a failure leaves is a gap in the
 * function table, which cannot shrink.
 */
function loadLibrary(
  { name, recordGeneration, place, compiled }: Wanted,
  wasmBytes: Uint8Array,
  options: LibraryOptions,
  { memoryOwnership, threadLocalStorage }: CatchUpOptions,
): { library: LoadedLibrary; bytes: Uint8Array } {
  wasmBytes = groupedSideModuleBytes(name, wasmBytes, options, place !== undefined);
  const memory = requireNativeDylinkMemory(options, name);
  const groupedBinding = memory instanceof GroupProcessAddressSpace ? options.groupedSideModule : undefined;
  const { ptrWidth, table, libraryContract: contract, forkActivationOwner: owner } = options;
  const pointerType = ptrWidth === 8 ? "i64" : "i32";
  const image = libraryImageOf(wasmBytes);
  const facts = describe(name, wasmBytes, options);
  const { metadata, functionImports, definedFunctionExports, instrumented } = facts;
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Compile with checks
  // here and wherever this file calls `compileGuestModule`.
  const sourceModule = image?.module ?? compiled ?? compileGuestModule(wasmBytes as Uint8Array<ArrayBuffer>, name);
  // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
  // cannot reflect a module with an anyref table; answer from its bytes.
  if (image) registerLibraryImageReflection(image);
  else registerLibraryReflection(sourceModule, facts);
  const borrowsMemory = memoryOwnership === "borrowed";
  if (borrowsMemory) {
    if (!(memory instanceof GroupProcessAddressSpace) && !(memory.buffer instanceof SharedArrayBuffer)) {
      throw new Error(`${name}: borrowed replay requires Shared Memory`);
    }
    // An active data segment writes the borrowed memory while the engine makes
    // the instance, before anything here can recover from it.
    if (facts.activeSegment !== null) {
      throw new Error(
        `${name}: borrowed replay requires passive data segments; segment ${facts.activeSegment} is not`,
      );
    }
    // So does a start function. The process already has the memory that
    // wasm-ld's `__wasm_init_memory` made, so that one is left out. Any other
    // is refused, because its effects are not known.
    if (facts.start && !facts.start.initializesMemory) {
      throw new Error(
        `${name}: borrowed replay cannot suppress unrecognized start function `
        + `${facts.start.function}; expected exported __wasm_init_memory`,
      );
    }
  }
  const borrowsStart = borrowsMemory && facts.start !== null;
  const module = borrowsStart ? compileGuestModule(withoutStart(wasmBytes, facts.start!), name) : sourceModule;
  // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] As above.
  if (borrowsStart) registerLibraryReflection(module, facts);
  const moduleImports = wasmModuleImports(module);
  const needed = options.dependencies(name, metadata.neededDynlibs.length);
  const bindings = options.bindings(name, facts.bindings, place !== undefined, metadata.weakImports);
  if (contract?.all) throw new Error(`${name}: ${contract.all}`);
  const refused = contract && moduleImports.find((entry) =>
    ((entry.module === "env" && entry.kind === "function") || entry.module === "GOT.func")
      && contract.names.includes(entry.name));
  if (refused) {
    throw new Error(`${name}: refused by the main program's fork contract: it imports ${refused.name}, ${contract.because}`);
  }
  const supportedExtensions = new Set([
    ...Object.keys(options.programExtensionImports ?? {}),
    ...owner?.activationExtensions ?? [],
  ]);
  // The translated library imports the caller's physical memory. Those modules
  // are not process-extension host functions, so they are absent from
  // programExtensionImports and would otherwise be refused as unknown.
  if (groupedBinding) {
    supportedExtensions.add(MEMORY_GROUP_MODULE);
    supportedExtensions.add(MEMORY_GROUP_GROWTH_MODULE);
  }
  // The activation owner serves the fork-tables namespace. Without an owner
  // the namespace is absent, so name the reason there is no owner instead of
  // calling the fork-instrumented module's imports unsupported.
  if (!owner && !supportedExtensions.has(FORK_TABLES_MODULE)
      && moduleImports.some((entry) => entry.module === FORK_TABLES_MODULE)) {
    throw new Error(forkActivationUnavailableMessage(name, options));
  }
  // Rust judges how a library uses an extension. What this process has of them
  // is known only here.
  const extensionFailures = new Set([
    ...moduleImports
      .filter((entry) => entry.module.startsWith(RESERVED_MODULE_PREFIX) && !supportedExtensions.has(entry.module))
      .map((entry) => `unsupported required program extension ${entry.module}.${entry.name}`),
    ...facts.extensionFailures,
  ]);
  if (extensionFailures.size) throw new Error(`${name}: ${[...extensionFailures].join("; ")}`);
  const refusal = libraryRefusal(facts, owner?.role ?? LIBRARY_ROLES.none, owner?.suspendsContinuations === true);
  if (refusal) throw new Error(`${name}: ${refusal}`);
  if (instrumented && !owner) throw new Error(forkActivationUnavailableMessage(name, options));

  const functionImportsByName = new Map<string, WasmFunctionImportType[]>();
  for (const imported of functionImports) {
    const key = `${imported.module.length}:${imported.module}${imported.name}`;
    const entries = functionImportsByName.get(key);
    if (entries) entries.push(imported);
    else functionImportsByName.set(key, [imported]);
  }
  const functionImportReads = new Map<string, number>();
  // The coordinator has no part in a fork that only fails.
  const forkStandIn = owner?.role === LIBRARY_ROLES.nonForking
    ? options.programExports[LOADER_FORK_STAND_IN] : undefined;
  const importsTag = (importModule: string, importName: string): boolean => moduleImports.some((entry) =>
    entry.module === importModule && entry.name === importName && (entry.kind as string) === "tag");
  const longjmpTag = importsTag("env", "__c_longjmp") ? requireLongjmpTag(options.longjmpTag, name) : undefined;
  const cppExceptionTag = importsTag("env", "__cpp_exception")
    ? requireCppExceptionTag(options.cppExceptionTag, name) : undefined;
  const unwindTag = !instrumented && importsTag(FORK_UNWIND_TAG_IMPORT_MODULE, FORK_UNWIND_TAG_IMPORT_NAME)
    ? requireForkUnwindTag(options.forkUnwindTag, name) : undefined;

  const tableBefore = tableLength(table);
  let activation: PreparedDylinkForkActivation | undefined;
  let release: (() => void) | undefined;
  let mapping = place?.mapping;
  let threadBlock: number | undefined;
  try {
    if (instrumented) {
      activation = owner!.prepare({
        name,
        displayName: options.path(name),
        module,
        moduleBytes: wasmBytes,
        savedFrames: facts.savedFrames,
        activationId: recordGeneration,
        known: place !== undefined,
      });
      release = releaseOnce(activation);
    }

    // The data of a library that the process has is already there, with the
    // addresses that this library's place gave it.
    let memoryBase = place?.memoryBase ?? 0;
    if (!place && metadata.memorySize > 0) {
      ({ address: memoryBase, mapping } = options.map(metadata.memorySize, 1 << metadata.memoryAlign));
      fillProcessBytes(memory, memoryBase, metadata.memorySize, 0);
    }
    if (memoryBase + metadata.memorySize > processMemoryByteLength(memory)) {
      throw new Error(`${name}: its memory at 0x${memoryBase.toString(16)} is outside of the program's`);
    }

    // A thread that missed libraries, or failed loads, has a shorter table.
    const tableBase = place?.tableBase ?? tableBefore;
    if (tableBase < tableBefore) {
      throw new Error(`${name}: this thread's function table has ${tableBefore} slots, more than the library's place ${tableBase}`);
    }
    growTable(options, tableBase + metadata.tableSize - tableBefore);

    const memoryBaseGlobal = new WebAssembly.Global(
      { value: pointerType, mutable: false }, wasmAddress(memoryBase, ptrWidth, `${name}: memory base`));
    const tableBaseGlobal = new WebAssembly.Global(
      { value: typeof (table as unknown as AddressedTable).length === "bigint" ? "i64" : "i32", mutable: false },
      tableAddress(table, tableBase, `${name}: table base`));

    // One cell for each symbol whose address the library reads: an address in
    // memory, or the table slot of a function. Imports of the same one share it.
    const cells = new Map<string, WebAssembly.Global>();
    const addressCell = (symbol: string, kind: "mem" | "func"): WebAssembly.Global => {
      const key = `${kind}:${symbol}`;
      let cell = cells.get(key);
      if (cell) return cell;
      // LLD's synthetic DSO identity is the start of the side image.
      const binding = key === "mem:__dso_handle" ? { address: 0, relative: true } : bindings.globals.get(key);
      if (!binding) throw new Error(`${name}: missing planned GOT.${kind} binding for ${symbol}`);
      const base = binding.relative ? kind === "mem" ? memoryBase : tableBase : 0;
      cell = new WebAssembly.Global({ value: pointerType, mutable: true },
        wasmAddress(base + binding.address, ptrWidth, `${name}: GOT.${kind}.${symbol}`));
      cells.set(key, cell);
      return cell;
    };

    const self: SelfInstance = { name, onImportFailure: options.onImportFailure };
    const localFunctions = new Map<string, Map<string, Function>>();
    for (const [importModule, functions] of bindings.localFunctions) {
      const local = new Map<string, Function>();
      localFunctions.set(importModule, local);
      for (const [importName, { address, exportName }] of functions) {
        if (address >= metadata.tableSize) {
          throw new Error(`${name}: invalid local definition for ${importModule}.${importName}`);
        }
        // A table-bound module offers the definition in its canonical slot,
        // not as a Wasm export.
        local.set(importName, definedFunctionExports.has(exportName)
          ? selfFunction(self, exportName) : tableSlotFunction(table, tableBase + address));
      }
    }
    const boundFunction = (importModule: string, importName: string): Function | undefined =>
      bindings.functions.get(importModule)?.get(importName) ?? localFunctions.get(importModule)?.get(importName);
    let bindsDirectly = true;
    const routeFunctionImport = (
      importModule: string,
      importName: string,
      value: WebAssembly.ImportValue | WebAssembly.Tag | undefined,
    ): WebAssembly.ImportValue | WebAssembly.Tag | undefined => {
      if (typeof value !== "function" || !options.routeFunctionImport) return value;
      const key = `${importModule.length}:${importModule}${importName}`;
      const entries = functionImportsByName.get(key);
      if (!entries) return value;
      const read = functionImportReads.get(key) ?? 0;
      functionImportReads.set(key, read + 1);
      return options.routeFunctionImport(entries[Math.min(read, entries.length - 1)]!, value);
    };
    const bound = (importModule: string, importName: string): WebAssembly.ImportValue | undefined => {
      const value = boundFunction(importModule, importName);
      return bindsDirectly && isWasmFunction(value)
        ? value : routeFunctionImport(importModule, importName, value) as WebAssembly.ImportValue;
    };

    /** What the loader itself supplies of `env`, or undefined. */
    const supplied = (symbol: string): WebAssembly.ImportValue | WebAssembly.Tag | undefined => {
      switch (symbol) {
        case "memory": return memory instanceof WebAssembly.Memory ? memory : undefined;
        case "__indirect_function_table": return table;
        case "__memory_base": return memoryBaseGlobal;
        case "__table_base": return tableBaseGlobal;
        case "__stack_pointer": return options.stackPointer;
        case "__c_longjmp": return longjmpTag;
        case "__cpp_exception": return cppExceptionTag;
        // WHY: Clang calls a `__funcref` pointer through a one-slot
        // scratch table. wasm-ld imports that weak table and also defines
        // it, and the module uses its own. wasm-opt removes the unused
        // import, but the SDK does not run it on a library linked with
        // -Bsymbolic.
        case "__funcref_call_table": return new WebAssembly.Table({ initial: 1, element: "anyfunc" });
        // One owner has the process's fork state. An unwind exception of an
        // instrumented library is that owner's.
        case FORK_UNWIND_TAG_IMPORT_NAME: return activation ? activation.env[symbol] : unwindTag;
      }
      if (symbol === "fork" && forkStandIn !== undefined) return forkStandIn;
      if (activation && Object.hasOwn(activation.env, symbol)) return activation.env[symbol];
      // The shadow-stack guard is always the program's own, from this thread's
      // instance and so with its own stack window, never a binding row (the
      // program's symbol index leaves `__kandelo_` names out) or another
      // library's definition.
      if (SIDE_STACK_GUARD_IMPORTS.has(symbol) || (LOADER_PROGRAM_EXPORTS as readonly string[]).includes(symbol)) {
        return options.programExports[symbol];
      }
      return undefined;
    };
    const isActivationFunction = (symbol: string): boolean =>
      instrumented && (symbol === "fork" || symbol.startsWith("__wpk_fork_"));

    // The engine reads each import once, in the order of its declaration.
    const imports: WebAssembly.Imports = {
      ...options.programExtensionImports,
      ...activation?.extensionImports,
      // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
      ...retirementImports(),
      env: new Proxy({} as Record<string, WebAssembly.ImportValue>, {
        get(_target, symbol: string) {
          const value = supplied(symbol);
          if (value !== undefined) return routeFunctionImport("env", symbol, value);
          // A function of the fork runtime that the owner lacks fails here, and
          // is not looked for in the program.
          return isActivationFunction(symbol) ? undefined : bound("env", symbol);
        },
        has(_target, symbol: string) {
          return supplied(symbol) !== undefined
            || (!isActivationFunction(symbol) && boundFunction("env", symbol) !== undefined);
        },
      }),
      "GOT.mem": new Proxy({}, { get: (_target, symbol: string) => addressCell(symbol, "mem") }),
      "GOT.func": new Proxy({}, { get: (_target, symbol: string) => addressCell(symbol, "func") }),
    };
    // Modules that a library provides (N-API's `napi`, ...). They are never
    // `env`, `GOT.*` or a `kandelo.` extension (loader_v3::is_provided_module),
    // so none replaces an entry above.
    for (const importModule of new Set([...bindings.functions.keys(), ...localFunctions.keys()])) {
      if (importModule === "env") continue;
      imports[importModule] = new Proxy({} as Record<string, WebAssembly.ImportValue>, {
        get: (_target, symbol: string) => bound(importModule, symbol),
        has: (_target, symbol: string) => boundFunction(importModule, symbol) !== undefined,
      });
    }
    if (groupedBinding) {
      imports[MEMORY_GROUP_MODULE] = { [MEMORY_GROUP_IMPORT]: groupedBinding.memory };
      imports[MEMORY_GROUP_GROWTH_MODULE] = {
        [MEMORY_GROUP_GROWTH_IMPORT]: (delta: number) => groupedBinding.growPrivate(delta),
      };
    }

    // Imported global/table identity is observable only while WebAssembly
    // lazily resolves this exact proxy graph. Give the process owner one
    // synchronous wrapper boundary; eager enumeration would collapse duplicate
    // `(module, name)` declarations and capture the wrong provider.
    const link = (created: WebAssembly.Module): WebAssembly.Instance => {
      // Duplicate import declarations are told apart by the order they are read in.
      functionImportReads.clear();
      return new WebAssembly.Instance(created, activation ? activation.wrapImports(imports) : imports);
    };
    const create = (created: WebAssembly.Module): WebAssembly.Instance => {
      try {
        return link(created);
      } catch (error) {
        // WHY: an engine binds a Wasm function only to an import of exactly
        // its type. C code built with another prototype of the function, such
        // as `int f(int)` for a `void f(int)`, commonly works on other
        // systems. A JavaScript function converts between the types, so route
        // every import. A refused instance has run nothing and changed no
        // memory or table. Any other link error only occurs again.
        if (!bindsDirectly || !options.routeFunctionImport || !(error instanceof WebAssembly.LinkError)) throw error;
        bindsDirectly = false;
        return link(created);
      }
    };
    const instantiate = (): WebAssembly.Instance => {
      // A group's memory has its whole extent from the start on affected engines.
      if (!(memory instanceof WebAssembly.Memory)) return create(module);
      // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
      // The process's other threads may grow its memory meanwhile, and the
      // instance is then created again. That fills the module's own table
      // slots again, now from the instance that is kept, and only that one
      // runs the start function. Fork instrumentation and a borrowed replay
      // leave no start section.
      const deferred = instancesCanMissGrows && !borrowsStart ? facts.start : null;
      const repeatable = deferred ? compileGuestModule(withoutStart(wasmBytes, deferred), name) : module;
      const created = instantiateOnProcessMemory(memory, ptrWidth, () => create(repeatable));
      if (deferred) {
        noteProcessMemoryInstance(created);
        (created.exports[deferred.deferred] as () => void)();
      }
      return created;
    };
    const instance = instantiate();
    self.instance = instance;
    if (groupedBinding) bindGroupedSideModule(name, instance, groupedBinding, place !== undefined);
    noteProcessMemoryInstance(instance);
    activation?.register(instance);
    const run = (exportName: string): void => {
      const entry = instance.exports[exportName];
      if (typeof entry === "function") (entry as () => void)();
    };
    if (activation?.restoresTable) run(WPK_FORK_EXPORT_MODULE_TABLE_BASELINE);
    // No program code runs in these two functions, so nothing in them can fork,
    // start a thread or open a library. WHY only for a new library: the memory
    // of a known one has what they wrote, and what the program wrote since.
    if (!place) {
      if (activation) {
        if (typeof instance.exports[WPK_FORK_EXPORT_MODULE_BOOTSTRAP] !== "function") {
          throw new Error(`${name}: fork activation is missing its module bootstrap`);
        }
        run(WPK_FORK_EXPORT_MODULE_BOOTSTRAP);
      }
      for (const [importModule, functions] of bindings.localFunctions) {
        for (const [importName, { address, exportName }] of functions) {
          if (definedFunctionExports.has(exportName)
              && getTableEntry(table, tableBase + address) !== instance.exports[exportName]) {
            throw new Error(`${name}: wrong table slot for local definition of ${importModule}.${importName}`);
          }
        }
      }
    }
    const block = threadLocalBlock(instance, name, options, {
      exported: metadata.tlsExports.size > 0,
      place, fresh: threadLocalStorage === "fresh",
      within: { address: memoryBase, bytes: metadata.memorySize },
      mapped: (address) => { threadBlock = address; },
    });
    if (!place) run("__wasm_apply_data_relocs");
    if (image) releaseLibraryFacts(image);
    else factsOfBytes.delete(wasmBytes);
    const library: LoadedLibrary = {
      name, recordGeneration, memoryBase, mapping, tableBase, release, instance,
      tlsBase: place ? place.tlsBase : block,
      tableSize: metadata.tableSize,
      dependencies: new Set([...needed, ...bindings.providers].filter((dependency) => dependency !== name)),
    };
    return { library, bytes: wasmBytes };
  } catch (error) {
    const failures: unknown[] = [];
    const attempt = (undo: () => void): void => {
      try { undo(); } catch (failure) { failures.push(failure); }
    };
    attempt(() => release?.());
    attempt(() => clearTable(options, tableBefore, tableLength(table) - tableBefore));
    // WHY not the mapping of a known library: the process's other threads run
    // on it, or it is a fork child's copy that libc still counts as mapped.
    attempt(() => { if (threadBlock) removeThreadBlock(options, threadBlock); });
    attempt(() => { if (!place && mapping) options.unmap(mapping); });
    if (failures.length === 0) throw error;
    throw new AggregateError([error, ...failures], `${name}: loading it failed, and so did taking it back`);
  }
}

/**
 * Give the instance its thread's thread-local block, and return the block's
 * address, or undefined for a library that has no thread-local variables.
 *
 * The start function of a threaded library, or its bootstrap, puts the block of
 * the thread that loads it into the library's own memory. A fork child's copied
 * memory says that this was done, so there the address comes from the list. WHY
 * not `__wasm_init_tls` in that child: it would write the first values over live
 * variables, the C++ unwinder's among them.
 */
function threadLocalBlock(
  instance: WebAssembly.Instance, name: string, options: LibraryOptions,
  { exported, place, fresh, within, mapped }: {
    readonly exported: boolean;
    readonly place?: LibraryPlace;
    readonly fresh: boolean;
    readonly within: LibraryMapping;
    readonly mapped: (address: number) => void;
  },
): number | undefined {
  const { __tls_size: size, __tls_align: alignment, __tls_base: base, __wasm_init_tls: initialize } = instance.exports;
  if (exported && !(size instanceof WebAssembly.Global)) {
    throw new Error(`${name}: TLS exports require an exported __tls_size global`);
  }
  const bytes = size instanceof WebAssembly.Global ? Number(size.value) : 0;
  if (bytes === 0) return undefined;
  if (!(base instanceof WebAssembly.Global) || !(alignment instanceof WebAssembly.Global)) {
    throw new Error(`${name}: a library with thread-local variables must export __tls_base and __tls_align`);
  }
  const align = Number(alignment.value);
  const address = (value: number): number | bigint => typeof base.value === "bigint" ? BigInt(value) : value;
  if (place && fresh) {
    if (typeof initialize !== "function") {
      throw new Error(`${name}: a library with thread-local variables must export __wasm_init_tls`);
    }
    // The kernel maps the block, so it has the process's address space and its
    // limits. The library writes the first values and its own `__tls_base`.
    const block = addThreadBlock(options, bytes, align);
    mapped(block);
    (initialize as (block: number | bigint) => void)(address(block));
    if (Number(base.value) !== block) throw new Error(`${name}: it did not take its thread-local block`);
    return block;
  }
  if (place) {
    if (!place.tlsBase) throw new Error(`${name}: the process's list has no thread-local block for it`);
    base.value = address(place.tlsBase);
    return place.tlsBase;
  }
  const block = Number(base.value);
  if (block <= 0 || block % align !== 0 || block < within.address || block + bytes > within.address + within.bytes) {
    throw new Error(`${name}: its thread-local block 0x${block.toString(16)} (${bytes} bytes) is not in its memory`);
  }
  return block;
}

/** A word of the program's pointer width in its memory. */
function readWord({ memory, ptrWidth }: LibraryOptions, address: number): number {
  const view = processDataView(memory, address, ptrWidth);
  return ptrWidth === 8 ? Number(view.getBigUint64(0, true)) : view.getUint32(0, true);
}

function writeWord({ memory, ptrWidth }: LibraryOptions, address: number, value: number): void {
  const view = processDataView(memory, address, ptrWidth);
  if (ptrWidth === 8) view.setBigUint64(0, BigInt(value), true);
  else view.setUint32(0, value, true);
}

/**
 * Map a thread-local block for a library that another thread loaded. POSIX and
 * C++ give every thread its own instance of a thread-local object, whichever
 * module defines it. Libc unmaps the block when the thread ends, so it is put
 * into the thread's list (`struct library_block` in libc/glue/dlopen.c): the
 * mapping starts with the address of the next one, and its own length.
 */
function addThreadBlock(options: LibraryOptions, bytes: number, align: number): number {
  const list = options.threadBlocks();
  if (list === 0) throw new Error("a vfork child cannot map a thread-local block in its parent's memory");
  const before = Math.ceil(2 * options.ptrWidth / align) * align;
  const { address, mapping } = options.map(before + bytes, align);
  writeWord(options, mapping.address, readWord(options, list));
  writeWord(options, mapping.address + options.ptrWidth, mapping.bytes);
  writeWord(options, list, mapping.address);
  return address + before;
}

/** Unmap the block of this thread that `address` is in. A library whose block
 * is in its own memory has none. */
function removeThreadBlock(options: LibraryOptions, address: number): void {
  for (let link = options.threadBlocks(); link !== 0;) {
    const block = readWord(options, link);
    if (block === 0) return;
    const bytes = readWord(options, block + options.ptrWidth);
    if (address >= block && address < block + bytes) {
      writeWord(options, link, readWord(options, block));
      options.unmap({ address: block, bytes });
      return;
    }
    link = block;
  }
}

/** Empty slots, so that no function of a library that is gone stays reachable. */
function clearTable(options: LibraryOptions, first: number, count: number): void {
  if (count === 0) return;
  for (let index = first; index < first + count; index++) setTableEntry(options.table, index, null);
  options.onTableMutation?.(options.table, first, count);
}

/** The libraries that this Worker has instances of. */
export class WorkerLibraries {
  /** By name, in the order in which the process loaded them. */
  readonly #loaded = new Map<string, LoadedLibrary>();

  constructor(private readonly options: LibraryOptions) {}

  get(name: string): LoadedLibrary | undefined {
    return this.#loaded.get(name);
  }

  /** Load a library that is new in the process. Returns the bytes that its
   * instance was made from, too: in a memory group, those of the translation.
   * WHY it does not keep them: LLVM's are over 100 MB. */
  load(library: Omit<Wanted, "place">, bytes: Uint8Array): { library: LoadedLibrary; bytes: Uint8Array } {
    if (this.#loaded.has(library.name)) throw new Error(`${library.name}: it is loaded already`);
    const loaded = loadLibrary(library, bytes, this.options, {});
    this.#loaded.set(library.name, loaded.library);
    return loaded;
  }

  /** Whether another library needs this one or binds something of it. */
  isNeeded(name: string): boolean {
    return [...this.#loaded.values()].some(({ dependencies }) => dependencies.has(name));
  }

  /** Take a library from the process: this Worker's instance and the memory. */
  remove(library: LoadedLibrary): void {
    this.#drop(library);
    if (library.mapping) this.options.unmap(library.mapping);
  }

  /** Catch up with the process: take away the libraries that another thread
   * closed, and load those that it opened. */
  catchUp({ numbers, libraries }: LibraryChanges, how: CatchUpOptions): void {
    // Those that need another one were loaded after it, and go first.
    for (const library of [...this.#loaded.values()].reverse()) {
      if (library.number !== undefined && !numbers.has(library.number)) this.#drop(library);
    }
    for (const known of libraries) {
      if (this.#loaded.get(known.name)?.number === known.number) continue;
      const { library: loaded } = loadLibrary({ ...known, place: known }, known.moduleBytes as Uint8Array, this.options, how);
      loaded.number = known.number;
      this.#loaded.set(known.name, loaded);
    }
    if (this.#loaded.size !== numbers.size) throw new Error("this thread has other libraries than its process");
  }

  /** Give the function table at least `slots` slots, and return how many it
   * has. A thread that missed a library that is gone, or a failed load, has
   * fewer than the others. */
  reserveTable(slots = 0): number {
    if (slots > 0x7fff_ffff) throw new RangeError("the function table cannot have that many slots");
    const length = tableLength(this.options.table);
    if (slots > length) growTable(this.options, slots - length);
    return Math.max(length, slots);
  }

  #drop(library: LoadedLibrary): void {
    clearTable(this.options, library.tableBase, library.tableSize);
    this.#loaded.delete(library.name);
    library.release?.();
    // Its own `__tls_base` says which block it uses: after a fork, that of the
    // thread that forked.
    const base = library.instance.exports.__tls_base;
    if (library.tlsBase !== undefined && base instanceof WebAssembly.Global) {
      removeThreadBlock(this.options, Number(base.value));
    }
  }
}
