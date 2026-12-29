/**
 * What a shared library says of itself, read once by the kernel's reader of
 * Wasm files (`crates/wasm-artifact/src/library.rs`), and how a program's
 * Worker gets it.
 *
 * WHY TypeScript: this only gives the answer the shape that import objects are
 * made from here, and carries it between Workers.
 *
 * WHY a program's Worker asks the kernel Worker, and does not run the reader:
 * a browser page can hold about 120 Wasm memories (Chromium), so no Worker may
 * have one of its own for this. In the kernel's memory, which never shrinks,
 * what the reader needs for a large library would stay. The kernel Worker's
 * reader drops its memory after one.
 */
import type {
  DecodedWasmExportDescriptor,
  DecodedWasmImportDescriptor,
  WasmFunctionImportType,
} from "./constants";
import { LOADER_BIND_WEAK } from "./generated/program-extensions";
import type { LoaderVersion } from "./program-extensions";
import { KINDS, shapeFacts, type EncodedProgramFacts, type LibraryRead, type LibraryRole } from "./program-facts";
import { registerDecodedWasmModuleReflection } from "./wasm-module-reflection";
import type { LibraryReadMessage } from "./worker-protocol";

/** Of the `dylink.0` section. */
export interface DylinkMetadata {
  /** Bytes of linear memory this module needs */
  memorySize: number;
  /** Memory alignment as power of 2 */
  memoryAlign: number;
  /** Number of indirect function table slots needed */
  tableSize: number;
  /** Table alignment as power of 2 */
  tableAlign: number;
  /** Dependent shared libraries (like ELF DT_NEEDED) */
  neededDynlibs: string[];
  /** Lists of directories to look for them in (like ELF DT_RUNPATH). In one,
   * $ORIGIN stands for the directory of the file itself. */
  runPath: readonly string[];
  /** Exports that are TLS-related */
  tlsExports: ReadonlySet<string>;
  /** Imports that are weakly bound */
  weakImports: ReadonlySet<string>;
}

/** An import that libc finds for a library, and how it is bound. */
export interface LibraryBinding {
  readonly module: string;
  readonly name: string;
  /** `LOADER_BIND_*`, without the flag for a weak one. */
  readonly kind: number;
}

/** What stands in place of a part of the file: from, to, and the bytes. */
type Edit = readonly [from: number, to: number, bytes: readonly number[]];

/** The start function of a library that has one. */
export interface LibraryStart {
  readonly function: number;
  /** The first name it is exported under. */
  readonly export: string | null;
  /** Whether it is wasm-ld's `__wasm_init_memory`. */
  readonly initializesMemory: boolean;
  /** Its export once the edits have taken the start section away. */
  readonly deferred: string;
  readonly edits: readonly Edit[];
}

export interface LibraryFacts {
  readonly ptrWidth: 4 | 8;
  readonly metadata: DylinkMetadata;
  readonly imports: readonly DecodedWasmImportDescriptor[];
  readonly exports: readonly DecodedWasmExportDescriptor[];
  readonly functionImports: readonly WasmFunctionImportType[];
  /** Exports of functions that the library defines and does not pass on. */
  readonly definedFunctionExports: ReadonlySet<string>;
  readonly bindings: readonly LibraryBinding[];
  /** Translated for a memory group. */
  readonly grouped: boolean;
  /** What is wrong with its extension imports for a host that has them all. */
  readonly extensionFailures: readonly string[];
  /** It has the whole fork runtime. */
  readonly instrumented: boolean;
  readonly resumesOnDemand: boolean;
  /** Why it cannot be loaded, for each kind of program (`libraryRefusal`). */
  readonly refusals: readonly (string | null)[];
  /** The first data segment that the engine would copy by itself. */
  readonly activeSegment: number | null;
  readonly start: LibraryStart | null;
}

interface EncodedLibraryFacts {
  readonly program: EncodedProgramFacts;
  readonly memorySize: number;
  readonly memoryAlign: number;
  readonly tableSize: number;
  readonly tableAlign: number;
  readonly needed: string[];
  readonly runPath: readonly string[];
  readonly tlsExports: readonly string[];
  readonly weakImports: readonly string[];
  readonly bindings: readonly (readonly [importOrdinal: number, kind: number])[];
  readonly exports: readonly (readonly [name: string, kind: number, own: 0 | 1])[];
  readonly extensionFailures: readonly string[];
  readonly refusals: readonly (string | null)[];
  readonly activeSegment: number | null;
  readonly start: LibraryStart | null;
}

/** Decode the facts, which must not be shared memory. Throws what is wrong
 * with a file that is no library. */
export function decodeLibraryFacts(text: Uint8Array): LibraryFacts {
  const encoded = JSON.parse(new TextDecoder().decode(text)) as EncodedLibraryFacts | { error: string };
  if ("error" in encoded) throw new Error(encoded.error);
  const { ptrWidth, grouped, imports, functionImports, canFork, resumesOnDemand } = shapeFacts(encoded.program);
  return {
    ptrWidth, grouped, imports, functionImports, resumesOnDemand,
    instrumented: canFork,
    metadata: {
      memorySize: encoded.memorySize, memoryAlign: encoded.memoryAlign,
      tableSize: encoded.tableSize, tableAlign: encoded.tableAlign,
      neededDynlibs: encoded.needed, runPath: encoded.runPath,
      tlsExports: new Set(encoded.tlsExports),
      weakImports: new Set(encoded.weakImports),
    },
    exports: encoded.exports.map(([name, kind]) => ({ name, kind: KINDS[kind]! })),
    definedFunctionExports: new Set(encoded.exports.filter(([, , own]) => own).map(([name]) => name)),
    bindings: encoded.bindings.map(([ordinal, kind]) => {
      const { module, name } = imports[ordinal]!;
      return { module, name, kind: kind & ~LOADER_BIND_WEAK };
    }),
    extensionFailures: encoded.extensionFailures,
    refusals: encoded.refusals,
    activeSegment: encoded.activeSegment,
    start: encoded.start,
  };
}

/**
 * Answer what a library's module imports and exports from its facts.
 *
 * WHY a function of its own: the closure lives as long as the module, and an
 * engine keeps everything the scope it was made in shares with other closures.
 * Made in the loader, it kept the program's exports. On WebKit a Worker ends
 * only once its instances are collected (wasm-instance-retention.ts), so none
 * that loaded a library ever ended, and `fork` failed with ENOMEM after about
 * thirty of them.
 */
export function registerLibraryReflection(module: WebAssembly.Module, facts: LibraryFacts): void {
  registerDecodedWasmModuleReflection(module, () => facts);
}

/** Why a program with this role cannot load the library, by the reader's
 * answer (`crates/wasm-artifact/src/loading.rs`). */
export const libraryRefusal = (
  { refusals }: LibraryFacts, role: LibraryRole, suspendsContinuations: boolean,
): string | null => refusals[role + (suspendsContinuations ? 4 : 0)]!;

/** The library without its start section. Its start function is the export
 * `start.deferred`. */
export function withoutStart(bytes: Uint8Array, start: LibraryStart): Uint8Array<ArrayBuffer> {
  const parts: Uint8Array[] = [];
  let at = 0;
  for (const [from, to, replacement] of start.edits) {
    parts.push(bytes.subarray(at, from), Uint8Array.from(replacement));
    at = to;
  }
  parts.push(bytes.subarray(at));
  const result = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
  at = 0;
  for (const part of parts) {
    result.set(part, at);
    at += part.length;
  }
  return result;
}

// The answer to a `library_read` message: three words, then the facts and the
// record. The first word is 0 until the answer is there.
const ANSWER_WORDS = 3;
const ANSWER_HEADER = 4 * ANSWER_WORDS;
const ANSWERED = 1;
/** The lengths are right, but the buffer has no room for the rest. */
const TOO_SMALL = 2;

/** Read a library for a program's Worker, in the kernel Worker. */
export function answerLibraryRead(
  { bytes, loader, answer }: LibraryReadMessage,
  read: (bytes: Uint8Array, loader: LoaderVersion) => LibraryRead,
): void {
  const words = new Int32Array(answer, 0, ANSWER_WORDS);
  let found: LibraryRead;
  try {
    found = read(new Uint8Array(bytes), loader);
  } catch (error) {
    // The Worker waits for an answer in any case.
    const text = JSON.stringify({ error: error instanceof Error ? error.message : String(error) });
    found = { facts: new TextEncoder().encode(text), record: -22 };
  }
  const { facts, record } = found;
  words[1] = facts.length;
  words[2] = typeof record === "number" ? record : record.length;
  const fits = ANSWER_HEADER + facts.length + Math.max(0, words[2]!) <= answer.byteLength;
  if (fits) {
    new Uint8Array(answer).set(facts, ANSWER_HEADER);
    if (typeof record !== "number") new Uint8Array(answer).set(record, ANSWER_HEADER + facts.length);
  }
  Atomics.store(words, 0, fits ? ANSWERED : TOO_SMALL);
  Atomics.notify(words, 0);
}

/** Have the kernel Worker read a library, and wait for it. */
export function askForLibrary(
  post: (message: LibraryReadMessage) => void, library: Uint8Array, loader: LoaderVersion,
): LibraryRead {
  const bytes = new SharedArrayBuffer(library.length);
  new Uint8Array(bytes).set(library);
  // The answer is seldom a quarter of the library.
  let room = ANSWER_HEADER + 65536 + (library.length >>> 2);
  for (;;) {
    const answer = new SharedArrayBuffer(room);
    const words = new Int32Array(answer, 0, ANSWER_WORDS);
    post({ type: "library_read", bytes, loader, answer });
    Atomics.wait(words, 0, 0);
    const facts = words[1]!, record = words[2]!;
    if (Atomics.load(words, 0) === TOO_SMALL) {
      room = ANSWER_HEADER + facts + Math.max(0, record);
      continue;
    }
    const at = ANSWER_HEADER + facts;
    const part = (from: number, to: number) => new Uint8Array(answer).slice(from, to);
    return { facts: part(ANSWER_HEADER, at), record: record < 0 ? record : part(at, at + record) };
  }
}
