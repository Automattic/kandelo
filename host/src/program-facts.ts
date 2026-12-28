/**
 * What a program file says of itself, read and judged once by the kernel's
 * reader of Wasm files (`crates/wasm-artifact`) and shared by every Worker
 * that runs the program.
 *
 * WHY TypeScript: this only moves bytes in and out of the reader's memory and
 * gives the answer the shape that import objects are made from here.
 */
import type {
  DecodedWasmExternalKind,
  DecodedWasmImportDescriptor,
  WasmFunctionImportType,
  WasmFunctionSignature,
  WasmValueType,
} from "./constants";
import {
  WASM_READER_INITIAL_PAGES,
  WASM_READER_MAX_PAGES,
  WASM_READER_VERSION,
} from "./generated/abi";
import type { ProgramBytes } from "./program-bytes";
import type { LoaderVersion } from "./program-extensions";
import { registerDecodedWasmModuleReflection } from "./wasm-module-reflection";

/** `Role` in `crates/wasm-artifact/src/loading.rs`. */
export const LIBRARY_ROLES = { none: 0, nonForking: 1, forking: 2, noForkStandIn: 3 } as const;
export type LibraryRole = typeof LIBRARY_ROLES[keyof typeof LIBRARY_ROLES];

/** Which libraries the program refuses for their imports, and why. */
export interface LibraryContract {
  /** Why it refuses every one. */
  readonly all: string | null;
  /** The functions that no library may import. */
  readonly names: readonly string[];
  readonly because: string;
}

/** `crates/wasm-artifact/src/host_facts.rs` has what each of these means. */
export interface ProgramFacts {
  readonly ptrWidth: 4 | 8;
  readonly abi: number | null;
  /** Why the kernel refuses the program. */
  readonly failures: readonly string[];
  readonly abiMarkerMissing: boolean;
  readonly contractMissing: boolean;
  /** Built to run in a memory group, and only there. */
  readonly grouped: boolean;
  readonly canFork: boolean;
  readonly loader: LoaderVersion | null;
  /** Generated code resumes the frames that a fork saved. */
  readonly resumesOnDemand: boolean;
  /** The functions that a fork child never returns through, and how it starts
   * in one. */
  readonly boundaries: readonly (readonly [functionOrdinal: number, sinkSignature: number])[];
  /** What the program does with the fork instrumentation of a library. */
  readonly libraryRole: LibraryRole;
  readonly refusesLibraries: boolean;
  readonly libraryContract: LibraryContract | null;
  readonly resumesContinuationsAlone: boolean;
  readonly suspendsContinuations: boolean;
  /** The libraries that an executable was linked against. */
  readonly linked: readonly string[];
  /** Its run path (-Wl,-rpath), as in `DylinkMetadata`. */
  readonly runPath: readonly string[];
  readonly imports: readonly DecodedWasmImportDescriptor[];
  readonly functionImports: readonly WasmFunctionImportType[];
}

type EncodedType = number | [code: number, heapType: number, shared: boolean];
export interface EncodedProgramFacts extends Omit<ProgramFacts, "imports" | "functionImports"> {
  readonly imports: readonly (readonly [module: string, name: string, kind: number])[];
  readonly signatures: readonly (readonly [params: EncodedType[], results: EncodedType[]])[];
  /** The place in `signatures` of each function in `imports`, in order. */
  readonly functions: readonly number[];
}

/** By the kind codes of the binary format. */
export const KINDS: readonly DecodedWasmExternalKind[] = ["function", "table", "memory", "global", "tag"];
const code = (type: EncodedType): number => typeof type === "number" ? type : type[0];
const valueType = (type: EncodedType): WasmValueType => typeof type === "number"
  ? { code: type, shared: false }
  : { code: type[0], heapType: type[1], shared: type[2] };

/** Give each import its kind and each imported function its signature. */
export function shapeFacts({ imports, signatures, functions, ...rest }: EncodedProgramFacts): ProgramFacts {
  // Imports of one type share one signature: a GTK library has thousands of
  // imported functions and a few dozen types.
  const types = signatures.map(([params, results]): WasmFunctionSignature => ({
    params: params.map(code), results: results.map(code),
    paramTypes: params.map(valueType), resultTypes: results.map(valueType),
  }));
  const functionImports: WasmFunctionImportType[] = [];
  return {
    ...rest,
    imports: imports.map(([module, name, kind], importOrdinal) => {
      if (kind === 0) {
        const functionIndex = functionImports.length;
        functionImports.push({
          module, name, importOrdinal, functionIndex, signature: types[functions[functionIndex]!]!,
        });
      }
      return { module, name, kind: KINDS[kind]! };
    }),
    functionImports,
  };
}

const decoded = new WeakMap<SharedArrayBuffer, ProgramFacts>();

export function decodeProgramFacts(shared: SharedArrayBuffer): ProgramFacts {
  let facts = decoded.get(shared);
  if (facts) return facts;
  // [RUNTIME-WORKAROUND: CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS] Decode a
  // copy.
  facts = shapeFacts(JSON.parse(new TextDecoder().decode(new Uint8Array(shared).slice())) as EncodedProgramFacts);
  decoded.set(shared, facts);
  return facts;
}

const factsOfModule = new WeakMap<WebAssembly.Module, SharedArrayBuffer>();

/** Remember what the program says that `module` was compiled from. */
export function bindProgramFacts(module: WebAssembly.Module, shared: SharedArrayBuffer): void {
  factsOfModule.set(module, shared);
  // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
  // cannot list the imports of a program that can fork.
  registerDecodedWasmModuleReflection(module, () => decodeProgramFacts(shared));
}

/** The facts of a program that this realm compiled or was given. */
export function sharedProgramFacts(module: WebAssembly.Module): SharedArrayBuffer {
  const shared = factsOfModule.get(module);
  if (!shared) throw new Error("the module is not a program that this host has read");
  return shared;
}

export const programFacts = (module: WebAssembly.Module): ProgramFacts =>
  decodeProgramFacts(sharedProgramFacts(module));

/** What the reader says of a library. */
export interface LibraryRead {
  /** JSON (`crates/wasm-artifact/src/library.rs`). */
  readonly facts: Uint8Array;
  /** What libc reads before it maps the library, or the negative errno with
   * which it cannot be mapped. */
  readonly record: Uint8Array | number;
}

interface ReaderExports {
  wr_version(): number;
  wr_contract(): number;
  wr_program(length: number, stamped: number): number;
  wr_facts(): number;
  wr_library(length: number, loader: number): number;
  wr_record(): number;
  wr_record_length(): number;
}

interface Reader {
  readonly memory: WebAssembly.Memory;
  readonly exports: ReaderExports;
  /** Fill `into` with the reader's bytes at `from`. */
  copy<Into extends Uint8Array>(from: number, into: Into): Into;
}

/** The reader that the kernel carries, on a memory of its own. */
export class WasmReader {
  #running: Reader | undefined;
  #file: Uint8Array | undefined;

  constructor(
    private readonly module: WebAssembly.Module,
    /** The ABI contract that the kernel was built with, if it has one. */
    private readonly contract: Uint8Array | null,
  ) {}

  /** Read a program, and judge it as the kernel does before `exec`. */
  program(bytes: ProgramBytes): SharedArrayBuffer {
    return this.#read(new Uint8Array(bytes), ({ exports, copy }, length) => {
      const facts = exports.wr_program(length, this.contract ? 1 : 0) >>> 0;
      return copy(exports.wr_facts(), new Uint8Array(new SharedArrayBuffer(facts))).buffer;
    });
  }

  /** Read a shared library, for a program that brings this version of the
   * library loader. */
  library(bytes: Uint8Array, loader: LoaderVersion): LibraryRead {
    return this.#read(bytes, ({ exports, copy }, length) => {
      const facts = new Uint8Array(exports.wr_library(length, loader) >>> 0);
      copy(exports.wr_facts(), facts);
      const record = exports.wr_record_length();
      return { facts, record: record < 0 ? record : copy(exports.wr_record(), new Uint8Array(record)) };
    });
  }

  #read<Result>(file: Uint8Array, ask: (reader: Reader, length: number) => Result): Result {
    const reader = this.#running ??= this.#start();
    this.#file = file;
    try {
      const result = ask(reader, file.byteLength);
      // A Wasm memory never shrinks. The next file gets a new one.
      if (reader.memory.buffer.byteLength > WASM_READER_INITIAL_PAGES * 0x1_0000) this.#running = undefined;
      return result;
    } catch (error) {
      this.#running = undefined;
      throw error;
    } finally {
      this.#file = undefined;
    }
  }

  #start(): Reader {
    const memory = new WebAssembly.Memory({ initial: WASM_READER_INITIAL_PAGES, maximum: WASM_READER_MAX_PAGES });
    const instance = new WebAssembly.Instance(this.module, {
      env: {
        memory,
        wr_read: (offset: number, length: number, destination: number): number => {
          const from = offset >>> 0;
          const part = this.#file!.subarray(from, from + (length >>> 0));
          if (part.byteLength !== length >>> 0) return -1;
          new Uint8Array(memory.buffer).set(part, destination >>> 0);
          return 0;
        },
      },
    });
    const exports = instance.exports as unknown as ReaderExports;
    if (exports.wr_version() !== WASM_READER_VERSION) {
      throw new Error("the kernel's reader of Wasm files has another version; rebuild the kernel");
    }
    if (this.contract) new Uint8Array(memory.buffer, exports.wr_contract() >>> 0, 32).set(this.contract);
    return {
      memory, exports,
      copy(from, into) {
        into.set(new Uint8Array(memory.buffer, from >>> 0, into.length));
        return into;
      },
    };
  }
}
