import { libraryImageOf } from "./library-image";
import { processDataView, processMemoryByteLength, type ProcessMemorySource } from "./process-memory-views";
import { WASM_PAGE_SIZE } from "../shared/constants";
import {
  WPK_FORK_MODULE_STATE_ARENA_VERSION,
  WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE,
  WPK_FORK_MODULE_STATE_FORMAT_MAGIC,
  WPK_FORK_MODULE_STATE_FORMAT_SECTION,
  WPK_FORK_MODULE_STATE_FORMAT_VERSION,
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
} from "../generated/abi";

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
