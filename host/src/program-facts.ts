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
  readonly resumesContinuationsAlone: boolean;
  readonly suspendsContinuations: boolean;
  readonly imports: readonly DecodedWasmImportDescriptor[];
  readonly functionImports: readonly WasmFunctionImportType[];
}

type EncodedType = number | [code: number, heapType: number, shared: boolean];
interface EncodedFacts extends Omit<ProgramFacts, "imports" | "functionImports"> {
  readonly imports: readonly (readonly [module: string, name: string, kind: number])[];
  readonly signatures: readonly (readonly [params: EncodedType[], results: EncodedType[]])[];
  /** The place in `signatures` of each function in `imports`, in order. */
  readonly functions: readonly number[];
}

/** By the kind codes of the binary format. */
const KINDS: readonly DecodedWasmExternalKind[] = ["function", "table", "memory", "global", "tag"];
const code = (type: EncodedType): number => typeof type === "number" ? type : type[0];
const valueType = (type: EncodedType): WasmValueType => typeof type === "number"
  ? { code: type, shared: false }
  : { code: type[0], heapType: type[1], shared: type[2] };

const decoded = new WeakMap<SharedArrayBuffer, ProgramFacts>();

export function decodeProgramFacts(shared: SharedArrayBuffer): ProgramFacts {
  let facts = decoded.get(shared);
  if (facts) return facts;
  // [RUNTIME-WORKAROUND: CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS] Decode a
  // copy.
  const { imports, signatures, functions, ...rest } =
    JSON.parse(new TextDecoder().decode(new Uint8Array(shared).slice())) as EncodedFacts;
  const types = signatures.map(([params, results]): WasmFunctionSignature => ({
    params: params.map(code), results: results.map(code),
    paramTypes: params.map(valueType), resultTypes: results.map(valueType),
  }));
  const functionImports: WasmFunctionImportType[] = [];
  facts = {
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

interface ReaderExports {
  wr_version(): number;
  wr_contract(): number;
  wr_program(length: number, stamped: number): number;
  wr_facts(): number;
}

/** The reader that the kernel carries, on a memory of its own. */
export class ProgramReader {
  #running: { readonly memory: WebAssembly.Memory; readonly exports: ReaderExports } | undefined;
  #program: Uint8Array | undefined;

  constructor(
    private readonly module: WebAssembly.Module,
    /** The ABI contract that the kernel was built with, if it has one. */
    private readonly contract: Uint8Array | null,
  ) {}

  /** Read a program, and judge it as the kernel does before `exec`. */
  read(bytes: ProgramBytes): SharedArrayBuffer {
    const { memory, exports } = this.#running ??= this.#start();
    this.#program = new Uint8Array(bytes);
    try {
      const length = exports.wr_program(bytes.byteLength, this.contract ? 1 : 0) >>> 0;
      const shared = new SharedArrayBuffer(length);
      new Uint8Array(shared).set(new Uint8Array(memory.buffer, exports.wr_facts() >>> 0, length));
      // A Wasm memory never shrinks. The next program gets a new one.
      if (memory.buffer.byteLength > WASM_READER_INITIAL_PAGES * 0x1_0000) this.#running = undefined;
      return shared;
    } catch (error) {
      this.#running = undefined;
      throw error;
    } finally {
      this.#program = undefined;
    }
  }

  #start(): { memory: WebAssembly.Memory; exports: ReaderExports } {
    const memory = new WebAssembly.Memory({ initial: WASM_READER_INITIAL_PAGES, maximum: WASM_READER_MAX_PAGES });
    const instance = new WebAssembly.Instance(this.module, {
      env: {
        memory,
        wr_read: (offset: number, length: number, destination: number): number => {
          const from = offset >>> 0;
          const part = this.#program!.subarray(from, from + (length >>> 0));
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
    return { memory, exports };
  }
}
