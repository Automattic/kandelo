import { decodeProgramText, type ProgramBytes } from "./program-bytes";
import {
  PROCESS_MEMORY_DEFAULT_MAX_PAGES,
  PROCESS_MEMORY_PAGES_PER_THREAD_SLOT,
  PROCESS_MEMORY_WASM_PAGE_SIZE,
  WPK_FORK_FRAME_IMPORT_COMMIT,
  WPK_FORK_FRAME_IMPORT_NEXT,
  WPK_FORK_FRAME_IMPORT_RESERVE,
} from "./generated/abi";

/**
 * The linked-frame imports every instrumented activation uses. A module that
 * imports any of them must import all of them. The remaining fork-runtime
 * imports serve optional state and may be absent when a module never uses
 * them (for example after wasm-opt removes unused imports).
 */
export const WPK_FORK_CORE_FRAME_IMPORT_NAMES: readonly string[] = [
  WPK_FORK_FRAME_IMPORT_RESERVE,
  WPK_FORK_FRAME_IMPORT_COMMIT,
  WPK_FORK_FRAME_IMPORT_NEXT,
];

/** WebAssembly page size (64 KiB) */
export const WASM_PAGE_SIZE = PROCESS_MEMORY_WASM_PAGE_SIZE;

export { CH_DATA_SIZE, CH_HEADER_SIZE, CH_TOTAL_SIZE } from "./generated/abi";

/** Default max pages for WebAssembly.Memory */
export const DEFAULT_MAX_PAGES = PROCESS_MEMORY_DEFAULT_MAX_PAGES;

/**
 * The most pages Node lets a program have, just under 4 GiB, unless its link
 * asks for less with `--max-memory=`. Browsers have less address space to
 * spare, so they keep to their memory profile (`runtime-memory-profile.ts`).
 */
export const NODE_MAX_PAGES = 65_535;

/**
 * Default ceiling for the kernel's own wasm address space (1 GiB).
 *
 * The kernel Wasm starts at its memory import's declared minimum and grows
 * on demand; this is a host budget, overridable per host via
 * `KernelConfig.kernelMaxPages`.
 */
export const DEFAULT_KERNEL_MAX_PAGES = 16384;

/** Default process-worker admission input shared by Node and browser hosts. */
export const DEFAULT_MAX_WORKERS = 4;

/**
 * Pages allocated per pthread slot: TLS/control, fork-save/scratch,
 * syscall channel primary, and syscall channel spill.
 */
export const PAGES_PER_THREAD = PROCESS_MEMORY_PAGES_PER_THREAD_SLOT;

/** Return true when bytes start with a WebAssembly module header. */
export function isWasmModuleBytes(programBytes: ProgramBytes): boolean {
  const src = new Uint8Array(programBytes);
  return src.length >= 8 &&
    src[0] === 0x00 &&
    src[1] === 0x61 &&
    src[2] === 0x73 &&
    src[3] === 0x6d &&
    src[4] === 0x01 &&
    src[5] === 0x00 &&
    src[6] === 0x00 &&
    src[7] === 0x00;
}

/**
 * Read an unsigned LEB128 starting at `off`.
 * Returns [value, bytesConsumed].
 */
function readULEB128(buf: Uint8Array, off: number): [number, number] {
  let result = 0, shift = 0, pos = off;
  for (;;) {
    const byte = buf[pos++];
    result |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) break;
    shift += 7;
  }
  return [result, pos - off];
}

/**
 * Read a signed LEB128 (i64 const init expression). Returns [value, bytesConsumed].
 * Returns a bigint to avoid precision loss for wasm64 addresses.
 */
function readSLEB128_i64(buf: Uint8Array, off: number): [bigint, number] {
  let result = 0n, shift = 0n, pos = off;
  let byte = 0;
  for (;;) {
    byte = buf[pos++];
    result |= BigInt(byte & 0x7f) << shift;
    shift += 7n;
    if ((byte & 0x80) === 0) break;
  }
  if (shift < 64n && (byte & 0x40) !== 0) {
    result |= (~0n) << shift;
  }
  return [result, pos - off];
}

export interface WasmValueType {
  /**
   * Leading binary opcode. Fork ABI signatures only compare numeric pointer
   * types, but retaining the leading opcode keeps diagnostics deterministic
   * while the parser skips the complete GC/reference encoding.
   */
  code: number;
  /** Signed heap type for the multi-byte `ref`/`ref null`/`exact` forms. */
  heapType?: number;
  /** Whether a multi-byte reference uses the shared heap-type prefix. */
  shared: boolean;
}

interface ParsedWasmValueType extends WasmValueType {
  next: number;
}

function skipSignedLeb128(
  buf: Uint8Array,
  off: number,
  maxBytes: number,
  context: string,
): number {
  for (let count = 0; count < maxBytes; count++) {
    if (off >= buf.length) throw new Error(`${context} is truncated`);
    if ((buf[off++]! & 0x80) === 0) return off;
  }
  throw new Error(`${context} has an overlong LEB128 encoding`);
}

/**
 * Read one complete value/reference type.
 *
 * Concrete and exact references are multi-byte (`ref[ null] heaptype`), and
 * recursive GC modules can use them in function, table, and global types.
 * Treating every value type as one byte desynchronizes the artifact guard and
 * can make a valid ABI function appear to have an arbitrary signature.
 */
function readWasmValueType(
  buf: Uint8Array,
  off: number,
  context: string,
): ParsedWasmValueType {
  if (off >= buf.length) throw new Error(`${context} is truncated`);
  const code = buf[off++]!;
  switch (code) {
    case 0x7f: // i32
    case 0x7e: // i64
    case 0x7d: // f32
    case 0x7c: // f64
    case 0x7b: // v128
    case 0x75: // nocontref
    case 0x74: // noexnref
    case 0x73: // nofuncref
    case 0x72: // noexternref
    case 0x71: // nullref
    case 0x70: // funcref
    case 0x6f: // externref
    case 0x6e: // anyref
    case 0x6d: // eqref
    case 0x6c: // i31ref
    case 0x6b: // structref
    case 0x6a: // arrayref
    case 0x69: // exnref
    case 0x68: // contref
      return { code, shared: false, next: off };
    case 0x62: // exact heaptype
    case 0x63: // ref null heaptype
    case 0x64: { // ref heaptype
      // Shared abstract heap types add a prefix before the signed heap type.
      const shared = buf[off] === 0x65;
      if (shared) off++;
      const next = skipSignedLeb128(buf, off, 5, `${context} heap type`);
      const [heapType] = readSLEB128_i64(buf, off);
      return {
        code,
        heapType: Number(heapType),
        shared,
        next,
      };
    }
    default:
      throw new Error(
        `${context} has unknown value type 0x${code.toString(16)}`,
      );
  }
}

function hasWasmMagic(src: Uint8Array): boolean {
  return src.length >= 8 &&
    src[0] === 0x00 &&
    src[1] === 0x61 &&
    src[2] === 0x73 &&
    src[3] === 0x6d;
}

// [RUNTIME-WORKAROUND: WEBKIT-TEXTDECODER-WRAPPER-CRASH] One decoder for
// every Wasm name: binaries such as PHP export about 22,000 names, and a
// TextDecoder per name made each process start create thousands of DOM
// wrappers. WebKit's page process crashed in cacheWrapper<TextDecoder>
// during those bursts. The cause is suspected, not a confirmed WebKit
// defect: there is no standalone reduction (docs/browser-support.md, "WebKit
// page-process crash while creating TextDecoders"). decode() without
// `stream` keeps no state.
const WASM_NAME_DECODER = new TextDecoder();

function readName(src: Uint8Array, pos: number): [string, number] {
  const [len, lenBytes] = readULEB128(src, pos);
  pos += lenBytes;
  const name = decodeProgramText(WASM_NAME_DECODER, src.subarray(pos, pos + len));
  return [name, pos + len];
}

export interface WasmFunctionSignature {
  readonly params: readonly number[];
  readonly results: readonly number[];
  /** Complete binary value types, including concrete heap type and nullability. */
  readonly paramTypes: readonly WasmValueType[];
  /** Complete binary value types, including concrete heap type and nullability. */
  readonly resultTypes: readonly WasmValueType[];
}

export interface WasmFunctionImportType {
  readonly module: string;
  readonly name: string;
  /** Ordinal among every import-section entry, regardless of import kind. */
  readonly importOrdinal: number;
  /** Function index assigned by the core Wasm index space. */
  readonly functionIndex: number;
  readonly signature: WasmFunctionSignature;
}

function readLimits(
  src: Uint8Array,
  pos: number,
): {
  flags: number;
  minimum: number;
  maximum: number | null;
  next: number;
} {
  const [flags, flagBytes] = readULEB128(src, pos);
  pos += flagBytes;
  const [minimum, minBytes] = readULEB128(src, pos);
  pos += minBytes;
  let maximum: number | null = null;
  if ((flags & 1) !== 0) {
    const [value, maxBytes] = readULEB128(src, pos);
    pos += maxBytes;
    maximum = value;
  }
  return { flags, minimum, maximum, next: pos };
}

export type DecodedWasmExternalKind =
  | "function"
  | "table"
  | "memory"
  | "global"
  | "tag";

export interface DecodedWasmImportDescriptor {
  readonly module: string;
  readonly name: string;
  readonly kind: DecodedWasmExternalKind;
}

export interface DecodedWasmExportDescriptor {
  readonly name: string;
  readonly kind: DecodedWasmExternalKind;
}

function decodedExternalKind(
  kind: number,
  context: string,
): DecodedWasmExternalKind {
  switch (kind) {
    case 0:
      return "function";
    case 1:
      return "table";
    case 2:
      return "memory";
    case 3:
      return "global";
    case 4:
      return "tag";
    default:
      throw new Error(`${context} has unsupported external kind ${kind}`);
  }
}

/**
 * Decode every import name and kind in declaration order.
 *
 * This is intentionally a binary-section parser rather than
 * `WebAssembly.Module.imports()`: release/resolver guards can inspect binaries
 * built with newer Wasm features than the current JS engine can reflect, and
 * WebKit cannot currently produce descriptors for some valid exception-
 * reference imports. The same parser already validates the richer ABI 43
 * function/global/table contract above.
 */
export function readWasmImportDescriptors(
  programBytes: ProgramBytes,
): readonly DecodedWasmImportDescriptor[] {
  const src = new Uint8Array(programBytes);
  if (!hasWasmMagic(src)) return [];

  const imports: DecodedWasmImportDescriptor[] = [];
  let offset = 8;
  while (offset < src.length) {
    const sectionId = src[offset];
    const [sectionSize, sizeBytes] = readULEB128(src, offset + 1);
    const contentOffset = offset + 1 + sizeBytes;

    if (sectionId === 2) {
      let pos = contentOffset;
      const [importCount, countBytes] = readULEB128(src, pos);
      pos += countBytes;
      for (let i = 0; i < importCount; i++) {
        const [moduleName, afterModule] = readName(src, pos);
        const [fieldName, afterField] = readName(src, afterModule);

        pos = afterField;
        const kind = src[pos++];
        imports.push({
          module: moduleName,
          name: fieldName,
          kind: decodedExternalKind(kind, `import ${moduleName}.${fieldName}`),
        });
        if (kind === 0) {
          const [, n] = readULEB128(src, pos); pos += n;
        } else if (kind === 1) {
          pos = readWasmValueType(src, pos, "table import type").next;
          pos = readLimits(src, pos).next;
        } else if (kind === 2) {
          pos = readLimits(src, pos).next;
        } else if (kind === 3) {
          pos = readWasmValueType(src, pos, "global import type").next;
          pos++;
        } else if (kind === 4) {
          pos++; // tag attribute
          const [, typeBytes] = readULEB128(src, pos); pos += typeBytes;
        }
      }
      break;
    }

    offset = contentOffset + sectionSize;
  }
  return imports;
}

/**
 * Custom-section name carrying the 32-byte ABI-contract digest
 * (`ABI_VERSION` plus the program surface of abi/snapshot.json) a wasm
 * artifact was built against.
 * Stamped by the SDK driver on every executable it links
 * (`crates/kandelo-cc`), on the build machine and inside Kandelo, and by the
 * local-build engine (`tools/xtask/src/build_stamp.rs`,
 * `ABI_CONTRACT_SECTION`) onto every program — kernel, userspace, and every
 * guest. The host reads the kernel's own stamp at init and tells the kernel,
 * which compares each guest's stamp with it at exec, so a structural ABI change can't let a
 * stale guest run against a mismatched kernel even when the ABI version
 * numbers coincide.
 */
export const ABI_CONTRACT_SECTION = "kandelo.abi.contract";

/**
 * Return the payload bytes (after the section name) of the first custom
 * section named `name`, or `null` if the module carries no such section.
 */
export function readWasmCustomSectionPayload(
  programBytes: ProgramBytes,
  name: string,
): Uint8Array | null {
  const src = new Uint8Array(programBytes);
  if (!hasWasmMagic(src)) return null;

  let offset = 8;
  while (offset < src.length) {
    const sectionId = src[offset];
    const [sectionSize, sizeBytes] = readULEB128(src, offset + 1);
    const contentOffset = offset + 1 + sizeBytes;
    const sectionEnd = contentOffset + sectionSize;

    if (sectionId === 0) {
      const [sectionName, afterName] = readName(src, contentOffset);
      if (sectionName === name) {
        return src.subarray(afterName, sectionEnd);
      }
    }

    offset = sectionEnd;
  }
  return null;
}

/**
 * The limits of a module's imported memory, or null when it imports none.
 * A host that creates that memory must give it at least `minimum` pages,
 * which the linker derives from the module's static data and stack.
 */
export function readImportedMemoryLimits(
  programBytes: ProgramBytes,
): { flags: number; minimum: number; maximum: number | null } | null {
  const src = new Uint8Array(programBytes);
  if (src.length < 8) return null;

  // Skip magic + version (8 bytes)
  let offset = 8;
  while (offset < src.length) {
    const sectionId = src[offset];
    const [sectionSize, sizeBytes] = readULEB128(src, offset + 1);
    const contentOffset = offset + 1 + sizeBytes;

    if (sectionId === 2) {
      // Import section — look for memory imports
      let pos = contentOffset;
      const [importCount, countBytes] = readULEB128(src, pos);
      pos += countBytes;
      for (let i = 0; i < importCount; i++) {
        const [modLen, modLenBytes] = readULEB128(src, pos); pos += modLenBytes + modLen;
        const [fieldLen, fieldLenBytes] = readULEB128(src, pos); pos += fieldLenBytes + fieldLen;
        const kind = src[pos++];
        if (kind === 2) {
          const { flags, minimum, maximum } = readLimits(src, pos);
          return { flags, minimum, maximum };
        }
        // Skip non-memory imports
        if (kind === 0) { const [, n] = readULEB128(src, pos); pos += n; }
        else if (kind === 1) {
          pos = readWasmValueType(src, pos, "table import type").next;
          pos = readLimits(src, pos).next;
        }
        else if (kind === 3) {
          pos = readWasmValueType(src, pos, "global import type").next;
          pos++;
        } else if (kind === 4) {
          pos++; // tag attribute
          const [, typeBytes] = readULEB128(src, pos);
          pos += typeBytes;
        }
      }
      break;
    }

    offset = contentOffset + sectionSize;
  }

  return null;
}
