import { decodeProgramText, type ProgramBytes } from "./program-bytes";
import { FORK_RESUME_MODULE } from "./generated/program-extensions";
import {
  PROCESS_MEMORY_DEFAULT_MAX_PAGES,
  PROCESS_MEMORY_PAGES_PER_THREAD_SLOT,
  PROCESS_MEMORY_WASM_PAGE_SIZE,
  WPK_FORK_CAP_KNOWN_MASK,
  WPK_FORK_CAP_ON_DEMAND_RESUME,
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
 * The most pages Node lets a program have, just under 4 GiB. A program gets
 * this only if its link asks for it with `--max-memory=`; the SDK's default
 * is `DEFAULT_MAX_PAGES`. Browsers have less address space to spare, so they
 * keep to their memory profile (`runtime-memory-profile.ts`).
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
 * Read a signed LEB128 (i32 const init expression). Returns [value, bytesConsumed].
 * Used for `i32.const` immediates in wasm globals. For our purposes, the value
 * is always a positive address < 2^31, but we sign-extend correctly anyway.
 */
function readSLEB128_i32(buf: Uint8Array, off: number): [number, number] {
  let result = 0, shift = 0, pos = off;
  let byte = 0;
  for (;;) {
    byte = buf[pos++];
    result |= (byte & 0x7f) << shift;
    shift += 7;
    if ((byte & 0x80) === 0) break;
  }
  // Sign-extend if the sign bit (0x40) of the last byte is set
  if (shift < 32 && (byte & 0x40) !== 0) {
    result |= ~0 << shift;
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

function skipWasmBlockType(buf: Uint8Array, off: number): number {
  const first = buf[off];
  if (
    first === 0x40 || // empty
    first === 0x7f || // i32
    first === 0x7e || // i64
    first === 0x7d || // f32
    first === 0x7c || // f64
    first === 0x7b || // v128
    first === 0x70 || // funcref
    first === 0x6f    // externref
  ) {
    return off + 1;
  }
  const [, bytes] = readSLEB128_i32(buf, off);
  return off + bytes;
}

function skipVectorMemarg(buf: Uint8Array, off: number): number {
  const [, alignBytes] = readULEB128(buf, off);
  off += alignBytes;
  const [, offsetBytes] = readULEB128(buf, off);
  return off + offsetBytes;
}

function skipPrefixedInstructionImmediate(prefix: number, buf: Uint8Array, off: number): number | null {
  const [subop, subopBytes] = readULEB128(buf, off);
  off += subopBytes;

  if (prefix === 0xfc) {
    switch (subop) {
      // saturating conversions
      case 0:
      case 1:
      case 2:
      case 3:
      case 4:
      case 5:
      case 6:
      case 7:
        return off;
      case 8: { // memory.init dataidx memidx
        const [, dataBytes] = readULEB128(buf, off);
        off += dataBytes;
        const [, memBytes] = readULEB128(buf, off);
        return off + memBytes;
      }
      case 9: { // data.drop dataidx
        const [, dataBytes] = readULEB128(buf, off);
        return off + dataBytes;
      }
      case 10: { // memory.copy dstmem srcmem
        const [, dstBytes] = readULEB128(buf, off);
        off += dstBytes;
        const [, srcBytes] = readULEB128(buf, off);
        return off + srcBytes;
      }
      case 11: { // memory.fill memidx
        const [, memBytes] = readULEB128(buf, off);
        return off + memBytes;
      }
      case 12: { // table.init elemidx tableidx
        const [, elemBytes] = readULEB128(buf, off);
        off += elemBytes;
        const [, tableBytes] = readULEB128(buf, off);
        return off + tableBytes;
      }
      case 13: { // elem.drop elemidx
        const [, elemBytes] = readULEB128(buf, off);
        return off + elemBytes;
      }
      case 14: { // table.copy dst src
        const [, dstBytes] = readULEB128(buf, off);
        off += dstBytes;
        const [, srcBytes] = readULEB128(buf, off);
        return off + srcBytes;
      }
      case 15:
      case 16:
      case 17: {
        // table.grow/table.size/table.fill tableidx
        const [, tableBytes] = readULEB128(buf, off);
        return off + tableBytes;
      }
      default:
        return null;
    }
  }

  if (prefix === 0xfd) {
    if (subop === 12 || subop === 13) return off + 16; // v128.const
    if (subop >= 21 && subop <= 34) return skipVectorMemarg(buf, off); // vector memory ops
    if (subop === 84) return off + 1; // i8x16.shuffle
    if (subop >= 92 && subop <= 99) return off + 1; // lane extraction/replacement
    if (subop >= 112 && subop <= 123) return off + 1;
    if (subop >= 124 && subop <= 131) return off + 1;
    if (subop >= 156 && subop <= 159) return off + 1;
    return off;
  }

  if (prefix === 0xfe) {
    if (subop === 0 || subop === 1) return skipVectorMemarg(buf, off); // memory.atomic.notify/wait32
    if (subop === 2) return skipVectorMemarg(buf, off); // memory.atomic.wait64
    if (subop === 3) return off; // atomic.fence
    if (subop >= 16 && subop <= 79) return skipVectorMemarg(buf, off);
    return null;
  }

  return null;
}

/**
 * Skip an import-section entry's payload at `pos`, returning the new position.
 * `numFuncImports` and `numGlobalImports` are incremented by reference if the
 * entry is a function or global import respectively (caller passes a holder).
 */
function skipImportEntry(
  src: Uint8Array,
  pos: number,
  counts: { funcImports: number; globalImports: number },
): number {
  // module name
  const [modLen, modLenBytes] = readULEB128(src, pos); pos += modLenBytes + modLen;
  // field name
  const [fieldLen, fieldLenBytes] = readULEB128(src, pos); pos += fieldLenBytes + fieldLen;
  const kind = src[pos++];
  if (kind === 0) {
    // function: type index
    counts.funcImports++;
    const [, n] = readULEB128(src, pos); pos += n;
  } else if (kind === 1) {
    // table: reftype + limits
    pos = readWasmValueType(src, pos, "table import type").next;
    pos = readLimits(src, pos).next;
  } else if (kind === 2) {
    // memory: limits
    pos = readLimits(src, pos).next;
  } else if (kind === 3) {
    // global: valtype + mutability
    counts.globalImports++;
    pos = readWasmValueType(src, pos, "global import type").next;
    pos++;
  } else if (kind === 4) {
    // exception tag: attribute byte + function type index
    pos++;
    const [, n] = readULEB128(src, pos); pos += n;
  }
  return pos;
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

/**
 * The fork capability flags a program may claim: the base ABI's flags, and
 * on-demand resume when the program declares `kandelo.fork-resume.v1`.
 *
 * WHY on-demand resume is outside `WPK_FORK_CAP_KNOWN_MASK`: that mask is
 * part of the program digest. The bit is a property of the extension, so a
 * program claims it only beside the declaration, and a host without the
 * extension refuses the declaration before instantiation. These hosts resume
 * it through the kernel's generator (host/src/fork-on-demand-resume.ts).
 */
export function acceptedForkCapabilities(declaresForkResume: boolean): number {
  return declaresForkResume
    ? WPK_FORK_CAP_KNOWN_MASK | WPK_FORK_CAP_ON_DEMAND_RESUME
    : WPK_FORK_CAP_KNOWN_MASK;
}

/**
 * Check that a program's on-demand capability bit and its
 * `kandelo.fork-resume.v1` declaration agree. Returns a failure or null.
 */
export function forkResumeDeclarationFailure(flags: number, declaresForkResume: boolean): string | null {
  const claims = (flags & WPK_FORK_CAP_ON_DEMAND_RESUME) !== 0;
  if (claims && !declaresForkResume) {
    return `on-demand fork resume capability requires importing ${FORK_RESUME_MODULE}`;
  }
  if (!claims && declaresForkResume) {
    return `${FORK_RESUME_MODULE} requires the on-demand resume capability bit 0x${WPK_FORK_CAP_ON_DEMAND_RESUME.toString(16)}`;
  }
  return null;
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
 * Extract the constant value returned by a program's `__abi_version`
 * export, if present. The glue (`libc/glue/channel_syscall.c`) defines this
 * function as a single `i32.const N; end` (often with the standard
 * export-wrapper `call __wasm_call_ctors` prefix). Fork instrumentation can
 * inject its own constants before that return path, so parse the body and only
 * accept an `i32.const` that is returned directly.
 *
 * Used by tests to skip cleanly when cached binaries were built against
 * a different `ABI_VERSION` than the running kernel.
 */
export function extractAbiVersion(programBytes: ProgramBytes): number | null {
  const src = new Uint8Array(programBytes);
  if (src.length < 8) return null;

  let funcImports = 0;
  let abiFuncIndex: number | null = null;
  let codeSectionContent: { offset: number; size: number } | null = null;

  let offset = 8;
  while (offset < src.length) {
    const sectionId = src[offset];
    const [sectionSize, sizeBytes] = readULEB128(src, offset + 1);
    const contentOffset = offset + 1 + sizeBytes;

    if (sectionId === 2) {
      const counts = { funcImports, globalImports: 0 };
      let pos = contentOffset;
      const [importCount, countBytes] = readULEB128(src, pos);
      pos += countBytes;
      for (let i = 0; i < importCount; i++) {
        pos = skipImportEntry(src, pos, counts);
      }
      funcImports = counts.funcImports;
    } else if (sectionId === 7) {
      let pos = contentOffset;
      const [exportCount, countBytes] = readULEB128(src, pos); pos += countBytes;
      for (let i = 0; i < exportCount; i++) {
        const [nameLen, nameLenBytes] = readULEB128(src, pos); pos += nameLenBytes;
        const name = decodeProgramText(WASM_NAME_DECODER, src.subarray(pos, pos + nameLen)); pos += nameLen;
        const kind = src[pos++];
        const [idx, idxBytes] = readULEB128(src, pos); pos += idxBytes;
        if (kind === 0 && name === "__abi_version") {
          abiFuncIndex = idx;
          break;
        }
      }
    } else if (sectionId === 10) {
      codeSectionContent = { offset: contentOffset, size: sectionSize };
    }

    offset = contentOffset + sectionSize;
  }

  if (abiFuncIndex === null || codeSectionContent === null) return null;

  let funcCountPos = codeSectionContent.offset;
  const [funcCount, funcCountBytes] = readULEB128(src, funcCountPos);
  funcCountPos += funcCountBytes;

  function bodyRangeForFunc(funcIndex: number): { start: number; end: number } | null {
    const definedIndex = funcIndex - funcImports;
    if (definedIndex < 0 || definedIndex >= funcCount) return null;

    let pos = funcCountPos;
    for (let i = 0; i < definedIndex; i++) {
      const [bodySize, bodySizeBytes] = readULEB128(src, pos);
      pos += bodySizeBytes + bodySize;
    }
    const [bodySize, bodySizeBytes] = readULEB128(src, pos);
    pos += bodySizeBytes;
    return { start: pos, end: pos + bodySize };
  }

  function skipLocals(pos: number, bodyEnd: number): number | null {
    if (pos >= bodyEnd) return null;
    const [localGroups, localGroupsBytes] = readULEB128(src, pos);
    pos += localGroupsBytes;
    for (let i = 0; i < localGroups; i++) {
      const [, n] = readULEB128(src, pos); pos += n; // count
      try {
        pos = readWasmValueType(src, pos, `function local group ${i}`).next;
      } catch {
        return null;
      }
      if (pos > bodyEnd) return null;
    }
    return pos;
  }

  function extractFromFunc(funcIndex: number, depth = 0): number | null {
    if (depth > 4) return null;
    const range = bodyRangeForFunc(funcIndex);
    if (!range) return null;

    const localsEnd = skipLocals(range.start, range.end);
    if (localsEnd === null) return null;
    let pos = localsEnd;
    const bodyEnd = range.end;

    // Walk instructions and find the constant directly returned by this
    // trivial marker export. wasm-fork-instrument may wrap exported command
    // functions; when the wrapper does `call real_marker; return`, follow it.
    while (pos < bodyEnd) {
      const op = src[pos++];
      if (op === 0x0b) {
        if (pos === bodyEnd) return null;
        continue;
      }
      if (op === 0x41) {
        const [val] = readSLEB128_i32(src, pos);
        const [, n] = readSLEB128_i32(src, pos);
        const next = pos + n;
        if (src[next] === 0x0f || (src[next] === 0x0b && next + 1 === bodyEnd)) {
          return val;
        }
        pos = next;
      } else if (op === 0x10) {
        const [callee, n] = readULEB128(src, pos);
        const next = pos + n;
        if (src[next] === 0x0f || (src[next] === 0x0b && next + 1 === bodyEnd)) {
          const val = extractFromFunc(callee, depth + 1);
          if (val !== null) return val;
        }
        pos = next;
      } else if (op === 0x0c || op === 0x0d || op === 0x12 || op === 0xd2) {
        const [, n] = readULEB128(src, pos);
        pos += n;
      } else if (op === 0x02 || op === 0x03 || op === 0x04) {
        pos = skipWasmBlockType(src, pos);
      } else if (op === 0x0e) {
        const [targetCount, targetCountBytes] = readULEB128(src, pos);
        pos += targetCountBytes;
        for (let i = 0; i <= targetCount; i++) {
          const [, n] = readULEB128(src, pos);
          pos += n;
        }
      } else if (op === 0x11) {
        const [, typeBytes] = readULEB128(src, pos);
        pos += typeBytes;
        const [, tableBytes] = readULEB128(src, pos);
        pos += tableBytes;
      } else if (op === 0x1c) {
        const [typeCount, typeCountBytes] = readULEB128(src, pos);
        pos += typeCountBytes;
        for (let i = 0; i < typeCount; i++) {
          const [, n] = readULEB128(src, pos);
          pos += n;
        }
      } else if ((op >= 0x20 && op <= 0x26) || op === 0xd0) {
        const [, n] = readULEB128(src, pos);
        pos += n;
      } else if (op >= 0x28 && op <= 0x3e) {
        pos = skipVectorMemarg(src, pos);
      } else if (op === 0x3f || op === 0x40) {
        pos++;
      } else if (op === 0x42) {
        const [, n] = readSLEB128_i64(src, pos);
        pos += n;
      } else if (op === 0x43) {
        pos += 4;
      } else if (op === 0x44) {
        pos += 8;
      } else if (op === 0xfc || op === 0xfd || op === 0xfe) {
        const next = skipPrefixedInstructionImmediate(op, src, pos);
        if (next === null) return null;
        pos = next;
      } else {
        // Most scalar numeric/control/parametric instructions have no immediates.
      }
    }
    return null;
  }

  return extractFromFunc(abiFuncIndex);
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
