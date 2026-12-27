import { libraryImageOf } from "./library-image";
import { processDataView, processMemoryByteLength, type ProcessMemorySource } from "./process-memory-views";
import { WASM_PAGE_SIZE } from "./constants";
import { wasmModuleImports } from "./wasm-module-reflection";
import {
  WPK_FORK_MODULE_STATE_ARENA_VERSION,
  WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE,
  WPK_FORK_MODULE_STATE_FORMAT_MAGIC,
  WPK_FORK_MODULE_STATE_FORMAT_SECTION,
  WPK_FORK_MODULE_STATE_FORMAT_VERSION,
  WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F32,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_V128,
  WPK_FORK_MODULE_STATE_KNOWN_FLAGS,
  WPK_FORK_MODULE_STATE_RECORD_ALIGNMENT,
  WPK_FORK_MODULE_STATE_RECORD_KIND_DATA_SEGMENTS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_ACTIVATION_CONTINUATIONS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_ELEMENT_SEGMENTS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_GLOBAL_BINDINGS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_TABLE_BINDINGS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_MODULE,
  WPK_FORK_MODULE_STATE_RECORD_KIND_MUTABLE_GLOBAL,
  WPK_FORK_MODULE_STATE_RECORD_KIND_REFERENCE_RECIPE,
  WPK_FORK_MODULE_STATE_RECORD_KIND_REFERENCE_RECIPE_SEGMENT,
  WPK_FORK_MODULE_STATE_RECORD_KIND_REPLAY_EVENTS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_REPLAY_EVENT_SEGMENT,
  WPK_FORK_MODULE_STATE_RECORD_KIND_TABLE,
  WPK_FORK_MODULE_STATE_RECORD_KIND_TABLE_PAGE,
  WPK_FORK_MODULE_STATE_RECORD_VERSION,
  WPK_FORK_MODULE_STATE_REQUIRED_FLAGS,
  WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET,
  WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE,
  WPK_FORK_IMPORTED_GLOBALS_FLAG_SHARED,
  WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_KNOWN_FLAGS,
  WPK_FORK_IMPORTED_GLOBALS_MAGIC,
  WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_SECTION,
  WPK_FORK_IMPORTED_GLOBALS_VERSION,
  WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE,
  WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBAL_BINDINGS_KNOWN_FLAGS,
  WPK_FORK_IMPORTED_GLOBAL_BINDINGS_MAGIC,
  WPK_FORK_IMPORTED_GLOBAL_BINDINGS_OWNER,
  WPK_FORK_IMPORTED_GLOBAL_BINDINGS_VERSION,
  WPK_FORK_IMPORTED_GLOBAL_BINDING_ACTIVATION_GLOBAL,
  WPK_FORK_IMPORTED_GLOBAL_BINDING_BASE_IMPORT,
  WPK_FORK_IMPORTED_GLOBAL_BINDING_RAW_BIGINT,
  WPK_FORK_IMPORTED_GLOBAL_BINDING_RAW_NUMBER,
  WPK_FORK_IMPORTED_GLOBAL_BINDING_RAW_REFERENCE,
  WPK_FORK_IMPORTED_TABLES_FLAG_TABLE64,
  WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_KNOWN_FLAGS,
  WPK_FORK_IMPORTED_TABLES_MAGIC,
  WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_SECTION,
  WPK_FORK_IMPORTED_TABLES_VERSION,
  WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE,
  WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLE_BINDINGS_KNOWN_FLAGS,
  WPK_FORK_IMPORTED_TABLE_BINDINGS_MAGIC,
  WPK_FORK_IMPORTED_TABLE_BINDINGS_OWNER,
  WPK_FORK_IMPORTED_TABLE_BINDINGS_VERSION,
  WPK_FORK_IMPORTED_TABLE_BINDING_ACTIVATION_TABLE,
  WPK_FORK_IMPORTED_TABLE_BINDING_BASE_IMPORT,
} from "./generated/abi";

/**
 * Versioned artifact metadata for activation-owned module-state recipes.
 *
 * The names are short here; every literal comes from the generated ABI contract.
 */
const FORK_MODULE_STATE_SECTION = WPK_FORK_MODULE_STATE_FORMAT_SECTION;
const FORK_MODULE_STATE_DESCRIPTOR_MAGIC = WPK_FORK_MODULE_STATE_FORMAT_MAGIC;
const FORK_MODULE_STATE_DESCRIPTOR_VERSION = WPK_FORK_MODULE_STATE_FORMAT_VERSION;
const FORK_MODULE_STATE_DESCRIPTOR_SIZE = WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE;
const FORK_MODULE_STATE_RECORD_ALIGNMENT = WPK_FORK_MODULE_STATE_RECORD_ALIGNMENT;
const FORK_MODULE_STATE_ARENA_VERSION = WPK_FORK_MODULE_STATE_ARENA_VERSION;
const FORK_MODULE_STATE_RECORD_VERSION = WPK_FORK_MODULE_STATE_RECORD_VERSION;
const FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET =
  WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET;
const FORK_MODULE_STATE_REQUIRED_FLAGS = WPK_FORK_MODULE_STATE_REQUIRED_FLAGS;
const FORK_MODULE_STATE_KNOWN_FLAGS = WPK_FORK_MODULE_STATE_KNOWN_FLAGS;
const GLOBAL_HEADER_SIZE = WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE;

interface ForkModuleStateDescriptor {
  version: number;
  ptrWidth: 4 | 8;
  alignment: number;
  flags: number;
  arenaVersion: number;
  recordVersion: number;
  rootPointerWordOffset: number;
}

export const ForkModuleStateRecordKind = {
  Module: WPK_FORK_MODULE_STATE_RECORD_KIND_MODULE,
  ReferenceRecipe: WPK_FORK_MODULE_STATE_RECORD_KIND_REFERENCE_RECIPE,
  MutableGlobal: WPK_FORK_MODULE_STATE_RECORD_KIND_MUTABLE_GLOBAL,
  Table: WPK_FORK_MODULE_STATE_RECORD_KIND_TABLE,
  TablePage: WPK_FORK_MODULE_STATE_RECORD_KIND_TABLE_PAGE,
  ElementSegments: WPK_FORK_MODULE_STATE_RECORD_KIND_ELEMENT_SEGMENTS,
  DataSegments: WPK_FORK_MODULE_STATE_RECORD_KIND_DATA_SEGMENTS,
  ReplayEvents: WPK_FORK_MODULE_STATE_RECORD_KIND_REPLAY_EVENTS,
  ImportedGlobalBindings: WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_GLOBAL_BINDINGS,
  ActivationContinuations: WPK_FORK_MODULE_STATE_RECORD_KIND_ACTIVATION_CONTINUATIONS,
  ImportedTableBindings: WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_TABLE_BINDINGS,
  ReferenceRecipeSegment:
    WPK_FORK_MODULE_STATE_RECORD_KIND_REFERENCE_RECIPE_SEGMENT,
  ReplayEventSegment: WPK_FORK_MODULE_STATE_RECORD_KIND_REPLAY_EVENT_SEGMENT,
} as const;

export type ForkModuleStateRecordKind =
  typeof ForkModuleStateRecordKind[keyof typeof ForkModuleStateRecordKind];

export interface ForkModuleStateRecord {
  kind: ForkModuleStateRecordKind;
  activationId: number;
  ownerId: number;
  payload: Uint8Array;
}

/**
 * A record whose payload may be a view of the program's memory.
 *
 * The view is valid only while the program keeps the records mapped. Consumers that need a longer lifetime must copy the specific bytes
 * they retain; streaming decoders should keep the view to avoid duplicating a
 * whole segmented transaction.
 */
export interface ForkModuleStateRecordView {
  readonly kind: ForkModuleStateRecordKind;
  readonly activationId: number;
  readonly ownerId: number;
  readonly payload: Uint8Array;
}

export interface ForkImportedGlobalState {
  module: string;
  name: string;
  importOrdinal: number;
  ownerId: number;
  typeCode: number;
  mutable: boolean;
  shared: boolean;
}

export interface ForkImportedTableState {
  module: string;
  name: string;
  importOrdinal: number;
  ownerId: number;
  typeCode: number;
  table64: boolean;
}

export const ForkImportedGlobalBindingKind = {
  RawNumber: WPK_FORK_IMPORTED_GLOBAL_BINDING_RAW_NUMBER,
  RawBigInt: WPK_FORK_IMPORTED_GLOBAL_BINDING_RAW_BIGINT,
  RawReference: WPK_FORK_IMPORTED_GLOBAL_BINDING_RAW_REFERENCE,
  ActivationGlobal: WPK_FORK_IMPORTED_GLOBAL_BINDING_ACTIVATION_GLOBAL,
  BaseImport: WPK_FORK_IMPORTED_GLOBAL_BINDING_BASE_IMPORT,
} as const;

export type ForkImportedGlobalBindingKind =
  typeof ForkImportedGlobalBindingKind[keyof typeof ForkImportedGlobalBindingKind];

export interface ForkImportedGlobalBinding {
  consumerActivation: number;
  consumerOwner: number;
  sourceActivation: number;
  sourceOwner: number;
  reserved: number;
  recipeId: number;
  rawBits: bigint;
  kind: ForkImportedGlobalBindingKind;
  mutable: boolean;
  shared: boolean;
  typeCode: number;
}

export const ForkImportedTableBindingKind = {
  ActivationTable: WPK_FORK_IMPORTED_TABLE_BINDING_ACTIVATION_TABLE,
  BaseImport: WPK_FORK_IMPORTED_TABLE_BINDING_BASE_IMPORT,
} as const;

export type ForkImportedTableBindingKind =
  typeof ForkImportedTableBindingKind[keyof typeof ForkImportedTableBindingKind];

export interface ForkImportedTableBinding {
  consumerActivation: number;
  consumerOwner: number;
  sourceActivation: number;
  sourceOwner: number;
  reserved: number;
  kind: ForkImportedTableBindingKind;
}

export interface ForkGlobalSnapshot {
  typeCode: number;
  value: Uint8Array;
  recipeId?: number;
}

export async function computeForkModuleTemplateId(
  bytes: ArrayBuffer | ArrayBufferView,
): Promise<Uint8Array> {
  if (!globalThis.crypto?.subtle) {
    throw new Error("SHA-256 is unavailable for fork module template identity");
  }
  const source = bytes instanceof ArrayBuffer
    ? new Uint8Array(bytes)
    : new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  // WebCrypto excludes SharedArrayBuffer-backed views. A module template is
  // immutable input, so one exact owned copy also avoids hashing a concurrently
  // changing shared view.
  const owned = new Uint8Array(source);
  return new Uint8Array(await globalThis.crypto.subtle.digest("SHA-256", owned));
}

const SHA256_INITIAL_STATE = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);

const SHA256_ROUND_CONSTANTS = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5,
  0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
  0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
  0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
  0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
  0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5,
  0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
  0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function rotateRight32(value: number, amount: number): number {
  return (value >>> amount) | (value << (32 - amount));
}

/**
 * Synchronous, host-neutral SHA-256 for the synchronous `dlopen` import.
 *
 * The implementation streams one 64-byte block at a time, so exact module
 * identity does not require a second module-sized padding allocation. Keep
 * the WebCrypto implementation above for async main-program admission; tests
 * require both paths to produce byte-identical digests.
 */
export function computeForkModuleTemplateIdSync(
  bytes: ArrayBuffer | ArrayBufferView,
): Uint8Array {
  const image = bytes instanceof ArrayBuffer ? undefined : libraryImageOf(bytes);
  if (image) return image.templateId;
  const source = bytes instanceof ArrayBuffer
    ? new Uint8Array(bytes)
    : new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const totalLength = Math.ceil((source.byteLength + 9) / 64) * 64;
  if (!Number.isSafeInteger(totalLength)) {
    throw new RangeError("fork module template is too large to hash safely");
  }

  const state = new Uint32Array(SHA256_INITIAL_STATE);
  const schedule = new Uint32Array(64);
  const block = new Uint8Array(64);
  const blockView = new DataView(block.buffer);
  const bitLength = BigInt(source.byteLength) * 8n;

  for (let offset = 0; offset < totalLength; offset += 64) {
    block.fill(0);
    const sourceEnd = Math.min(offset + 64, source.byteLength);
    if (offset < sourceEnd) {
      block.set(source.subarray(offset, sourceEnd));
    }
    if (source.byteLength >= offset && source.byteLength < offset + 64) {
      block[source.byteLength - offset] = 0x80;
    }
    if (offset + 64 === totalLength) {
      blockView.setBigUint64(56, bitLength, false);
    }

    for (let word = 0; word < 16; word++) {
      schedule[word] = blockView.getUint32(word * 4, false);
    }
    for (let word = 16; word < 64; word++) {
      const x = schedule[word - 15]!;
      const y = schedule[word - 2]!;
      const sigma0 = rotateRight32(x, 7) ^ rotateRight32(x, 18) ^ (x >>> 3);
      const sigma1 = rotateRight32(y, 17) ^ rotateRight32(y, 19) ^ (y >>> 10);
      schedule[word] = (
        schedule[word - 16]!
        + sigma0
        + schedule[word - 7]!
        + sigma1
      ) >>> 0;
    }

    let a = state[0]!;
    let b = state[1]!;
    let c = state[2]!;
    let d = state[3]!;
    let e = state[4]!;
    let f = state[5]!;
    let g = state[6]!;
    let h = state[7]!;
    for (let round = 0; round < 64; round++) {
      const upper = rotateRight32(e, 6)
        ^ rotateRight32(e, 11)
        ^ rotateRight32(e, 25);
      const choose = (e & f) ^ (~e & g);
      const temporary1 = (
        h
        + upper
        + choose
        + SHA256_ROUND_CONSTANTS[round]!
        + schedule[round]!
      ) >>> 0;
      const lower = rotateRight32(a, 2)
        ^ rotateRight32(a, 13)
        ^ rotateRight32(a, 22);
      const majority = (a & b) ^ (a & c) ^ (b & c);
      const temporary2 = (lower + majority) >>> 0;
      h = g;
      g = f;
      f = e;
      e = (d + temporary1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temporary1 + temporary2) >>> 0;
    }
    state[0] = (state[0]! + a) >>> 0;
    state[1] = (state[1]! + b) >>> 0;
    state[2] = (state[2]! + c) >>> 0;
    state[3] = (state[3]! + d) >>> 0;
    state[4] = (state[4]! + e) >>> 0;
    state[5] = (state[5]! + f) >>> 0;
    state[6] = (state[6]! + g) >>> 0;
    state[7] = (state[7]! + h) >>> 0;
  }

  const digest = new Uint8Array(32);
  const digestView = new DataView(digest.buffer);
  for (let word = 0; word < state.length; word++) {
    digestView.setUint32(word * 4, state[word]!, false);
  }
  return digest;
}

function littleEndianMagic(bytes: readonly number[]): number {
  return (
    bytes[0]!
    | (bytes[1]! << 8)
    | (bytes[2]! << 16)
    | (bytes[3]! << 24)
  ) >>> 0;
}

function checkedEnd(addr: number, size: number, context: string): number {
  const end = addr + size;
  if (
    !Number.isSafeInteger(addr)
    || !Number.isSafeInteger(size)
    || addr < 0
    || size < 0
    || !Number.isSafeInteger(end)
  ) {
    throw new RangeError(`${context}: invalid range addr=${addr} size=${size}`);
  }
  return end;
}

function checkedMemoryRange(
  memory: ProcessMemorySource,
  addr: number,
  size: number,
  context: string,
): void {
  if (checkedEnd(addr, size, context) > processMemoryByteLength(memory)) {
    throw new RangeError(`${context}: range exceeds WebAssembly memory`);
  }
}

function checkedU32(value: number, context: string, allowZero = true): number {
  if (
    !Number.isInteger(value)
    || value < (allowZero ? 0 : 1)
    || value > 0xffff_ffff
  ) {
    throw new RangeError(`${context}: expected ${allowZero ? "a" : "a nonzero"} u32`);
  }
  return value;
}

function checkedU64(value: number | bigint, context: string): bigint {
  if (
    typeof value === "number"
    && (!Number.isSafeInteger(value) || value < 0)
  ) {
    throw new RangeError(`${context}: expected a u64`);
  }
  const result = typeof value === "bigint" ? value : BigInt(value);
  if (result < 0n || result > 0xffff_ffff_ffff_ffffn) {
    throw new RangeError(`${context}: expected a u64`);
  }
  return result;
}

function checkedPointer(
  value: number | bigint,
  ptrWidth: 4 | 8,
  context: string,
  allowZero: boolean,
): number {
  const result = typeof value === "bigint" ? Number(value) : value;
  if (
    (typeof value === "bigint" && BigInt(result) !== value)
    || !Number.isSafeInteger(result)
    || result < (allowZero ? 0 : 1)
    || (ptrWidth === 4 && result > 0xffff_ffff)
  ) {
    throw new RangeError(`${context}: invalid ${ptrWidth * 8}-bit guest pointer`);
  }
  return result;
}

function readPointer(
  memory: ProcessMemorySource,
  ptrWidth: 4 | 8,
  addr: number,
  context: string,
): number {
  checkedMemoryRange(memory, addr, ptrWidth, context);
  const view = processDataView(memory);
  const raw = ptrWidth === 8
    ? view.getBigUint64(addr, true)
    : BigInt(view.getUint32(addr, true));
  return checkedPointer(raw, ptrWidth, context, true);
}

function bytesEqual(actual: Uint8Array, expected: ArrayLike<number>): boolean {
  if (actual.byteLength < expected.length) return false;
  for (let index = 0; index < expected.length; index++) {
    if (actual[index] !== expected[index]) return false;
  }
  return true;
}

export function decodeForkModuleStateDescriptor(
  bytes: Uint8Array,
): ForkModuleStateDescriptor {
  if (bytes.byteLength !== FORK_MODULE_STATE_DESCRIPTOR_SIZE) {
    throw new Error(
      `module-state descriptor has ${bytes.byteLength} bytes, `
      + `expected ${FORK_MODULE_STATE_DESCRIPTOR_SIZE}`,
    );
  }
  if (!bytesEqual(bytes, FORK_MODULE_STATE_DESCRIPTOR_MAGIC)) {
    throw new Error("module-state descriptor has invalid magic");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = view.getUint16(4, true);
  if (version !== FORK_MODULE_STATE_DESCRIPTOR_VERSION) {
    throw new Error(`unsupported module-state descriptor version ${version}`);
  }
  if (view.getUint16(6, true) !== FORK_MODULE_STATE_DESCRIPTOR_SIZE) {
    throw new Error("module-state descriptor declares an invalid size");
  }
  const ptrWidth = view.getUint8(8);
  if (ptrWidth !== 4 && ptrWidth !== 8) {
    throw new Error(`unsupported module-state pointer width ${ptrWidth}`);
  }
  const alignment = view.getUint8(9);
  if (alignment !== FORK_MODULE_STATE_RECORD_ALIGNMENT) {
    throw new Error(`unsupported module-state record alignment ${alignment}`);
  }
  const flags = view.getUint16(10, true);
  if ((flags & ~FORK_MODULE_STATE_KNOWN_FLAGS) !== 0) {
    throw new Error(`unknown module-state descriptor flags 0x${flags.toString(16)}`);
  }
  if ((flags & FORK_MODULE_STATE_REQUIRED_FLAGS) !== FORK_MODULE_STATE_REQUIRED_FLAGS) {
    throw new Error("module-state descriptor omits required ownership features");
  }
  const arenaVersion = view.getUint16(12, true);
  if (arenaVersion !== FORK_MODULE_STATE_ARENA_VERSION) {
    throw new Error(`unsupported module-state arena version ${arenaVersion}`);
  }
  const recordVersion = view.getUint16(14, true);
  if (recordVersion !== FORK_MODULE_STATE_RECORD_VERSION) {
    throw new Error(`unsupported module-state record version ${recordVersion}`);
  }
  const rootPointerWordOffset = view.getUint32(16, true);
  if (rootPointerWordOffset !== FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET) {
    throw new Error(
      `unsupported module-state root-pointer word offset ${rootPointerWordOffset}`,
    );
  }
  if (view.getUint32(20, true) !== 0) {
    throw new Error("module-state descriptor reserved field is nonzero");
  }
  return {
    version,
    ptrWidth,
    alignment,
    flags,
    arenaVersion,
    recordVersion,
    rootPointerWordOffset,
  };
}

export function readForkModuleStateDescriptor(
  module: WebAssembly.Module,
): ForkModuleStateDescriptor {
  const sections = WebAssembly.Module.customSections(module, FORK_MODULE_STATE_SECTION);
  if (sections.length !== 1) {
    throw new Error(
      `expected one ${FORK_MODULE_STATE_SECTION} section, found ${sections.length}`,
    );
  }
  return decodeForkModuleStateDescriptor(new Uint8Array(sections[0]!));
}

const IMPORTED_GLOBAL_TYPE_CODES = new Set<number>([
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F32,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_V128,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
]);

/**
 * Resolve imported-global/table records (format 2) to import-section ordinals
 * by kind, module and name.
 *
 * WHY names, not stored ordinals: tools such as wasm-opt run after fork
 * instrumentation and may remove unused imports or reorder them, which shifts
 * every position. Identities survive. Repeated identities are legal (the
 * instrumenter keeps every declaration), so the k-th record of an identity
 * pairs with the k-th import of that identity, and the counts must match.
 */
class ImportIdentityResolver {
  readonly #byIdentity = new Map<string, number[]>();
  readonly #used = new Map<string, number>();
  readonly #context: string;

  constructor(module: WebAssembly.Module, context: string) {
    this.#context = context;
    // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] WHY the
    // registered reflection: JavaScriptCore compiles fork artifacts, whose
    // imports include an anyref table, but its WebAssembly.Module.imports()
    // throws on them. wasmModuleImports answers from the admitted bytes
    // (see wasm-module-reflection.ts).
    wasmModuleImports(module).forEach((declaration, ordinal) => {
      if (declaration.kind !== "global" && declaration.kind !== "table") return;
      const key = `${declaration.kind}\u0000${declaration.module}\u0000${declaration.name}`;
      const list = this.#byIdentity.get(key) ?? [];
      list.push(ordinal);
      this.#byIdentity.set(key, list);
    });
  }

  next(kind: "global" | "table", moduleName: string, name: string, index: number): number {
    const key = `${kind}\u0000${moduleName}\u0000${name}`;
    const ordinals = this.#byIdentity.get(key) ?? [];
    const used = this.#used.get(key) ?? 0;
    if (used >= ordinals.length) {
      const times = used === 0 ? "" : " that many times";
      throw new Error(
        `${this.#context} record ${index} names ${kind} import ${moduleName}.${name}, `
          + `which the module does not import${times}`,
      );
    }
    this.#used.set(key, used + 1);
    return ordinals[used]!;
  }

  /** Every repeated identity must be covered as many times as it is imported. */
  finish(): void {
    for (const [key, used] of this.#used) {
      const imported = this.#byIdentity.get(key)!.length;
      if (used !== imported) {
        const [kind, moduleName, name] = key.split("\u0000");
        throw new Error(
          `${this.#context} records cover ${used} of ${imported} ${kind} imports named ${moduleName}.${name}`,
        );
      }
    }
  }
}

/**
 * Read the pre-instantiation ownership recipe for imported globals.
 *
 * Immutable imports must be supplied with their saved parent value before
 * WebAssembly instantiation: exported imported Globals and const initializers
 * observe that exact binding and cannot be repaired by a later `global.set`.
 */
export function readForkImportedGlobals(
  module: WebAssembly.Module,
): readonly ForkImportedGlobalState[] {
  const sections = WebAssembly.Module.customSections(
    module,
    WPK_FORK_IMPORTED_GLOBALS_SECTION,
  );
  if (sections.length !== 1) {
    throw new Error(
      `expected one ${WPK_FORK_IMPORTED_GLOBALS_SECTION} section, found ${sections.length}`,
    );
  }
  const bytes = new Uint8Array(sections[0]!);
  if (bytes.byteLength < WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE) {
    throw new Error("imported-global descriptor is truncated");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (
    view.getUint32(0, true)
    !== littleEndianMagic(WPK_FORK_IMPORTED_GLOBALS_MAGIC)
  ) {
    throw new Error("imported-global descriptor has the wrong magic");
  }
  if (view.getUint16(4, true) !== WPK_FORK_IMPORTED_GLOBALS_VERSION) {
    throw new Error(
      `unsupported imported-global descriptor version ${view.getUint16(4, true)}`,
    );
  }
  if (view.getUint16(6, true) !== WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE) {
    throw new Error("imported-global descriptor declares an invalid header size");
  }
  const count = view.getUint32(8, true);
  if (view.getUint32(12, true) !== 0) {
    throw new Error("imported-global descriptor reserved field is nonzero");
  }

  const decoder = new TextDecoder("utf-8", { fatal: true });
  const owners = new Set<number>();
  const globals: ForkImportedGlobalState[] = [];
  let offset = WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE;
  for (let index = 0; index < count; index++) {
    if (offset + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE > bytes.byteLength) {
      throw new Error(`imported-global record ${index} header is truncated`);
    }
    const recordSize = view.getUint32(offset, true);
    const ownerId = view.getUint32(offset + 4, true);
    const typeCode = view.getUint8(offset + 8);
    const flags = view.getUint8(offset + 9);
    const moduleLength = view.getUint32(offset + 12, true);
    const nameLength = view.getUint32(offset + 16, true);
    const reservedZero = view.getUint32(offset + 20, true);
    const expectedSize = WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
      + moduleLength
      + nameLength;
    if (
      recordSize !== expectedSize
      || recordSize < WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE
      || offset + recordSize > bytes.byteLength
    ) {
      throw new Error(`imported-global record ${index} has invalid bounds`);
    }
    checkedU32(ownerId, `imported-global record ${index} owner`, false);
    if (owners.has(ownerId)) {
      throw new Error(`imported-global record ${index} duplicates owner ${ownerId}`);
    }
    owners.add(ownerId);
    if (!IMPORTED_GLOBAL_TYPE_CODES.has(typeCode)) {
      throw new Error(
        `imported-global record ${index} has unknown value type ${typeCode}`,
      );
    }
    if ((flags & ~WPK_FORK_IMPORTED_GLOBALS_KNOWN_FLAGS) !== 0) {
      throw new Error(
        `imported-global record ${index} has unknown flags 0x${flags.toString(16)}`,
      );
    }
    if (view.getUint16(offset + 10, true) !== 0) {
      throw new Error(`imported-global record ${index} reserved field is nonzero`);
    }
    const namesOffset = offset + WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE;
    let moduleName: string;
    let fieldName: string;
    try {
      moduleName = decoder.decode(
        bytes.subarray(namesOffset, namesOffset + moduleLength),
      );
      fieldName = decoder.decode(
        bytes.subarray(
          namesOffset + moduleLength,
          namesOffset + moduleLength + nameLength,
        ),
      );
    } catch {
      throw new Error(`imported-global record ${index} contains invalid UTF-8`);
    }
    if (reservedZero !== 0) {
      throw new Error(`imported-global record ${index} reserved import word is nonzero`);
    }
    globals.push({
      module: moduleName,
      name: fieldName,
      // Resolved below, once the whole descriptor is structurally valid.
      importOrdinal: -1,
      ownerId,
      typeCode,
      mutable: (flags & WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE) !== 0,
      shared: (flags & WPK_FORK_IMPORTED_GLOBALS_FLAG_SHARED) !== 0,
    });
    offset += recordSize;
  }
  if (offset !== bytes.byteLength) {
    throw new Error("imported-global descriptor has trailing bytes");
  }
  const resolver = new ImportIdentityResolver(module, "imported-global");
  globals.forEach((record, index) => {
    record.importOrdinal = resolver.next("global", record.module, record.name, index);
  });
  resolver.finish();
  return globals;
}

const IMPORTED_TABLE_ELEMENT_TYPE_CODES = new Set<number>([
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
]);

/**
 * Read exact import-section coordinates for every application-owned table.
 *
 * A table import is an identity edge in the module graph, not just an initial
 * sequence of elements. The fresh child must wire that edge before
 * instantiation so aliases, active element initializers, and exported imported
 * tables all observe the same reconstructed Table object.
 */
export function readForkImportedTables(
  module: WebAssembly.Module,
): readonly ForkImportedTableState[] {
  const sections = WebAssembly.Module.customSections(
    module,
    WPK_FORK_IMPORTED_TABLES_SECTION,
  );
  if (sections.length !== 1) {
    throw new Error(
      `expected one ${WPK_FORK_IMPORTED_TABLES_SECTION} section, found ${sections.length}`,
    );
  }
  const bytes = new Uint8Array(sections[0]!);
  if (bytes.byteLength < WPK_FORK_IMPORTED_TABLES_HEADER_SIZE) {
    throw new Error("imported-table descriptor is truncated");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (
    view.getUint32(0, true)
    !== littleEndianMagic(WPK_FORK_IMPORTED_TABLES_MAGIC)
  ) {
    throw new Error("imported-table descriptor has the wrong magic");
  }
  if (view.getUint16(4, true) !== WPK_FORK_IMPORTED_TABLES_VERSION) {
    throw new Error(
      `unsupported imported-table descriptor version ${view.getUint16(4, true)}`,
    );
  }
  if (view.getUint16(6, true) !== WPK_FORK_IMPORTED_TABLES_HEADER_SIZE) {
    throw new Error("imported-table descriptor declares an invalid header size");
  }
  const count = view.getUint32(8, true);
  if (view.getUint32(12, true) !== 0) {
    throw new Error("imported-table descriptor reserved field is nonzero");
  }

  const decoder = new TextDecoder("utf-8", { fatal: true });
  const owners = new Set<number>();
  const tables: ForkImportedTableState[] = [];
  let offset = WPK_FORK_IMPORTED_TABLES_HEADER_SIZE;
  for (let index = 0; index < count; index++) {
    if (offset + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE > bytes.byteLength) {
      throw new Error(`imported-table record ${index} header is truncated`);
    }
    const recordSize = view.getUint32(offset, true);
    const ownerId = view.getUint32(offset + 4, true);
    const typeCode = view.getUint8(offset + 8);
    const flags = view.getUint8(offset + 9);
    const moduleLength = view.getUint32(offset + 12, true);
    const nameLength = view.getUint32(offset + 16, true);
    const reservedZero = view.getUint32(offset + 20, true);
    const expectedSize = WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
      + moduleLength
      + nameLength;
    if (
      recordSize !== expectedSize
      || recordSize < WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE
      || offset + recordSize > bytes.byteLength
    ) {
      throw new Error(`imported-table record ${index} has invalid bounds`);
    }
    checkedU32(ownerId, `imported-table record ${index} owner`, false);
    if (owners.has(ownerId)) {
      throw new Error(`imported-table record ${index} duplicates owner ${ownerId}`);
    }
    owners.add(ownerId);
    if (!IMPORTED_TABLE_ELEMENT_TYPE_CODES.has(typeCode)) {
      throw new Error(
        `imported-table record ${index} has unknown element type ${typeCode}`,
      );
    }
    if ((flags & ~WPK_FORK_IMPORTED_TABLES_KNOWN_FLAGS) !== 0) {
      throw new Error(
        `imported-table record ${index} has unknown flags 0x${flags.toString(16)}`,
      );
    }
    if (view.getUint16(offset + 10, true) !== 0) {
      throw new Error(`imported-table record ${index} reserved field is nonzero`);
    }
    const namesOffset = offset + WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE;
    let moduleName: string;
    let fieldName: string;
    try {
      moduleName = decoder.decode(
        bytes.subarray(namesOffset, namesOffset + moduleLength),
      );
      fieldName = decoder.decode(
        bytes.subarray(
          namesOffset + moduleLength,
          namesOffset + moduleLength + nameLength,
        ),
      );
    } catch {
      throw new Error(`imported-table record ${index} contains invalid UTF-8`);
    }
    if (reservedZero !== 0) {
      throw new Error(`imported-table record ${index} reserved import word is nonzero`);
    }
    tables.push({
      module: moduleName,
      name: fieldName,
      // Resolved below, once the whole descriptor is structurally valid.
      importOrdinal: -1,
      ownerId,
      typeCode,
      table64: (flags & WPK_FORK_IMPORTED_TABLES_FLAG_TABLE64) !== 0,
    });
    offset += recordSize;
  }
  if (offset !== bytes.byteLength) {
    throw new Error("imported-table descriptor has trailing bytes");
  }
  const resolver = new ImportIdentityResolver(module, "imported-table");
  tables.forEach((record, index) => {
    record.importOrdinal = resolver.next("table", record.module, record.name, index);
  });
  resolver.finish();
  return tables;
}

export function readForkModuleStateRoot(
  memory: ProcessMemorySource,
  moduleBufferAddr: number,
  ptrWidth: 4 | 8,
): number {
  const moduleBuffer = checkedPointer(
    moduleBufferAddr,
    ptrWidth,
    "module-state module buffer",
    false,
  );
  const root = readPointer(
    memory,
    ptrWidth,
    moduleBuffer + FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET * ptrWidth,
    "module-state root-prefix pointer",
  );
  if (root !== 0 && root % WASM_PAGE_SIZE !== 0) {
    throw new Error("module-state root-prefix pointer is not page-aligned");
  }
  return root;
}

const IMPORTED_GLOBAL_BINDING_KINDS = new Set<number>(
  Object.values(ForkImportedGlobalBindingKind),
);

function importedGlobalBindingFlags(binding: ForkImportedGlobalBinding): number {
  return (binding.mutable ? WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE : 0)
    | (binding.shared ? WPK_FORK_IMPORTED_GLOBALS_FLAG_SHARED : 0);
}

function validateImportedGlobalBinding(
  binding: ForkImportedGlobalBinding,
  context: string,
): void {
  checkedU32(binding.consumerActivation, `${context} consumer activation`);
  checkedU32(binding.consumerOwner, `${context} consumer owner`, false);
  checkedU32(binding.sourceActivation, `${context} source activation`);
  checkedU32(binding.sourceOwner, `${context} source owner`);
  checkedU32(binding.reserved, `${context} reserved field`);
  checkedU32(binding.recipeId, `${context} recipe id`);
  checkedU64(binding.rawBits, `${context} raw bits`);
  if (!IMPORTED_GLOBAL_BINDING_KINDS.has(binding.kind)) {
    throw new Error(`${context}: unknown binding kind ${binding.kind}`);
  }
  if (!IMPORTED_GLOBAL_TYPE_CODES.has(binding.typeCode)) {
    throw new Error(`${context}: unknown value type ${binding.typeCode}`);
  }

  const zeroSource = (): boolean =>
    binding.sourceActivation === 0 && binding.sourceOwner === 0;
  const zeroRaw = (): boolean => binding.rawBits === 0n;
  switch (binding.kind) {
    case ForkImportedGlobalBindingKind.RawNumber:
    case ForkImportedGlobalBindingKind.RawBigInt:
      if (!zeroSource() || binding.reserved !== 0 || binding.recipeId !== 0) {
        throw new Error(`${context}: raw scalar binding has nonzero owner fields`);
      }
      break;
    case ForkImportedGlobalBindingKind.RawReference:
      if (!zeroSource() || binding.reserved !== 0 || !zeroRaw()) {
        throw new Error(`${context}: raw reference binding has nonzero owner fields`);
      }
      break;
    case ForkImportedGlobalBindingKind.ActivationGlobal:
      if (
        binding.sourceOwner === 0
        || binding.reserved !== 0
        || binding.recipeId !== 0
        || !zeroRaw()
      ) {
        throw new Error(`${context}: activation-global binding fields are inconsistent`);
      }
      break;
    case ForkImportedGlobalBindingKind.BaseImport:
      if (
        binding.reserved !== 0
        || !zeroSource()
        || binding.recipeId !== 0
        || !zeroRaw()
      ) {
        throw new Error(`${context}: base-import binding fields are inconsistent`);
      }
      break;
  }
}

/**
 * Encode the process-wide provenance of every imported global declaration.
 *
 * Entries are declaration-owned, while repeated `(module,name)` properties
 * intentionally carry the same raw recipe/provider coordinates. This keeps
 * independent Wasm coercions valid without losing the JavaScript binding that
 * produced them.
 */
export function encodeForkImportedGlobalBindings(
  bindings: readonly ForkImportedGlobalBinding[],
): Uint8Array {
  if (bindings.length > 0xffff_ffff) {
    throw new RangeError("imported-global binding count exceeds u32");
  }
  const payloadSize = WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE
    + bindings.length * WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE;
  if (!Number.isSafeInteger(payloadSize)) {
    throw new RangeError(
      "imported-global binding payload size exceeds JavaScript safe integer",
    );
  }
  const payload = new Uint8Array(payloadSize);
  const view = new DataView(payload.buffer);
  view.setUint32(
    0,
    littleEndianMagic(WPK_FORK_IMPORTED_GLOBAL_BINDINGS_MAGIC),
    true,
  );
  view.setUint16(4, WPK_FORK_IMPORTED_GLOBAL_BINDINGS_VERSION, true);
  view.setUint16(6, WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE, true);
  view.setUint16(8, WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE, true);
  view.setUint16(10, WPK_FORK_IMPORTED_GLOBAL_BINDINGS_KNOWN_FLAGS, true);
  view.setUint32(12, bindings.length, true);
  view.setBigUint64(16, 0n, true);

  let previousKey = "";
  for (const [index, binding] of bindings.entries()) {
    const context = `imported-global binding ${index}`;
    validateImportedGlobalBinding(binding, context);
    const key = `${binding.consumerActivation.toString(16).padStart(8, "0")}:`
      + binding.consumerOwner.toString(16).padStart(8, "0");
    if (key <= previousKey) {
      throw new Error(
        `${context}: consumer declarations must be unique and strictly ordered`,
      );
    }
    previousKey = key;
    const offset = WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE
      + index * WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE;
    view.setUint32(offset, binding.consumerActivation, true);
    view.setUint32(offset + 4, binding.consumerOwner, true);
    view.setUint32(offset + 8, binding.sourceActivation, true);
    view.setUint32(offset + 12, binding.sourceOwner, true);
    view.setUint32(offset + 16, binding.reserved, true);
    view.setUint32(offset + 20, binding.recipeId, true);
    view.setBigUint64(offset + 24, binding.rawBits, true);
    view.setUint8(offset + 32, binding.kind);
    view.setUint8(offset + 33, importedGlobalBindingFlags(binding));
    view.setUint8(offset + 34, binding.typeCode);
  }
  return payload;
}

export function decodeForkImportedGlobalBindings(
  payload: Uint8Array,
  context = "module-state imported-global bindings",
): ForkImportedGlobalBinding[] {
  if (payload.byteLength < WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE) {
    throw new Error(`${context}: payload is truncated`);
  }
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  if (
    view.getUint32(0, true)
    !== littleEndianMagic(WPK_FORK_IMPORTED_GLOBAL_BINDINGS_MAGIC)
  ) {
    throw new Error(`${context}: wrong magic`);
  }
  if (view.getUint16(4, true) !== WPK_FORK_IMPORTED_GLOBAL_BINDINGS_VERSION) {
    throw new Error(`${context}: unsupported version ${view.getUint16(4, true)}`);
  }
  if (
    view.getUint16(6, true) !== WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE
    || view.getUint16(8, true) !== WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE
  ) {
    throw new Error(`${context}: header or entry size is inconsistent`);
  }
  const flags = view.getUint16(10, true);
  if ((flags & ~WPK_FORK_IMPORTED_GLOBAL_BINDINGS_KNOWN_FLAGS) !== 0) {
    throw new Error(`${context}: unknown flags 0x${flags.toString(16)}`);
  }
  const count = view.getUint32(12, true);
  if (view.getBigUint64(16, true) !== 0n) {
    throw new Error(`${context}: reserved header field is nonzero`);
  }
  const expectedSize = WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE
    + count * WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE;
  if (payload.byteLength !== expectedSize) {
    throw new Error(`${context}: entry count is inconsistent with payload size`);
  }

  const bindings: ForkImportedGlobalBinding[] = [];
  let previousKey = "";
  for (let index = 0; index < count; index++) {
    const offset = WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE
      + index * WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE;
    if (view.getUint8(offset + 35) !== 0 || view.getUint32(offset + 36, true) !== 0) {
      throw new Error(`${context} entry ${index}: reserved fields are nonzero`);
    }
    const entryFlags = view.getUint8(offset + 33);
    if ((entryFlags & ~WPK_FORK_IMPORTED_GLOBALS_KNOWN_FLAGS) !== 0) {
      throw new Error(
        `${context} entry ${index}: unknown flags 0x${entryFlags.toString(16)}`,
      );
    }
    const binding: ForkImportedGlobalBinding = {
      consumerActivation: view.getUint32(offset, true),
      consumerOwner: view.getUint32(offset + 4, true),
      sourceActivation: view.getUint32(offset + 8, true),
      sourceOwner: view.getUint32(offset + 12, true),
      reserved: view.getUint32(offset + 16, true),
      recipeId: view.getUint32(offset + 20, true),
      rawBits: view.getBigUint64(offset + 24, true),
      kind: view.getUint8(offset + 32) as ForkImportedGlobalBindingKind,
      mutable: (entryFlags & WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE) !== 0,
      shared: (entryFlags & WPK_FORK_IMPORTED_GLOBALS_FLAG_SHARED) !== 0,
      typeCode: view.getUint8(offset + 34),
    };
    validateImportedGlobalBinding(binding, `${context} entry ${index}`);
    const key = `${binding.consumerActivation.toString(16).padStart(8, "0")}:`
      + binding.consumerOwner.toString(16).padStart(8, "0");
    if (key <= previousKey) {
      throw new Error(
        `${context} entry ${index}: consumer declarations are duplicated or unordered`,
      );
    }
    previousKey = key;
    bindings.push(binding);
  }
  return bindings;
}

const IMPORTED_TABLE_BINDING_KINDS = new Set<number>(
  Object.values(ForkImportedTableBindingKind),
);

function validateImportedTableBinding(
  binding: ForkImportedTableBinding,
  context: string,
): void {
  checkedU32(binding.consumerActivation, `${context} consumer activation`);
  checkedU32(binding.consumerOwner, `${context} consumer owner`, false);
  checkedU32(binding.sourceActivation, `${context} source activation`);
  checkedU32(binding.sourceOwner, `${context} source owner`);
  checkedU32(binding.reserved, `${context} reserved field`);
  if (!IMPORTED_TABLE_BINDING_KINDS.has(binding.kind)) {
    throw new Error(`${context}: unknown binding kind ${binding.kind}`);
  }
  switch (binding.kind) {
    case ForkImportedTableBindingKind.ActivationTable:
      if (binding.sourceOwner === 0 || binding.reserved !== 0) {
        throw new Error(`${context}: activation-table binding fields are inconsistent`);
      }
      break;
    case ForkImportedTableBindingKind.BaseImport:
      if (
        binding.sourceActivation !== 0
        || binding.sourceOwner !== 0
        || binding.reserved !== 0
      ) {
        throw new Error(`${context}: base-import binding fields are inconsistent`);
      }
      break;
  }
}

/**
 * Encode the process-wide identity graph for imported Table declarations.
 *
 * KFMS table records own element contents. This manifest separately owns
 * pre-instantiation identity: every consumer declaration is wired either to a
 * table exported by another activation or re-resolved through the child's
 * exact base import builder. The split avoids copying a full table per
 * activation while preserving aliases.
 */
export function encodeForkImportedTableBindings(
  bindings: readonly ForkImportedTableBinding[],
): Uint8Array {
  if (bindings.length > 0xffff_ffff) {
    throw new RangeError("imported-table binding count exceeds u32");
  }
  const payloadSize = WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE
    + bindings.length * WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE;
  if (!Number.isSafeInteger(payloadSize)) {
    throw new RangeError(
      "imported-table binding payload size exceeds JavaScript safe integer",
    );
  }
  const payload = new Uint8Array(payloadSize);
  const view = new DataView(payload.buffer);
  view.setUint32(
    0,
    littleEndianMagic(WPK_FORK_IMPORTED_TABLE_BINDINGS_MAGIC),
    true,
  );
  view.setUint16(4, WPK_FORK_IMPORTED_TABLE_BINDINGS_VERSION, true);
  view.setUint16(6, WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE, true);
  view.setUint16(8, WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE, true);
  view.setUint16(10, WPK_FORK_IMPORTED_TABLE_BINDINGS_KNOWN_FLAGS, true);
  view.setUint32(12, bindings.length, true);
  view.setBigUint64(16, 0n, true);

  let previousKey = "";
  for (const [index, binding] of bindings.entries()) {
    const context = `imported-table binding ${index}`;
    validateImportedTableBinding(binding, context);
    const key = `${binding.consumerActivation.toString(16).padStart(8, "0")}:`
      + binding.consumerOwner.toString(16).padStart(8, "0");
    if (key <= previousKey) {
      throw new Error(
        `${context}: consumer declarations must be unique and strictly ordered`,
      );
    }
    previousKey = key;
    const offset = WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE
      + index * WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE;
    view.setUint32(offset, binding.consumerActivation, true);
    view.setUint32(offset + 4, binding.consumerOwner, true);
    view.setUint32(offset + 8, binding.sourceActivation, true);
    view.setUint32(offset + 12, binding.sourceOwner, true);
    view.setUint32(offset + 16, binding.reserved, true);
    view.setUint8(offset + 20, binding.kind);
  }
  return payload;
}

export function decodeForkImportedTableBindings(
  payload: Uint8Array,
  context = "module-state imported-table bindings",
): ForkImportedTableBinding[] {
  if (payload.byteLength < WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE) {
    throw new Error(`${context}: payload is truncated`);
  }
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  if (
    view.getUint32(0, true)
    !== littleEndianMagic(WPK_FORK_IMPORTED_TABLE_BINDINGS_MAGIC)
  ) {
    throw new Error(`${context}: wrong magic`);
  }
  if (view.getUint16(4, true) !== WPK_FORK_IMPORTED_TABLE_BINDINGS_VERSION) {
    throw new Error(`${context}: unsupported version ${view.getUint16(4, true)}`);
  }
  if (
    view.getUint16(6, true) !== WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE
    || view.getUint16(8, true) !== WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE
  ) {
    throw new Error(`${context}: header or entry size is inconsistent`);
  }
  const flags = view.getUint16(10, true);
  if ((flags & ~WPK_FORK_IMPORTED_TABLE_BINDINGS_KNOWN_FLAGS) !== 0) {
    throw new Error(`${context}: unknown flags 0x${flags.toString(16)}`);
  }
  const count = view.getUint32(12, true);
  if (view.getBigUint64(16, true) !== 0n) {
    throw new Error(`${context}: reserved header field is nonzero`);
  }
  const expectedSize = WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE
    + count * WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE;
  if (payload.byteLength !== expectedSize) {
    throw new Error(`${context}: entry count is inconsistent with payload size`);
  }

  const bindings: ForkImportedTableBinding[] = [];
  let previousKey = "";
  for (let index = 0; index < count; index++) {
    const offset = WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE
      + index * WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE;
    if (view.getUint8(offset + 21) !== 0 || view.getUint16(offset + 22, true) !== 0) {
      throw new Error(`${context} entry ${index}: reserved fields are nonzero`);
    }
    const binding: ForkImportedTableBinding = {
      consumerActivation: view.getUint32(offset, true),
      consumerOwner: view.getUint32(offset + 4, true),
      sourceActivation: view.getUint32(offset + 8, true),
      sourceOwner: view.getUint32(offset + 12, true),
      reserved: view.getUint32(offset + 16, true),
      kind: view.getUint8(offset + 20) as ForkImportedTableBindingKind,
    };
    validateImportedTableBinding(binding, `${context} entry ${index}`);
    const key = `${binding.consumerActivation.toString(16).padStart(8, "0")}:`
      + binding.consumerOwner.toString(16).padStart(8, "0");
    if (key <= previousKey) {
      throw new Error(
        `${context} entry ${index}: consumer declarations are duplicated or unordered`,
      );
    }
    previousKey = key;
    bindings.push(binding);
  }
  return bindings;
}

export function importedGlobalBindingsForChild(
  records: readonly ForkModuleStateRecord[],
): ForkImportedGlobalBinding[] {
  const matches = records.filter(
    (record) => record.kind === ForkModuleStateRecordKind.ImportedGlobalBindings,
  );
  if (matches.length !== 1) {
    throw new Error(
      `module-state arena has ${matches.length} imported-global binding records; expected one`,
    );
  }
  const record = matches[0]!;
  if (
    record.activationId !== 0
    || record.ownerId !== WPK_FORK_IMPORTED_GLOBAL_BINDINGS_OWNER
  ) {
    throw new Error("module-state imported-global bindings have invalid ownership");
  }
  return decodeForkImportedGlobalBindings(record.payload);
}

export function importedTableBindingsForChild(
  records: readonly ForkModuleStateRecord[],
): ForkImportedTableBinding[] {
  const matches = records.filter(
    (record) => record.kind === ForkModuleStateRecordKind.ImportedTableBindings,
  );
  if (matches.length !== 1) {
    throw new Error(
      `module-state arena has ${matches.length} imported-table binding records; expected one`,
    );
  }
  const record = matches[0]!;
  if (
    record.activationId !== 0
    || record.ownerId !== WPK_FORK_IMPORTED_TABLE_BINDINGS_OWNER
  ) {
    throw new Error("module-state imported-table bindings have invalid ownership");
  }
  return decodeForkImportedTableBindings(record.payload);
}

function decodeForkGlobalSnapshot(
  payload: Uint8Array,
  context = "module-state global",
): ForkGlobalSnapshot {
  if (payload.byteLength < GLOBAL_HEADER_SIZE) {
    throw new Error(`${context}: mutable-global payload is truncated`);
  }
  const valueSizes = new Map<number, number>([
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I32, 4],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64, 8],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F32, 4],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_F64, 8],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_V128, 16],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF, 4],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF, 4],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF, 4],
    [WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF, 4],
  ]);
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const type = view.getUint8(0);
  const expectedValueSize = valueSizes.get(type);
  if (expectedValueSize === undefined) {
    throw new Error(`${context}: unknown mutable-global value type ${type}`);
  }
  const valueSize = view.getUint8(1);
  if (
    valueSize !== expectedValueSize
    || payload.byteLength !== GLOBAL_HEADER_SIZE + expectedValueSize
  ) {
    throw new Error(`${context}: mutable-global value size is inconsistent`);
  }
  if (view.getUint16(2, true) !== 0 || view.getUint32(4, true) !== 0) {
    throw new Error(`${context}: mutable-global reserved fields are nonzero`);
  }
  const value = payload.slice(GLOBAL_HEADER_SIZE);
  const snapshot: ForkGlobalSnapshot = { typeCode: type, value };
  if (
    type === WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF
    || type === WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF
    || type === WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF
    || type === WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF
  ) {
    snapshot.recipeId = new DataView(
      value.buffer,
      value.byteOffset,
      value.byteLength,
    ).getUint32(0, true);
  }
  return snapshot;
}

export function findForkGlobalSnapshot(
  records: readonly ForkModuleStateRecord[],
  activationId: number,
  ownerId: number,
): ForkGlobalSnapshot {
  checkedU32(activationId, "global snapshot activation");
  checkedU32(ownerId, "global snapshot owner", false);
  const matches = records.filter(
    (record) =>
      record.kind === ForkModuleStateRecordKind.MutableGlobal
      && record.activationId === activationId
      && record.ownerId === ownerId,
  );
  if (matches.length !== 1) {
    throw new Error(
      `module-state has ${matches.length} global snapshots for `
      + `${activationId}:${ownerId}; expected one`,
    );
  }
  return decodeForkGlobalSnapshot(
    matches[0]!.payload,
    `module-state global ${activationId}:${ownerId}`,
  );
}
