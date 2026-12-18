import { GroupMemoryResources, GroupMemoryResourceError } from "./group-memory-resources";
import { readImportSignatures, type ImportSignature } from "./direct/wasm-import-signatures";
import type { HostDiagnostic } from "./host-diagnostic.js";
import { recordComparisonMemoryShape, lookupComparisonMemoryShape, getSnapshotComparatorModule } from "./process-snapshot-comparator";
import { GroupProcessAddressSpace, ProcessAddressFault, processAddressFromWasm, type ProcessAddressSpace } from "./process-address-space";
import { MemoryGroupProtocolFault } from "./memory-group-protocol";
/**
 * WasmPosixKernel — Loads the kernel Wasm module and provides host
 * import functions that bridge Wasm syscalls to the PlatformIO backend.
 *
 * Host import functions exposed to Wasm:
 *   env.host_open(path_ptr, path_len, flags, mode) -> i64
 *   env.host_close(handle: i64) -> i32
 *   env.host_read(handle: i64, buf_ptr, buf_len) -> i32
 *   env.host_write(handle: i64, buf_ptr, buf_len) -> i32
 *   env.host_append(handle: i64, buf_ptr, buf_len, limit_lo, limit_hi) -> i32
 *   env.host_append_position(handle: i64, written) -> i64
 *   env.host_pread(handle: i64, buf_ptr, buf_len, offset_lo, offset_hi) -> i32
 *   env.host_pwrite(handle: i64, buf_ptr, buf_len, offset_lo, offset_hi) -> i32
 *   env.host_seek(handle: i64, offset_lo, offset_hi, whence) -> i64
 *   env.host_fstat(handle: i64, stat_ptr) -> i32
 *   env.host_statfs(path_ptr, path_len, statfs_ptr) -> i32
 *   env.host_fstatfs(handle, statfs_ptr) -> i32
 *
 * IMPORTANT: Wasm i64 values appear as BigInt in JavaScript.
 */

import type {
  AppendOutcome,
  HostFileOffset,
  KernelConfig,
  PlatformIO,
  StatResult,
  StatfsResult,
  GuestTcpPeer,
  NetworkAddress,
} from "./types";
import { checkedHostFileOffset } from "./file-offset";
import type { PersistentOverlayStorage } from "./vfs/overlay-storage";
import type { ResolvedStore } from "./vfs/resolved-store";
import type { RootfsResolution } from "./vfs/rootfs-lazy-archives";
import { isHostAppendContractError } from "./append-contract";
import { SharedPipeBuffer } from "./shared-pipe-buffer";
import { FramebufferRegistry } from "./framebuffer/registry";
import { KmsRegistry } from "./dri/kms-registry";
import { resolveIoctlContract } from "./ioctl-contract";
import {
  KERNEL_SCRATCH_FD_PAIR_BYTES,
  KERNEL_SCRATCH_SOCKLEN_BYTES,
  NET_READINESS,
  SELECT_FD_SET_BYTES,
  SELECT_FD_SETSIZE,
  STRUCT_SIZE_WASM_DIRENT,
  STRUCT_SIZE_WASM_POLL_FD,
  STRUCT_SIZE_WASM_STAT,
  WASM_STAT_RDEV_OFFSET,
  WASM_STAT_BLKSIZE_OFFSET,
  WASM_STAT_BLOCKS_OFFSET,
  WASM_STAT_BLKSIZE_UNKNOWN,
  WASM_STAT_BLOCKS_UNKNOWN,
  STRUCT_SIZE_WASM_STATFS,
  STATFS_FLAGS,
  WASM_DIRENT_INO_OFFSET,
  WASM_DIRENT_NAME_LENGTH_OFFSET,
  WASM_DIRENT_TYPE_OFFSET,
  WASM_POLL_FD_EVENTS_OFFSET,
  WASM_POLL_FD_FD_OFFSET,
  WASM_POLL_FD_REVENTS_OFFSET,
  CH_ERRNO, CH_RETURN, CH_STATUS, CHANNEL_STATUS_COMPLETE,
  DRI_CLEANUP_COMPLETE,
  PROCESS_MEMORY_ACCESS_READ, PROCESS_MEMORY_ACCESS_WRITE,
} from "./generated/abi";
import { DriCleanupFault } from "./dri/cleanup-fault.js";
import { isKernelExportFailure } from "./kernel-entry-gate.js";
import { DEFAULT_KERNEL_MAX_PAGES, detectPtrWidth, WASM_PAGE_SIZE } from "./constants";
import {
  allocateKernelScratchRegion,
  checkedKernelExportPointer,
  checkedMemoryRange,
  checkedWasmImportMemoryRange,
  checkedWasmPointer,
  intrinsicUint8ArrayView,
  KernelScratchError,
  type KernelScratchRegion,
} from "./kernel-scratch";
import {
  createKernelEntryGatedInstance,
  createKernelEntryScopedInstance,
  KernelEntryGate,
  KernelReentrantEntryError,
} from "./kernel-entry-gate";

export type KernelPointer = number | bigint;

interface WasmPosixKernelRuntimeAccess {
  readonly gate: KernelEntryGate;
  readonly instance: () => WebAssembly.Instance | null;
  readonly memory: () => WebAssembly.Memory | null;
  readonly groupMemory: (resource: bigint) => WebAssembly.Memory;
  /** Hear each backing the kernel drops (`host_group_memory_drop`), by its
   * resource. The kernel ends a group it created by rule, so the owner of
   * the transports learns it here. The listener only detaches host objects. */
  readonly onGroupMemoryDropped: (listener: (resource: bigint) => void) => void;
  /** Compiled kernel module (experimental in-thread kernel instances). */
  readonly module: () => WebAssembly.Module | null;
  /** TLS block size and alignment for in-thread instances, or null. */
  readonly directTls: () => { size: number; align: number } | null;
  /** The kernel module's import signatures (in-thread kernels only). */
  readonly directImports: () => ImportSignature[] | null;
  /** Install the probe for "this Worker holds parked channel requests". */
  readonly setDirectHostInterest: (probe: () => boolean) => void;
  /**
   * Without taking the kernel lock: if Worker generation `owner` holds it,
   * poison it (the Worker died inside kernel code). Returns whether it did;
   * always false for kernels without direct entries.
   */
  readonly directPoisonIfHolder: (owner: number) => boolean;
  /** Without the lock: the Worker generation holding it, or 0. */
  readonly directLockHolder: () => number;
  /** Settles when the kernel lock may have changed hands. */
  readonly waitForDirectLock: () => Promise<void>;
}

// Package-private authority used by kernel-worker.ts. It is intentionally not
// re-exported from the host package entry point.
const wasmPosixKernelRuntimeAccess =
  new WeakMap<WasmPosixKernel, WasmPosixKernelRuntimeAccess>();

/** @internal Dedicated-worker access; never return this from a public API. */
export function getWasmPosixKernelRuntimeAccess(
  kernel: WasmPosixKernel,
): WasmPosixKernelRuntimeAccess {
  const access = intrinsicApply(
    intrinsicWeakMapGet,
    wasmPosixKernelRuntimeAccess,
    [kernel],
  ) as WasmPosixKernelRuntimeAccess | undefined;
  if (access === undefined) {
    throw new Error("unknown WasmPosixKernel runtime");
  }
  return access;
}

const MAX_U64 = (1n << 64n) - 1n;
/**
 * The first host handle a program image is held by (see `#programImages`):
 * far above any handle a `PlatformIO` backend allocates, and still a safe
 * integer.
 */
const PROGRAM_IMAGE_HANDLE_BASE = 2 ** 48;
const intrinsicApply = Reflect.apply;
const intrinsicBigInt = BigInt;
const intrinsicNumber = Number;
const intrinsicNumberIsSafeInteger = Number.isSafeInteger;
const INTRINSIC_NUMBER_MAX_SAFE_INTEGER = Number.MAX_SAFE_INTEGER;
const intrinsicWeakMapGet = WeakMap.prototype.get;
const intrinsicWeakMapSet = WeakMap.prototype.set;
const intrinsicArrayBufferIsView = ArrayBuffer.isView;
const intrinsicArrayBufferByteLength = Object.getOwnPropertyDescriptor(
  ArrayBuffer.prototype,
  "byteLength",
)!.get!;
const intrinsicSharedArrayBufferByteLength =
  typeof SharedArrayBuffer === "undefined"
    ? null
    : Object.getOwnPropertyDescriptor(
      SharedArrayBuffer.prototype,
      "byteLength",
    )!.get!;
const intrinsicDataViewBuffer = Object.getOwnPropertyDescriptor(
  DataView.prototype,
  "buffer",
)!.get!;
const intrinsicDataViewByteOffset = Object.getOwnPropertyDescriptor(
  DataView.prototype,
  "byteOffset",
)!.get!;
const intrinsicDataViewByteLength = Object.getOwnPropertyDescriptor(
  DataView.prototype,
  "byteLength",
)!.get!;
const intrinsicTypedArrayPrototype = Object.getPrototypeOf(
  Uint8Array.prototype,
);
const intrinsicTypedArrayBuffer = Object.getOwnPropertyDescriptor(
  intrinsicTypedArrayPrototype,
  "buffer",
)!.get!;
const intrinsicTypedArrayByteOffset = Object.getOwnPropertyDescriptor(
  intrinsicTypedArrayPrototype,
  "byteOffset",
)!.get!;
const intrinsicTypedArrayByteLength = Object.getOwnPropertyDescriptor(
  intrinsicTypedArrayPrototype,
  "byteLength",
)!.get!;
const IntrinsicUint8Array = Uint8Array;
const IntrinsicWasmInstance = WebAssembly.Instance;
const intrinsicUint8ArrayFill = Uint8Array.prototype.fill;
const IntrinsicInt32Array = Int32Array;
const IntrinsicDataView = DataView;
const IntrinsicWasmMemory = WebAssembly.Memory;
const intrinsicUint8ArraySet = Uint8Array.prototype.set;
const intrinsicUint8ArraySlice = Uint8Array.prototype.slice;
const intrinsicUint8ArraySubarray = Uint8Array.prototype.subarray;
const intrinsicDataViewGetInt16 = DataView.prototype.getInt16;
const intrinsicDataViewGetInt32 = DataView.prototype.getInt32;
const intrinsicDataViewGetUint8 = DataView.prototype.getUint8;
const intrinsicDataViewGetUint32 = DataView.prototype.getUint32;
const intrinsicDataViewSetBigInt64 = DataView.prototype.setBigInt64;
const intrinsicDataViewSetBigUint64 = DataView.prototype.setBigUint64;
const intrinsicDataViewSetInt16 = DataView.prototype.setInt16;
const intrinsicDataViewSetInt32 = DataView.prototype.setInt32;
const intrinsicDataViewSetUint8 = DataView.prototype.setUint8;
const intrinsicDataViewSetUint16 = DataView.prototype.setUint16;
const intrinsicDataViewSetUint32 = DataView.prototype.setUint32;
const intrinsicAtomicsCompareExchange = Atomics.compareExchange;
const intrinsicAtomicsLoad = Atomics.load;
const intrinsicAtomicsStore = Atomics.store;
const intrinsicAtomicsWait = Atomics.wait;
const intrinsicAtomicsNotify = Atomics.notify;
const intrinsicReflectConstruct = Reflect.construct;
const intrinsicObjectCreate = Object.create;
const intrinsicObjectDefineProperty = Object.defineProperty;
const intrinsicObjectFreeze = Object.freeze;
const intrinsicWasmCompile = WebAssembly.compile;
const intrinsicWasmInstantiate = WebAssembly.instantiate;
const intrinsicWasmMemoryBuffer = Object.getOwnPropertyDescriptor(
  WebAssembly.Memory.prototype,
  "buffer",
)!.get!;
const intrinsicWasmInstanceExports = Object.getOwnPropertyDescriptor(
  WebAssembly.Instance.prototype,
  "exports",
)!.get!;

const wasmPosixKernelTestCapability = {};

interface WasmPosixKernelTestHarnessOptions {
  readonly config?: KernelConfig;
  readonly io?: PlatformIO;
  readonly callbacks?: KernelCallbacks;
  readonly instance?: WebAssembly.Instance | null;
  readonly memory?: WebAssembly.Memory | null;
  readonly pointerWidth?: 4 | 8;
  readonly initialized?: boolean;
  readonly engine?: {
    readonly compile: (
      bytes: BufferSource,
    ) => Promise<WebAssembly.Module>;
    readonly instantiate: (
      module: WebAssembly.Module,
      imports: WebAssembly.Imports,
    ) => Promise<WebAssembly.Instance>;
  };
}

interface WasmPosixKernelTestAuthority {
  buildImportObject(memory: WebAssembly.Memory): WebAssembly.Imports;
  writeKernelBytes(
    pointer: KernelPointer,
    capacity: number | bigint,
    bytes: Uint8Array,
  ): void;
  hostFstat(handle: bigint, statPointer: KernelPointer): number;
  hostOpenat(
    dir: bigint,
    namePointer: KernelPointer,
    nameLength: number,
    flags: number,
    mode: number,
  ): bigint;
  hostReaddir(
    handle: bigint,
    direntPointer: KernelPointer,
    namePointer: KernelPointer,
    nameLength: number,
  ): number;
  hostClose(handle: bigint): number;
}

type WasmPosixKernelTestHarness = WasmPosixKernel & {
  readonly testAuthority: WasmPosixKernelTestAuthority;
};

declare const rustLentKernelDestinationBrand: unique symbol;

/**
 * Opaque proof that one host-import destination belongs to this exact kernel
 * generation and carries an explicit Rust-declared capacity.
 *
 * The pointer and ownership record intentionally live only in the module
 * WeakMap below. Structural objects with the same public capacity cannot be
 * used to authorize a write.
 */
interface RustLentKernelDestination {
  readonly [rustLentKernelDestinationBrand]: never;
  readonly capacity: number;
}

interface RustLentKernelDestinationRecord {
  readonly owner: WasmPosixKernel;
  readonly generation: object;
  readonly memory: WebAssembly.Memory;
  readonly pointer: number;
  readonly capacity: number;
  readonly label: string;
  consumed: boolean;
}

const rustLentKernelDestinationRecords =
  new WeakMap<object, RustLentKernelDestinationRecord>();

/**
 * @internal Build a real private-branded wrapper for focused host unit tests.
 *
 * WHY: scratch tests need deterministic fake Wasm exports, but an
 * `Object.create(WasmPosixKernel.prototype)` double has no JavaScript private
 * field brand. The unexported capability keeps this construction path out of
 * supported package entry points and prevents reflective callers from
 * replacing a live generation's Instance or Memory after construction.
 */
export function createWasmPosixKernelTestHarness(
  options: WasmPosixKernelTestHarnessOptions,
): WasmPosixKernelTestHarness {
  return intrinsicReflectConstruct(
    WasmPosixKernel,
    [
      options.config ?? ({} as KernelConfig),
      options.io ?? ({} as PlatformIO),
      options.callbacks,
      wasmPosixKernelTestCapability,
      options,
    ],
  ) as WasmPosixKernelTestHarness;
}

function wasmMemoryBuffer(memory: WebAssembly.Memory): ArrayBufferLike {
  return intrinsicApply(
    intrinsicWasmMemoryBuffer,
    memory,
    [],
  ) as ArrayBufferLike;
}

function wasmInstanceExports(
  instance: WebAssembly.Instance,
): WebAssembly.Exports {
  return intrinsicApply(
    intrinsicWasmInstanceExports,
    instance,
    [],
  ) as WebAssembly.Exports;
}

function bufferByteLength(buffer: ArrayBufferLike): number {
  try {
    return intrinsicApply(
      intrinsicArrayBufferByteLength,
      buffer,
      [],
    ) as number;
  } catch {
    if (intrinsicSharedArrayBufferByteLength !== null) {
      return intrinsicApply(
        intrinsicSharedArrayBufferByteLength,
        buffer,
        [],
      ) as number;
    }
    throw new TypeError("memory buffer is not a genuine attached buffer");
  }
}

function typedArrayBuffer(view: Uint8Array): ArrayBufferLike {
  return intrinsicApply(
    intrinsicTypedArrayBuffer,
    view,
    [],
  ) as ArrayBufferLike;
}

function typedArrayByteOffset(view: Uint8Array): number {
  return intrinsicApply(
    intrinsicTypedArrayByteOffset,
    view,
    [],
  ) as number;
}

function typedArrayByteLength(view: Uint8Array): number {
  return intrinsicApply(
    intrinsicTypedArrayByteLength,
    view,
    [],
  ) as number;
}

function sliceUint8Array(
  view: Uint8Array,
  start?: number,
  end?: number,
): Uint8Array {
  return intrinsicApply(
    intrinsicUint8ArraySlice,
    view,
    end === undefined
      ? start === undefined ? [] : [start]
      : [start ?? 0, end],
  ) as Uint8Array;
}

function subarrayUint8Array(
  view: Uint8Array,
  start: number,
  end?: number,
): Uint8Array {
  return intrinsicApply(
    intrinsicUint8ArraySubarray,
    view,
    end === undefined ? [start] : [start, end],
  ) as Uint8Array;
}

function dataViewGetInt16(
  view: DataView,
  byteOffset: number,
  littleEndian = false,
): number {
  return intrinsicApply(
    intrinsicDataViewGetInt16,
    view,
    [byteOffset, littleEndian],
  ) as number;
}

function dataViewGetInt32(
  view: DataView,
  byteOffset: number,
  littleEndian = false,
): number {
  return intrinsicApply(
    intrinsicDataViewGetInt32,
    view,
    [byteOffset, littleEndian],
  ) as number;
}

function dataViewGetUint8(view: DataView, byteOffset: number): number {
  return intrinsicApply(
    intrinsicDataViewGetUint8,
    view,
    [byteOffset],
  ) as number;
}

function dataViewGetUint32(
  view: DataView,
  byteOffset: number,
  littleEndian = false,
): number {
  return intrinsicApply(
    intrinsicDataViewGetUint32,
    view,
    [byteOffset, littleEndian],
  ) as number;
}

function dataViewSetBigInt64(
  view: DataView,
  byteOffset: number,
  value: bigint,
  littleEndian = false,
): void {
  intrinsicApply(
    intrinsicDataViewSetBigInt64,
    view,
    [byteOffset, value, littleEndian],
  );
}

function dataViewSetBigUint64(
  view: DataView,
  byteOffset: number,
  value: bigint,
  littleEndian = false,
): void {
  intrinsicApply(
    intrinsicDataViewSetBigUint64,
    view,
    [byteOffset, value, littleEndian],
  );
}

function dataViewSetInt16(
  view: DataView,
  byteOffset: number,
  value: number,
  littleEndian = false,
): void {
  intrinsicApply(
    intrinsicDataViewSetInt16,
    view,
    [byteOffset, value, littleEndian],
  );
}

function dataViewSetInt32(
  view: DataView,
  byteOffset: number,
  value: number,
  littleEndian = false,
): void {
  intrinsicApply(
    intrinsicDataViewSetInt32,
    view,
    [byteOffset, value, littleEndian],
  );
}

function dataViewSetUint8(
  view: DataView,
  byteOffset: number,
  value: number,
): void {
  intrinsicApply(intrinsicDataViewSetUint8, view, [byteOffset, value]);
}

function dataViewSetUint16(
  view: DataView,
  byteOffset: number,
  value: number,
  littleEndian = false,
): void {
  intrinsicApply(
    intrinsicDataViewSetUint16,
    view,
    [byteOffset, value, littleEndian],
  );
}

function dataViewSetUint32(
  view: DataView,
  byteOffset: number,
  value: number,
  littleEndian = false,
): void {
  intrinsicApply(
    intrinsicDataViewSetUint32,
    view,
    [byteOffset, value, littleEndian],
  );
}

function signedI64FromWords(offsetLo: number, offsetHi: number): bigint {
  return (intrinsicBigInt(offsetHi | 0) << 32n)
    | intrinsicBigInt(offsetLo >>> 0);
}

/** Reconstruct an unsigned 64-bit value from two 32-bit words (both treated as
 * unsigned). Used for rootfs `blob_id`/`offset`, which are never negative. */
function u64FromWords(lo: number, hi: number): bigint {
  return (intrinsicBigInt(hi >>> 0) << 32n)
    | intrinsicBigInt(lo >>> 0);
}

interface IntrinsicBufferSourceSpan {
  buffer: ArrayBufferLike;
  byteOffset: number;
  byteLength: number;
}

function exactU64(value: number | bigint, field: string): bigint {
  if (typeof value === "bigint") {
    if (value >= 0n && value <= MAX_U64) return value;
  } else if (Number.isSafeInteger(value) && value >= 0) {
    return BigInt(value);
  }
  const error = new Error(
    `EOVERFLOW: ${field} is not exactly representable as an unsigned 64-bit value`,
  ) as Error & { code: string };
  error.code = "EOVERFLOW";
  throw error;
}

function intrinsicBufferSourceSpan(
  source: BufferSource,
): IntrinsicBufferSourceSpan {
  try {
    if (!intrinsicArrayBufferIsView(source)) {
      return {
        buffer: source,
        byteOffset: 0,
        byteLength: intrinsicApply(
          intrinsicArrayBufferByteLength,
          source,
          [],
        ) as number,
      };
    }

    try {
      return {
        buffer: intrinsicApply(
          intrinsicDataViewBuffer,
          source,
          [],
        ) as ArrayBufferLike,
        byteOffset: intrinsicApply(
          intrinsicDataViewByteOffset,
          source,
          [],
        ) as number,
        byteLength: intrinsicApply(
          intrinsicDataViewByteLength,
          source,
          [],
        ) as number,
      };
    } catch {
      return {
        buffer: intrinsicApply(
          intrinsicTypedArrayBuffer,
          source,
          [],
        ) as ArrayBufferLike,
        byteOffset: intrinsicApply(
          intrinsicTypedArrayByteOffset,
          source,
          [],
        ) as number,
        byteLength: intrinsicApply(
          intrinsicTypedArrayByteLength,
          source,
          [],
        ) as number,
      };
    }
  } catch {
    throw new TypeError(
      "kernel WebAssembly bytes must be an attached, genuine BufferSource",
    );
  }
}

function bufferSourceToArrayBuffer(source: BufferSource): ArrayBuffer {
  const span = intrinsicBufferSourceSpan(source);
  let exactView: Uint8Array;
  try {
    exactView = new IntrinsicUint8Array(
      span.buffer,
      span.byteOffset,
      span.byteLength,
    );
  } catch {
    throw new TypeError(
      "kernel WebAssembly bytes must be an attached, genuine BufferSource",
    );
  }

  const snapshot = new IntrinsicUint8Array(span.byteLength);
  intrinsicApply(intrinsicUint8ArraySet, snapshot, [exactView]);
  return intrinsicApply(
    intrinsicTypedArrayBuffer,
    snapshot,
    [],
  ) as ArrayBuffer;
}

/**
 * Map filesystem error codes to negative errno values.
 * Handles both Node.js-style string codes ("ENOENT") and
 * numeric codes from SFSError (2, 17, etc.).
 * Returns -EIO for unknown errors.
 */
const NEG_ERRNO_BY_NAME: Readonly<Record<string, number>> = {
  EPERM: -1,
  ENOENT: -2,
  ESRCH: -3,
  EINTR: -4,
  EIO: -5,
  ENXIO: -6,
  E2BIG: -7,
  ENOEXEC: -8,
  EBADF: -9,
  ECHILD: -10,
  EAGAIN: -11,
  EWOULDBLOCK: -11,
  ENOMEM: -12,
  EACCES: -13,
  EFAULT: -14,
  EBUSY: -16,
  EEXIST: -17,
  EXDEV: -18,
  ENODEV: -19,
  ENOTDIR: -20,
  EISDIR: -21,
  EINVAL: -22,
  ENFILE: -23,
  EMFILE: -24,
  ENOTTY: -25,
  ETXTBSY: -26,
  EFBIG: -27,
  ENOSPC: -28,
  ESPIPE: -29,
  EROFS: -30,
  EMLINK: -31,
  EPIPE: -32,
  ERANGE: -34,
  EDEADLK: -35,
  ENAMETOOLONG: -36,
  ENOSYS: -38,
  ENOTEMPTY: -39,
  ELOOP: -40,
  ENOMSG: -42,
  EIDRM: -43,
  ENODATA: -61,
  EOVERFLOW: -75,
  ENOTSOCK: -88,
  EDESTADDRREQ: -89,
  EMSGSIZE: -90,
  EPROTOTYPE: -91,
  ENOPROTOOPT: -92,
  EPROTONOSUPPORT: -93,
  EOPNOTSUPP: -95,
  ENOTSUP: -95,
  EAFNOSUPPORT: -97,
  EADDRINUSE: -98,
  EADDRNOTAVAIL: -99,
  ENETUNREACH: -101,
  ECONNABORTED: -103,
  ECONNRESET: -104,
  EISCONN: -106,
  ENOTCONN: -107,
  ESHUTDOWN: -108,
  ETIMEDOUT: -110,
  ECONNREFUSED: -111,
  EALREADY: -114,
  EINPROGRESS: -115,
};

export function negErrno(err: unknown): number {
  if (err && typeof err === "object" && "code" in err) {
    const code = (err as { code: string | number }).code;
    // Numeric errno (e.g. `SFSError` from `vfs/vfs-errors.ts`), which uses
    // negative codes (-2 for ENOENT, -17 for EEXIST, etc.)
    if (typeof code === "number" && code !== 0) {
      return code < 0 ? code : -code;
    }
    if (typeof code === "string") {
      const mapped = NEG_ERRNO_BY_NAME[code];
      if (mapped !== undefined) return mapped;
    }
  }
  if (err && typeof err === "object" && "errno" in err) {
    const errno = (err as { errno: unknown }).errno;
    if (typeof errno === "number" && Number.isInteger(errno) && errno !== 0) {
      return errno < 0 ? errno : -errno;
    }
  }
  // Check error message for errno names (e.g. plain Error("ENOENT") from DeviceFS)
  if (err instanceof Error) {
    const name = /^([A-Z][A-Z0-9_]*)\b/.exec(err.message)?.[1];
    if (name !== undefined) {
      const mapped = NEG_ERRNO_BY_NAME[name];
      if (mapped !== undefined) return mapped;
    }
  }
  return -5; // EIO
}

/** Size of the WasmStat struct in bytes (repr(C) layout). */
const WASM_STAT_SIZE = STRUCT_SIZE_WASM_STAT;
/** `host_lstat_components` outcome: anchor i64, stopping errno i32, 4 reserved bytes. */
const HOST_COMPONENT_WALK_OUTCOME_SIZE = 16;

/** Size of the WasmStatfs struct in bytes (repr(C) layout). */
const WASM_STATFS_SIZE = STRUCT_SIZE_WASM_STATFS;

/** Size of the WasmDirent struct: d_ino(u64) + d_type(u32) + d_namlen(u32). */
const WASM_DIRENT_SIZE = STRUCT_SIZE_WASM_DIRENT;

/** A KMS display size in pixels: the size a presenter draws at, or the
 *  connector's preferred mode as the kernel derived it. */
/**
 * A live task's CPU time in nanoseconds (`host_task_cpu_time`), or undefined
 * when the host has no channel for that task.
 */
export type TaskCpuTimeSource = (pid: number, tid: number) => { userNs: bigint; systemNs: bigint } | undefined;

export interface KmsDisplaySize {
  width: number;
  height: number;
}

/** A display reported as a reference grid (CSS pixels over the image's
 *  scale) rather than device pixels, with the image's declared maximum
 *  mode. See `CentralizedKernelWorker.setKmsDisplaySize`. */
export interface KmsDisplayGrid {
  maximum?: { width: number; height: number };
}

/** What a display report resolves with: the connector's preferred mode as
 *  the kernel derived it, and the size presenters draw at (absent until a
 *  visible size has been reported). */
export interface KmsDisplayReportResult {
  mode: KmsDisplaySize;
  display?: KmsDisplaySize;
}

export interface KernelCallbacks {
  onAlarm?: (delayMs: bigint) => number;
  publishOrdinarySignalWork?: (pid: number, tid: number, generation: bigint, work: number, holdForStop: boolean) => number;
  onPosixTimer?: (timerId: number, signo: number, valueMs: number, intervalMs: number) => number;
  onNetListen?: (fd: number, port: number, addr: [number, number, number, number]) => number;
  /** Packed IPv4 source in network byte order, or a negative errno. */
  onUdpSourceAddress?: (destination: [number, number, number, number]) => number;
  onUdpBind?: (handle: number, addr: [number, number, number, number], port: number) => number;
  onUdpUnbind?: (handle: number) => number;
  onStdout?: (data: Uint8Array) => void;
  onStderr?: (data: Uint8Array) => void;
  /**
   * Resolve the wasm `Memory` for `pid`, the source of process-copy and
   * wait-completion imports when `getProcessAddressSpace` is absent.
   * Returning `undefined` means "the process is gone".
   */
  getProcessMemory?: (pid: number) => WebAssembly.Memory | undefined;
  /** Exact current source for process-copy and wait-completion imports. Native
   * Memory keeps its direct-copy/comparison path; virtual roots use checked
   * operations. An absent explicit source never falls back to getProcessMemory.
   * This alone does not enable grouped launch or adapt graphics consumers.
   */
  getProcessAddressSpace?: (pid: number) => ProcessAddressSpace | WebAssembly.Memory | undefined;
  /**
   * The mutation epoch of `pid`'s memory while the process is provably
   * quiescent (every thread parked in a syscall, no vfork child borrowing
   * the memory), or a negative value. Backs `host_proc_quiescent_epoch`;
   * see `CleanStamp` in crates/runtime-core/src/memory.rs. Omitted, the
   * kernel never treats a process as quiescent and compares every mapping.
   */
  getProcessQuiescentEpoch?: (pid: number) => bigint;
  /**
   * The host wrote `pid`'s memory on the kernel's behalf, or released guest
   * code onto it outside the kernel worker's own completion path. The
   * embedder must change the process's mutation epoch.
   */
  onProcessMemoryChanged?: (pid: number) => void;
  /** A host-runtime failure the guest cannot observe through a syscall,
   * delivered as a host_diagnostic message by the worker entry. */
  onHostDiagnostic?: (diagnostic: HostDiagnostic) => void;
  /** A host-internal fault that leaves host state no longer matching the
   * kernel's (a lost final writeback, a DRI/GL release the host could not
   * finish, a native GL deletion or restoration a live renderer refused).
   * The kernel worker makes this its kernel-fatal shutdown; the reporting
   * code then throws the same error. */
  onHostFault?: (fault: Error) => void;
  /**
   * Observe a persistent kernel-realm wrapper of process Memory for weak
   * retirement telemetry. This callback must not retain either argument.
   */
  onProcessMemoryTarget?: (
    memory: WebAssembly.Memory,
    target: object,
  ) => void;
  /**
   * The kernel's kgpu outbox went from empty to non-empty
   * (`host_kgpu_kick`). Called synchronously from inside the kernel entry
   * that queued the record, so it must not re-enter the kernel: it only
   * schedules a later entry that drains the outbox until it is empty.
   */
  onKgpuKick?: () => void;
}

export class WasmPosixKernel {
  private config: KernelConfig;
  private io: PlatformIO;
  private callbacks: KernelCallbacks;
  #instance: WebAssembly.Instance | null = null;
  #module: WebAssembly.Module | null = null;
  #directTls: { size: number; align: number } | null = null;
  #directPoisonIfHolder: ((owner: number) => number) | null = null;
  #directLockHolder: (() => number) | null = null;
  #waitForDirectLock: (() => Promise<void>) | null = null;
  #directImports: ImportSignature[] | null = null;
  #directHostInterest: (() => boolean) | null = null;
  #memory: WebAssembly.Memory | null = null;
  #memoryGeneration: object = intrinsicObjectFreeze({});
  readonly #kernelEntryGate = new KernelEntryGate();
  #kernelPtrWidth: 4 | 8 = 4;
  #testEngine: WasmPosixKernelTestHarnessOptions["engine"] | undefined;
  /**
   * One wrapper owns exactly one kernel Wasm generation.
   *
   * WHY: allocator-owned scratch regions retain the instance, Memory, pointer,
   * and capacity that created them. Replacing only `instance`/`memory` would
   * leave those regions authorized against the old generation. Rejecting a
   * second initialization before it mutates any state keeps that lifetime
   * invariant structural instead of relying on every cached region being
   * remembered during a future reinitialization.
   */
  #initializationState:
    | "uninitialized"
    | "initializing"
    | "initialized" = "uninitialized";
  private sharedPipes = new Map<number, { pipe: SharedPipeBuffer; end: "read" | "write" }>();
  /**
   * The host half of deferred-resource resolution and the scratch store the
   * kernel keeps resolved bytes in (`host_resolve_*`, `host_resolved_store_*`).
   * Installed by the worker at boot; until then the imports report ENOSYS, so
   * the seam is truthfully unbacked.
   */
  #rootfsResolution: RootfsResolution | undefined = undefined;
  #resolvedStore: ResolvedStore | undefined = undefined;
  #kernelWake: ((events: number) => void) | undefined = undefined;
  #taskCpuTime: TaskCpuTimeSource | undefined = undefined;
  #rootfsExportLazyResolver: ((uri: string) => URL) | undefined;
  /**
   * Kandelo exchange input bytes, by source id. Fills `dest` from `offset`
   * and returns the count, `-EAGAIN` while the bytes are being fetched from
   * the side that offered the source, or another negative errno. Until the
   * worker installs one, a read is `EIO`: no source was ever offered.
   */
  #exchangeSourceProvider:
    | ((source: bigint, offset: bigint, dest: Uint8Array) => number)
    | undefined = undefined;
  readonly #groupMemoryResources = new GroupMemoryResources();
  #groupMemoryDropped: ((resource: bigint) => void) | undefined;
  /**
   * Raw VFS image byte window. The Rust kernel parses the `/` image itself — it
   * mounts the image's own filesystem, walks it, and reads its deferred-file
   * section — so the host never builds or encodes a tree. The host resolves no
   * names here: there is exactly one image, so the provider takes only an
   * offset. Until set, `host_image_read` reports ENOSYS, so
   * `kernel_rootfs_load_image` fails rather than reading anything.
   */
  #rootfsImageProvider:
    | ((offset: bigint, dest: Uint8Array) => number)
    | undefined = undefined;
  #persistentOverlayStorage: PersistentOverlayStorage | null = null;
  #persistentOverlayTargetStorage: PersistentOverlayStorage | null = null;
  #persistentOverlayCompactionStorage: PersistentOverlayStorage | null = null;
  #reportedStorageReadFailure = false;
  #reportedStorageSpaceFailure = false;
  #storageReadStaging: Uint8Array | null = null;
  #storageReadStagingInUse = false;
  /**
   * A backend directory iterator may already have advanced before the host
   * bridge discovers that it cannot marshal the returned entry into Wasm
   * memory. Keep that entry here until every output write succeeds so the
   * guest can retry without losing it.
   */
  private pendingDirectoryEntries = new Map<
    number,
    { name: string; type: number; ino: number | bigint }
  >();
  /**
   * Extra host-handle ownership held by regular-file MAP_SHARED backings.
   * The Rust kernel emits host_close only after the last guest descriptor is
   * gone; a mapping retain defers that physical close until its backing is
   * also released.
   */
  private retainedHostFileHandles = new Map<
    number,
    { mappingRefs: number; descriptorClosePending: boolean }
  >();
  /** Active synchronous host_fstat capture used by mmap preflight. */
  private fstatHandleCapture: {
    token: object;
    handle: number | null;
  } | null = null;
  isThreadWorker = false;
  /**
   * Live `/dev/fb0` mappings the kernel has reported via
   * `host_bind_framebuffer`. Renderers (canvas in browser, no-op in
   * Node) read this on each frame.
   */
  readonly framebuffers = new FramebufferRegistry();
  readonly kms = new KmsRegistry();
  /**
   * Merge additional callbacks into the existing set.
   * Existing callbacks not specified in the argument are preserved.
   */
  mergeCallbacks(callbacks: Partial<KernelCallbacks>): void {
    this.callbacks = { ...this.callbacks, ...callbacks };
  }

  /**
   * Run the steps of one DRI/GL release the kernel has already committed.
   * A step that faults leaves host state the kernel can no longer release,
   * so it is a fatal host fault (see DriCleanupFault): latched through
   * onHostFault and thrown with the operation, object, pid and reason. A
   * kernel export failure, or a fault a registry already reported, passes
   * through unchanged.
   */
  private runDriCleanup(pid: number, operation: string, object: string, steps: readonly (() => unknown)[]): void {
    for (const step of steps) {
      try { step(); }
      catch (error) { this.driCleanupFailed(error, pid, operation, object); }
    }
  }

  /** Turn an error caught during a committed DRI/GL release into the fatal
   * host fault described at runDriCleanup. */
  private driCleanupFailed(error: unknown, pid: number, operation: string, object: string): never {
    if (isKernelExportFailure(error) || error instanceof DriCleanupFault) throw error;
    const fault = new DriCleanupFault(operation, pid, object, String((error as Error | null)?.message ?? error), error);
    try { this.callbacks.onHostFault?.(fault); }
    catch (callbackError) { if (isKernelExportFailure(callbackError)) throw callbackError; }
    throw fault;
  }

  #kernelIdentity(value: bigint, label: string): bigint {
    // Wasm i64 imports use signed JS BigInts; preserve unsigned Rust IDs
    // without narrowing through Number or wrapping out-of-range inputs.
    if (typeof value !== "bigint" || value < -0x8000_0000_0000_0000n
        || value > 0xffff_ffff_ffff_ffffn) throw new Error(`Invalid ${label}`);
    const identity = BigInt.asUintN(64, value);
    if (identity === 0n) throw new Error(`Missing ${label}`);
    return identity;
  }

  /**
   * Release every device-side alias owned by one process generation.
   *
   * Normal guest close/unmap paths remain authoritative for device semantics;
   * exec retires address-space aliases while retaining open DRI resources.
   * The exit backstop also releases ownership for traps or forced termination
   * where guest cleanup hooks may never run.
   */
  releaseProcessViews(pid: number, transition: "exit" | "exec" = "exit"): void {
    const operation = `${transition} device-view release`;
    const object = "every framebuffer";
    // This backstop runs exactly when the guest-side release hooks did not:
    // exec, traps, forced termination. The address space is gone either
    // way, so a release that cannot finish is a fatal host fault.
    this.runDriCleanup(pid, operation, object, [
      () => this.framebuffers.unbind(pid),
      () => { if (transition === "exit") this.kms.retirePresenter(pid); },
    ]);
  }

  /**
   * Programs the HOST supplied as bytes (`spawn(programBytes)`), held as host
   * file handles the kernel keeps as the running image's executable
   * (`kernel_process_attach_exe_handle`, `Process::exe` in the kernel).
   *
   * WHY A HANDLE, NOT A COPY: such a program has no file in the namespace,
   * yet the kernel must keep the object a process runs (so `/proc/self/exe`
   * opens it, and the fork module reads the program's fork sections through
   * it). Copying the bytes into kernel memory would cost a whole program per
   * distinct program -- node.wasm is tens of megabytes -- in a memory that
   * never shrinks. A handle onto the bytes this worker already holds costs
   * nothing: the kernel reads it through `host_pread` one request at a time,
   * like any host file, and closes it (`host_close`) when the last
   * description of it goes, which is when the entry here is dropped.
   *
   * Handles come from a range no `PlatformIO` backend issues, so no host file
   * can be mistaken for a program image or the reverse.
   */
  readonly #programImages = new Map<number, Uint8Array>();
  #nextProgramImageHandle = PROGRAM_IMAGE_HANDLE_BASE;

  /**
   * Hold `bytes` as a program image and return the host handle the kernel
   * reads it by. The bytes are referenced, never copied; they must not change
   * while a process can read them, which is what an immutable program buffer
   * already promises.
   */
  registerProgramImage(bytes: Uint8Array): bigint {
    const handle = this.#nextProgramImageHandle++;
    this.#programImages.set(handle, bytes);
    return intrinsicBigInt(handle);
  }

  discardUnclaimedProgramImage(handle: bigint): void {
    if (!this.#programImages.delete(Number(handle))) {
      throw new Error("Program image handle is not owned by this registration");
    }
  }

  /** How many program images the kernel still holds (tests only). */
  get heldProgramImageCount(): number {
    return this.#programImages.size;
  }

  /**
   * Install the host half of deferred-resource resolution and its store. The
   * worker installs them once, when this kernel instance loads its `/`, so
   * the kernel's resolver starts empty with this store.
   */
  setRootfsResolution(resolution: RootfsResolution, store: ResolvedStore): void {
    this.#rootfsResolution = resolution;
    this.#resolvedStore = store;
  }

  /**
   * Where the kernel's `host_kernel_wake` events go: bit 1, background work
   * is pending; bit 2, something a parked reader waits on settled. The
   * handler runs inside a kernel call, so it may only record or schedule.
   */
  setKernelWake(wake: ((events: number) => void) | undefined): void {
    this.#kernelWake = wake;
  }

  /**
   * Where `host_task_cpu_time` reads a live task's CPU time. The source
   * returns undefined for a task it has no channel for (ESRCH).
   */
  setTaskCpuTime(source: TaskCpuTimeSource | undefined): void {
    this.#taskCpuTime = source;
  }

  setRootfsExportLazyResolver(resolve: (uri: string) => URL): void {
    this.#rootfsExportLazyResolver = resolve;
  }

  setExchangeSourceProvider(
    provider: ((source: bigint, offset: bigint, dest: Uint8Array) => number) | undefined,
  ): void {
    this.#exchangeSourceProvider = provider;
  }

  /** Install the raw VFS image byte window. */
  setRootfsImageProvider(
    provider: (offset: bigint, dest: Uint8Array) => number,
  ): void {
    this.#rootfsImageProvider = provider;
  }

  setPersistentOverlayStorage(storage: PersistentOverlayStorage | null): void {
    this.#persistentOverlayStorage = storage;
  }

  setPersistentOverlayTargetStorage(storage: PersistentOverlayStorage | null): void {
    this.#persistentOverlayTargetStorage = storage;
  }

  setPersistentOverlayCompactionStorage(storage: PersistentOverlayStorage | null): void {
    this.#persistentOverlayCompactionStorage = storage;
  }

  withInactiveKifsPair<Result>(
    checkpoint: PersistentOverlayStorage, redo: PersistentOverlayStorage, run: () => Result,
  ): Result {
    // 2026-12-02: Boot can verify a staged pair in a synchronous entry
    // while the legacy mount keeps its exact storage slots for retry.
    const previousCheckpoint = this.#persistentOverlayStorage;
    const previousRedo = this.#persistentOverlayCompactionStorage;
    this.#persistentOverlayStorage = checkpoint;
    this.#persistentOverlayCompactionStorage = redo;
    try { return run(); }
    finally {
      this.#persistentOverlayStorage = previousCheckpoint;
      this.#persistentOverlayCompactionStorage = previousRedo;
    }
  }

  constructor(
    config: KernelConfig,
    io: PlatformIO,
    callbacks?: KernelCallbacks,
  ) {
    this.config = config;
    this.io = io;
    this.callbacks = callbacks ?? {};
    if (arguments[3] === wasmPosixKernelTestCapability) {
      const testRuntime = arguments[4] as
        | WasmPosixKernelTestHarnessOptions
        | undefined;
      if (testRuntime === undefined) {
        throw new Error("missing WasmPosixKernel test runtime");
      }
      this.#instance = testRuntime.instance ?? null;
      this.#memory = testRuntime.memory ?? null;
      this.#kernelPtrWidth = testRuntime.pointerWidth ?? 4;
      this.#testEngine = testRuntime.engine;
      if (
        testRuntime.initialized
          ?? (
            testRuntime.instance !== undefined
            || testRuntime.memory !== undefined
          )
      ) {
        this.#initializationState = "initialized";
      }
    }
    intrinsicApply(
      intrinsicWeakMapSet,
      wasmPosixKernelRuntimeAccess,
      [
        this,
        {
          gate: this.#kernelEntryGate,
          instance: () => this.#instance,
          memory: () => this.#memory,
          groupMemory: (resource: bigint) => this.#groupMemoryResources.memory(resource),
          onGroupMemoryDropped: (listener: (resource: bigint) => void) => { this.#groupMemoryDropped = listener; },
          module: () => this.#module,
          directTls: () => this.#directTls,
          directImports: () => this.#directImports,
          setDirectHostInterest: (probe: () => boolean) => { this.#directHostInterest = probe; },
          directPoisonIfHolder: (owner: number) => this.#directPoisonIfHolder?.(owner) === 1,
          directLockHolder: () => this.#directLockHolder?.() ?? 0,
          waitForDirectLock: () => this.#waitForDirectLock?.() ?? Promise.resolve(),
        },
      ],
    );
    if (arguments[3] === wasmPosixKernelTestCapability) {
      intrinsicObjectDefineProperty(this, "testAuthority", {
        configurable: false,
        enumerable: false,
        writable: false,
        value: this.#createTestAuthority(),
      });
    }
  }

  /**
   * Expose only the six white-box operations used by focused tests.
   *
   * WHY: a Proxy would retain the kernel object as its mutation target and
   * bind every otherwise-unhandled method to that target. The frozen
   * method-only companion exposes no raw Instance, Memory, gate, scratch
   * region, getter, or arbitrary property dispatch. Its six retained closures
   * are intentional test-generation authority and exist only on an object
   * produced with the module-secret constructor capability.
   */
  #createTestAuthority(): WasmPosixKernelTestAuthority {
    const authority = intrinsicObjectCreate(
      null,
    ) as WasmPosixKernelTestAuthority;
    const defineMethod = (
      name: keyof WasmPosixKernelTestAuthority,
      value: Function,
    ): void => {
      intrinsicObjectDefineProperty(authority, name, {
        configurable: false,
        enumerable: true,
        writable: false,
        value,
      });
    };
    defineMethod(
      "buildImportObject",
      (memory: WebAssembly.Memory) => this.#buildImportObject(memory),
    );
    defineMethod(
      "writeKernelBytes",
      (
        pointer: KernelPointer,
        capacity: number | bigint,
        bytes: Uint8Array,
      ) => this.#writeKernelBytes(
        this.#rustLentKernelDestination(
          pointer,
          capacity,
          "test kernel destination",
        ),
        bytes,
      ),
    );
    defineMethod(
      "hostFstat",
      (handle: bigint, statPointer: KernelPointer) => {
        try {
          return this.#hostFstat(
            handle,
            this.#rustLentKernelDestination(
              statPointer,
              WASM_STAT_SIZE,
              "test host_fstat destination",
            ),
          );
        } catch {
          return -14; // EFAULT
        }
      },
    );
    defineMethod(
      "hostOpenat",
      (
        dir: bigint,
        namePointer: KernelPointer,
        nameLength: number,
        flags: number,
        mode: number,
      ) => this.#hostOpenat(dir, namePointer, nameLength, flags, mode),
    );
    defineMethod(
      "hostReaddir",
      (
        handle: bigint,
        direntPointer: KernelPointer,
        namePointer: KernelPointer,
        nameLength: number,
      ) => {
        try {
          return this.#hostReaddir(
            handle,
            this.#rustLentKernelDestination(
              direntPointer,
              WASM_DIRENT_SIZE,
              "test host_readdir dirent destination",
            ),
            this.#rustLentKernelDestination(
              namePointer,
              nameLength,
              "test host_readdir name destination",
            ),
          );
        } catch {
          return -14; // EFAULT
        }
      },
    );
    defineMethod(
      "hostClose",
      (handle: bigint) => this.#hostClose(handle),
    );
    return intrinsicObjectFreeze(authority);
  }

  getKernelPtrWidth(): 4 | 8 {
    return this.#kernelPtrWidth;
  }

  toKernelPtr(value: number | bigint): KernelPointer {
    const numberValue = checkedWasmPointer(
      value,
      this.#kernelPtrWidth,
      "kernel export pointer",
    );
    return this.#kernelPtrWidth === 8 ? BigInt(numberValue) : numberValue;
  }

  /**
   * Losslessly convert one kernel `usize` value for a host API that stores an
   * address, offset, or length as a JavaScript number.
   *
   * WHY: `Number(bigint)` silently rounds above MAX_SAFE_INTEGER and bitwise
   * operators silently discard every bit above bit 31. Device metadata is not
   * scratch, but it still must not alias a different process-memory range.
   */
  #checkedKernelIndex(value: KernelPointer, field: string): number {
    return checkedWasmPointer(value, this.#kernelPtrWidth, field);
  }

  #checkedKernelSpan(
    offsetValue: KernelPointer,
    lengthValue: KernelPointer,
    limit: number,
    field: string,
  ): { offset: number; length: number; end: number } {
    const offset = this.#checkedKernelIndex(offsetValue, `${field} offset`);
    const length = this.#checkedKernelIndex(lengthValue, `${field} length`);
    if (!Number.isSafeInteger(limit) || limit < 0) {
      throw new KernelScratchError(`${field} has an invalid capacity`);
    }
    const end = offset + length;
    if (!Number.isSafeInteger(end) || end < offset || end > limit) {
      throw new KernelScratchError(`${field} exceeds its declared capacity`);
    }
    return { offset, length, end };
  }

  /**
   * Begin capturing the concrete host handle used by one synchronous fstat.
   *
   * WHY: the worker must invoke the kernel export directly inside its active
   * scratch lease; accepting an opaque callback here would let a primitive
   * scratch address cross a boundary that cannot revoke it. The token makes
   * the begin/finish pair exact while a `finally` at the caller preserves the
   * synchronous capture lifetime.
   */
  beginFstatHandleCapture(): object {
    if (this.fstatHandleCapture) {
      throw new Error("nested host fstat handle capture");
    }
    const token = {};
    this.fstatHandleCapture = { token, handle: null };
    return token;
  }

  /**
   * Finish the exact synchronous fstat capture started by the matching token.
   */
  finishFstatHandleCapture(token: object): number | null {
    const capture = this.fstatHandleCapture;
    if (!capture || capture.token !== token) {
      throw new Error("mismatched host fstat handle capture");
    }
    this.fstatHandleCapture = null;
    return capture.handle;
  }

  /** Retain one mapping-owned reference to an existing host file handle. */
  retainHostFileHandle(handle: number): void {
    if (!Number.isSafeInteger(handle) || handle < 0) {
      throw new Error(`invalid host file handle ${handle}`);
    }
    const retained = this.retainedHostFileHandles.get(handle);
    if (retained) {
      if (retained.descriptorClosePending) {
        throw new Error(`cannot retain closed host file handle ${handle}`);
      }
      retained.mappingRefs++;
      return;
    }
    this.retainedHostFileHandles.set(handle, {
      mappingRefs: 1,
      descriptorClosePending: false,
    });
  }

  /**
   * Release one mapping-owned reference. If the guest descriptor lifetime
   * ended first, this performs the deferred physical backend close.
   */
  releaseHostFileHandle(handle: number): number {
    const retained = this.retainedHostFileHandles.get(handle);
    if (!retained || retained.mappingRefs <= 0) return -9; // EBADF
    retained.mappingRefs--;
    if (retained.mappingRefs > 0) return 0;
    this.retainedHostFileHandles.delete(handle);
    if (!retained.descriptorClosePending) return 0;
    try {
      return this.io.close(handle);
    } catch (e) {
      return negErrno(e);
    }
  }

  #createKernelMemory(pointerWidth: 4 | 8): WebAssembly.Memory {
    // The ceiling is a host budget, not a kernel requirement: the kernel Wasm
    // starts at 24 pages and grows on demand. Engines that charge a declared
    // `maximum` against a reservation pool pass a smaller one.
    const maximumPages = this.config.kernelMaxPages ?? DEFAULT_KERNEL_MAX_PAGES;
    if (!Number.isSafeInteger(maximumPages) || maximumPages < 24) {
      throw new Error(`invalid kernel maximum pages: ${maximumPages}`);
    }
    const memory = pointerWidth === 8
      ? new IntrinsicWasmMemory({
          initial: 24n,
          maximum: intrinsicBigInt(maximumPages),
          shared: true,
          address: "i64",
        } as unknown as WebAssembly.MemoryDescriptor)
      : new IntrinsicWasmMemory({
          // The linker minimum is 24 pages; the ceiling remains the host budget.
          initial: 24,
          maximum: maximumPages,
          shared: true,
        });
    recordComparisonMemoryShape(memory, pointerWidth, true, maximumPages);
    return memory;
  }

  /**
   * Push one PS/2 mouse packet into the kernel's `/dev/input/mice`
   * queue. Silently dropped if the kernel module hasn't been
   * instantiated yet — a canvas can fire `mousemove` before the program
   * registers the device. `dy` is in PS/2 sense (positive-up); the
   * caller must invert browser deltaY before calling.
   */
  injectMouseEvent(dx: number, dy: number, buttons: number): void {
    this.#kernelEntryGate.runOrDeferVoidIngress(
      "mouse input",
      (scope) => {
        if (!this.#instance) return;
        const scoped = createKernelEntryScopedInstance(
          this.#instance,
          scope,
        );
        const inject = scoped.exports.kernel_inject_mouse_event as
          | ((dx: number, dy: number, buttons: number) => void)
          | undefined;
        if (!inject) return;
        inject(dx, dy, buttons);
      },
    );
  }

  // ---------------------------------------------------------------------------
  // /dev/dsp — host-drained PCM audio
  // ---------------------------------------------------------------------------

  /**
   * Lazily-allocated kernel-memory scratch region for audio drains. We
   * allocate on first use so the kernel module doesn't reserve audio
   * memory in processes that never play sound. ~64 KiB is comfortably
   * larger than any single drain call would ask for.
   */
  #audioScratchRegion: KernelScratchRegion | null = null;
  private static readonly AUDIO_SCRATCH_SIZE = 65536;
  #apiScratchRegion: KernelScratchRegion | null = null;
  private static readonly API_SCRATCH_SIZE = 65536;

  #requireApiScratch(): KernelScratchRegion {
    if (this.#apiScratchRegion) return this.#apiScratchRegion;
    if (!this.#memory) {
      throw new Error("kernel memory is not initialized");
    }
    const allocator = this.#instance?.exports.kernel_alloc_scratch as
      | ((size: number) => KernelPointer)
      | undefined;
    if (!allocator) {
      throw new Error("kernel is missing its scratch allocator");
    }
    this.#apiScratchRegion = allocateKernelScratchRegion(
      this.#memory,
      allocator,
      WasmPosixKernel.API_SCRATCH_SIZE,
      this.#kernelPtrWidth,
      "kernel public API scratch",
      this.#instance!,
    );
    return this.#apiScratchRegion;
  }

  #ensureAudioScratch(): boolean {
    if (this.#audioScratchRegion) return true;
    if (!this.#memory) return false;
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    const alloc = exports?.kernel_alloc_scratch as
      | ((size: number) => bigint | number)
      | undefined;
    if (!alloc) return false;
    try {
      this.#audioScratchRegion = allocateKernelScratchRegion(
        this.#memory,
        alloc,
        WasmPosixKernel.AUDIO_SCRATCH_SIZE,
        this.#kernelPtrWidth,
        "kernel audio scratch",
        this.#instance!,
      );
      return true;
    } catch {
      return false;
    }
  }

  /**
   * Drain up to `out.byteLength` bytes of PCM audio buffered in
   * `/dev/dsp` into the host-provided buffer. Returns the number of
   * bytes copied. Reads stop at whole-frame boundaries so the host
   * never receives a torn L/R pair.
   *
   * Returns 0 if the kernel hasn't been instantiated, no scratch
   * buffer can be allocated, or the ring is empty — the caller doesn't
   * have to special-case any of those.
   */
  drainAudio(out: Uint8Array): number {
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    if (
      typeof exports?.kernel_drain_audio !== "function"
      || !this.#memory
      || !this.#ensureAudioScratch()
    ) return 0;
    // Cap the request at our scratch size. Typical drain rates
    // (~22 ms of stereo S16 @ 44.1 kHz = ~7.7 KiB per call) are well
    // under the cap; callers needing more invoke drainAudio in a loop.
    const region = this.#audioScratchRegion!;
    const want = Math.min(typedArrayByteLength(out), region.capacity);
    return region.withLease((scratch) => {
      const n = scratch.invokeKernelExport("kernel_drain_audio", [
        scratch.exportPointer(0, want),
        want,
      ]);
      if (!Number.isSafeInteger(n) || n < 0 || n > want) return 0;
      if (n > 0) scratch.copyTo(out, 0, 0, n);
      return n;
    });
  }

  /**
   * Currently-configured `/dev/dsp` sample rate (Hz). 0 if the kernel
   * isn't instantiated yet.
   */
  audioSampleRate(): number {
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    const fn = exports?.kernel_audio_sample_rate as (() => number) | undefined;
    return fn ? fn() : 0;
  }

  /**
   * Currently-configured `/dev/dsp` channel count (1 = mono, 2 = stereo).
   * 0 if the kernel isn't instantiated yet.
   */
  audioChannels(): number {
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    const fn = exports?.kernel_audio_channels as (() => number) | undefined;
    return fn ? fn() : 0;
  }

  /**
   * Bytes currently buffered in the `/dev/dsp` ring. Lets the host
   * estimate how much audio is queued ahead of the AudioContext clock.
   */
  audioPending(): number {
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    const fn = exports?.kernel_audio_pending as (() => number) | undefined;
    return fn ? fn() : 0;
  }

  registerSharedPipe(handle: number, sab: SharedArrayBuffer, end: "read" | "write"): void {
    this.sharedPipes.set(handle, { pipe: SharedPipeBuffer.fromSharedBuffer(sab), end });
  }

  unregisterSharedPipe(handle: number): void {
    this.sharedPipes.delete(handle);
  }

  /** Returns all registered shared pipes (for transferring during exec). */
  getSharedPipes(): Map<number, { pipe: SharedPipeBuffer; end: "read" | "write" }> {
    return this.sharedPipes;
  }

  /**
   * Load and instantiate the kernel Wasm module exactly once.
   *
   * @param wasmBytes - The compiled kernel Wasm binary
   */
  async init(wasmBytes: BufferSource): Promise<void> {
    this.#beginInitialization();
    try {
      const { module, pointerWidth } =
        await this.#compileKernelModule(wasmBytes);
      this.#kernelPtrWidth = pointerWidth;
      const memory = this.#createKernelMemory(pointerWidth);
      this.#memoryGeneration = intrinsicObjectFreeze({});
      this.#memory = memory;
      const importObject = this.#buildImportObject(memory);
      const rawInstance =
        this.#testEngine === undefined
          ? await intrinsicApply(
              intrinsicWasmInstantiate,
              WebAssembly,
              [module, importObject],
            ) as WebAssembly.Instance
          : await this.#testEngine.instantiate(module, importObject);
      this.#instance = createKernelEntryGatedInstance(
        rawInstance,
        this.#kernelEntryGate,
      );
      this.#module = module;
      // Experimental in-thread kernel (`direct-entry` kernels only): every
      // entry from this Worker takes the big kernel lock that process
      // Workers take in their own kernel instances. Recursive for this
      // Worker, so nested export calls inside one ingress are free of
      // self-deadlock. Kernels without the export keep today's behavior.
      const rawExports = rawInstance.exports as Record<string, unknown>;
      if (
        typeof rawExports.kernel_direct_bkl_enter === "function"
        && typeof rawExports.kernel_direct_bkl_exit === "function"
      ) {
        const enter = rawExports.kernel_direct_bkl_enter as () => void;
        const exit = rawExports.kernel_direct_bkl_exit as () => void;
        const setInterest = rawExports.kernel_direct_set_host_interest as ((v: number) => void) | undefined;
        const tryEnter = rawExports.kernel_direct_bkl_try_enter as (() => number) | undefined;
        const lockAddress = rawExports.kernel_direct_bkl_addr as (() => number) | undefined;
        // Resolves when the lock word changes, or after 2 ms: an unlock that
        // had no sleeping waiter does not notify, so the timeout is the
        // retry tick while a process Worker holds the lock.
        const waitForRelease = lockAddress
          ? (): Promise<void> => {
            const memory = this.#memory;
            if (memory === null) return Promise.resolve();
            const address = lockAddress();
            if (address % 4 !== 0 || address + 4 > memory.buffer.byteLength) {
              throw new Error(`kernel lock address ${address} is outside kernel memory`);
            }
            const word = new Int32Array(memory.buffer, address, 1);
            const waited = Atomics.waitAsync(word, 0, Atomics.load(word, 0), 2);
            return waited.async ? waited.value.then(() => undefined) : Promise.resolve();
          }
          : undefined;
        this.#waitForDirectLock = waitForRelease ?? null;
        const lockHolder = rawExports.kernel_direct_lock_holder;
        if (typeof lockHolder === "function") this.#directLockHolder = lockHolder as () => number;
        let depth = 0;
        this.#kernelEntryGate.setKernelLock({
          enter: () => { enter(); depth++; },
          tryEnter: tryEnter && lockAddress
            ? () => {
              if (tryEnter() !== 1) return false;
              depth++;
              return true;
            }
            : undefined,
          waitForRelease,
          exit: () => {
            // Last act of an outermost entry, still under the lock: tell
            // direct entries whether this Worker holds parked requests.
            if (depth === 1 && setInterest && this.#directHostInterest) {
              setInterest(this.#directHostInterest() ? 1 : 0);
            }
            depth--;
            exit();
          },
        });
        // Raw, like the lock's enter and exit: it must run while a dead
        // Worker holds the lock, so it cannot go through a locked entry.
        // It touches only the lock's atomics.
        const poisonIfHolder = rawExports.kernel_direct_poison_if_holder;
        if (typeof poisonIfHolder === "function") {
          this.#directPoisonIfHolder = poisonIfHolder as (owner: number) => number;
        }
        const size = rawExports.__tls_size as WebAssembly.Global | undefined;
        const align = rawExports.__tls_align as WebAssembly.Global | undefined;
        this.#directTls = {
          size: Number(size?.value ?? 0),
          align: Number(align?.value ?? 1),
        };
        this.#directImports = readImportSignatures(bufferSourceToArrayBuffer(wasmBytes));
      }
      this.#initializationState = "initialized";
      this.#publishHostDirectoryRoots();
    } catch (error) {
      this.#abortInitialization(error);
    }
  }

  /**
   * Publish this host's directory anchors to the kernel.
   *
   * The kernel owns the POSIX namespace. To reach a host filesystem at all it
   * needs a directory handle to start from, and only the host can issue one —
   * so this runs once, as soon as there is an instance to call, and hands the
   * kernel one handle per host-backed mount.
   *
   * The payload is self-describing: an 8-byte little-endian handle, then the
   * mount's canonical guest path, then a NUL. Records carry their prefix
   * rather than relying on position because this host sorts its mounts by
   * prefix length and so does not share an index space with the separate
   * prefix list the worker publishes.
   *
   * A host with no host-backed mount publishes nothing, and the kernel then
   * calls none of the directory family — which is every browser host, since
   * the browser has no host-backed mounts beneath the kernel-owned `/`.
   */
  #publishHostDirectoryRoots(): void {
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    // A kernel that predates the export simply has no host directory
    // capability, which is a real boundary rather than something to patch.
    if (typeof exports?.kernel_rootfs_set_foreign_mount_roots !== "function") {
      return;
    }
    const roots = this.io.foreignMountRoots();
    if (roots.length === 0) return;

    const encoder = new TextEncoder();
    const records = roots.map((r) => encoder.encode(r.prefix));
    const total = records.reduce((n, bytes) => n + 8 + bytes.length + 1, 0);
    const payload = new IntrinsicUint8Array(total);
    const view = new IntrinsicDataView(typedArrayBuffer(payload));
    let offset = 0;
    for (let i = 0; i < roots.length; i++) {
      dataViewSetBigInt64(view, offset, BigInt(roots[i]!.handle), true);
      offset += 8;
      payload.set(records[i]!, offset);
      offset += records[i]!.length;
      payload[offset] = 0;
      offset += 1;
    }

    this.#requireApiScratch().withLease((scratch) => {
      scratch.copyFrom(payload, 0, 0, total);
      scratch.invokeKernelExport("kernel_rootfs_set_foreign_mount_roots", [
        scratch.exportPointer(0, total),
        total,
      ]);
    });
  }

  #beginInitialization(): void {
    if (this.#initializationState === "initializing") {
      throw new Error("kernel initialization is already in progress");
    }
    if (this.#initializationState === "initialized") {
      throw new Error(
        "kernel is already initialized; create a new WasmPosixKernel " +
          "for a different kernel generation",
      );
    }
    this.#initializationState = "initializing";
  }

  async #compileKernelModule(
    wasmBytes: BufferSource,
  ): Promise<{ module: WebAssembly.Module; pointerWidth: 4 | 8 }> {
    // WHY: view subclasses can spoof public span getters. Pointer-width
    // parsing and engine compilation must consume one identical immutable
    // snapshot or imports can normalize every pointer for the wrong Wasm ABI.
    const wasmSnapshot = bufferSourceToArrayBuffer(wasmBytes);
    const pointerWidth = detectPtrWidth(wasmSnapshot);
    const module = this.#testEngine === undefined
      ? await intrinsicApply(
          intrinsicWasmCompile,
          WebAssembly,
          [wasmSnapshot],
        ) as WebAssembly.Module
      : await this.#testEngine.compile(wasmSnapshot);
    return { module, pointerWidth };
  }

  #abortInitialization(error: unknown): never {
    // A failed first attempt has created no usable kernel generation. Clear
    // the partially published import state so callers may retry cleanly.
    this.#instance = null;
    this.#memoryGeneration = intrinsicObjectFreeze({});
    this.#memory = null;
    this.#kernelPtrWidth = 4;
    this.#initializationState = "uninitialized";
    throw error;
  }

  #buildImportObject(memory: WebAssembly.Memory): WebAssembly.Imports {
    return {
      env: {
        memory,
        host_debug_log: (ptr: KernelPointer, len: number): void => {
          const msg = new TextDecoder().decode(
            this.#readKernelBytes(ptr, len),
          );
          console.log(`[KERNEL] ${msg}`);
        },
        host_openat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          flags: number,
          mode: number,
        ): bigint => {
          return this.#hostOpenat(dir, namePtr, nameLen, flags, mode);
        },
        host_close: (handle: bigint): number => {
          return this.#hostClose(handle);
        },
        host_read: (handle: bigint, bufPtr: KernelPointer, bufLen: number): number => {
          try {
            return this.#hostRead(
              handle,
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_read destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_write: (handle: bigint, bufPtr: KernelPointer, bufLen: number): number => {
          return this.#hostWrite(handle, bufPtr, bufLen);
        },
        host_append: (
          handle: bigint,
          bufPtr: KernelPointer,
          bufLen: number,
          limitLo: number,
          limitHi: number,
        ): number => {
          return this.#hostAppend(
            handle,
            bufPtr,
            bufLen,
            limitLo,
            limitHi,
          );
        },
        host_append_position: (
          handle: bigint,
          written: number,
        ): bigint => {
          return this.#hostAppendPosition(handle, written);
        },
        host_pread: (
          handle: bigint,
          bufPtr: KernelPointer,
          bufLen: number,
          offsetLo: number,
          offsetHi: number,
        ): number => {
          try {
            return this.#hostPread(
              handle,
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_pread destination",
              ),
              offsetLo,
              offsetHi,
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_exchange_source_read: (
          sourceLo: number,
          sourceHi: number,
          offsetLo: number,
          offsetHi: number,
          bufPtr: KernelPointer,
          bufLen: number,
        ): number => {
          try {
            return this.#hostExchangeSourceRead(
              u64FromWords(sourceLo, sourceHi),
              u64FromWords(offsetLo, offsetHi),
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_exchange_source_read destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_group_memory_create: (resource: bigint, initial: number, maximum: number): number => {
          try { this.#groupMemoryResources.create(BigInt.asUintN(64, resource), initial, maximum); return 0; }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_drop: (resource: bigint): number => {
          try {
            const id = BigInt.asUintN(64, resource);
            this.#groupMemoryResources.drop(id);
            this.#groupMemoryDropped?.(id);
            return 0;
          }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_pages: (resource: bigint): number => {
          try { return this.#groupMemoryResources.pages(BigInt.asUintN(64, resource)); }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_grow: (resource: bigint, additional: number): number => {
          try { return this.#groupMemoryResources.grow(BigInt.asUintN(64, resource), additional); }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_fill: (resource: bigint, address: number, length: number, byte: number): number => {
          try { this.#groupMemoryResources.fill(BigInt.asUintN(64, resource), address >>> 0, length >>> 0, byte >>> 0); return 0; }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_copy: (resource: bigint, destination: number, source: number, length: number): number => {
          try { this.#groupMemoryResources.copy(BigInt.asUintN(64, resource), destination >>> 0, source >>> 0, length >>> 0); return 0; }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_atomic_store: (resource: bigint, address: number, value: number): number => {
          try { this.#groupMemoryResources.store(BigInt.asUintN(64, resource), address >>> 0, value >>> 0); return 0; }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_atomic_notify: (resource: bigint, address: number, count: number): number => {
          try { return this.#groupMemoryResources.notify(BigInt.asUintN(64, resource), address >>> 0, count >>> 0); }
          catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -5; }
        },
        host_group_memory_next_nonzero: (resource: bigint, address: number, words: number): bigint => {
          try { return this.#groupMemoryResources.nextNonzero(BigInt.asUintN(64, resource), address >>> 0, words >>> 0); }
          catch (error) { return BigInt(error instanceof GroupMemoryResourceError ? -error.errno : -5); }
        },
        host_group_memory_atomic_load: (resource: bigint, address: number): bigint => {
          try { return BigInt(this.#groupMemoryResources.load(BigInt.asUintN(64, resource), address >>> 0)); }
          catch (error) { return BigInt(error instanceof GroupMemoryResourceError ? -error.errno : -5); }
        },
        host_group_memory_atomic_compare_exchange: (resource: bigint, address: number, expected: number, replacement: number): bigint => {
          try { return BigInt(this.#groupMemoryResources.compareExchange(BigInt.asUintN(64, resource), address >>> 0, expected >>> 0, replacement >>> 0)); }
          catch (error) { return BigInt(error instanceof GroupMemoryResourceError ? -error.errno : -5); }
        },
        host_group_memory_read: (resource: bigint, address: number, ptr: KernelPointer, len: number): number => {
          try {
            if (!Number.isInteger(len) || len < 0 || len > 65536) return -22;
            const destination = this.#rustLentKernelDestination(ptr, len, 'host_group_memory_read destination');
            const bytes = new IntrinsicUint8Array(destination.capacity);
            this.#groupMemoryResources.read(BigInt.asUintN(64, resource), address >>> 0, bytes);
            this.#writeKernelBytes(destination, bytes); return 0;
          } catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -14; }
        },
        host_group_memory_write: (resource: bigint, address: number, ptr: KernelPointer, len: number): number => {
          try {
            if (!Number.isInteger(len) || len < 0 || len > 65536) return -22;
            const bytes = this.#readKernelBytes(ptr, len);
            this.#groupMemoryResources.write(BigInt.asUintN(64, resource), address >>> 0, bytes); return 0;
          } catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -14; }
        },
        host_resolve_resource: (
          request: number, uriPtr: KernelPointer, uriLen: number,
          sizeLo: number, sizeHi: number, reload: number,
        ): number => {
          const resolution = this.#rootfsResolution;
          if (resolution === undefined) return -38; // ENOSYS
          try {
            const size = (sizeHi >>> 0) * 2 ** 32 + (sizeLo >>> 0);
            if (!intrinsicNumberIsSafeInteger(size)) return -75; // EOVERFLOW
            return resolution.resolve(request >>> 0, this.#readComponentFromMemory(uriPtr, uriLen), size, reload !== 0);
          } catch {
            return -5; // EIO: the resolution violated its contract.
          }
        },
        host_resolve_cancel: (request: number): void => {
          try { this.#rootfsResolution?.cancel(request >>> 0); }
          catch (error) { console.error("Deferred resolution cancel failed", error); }
        },
        host_resolution_rejected: (uriPtr: KernelPointer, uriLen: number): void => {
          const uri = this.#readComponentFromMemory(uriPtr, uriLen);
          try { this.#rootfsResolution?.rejected(uri); }
          catch (error) { console.error("Deferred resolution rejection report failed", error); }
          // WHY: libraries may recover from EIO with missing fonts or data.
          // Native integrity rejection must still be visible to the operator,
          // not remain a successful download followed by silent degradation.
          // The kernel decides what follows (`crate::resolved` in
          // runtime-core): a download that may have come from a host cache is
          // resolved once more bypassing caches, and a refused download that
          // already bypassed them fails the read with EIO.
          const message = `Lazy VFS asset rejected: size or SHA-256 mismatch for ${uri.split(/[?#]/, 1)[0]}; `
            + "a cached download is fetched again bypassing caches, otherwise the read fails with EIO";
          console.error(message);
          try { this.callbacks.onHostDiagnostic?.({ pid: 0, source: "vfs-integrity", message }); }
          catch (error) { console.error("VFS integrity diagnostic reporter failed", error); }
        },
        host_resolved_store_read: (offsetLo: number, offsetHi: number, bufPtr: KernelPointer, bufLen: number): number => {
          let destination: RustLentKernelDestination;
          try {
            destination = this.#rustLentKernelDestination(bufPtr, bufLen, "host_resolved_store_read destination");
          } catch {
            return -14; // EFAULT
          }
          return this.#resolvedStoreRead(u64FromWords(offsetLo, offsetHi), destination);
        },
        host_resolved_store_write: (offsetLo: number, offsetHi: number, bufPtr: KernelPointer, bufLen: number): number => {
          const store = this.#resolvedStore;
          if (store === undefined) return -38; // ENOSYS
          const offset = u64FromWords(offsetLo, offsetHi);
          if (offset > BigInt(Number.MAX_SAFE_INTEGER)) return -75; // EOVERFLOW
          let bytes: Uint8Array;
          try { bytes = this.#readKernelBytes(bufPtr, bufLen); } catch { return -14; }
          try {
            const count = store.writeAt(Number(offset), bytes);
            return Number.isSafeInteger(count) && count >= 0 && count <= bytes.byteLength ? count : -5;
          } catch (error) {
            return this.#persistentWriteErrno("resolved-resource write", error);
          }
        },
        host_kernel_wake: (events: number): void => {
          try { this.#kernelWake?.(events >>> 0); }
          catch (error) { console.error("Kernel wake handler failed", error); }
        },
        host_resolve_export_lazy_url: (
          uriPtr: KernelPointer, uriLen: number, outPtr: KernelPointer, outLen: number,
        ): number => {
          let resolved: URL | undefined;
          let destination: RustLentKernelDestination;
          try {
            destination = this.#rustLentKernelDestination(outPtr, outLen, "host_resolve_export_lazy_url destination");
            const uri = this.#readComponentFromMemory(uriPtr, uriLen);
            try { resolved = this.#rootfsExportLazyResolver?.(uri); }
            catch { return -95; } // ENOTSUP: the source has no portable address.
            if (!resolved || !["https:", "http:"].includes(resolved.protocol) || resolved.username || resolved.password) {
              return -95;
            }
            const bytes = new TextEncoder().encode(resolved.href);
            if (bytes.byteLength > destination.capacity) return NEG_ERRNO_BY_NAME.ENAMETOOLONG;
            this.#writeKernelBytes(destination, bytes);
            return bytes.byteLength;
          } catch {
            return NEG_ERRNO_BY_NAME.EFAULT;
          }
        },
        host_image_read: (
          bufPtr: KernelPointer,
          bufLen: number,
          offsetLo: number,
          offsetHi: number,
        ): number => {
          try {
            return this.#hostImageRead(
              u64FromWords(offsetLo, offsetHi),
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_image_read destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_overlay_len: (): bigint => {
          const storage = this.#persistentOverlayStorage;
          if (storage === null) return -38n;
          try { return BigInt(storage.len()); } catch (error) { return BigInt(negErrno(error)); }
        },
        host_overlay_read: (offset: bigint, ptr: KernelPointer, len: number): number => {
          const storage = this.#persistentOverlayStorage;
          if (storage === null) return -38;
          try {
            const destination = this.#rustLentKernelDestination(ptr, len, "host_overlay_read destination");
            return this.#readOverlayIntoDestination("overlay", storage, offset, destination);
          } catch (error) {
            this.#reportStorageReadFailure("overlay read", offset, len, error);
            return negErrno(error);
          }
        },
        host_overlay_write: (offset: bigint, ptr: KernelPointer, len: number): number => {
          const storage = this.#persistentOverlayStorage;
          if (storage === null) return -38;
          try { storage.writeAllAt(offset, this.#readKernelBytes(ptr, len)); return 0; }
          catch (error) { return this.#persistentWriteErrno("write", error); }
        },
        host_overlay_flush: (): number => {
          const storage = this.#persistentOverlayStorage;
          if (storage === null) return -38;
          try { storage.flush(); return 0; } catch (error) { return this.#persistentWriteErrno("flush", error); }
        },
        host_overlay_truncate: (length: bigint): number => {
          const storage = this.#persistentOverlayStorage;
          if (storage === null) return -38;
          try { storage.truncate(length); return 0; } catch (error) { return this.#persistentWriteErrno("truncate", error); }
        },
        host_overlay_target_len: (): bigint => {
          const storage = this.#persistentOverlayTargetStorage;
          if (storage === null) return -38n;
          try { return BigInt(storage.len()); } catch (error) { return BigInt(negErrno(error)); }
        },
        host_overlay_target_read: (offset: bigint, ptr: KernelPointer, len: number): number => {
          const storage = this.#persistentOverlayTargetStorage;
          if (storage === null) return -38;
          try {
            const destination = this.#rustLentKernelDestination(ptr, len, "host_overlay_target_read destination");
            return this.#readOverlayIntoDestination("overlay target", storage, offset, destination);
          } catch (error) {
            this.#reportStorageReadFailure("overlay target read", offset, len, error);
            return negErrno(error);
          }
        },
        host_overlay_target_write: (offset: bigint, ptr: KernelPointer, len: number): number => {
          const storage = this.#persistentOverlayTargetStorage;
          if (storage === null) return -38;
          try { storage.writeAllAt(offset, this.#readKernelBytes(ptr, len)); return 0; }
          catch (error) { return this.#persistentWriteErrno("write staging", error); }
        },
        host_overlay_target_flush: (): number => {
          const storage = this.#persistentOverlayTargetStorage;
          if (storage === null) return -38;
          try { storage.flush(); return 0; } catch (error) { return this.#persistentWriteErrno("flush staging", error); }
        },
        host_overlay_target_truncate: (length: bigint): number => {
          const storage = this.#persistentOverlayTargetStorage;
          if (storage === null) return -38;
          try { storage.truncate(length); return 0; } catch (error) { return this.#persistentWriteErrno("truncate staging", error); }
        },
        host_overlay_compaction_len: (): bigint => {
          const storage = this.#persistentOverlayCompactionStorage;
          if (storage === null) return -38n;
          try { return BigInt(storage.len()); } catch (error) { return BigInt(negErrno(error)); }
        },
        host_overlay_compaction_read: (offset: bigint, ptr: KernelPointer, len: number): number => {
          const storage = this.#persistentOverlayCompactionStorage;
          if (storage === null) return -38;
          try {
            const destination = this.#rustLentKernelDestination(ptr, len, "host_overlay_compaction_read destination");
            return this.#readOverlayIntoDestination("overlay compaction", storage, offset, destination);
          } catch (error) {
            this.#reportStorageReadFailure("overlay compaction read", offset, len, error);
            return negErrno(error);
          }
        },
        host_overlay_compaction_write: (offset: bigint, ptr: KernelPointer, len: number): number => {
          const storage = this.#persistentOverlayCompactionStorage;
          if (storage === null) return -38;
          try { storage.writeAllAt(offset, this.#readKernelBytes(ptr, len)); return 0; }
          catch (error) { return this.#persistentWriteErrno("write compaction", error); }
        },
        host_overlay_compaction_flush: (): number => {
          const storage = this.#persistentOverlayCompactionStorage;
          if (storage === null) return -38;
          try { storage.flush(); return 0; } catch (error) { return this.#persistentWriteErrno("flush compaction", error); }
        },
        host_overlay_compaction_truncate: (length: bigint): number => {
          const storage = this.#persistentOverlayCompactionStorage;
          if (storage === null) return -38;
          try { storage.truncate(length); return 0; } catch (error) { return this.#persistentWriteErrno("truncate compaction", error); }
        },
        host_pwrite: (
          handle: bigint,
          bufPtr: KernelPointer,
          bufLen: number,
          offsetLo: number,
          offsetHi: number,
        ): number => {
          return this.#hostPwrite(
            handle,
            bufPtr,
            bufLen,
            offsetLo,
            offsetHi,
          );
        },
        host_seek: (handle: bigint, offsetLo: number, offsetHi: number, whence: number): bigint => {
          return this.#hostSeek(handle, offsetLo, offsetHi, whence);
        },
        host_fstat: (handle: bigint, statPtr: KernelPointer): number => {
          try {
            return this.#hostFstat(
              handle,
              this.#rustLentKernelDestination(
                statPtr,
                WASM_STAT_SIZE,
                "host_fstat destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_fstatat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          flags: number,
          statPtr: KernelPointer,
        ): number => {
          try {
            return this.#hostFstatat(
              dir,
              namePtr,
              nameLen,
              flags,
              this.#rustLentKernelDestination(
                statPtr,
                WASM_STAT_SIZE,
                "host_fstatat destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_lstat_components: (
          dir: bigint,
          namesPtr: KernelPointer,
          namesLen: number,
          statsPtr: KernelPointer,
          statsLen: number,
          outcomePtr: KernelPointer,
        ): number => {
          try {
            return this.#hostLstatComponents(
              dir,
              namesPtr,
              namesLen,
              this.#rustLentKernelDestination(
                statsPtr,
                statsLen,
                "host_lstat_components stats destination",
              ),
              this.#rustLentKernelDestination(
                outcomePtr,
                HOST_COMPONENT_WALK_OUTCOME_SIZE,
                "host_lstat_components outcome destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_fstatfs: (handle: bigint, statfsPtr: KernelPointer): number => {
          try {
            return this.#hostFstatfs(
              handle,
              this.#rustLentKernelDestination(
                statfsPtr,
                WASM_STATFS_SIZE,
                "host_fstatfs destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_fpathconf: (handle: bigint, name: number, valuePtr: KernelPointer): number => {
          try {
            return this.#hostFpathconf(
              handle,
              name,
              this.#rustLentKernelDestination(
                valuePtr,
                8,
                "host_fpathconf destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_mkdirat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          mode: number,
        ): number => {
          return this.#hostMkdirat(dir, namePtr, nameLen, mode);
        },
        host_unlinkat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          flags: number,
        ): number => {
          return this.#hostUnlinkat(dir, namePtr, nameLen, flags);
        },
        host_renameat: (
          oldDir: bigint,
          oldPtr: KernelPointer,
          oldLen: number,
          newDir: bigint,
          newPtr: KernelPointer,
          newLen: number,
        ): number => {
          return this.#hostRenameat(oldDir, oldPtr, oldLen, newDir, newPtr, newLen);
        },
        host_linkat: (
          oldDir: bigint,
          oldPtr: KernelPointer,
          oldLen: number,
          newDir: bigint,
          newPtr: KernelPointer,
          newLen: number,
          flags: number,
        ): number => {
          return this.#hostLinkat(oldDir, oldPtr, oldLen, newDir, newPtr, newLen, flags);
        },
        host_symlinkat: (
          targetPtr: KernelPointer,
          targetLen: number,
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
        ): number => {
          return this.#hostSymlinkat(targetPtr, targetLen, dir, namePtr, nameLen);
        },
        host_readlinkat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          bufPtr: KernelPointer,
          bufLen: number,
        ): number => {
          try {
            return this.#hostReadlinkat(
              dir,
              namePtr,
              nameLen,
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_readlinkat destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_fchmodat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          mode: number,
        ): number => {
          return this.#hostFchmodat(dir, namePtr, nameLen, mode);
        },
        host_fchownat: (
          dir: bigint,
          namePtr: KernelPointer,
          nameLen: number,
          uid: number,
          gid: number,
          flags: number,
        ): number => {
          return this.#hostFchownat(dir, namePtr, nameLen, uid, gid, flags);
        },
        host_readdir: (dirHandle: bigint, direntPtr: KernelPointer, namePtr: KernelPointer, nameLen: number): number => {
          try {
            return this.#hostReaddir(
              dirHandle,
              this.#rustLentKernelDestination(
                direntPtr,
                WASM_DIRENT_SIZE,
                "host_readdir dirent destination",
              ),
              this.#rustLentKernelDestination(
                namePtr,
                nameLen,
                "host_readdir name destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_clock_gettime: (clockId: number, secPtr: KernelPointer, nsecPtr: KernelPointer): number => {
          try {
            return this.#hostClockGettime(
              clockId,
              this.#rustLentKernelDestination(
                secPtr,
                8,
                "host_clock_gettime seconds destination",
              ),
              this.#rustLentKernelDestination(
                nsecPtr,
                8,
                "host_clock_gettime nanoseconds destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_task_cpu_time: (pid: number, tid: number, userPtr: KernelPointer, systemPtr: KernelPointer): number => {
          let user: RustLentKernelDestination;
          let system: RustLentKernelDestination;
          try {
            user = this.#rustLentKernelDestination(userPtr, 8, "host_task_cpu_time user destination");
            system = this.#rustLentKernelDestination(systemPtr, 8, "host_task_cpu_time system destination");
          } catch {
            return -14; // EFAULT
          }
          try {
            const source = this.#taskCpuTime;
            if (!source) return -38; // ENOSYS
            const time = source(pid >>> 0, tid >>> 0);
            if (!time) return -3; // ESRCH
            const userBytes = new IntrinsicUint8Array(8);
            const systemBytes = new IntrinsicUint8Array(8);
            dataViewSetBigUint64(new IntrinsicDataView(typedArrayBuffer(userBytes)), 0, time.userNs, true);
            dataViewSetBigUint64(new IntrinsicDataView(typedArrayBuffer(systemBytes)), 0, time.systemNs, true);
            this.#writeKernelBytes(user, userBytes);
            this.#writeKernelBytes(system, systemBytes);
            return 0;
          } catch (error) {
            return negErrno(error);
          }
        },
        host_ftruncate: (handle: bigint, length: bigint): number => {
          return this.#hostFtruncate(handle, length);
        },
        host_fsync: (handle: bigint): number => {
          return this.#hostFsync(handle);
        },
        host_fchmod: (handle: bigint, mode: number): number => {
          return this.#hostFchmod(handle, mode);
        },
        host_fchown: (handle: bigint, uid: number, gid: number): number => {
          return this.#hostFchown(handle, uid, gid);
        },
        host_set_alarm: (delayMs: bigint): number => {
          return this.#hostSetAlarm(delayMs);
        },
        host_set_posix_timer: (timerId: number, signo: number, valueMsLo: number, valueMsHi: number, intervalMsLo: number, intervalMsHi: number): number => {
          const valueMs = (valueMsHi >>> 0) * 0x100000000 + (valueMsLo >>> 0);
          const intervalMs = (intervalMsHi >>> 0) * 0x100000000 + (intervalMsLo >>> 0);
          return this.#hostSetPosixTimer(timerId, signo, valueMs, intervalMs);
        },
        host_getrandom: (bufPtr: KernelPointer, bufLen: number): number => {
          try {
            const destination = this.#rustLentKernelDestination(
              bufPtr,
              bufLen,
              "host_getrandom destination",
            );
            if (destination.capacity === 0) return 0;
            const provider = globalThis.crypto;
            if (!provider || typeof provider.getRandomValues !== "function") {
              return -38; // ENOSYS: no cryptographic entropy provider.
            }
            // Bound the backing allocation, not just the provider view.
            // Rust owns syscall progress across these private windows.
            // Publish only after this fill succeeds: a failed provider must
            // never write uninitialized or partial bytes into kernel memory.
            const random = new IntrinsicUint8Array(Math.min(destination.capacity, 65_536));
            intrinsicApply(provider.getRandomValues, provider, [random]);
            this.#writeKernelBytes(destination, random);
            return random.length;
          } catch (error) {
            return negErrno(error);
          }
        },
        // Workstream H4 (host-surface minimization): the network-interface
        // ioctl content (interface table, MAC, flags, ifreq/ifconf layout) is
        // kernel-owned (`crates/runtime-core/src/netif.rs`). The address the
        // host assigned and the netmask of its link are the one remaining
        // host-owned fact the kernel cannot compute itself.
        host_network_interface: (bufPtr: KernelPointer): number => {
          const address = this.io.network?.localAddress;
          const netmask = this.io.network?.localNetmask;
          if (address?.length !== 4) return 0;
          // An address without its link's netmask is an incomplete adapter,
          // not a /32: say so instead of inventing a subnet.
          if (netmask?.length !== 4) {
            throw new Error("the network adapter reports an address without its netmask");
          }
          try {
            const destination = this.#rustLentKernelDestination(
              bufPtr,
              8,
              "host_network_interface destination",
            );
            const config = new IntrinsicUint8Array(8);
            config.set(address, 0);
            config.set(netmask, 4);
            this.#writeKernelBytes(destination, config);
            return 1;
          } catch {
            return 0;
          }
        },
        host_utimensat: (
          dir: bigint, namePtr: KernelPointer, nameLen: number,
          atimeSec: bigint, atimeNsec: bigint, mtimeSec: bigint, mtimeNsec: bigint,
          flags: number,
        ): number => {
          return this.#hostUtimensat(
            dir, namePtr, nameLen, atimeSec, atimeNsec, mtimeSec, mtimeNsec, flags,
          );
        },
        host_net_connect: (
          handle: number, addrPtr: KernelPointer, addrLen: number, port: number,
          pid: number, uid: number, gid: number,
        ): number => this.#hostNetConnect(handle, addrPtr, addrLen, port, {
          pid: pid >>> 0, uid: uid >>> 0, gid: gid >>> 0,
        }),
        host_net_send: (handle: number, bufPtr: KernelPointer, bufLen: number, flags: number): number => {
          return this.#hostNetSend(handle, bufPtr, bufLen, flags);
        },
        host_net_recv: (handle: number, bufPtr: KernelPointer, bufLen: number, flags: number): number => {
          if (!this.io.network) return -107; // -ENOTCONN
          try {
            return this.#hostNetRecv(
              handle,
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_net_recv destination",
              ),
              flags,
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_net_readiness_generation: (handle: number, direction: number): bigint => {
          try { return this.io.network?.readinessGeneration?.(handle, direction) ?? -1n; }
          catch { return -1n; }
        },
        host_net_readiness: (handle: number): number => {
          return this.#hostNetReadiness(handle);
        },
        host_net_connect_from: (
          handle: number, addrPtr: KernelPointer, addrLen: number, port: number,
          source: number, sourcePort: number, pid: number, uid: number, gid: number,
        ): number => this.#hostNetConnect(
          handle, addrPtr, addrLen, port,
          { pid: pid >>> 0, uid: uid >>> 0, gid: gid >>> 0 },
          { addr: new Uint8Array([source >>> 24, source >>> 16, source >>> 8, source]), port: sourcePort },
        ),
        host_net_connect_status: (handle: number): number => {
          return this.#hostNetConnectStatus(handle);
        },
        host_net_local_endpoint: (handle: number): bigint => {
          try {
            const value = this.io.network?.localEndpoint?.(handle);
            if (!value) return -95n;
            if (!(value.addr instanceof Uint8Array) || value.addr.length !== 4 || !Number.isInteger(value.port) || value.port < 1 || value.port > 65535) return -5n;
            let packed = 0n;
            for (const byte of value.addr) packed = (packed << 8n) | BigInt(byte);
            return (packed << 16n) | BigInt(value.port);
          } catch (error: any) { return Number.isInteger(error?.errno) && error.errno > 0 && error.errno <= 4095 ? -BigInt(error.errno) : -5n; }
        },
        host_net_shutdown: (handle: number, how: number): number => {
          try {
            if (!this.io.network?.shutdown) return -95;
            this.io.network.shutdown(handle, how); return 0;
          } catch (error: any) { return Number.isInteger(error?.errno) && error.errno > 0 && error.errno <= 4095 ? -error.errno : -5; }
        },
        host_net_close: (handle: number): number => {
          return this.#hostNetClose(handle);
        },
        host_net_listen: (fd: number, port: number, addrA: number, addrB: number, addrC: number, addrD: number): number => {
          return this.#hostNetListen(fd, port, addrA, addrB, addrC, addrD);
        },
        host_udp_bind: (handle: number, addrA: number, addrB: number, addrC: number, addrD: number, port: number): number => {
          return this.#hostUdpBind(handle, addrA, addrB, addrC, addrD, port);
        },
        host_udp_source_address: (a: number, b: number, c: number, d: number): bigint => {
          return BigInt(this.callbacks.onUdpSourceAddress?.([a, b, c, d]) ?? -101);
        },
        host_udp_unbind: (handle: number): number => {
          return this.#hostUdpUnbind(handle);
        },
        host_udp_send: (
          srcA: number, srcB: number, srcC: number, srcD: number, srcPort: number,
          dstA: number, dstB: number, dstC: number, dstD: number, dstPort: number,
          dataPtr: KernelPointer, dataLen: number,
        ): number => {
          return this.#hostUdpSend(
            srcA, srcB, srcC, srcD, srcPort,
            dstA, dstB, dstC, dstD, dstPort,
            dataPtr, dataLen,
          );
        },
        host_getaddrinfo: (namePtr: KernelPointer, nameLen: number, resultPtr: KernelPointer, resultLen: number): number => {
          if (!this.io.network) return -2; // -ENOENT
          try {
            return this.#hostGetaddrinfo(
              namePtr,
              nameLen,
              this.#rustLentKernelDestination(
                resultPtr,
                resultLen,
                "host_getaddrinfo destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
        },
        host_is_thread_worker: (): number => {
          return this.isThreadWorker ? 1 : 0;
        },
        // /dev/fb0 hooks: the kernel notifies the host when a process
        // maps or unmaps the framebuffer. The registry is purely
        // metadata; whether anything renders is the consuming app's
        // choice (canvas in browser, no-op in Node tests).
        host_bind_framebuffer: (
          pid: number, addr: KernelPointer, len: KernelPointer,
          w: number, h: number, stride: number, fmt: number,
        ): void => {
          const binding = this.#checkedKernelSpan(
            addr,
            len,
            Number.MAX_SAFE_INTEGER,
            "host_bind_framebuffer process range",
          );
          this.framebuffers.bind({
            pid,
            addr: binding.offset,
            len: binding.length,
            w,
            h,
            stride,
            // Only BGRA32 is defined today (fmt=0). If we ever add
            // formats we'll branch on the tag here.
            fmt: fmt === 0 ? "BGRA32" : "BGRA32",
          });
        },
        host_unbind_framebuffer: (pid: number): void => {
          this.framebuffers.unbind(pid);
        },
        host_fb_write: (
          pid: number,
          offset: KernelPointer,
          srcPtr: KernelPointer,
          len: KernelPointer,
        ): void => {
          this.framebuffers.fbWrite(
            pid,
            this.#checkedKernelIndex(offset, "host_fb_write offset"),
            this.#readKernelBytes(srcPtr, len),
          );
        },
        host_kms_set_master: (pid: number, fileId: bigint, leaseId: bigint): void => {
          this.kms.setMaster(pid, this.#kernelIdentity(fileId, "DRM file identity"),
            this.#kernelIdentity(leaseId, "DRM master grant identity"));
        },
        host_kms_drop_master: (pid: number, fileId: bigint, leaseId: bigint): number => {
          // The kernel never issues identity 0 or one outside u64, so such a
          // release is a broken host/kernel contract and fatal. dropMaster's
          // false means the host already holds a newer grant, so this one is
          // retired either way.
          this.runDriCleanup(pid, "kms_drop_master", `master grant ${leaseId} (file ${fileId})`, [() => {
            this.kms.dropMaster(this.#kernelIdentity(fileId, "DRM release file identity"),
              this.#kernelIdentity(leaseId, "DRM release grant identity"));
          }]);
          return DRI_CLEANUP_COMPLETE;
        },
        // `addr` is a GUEST address and arrives as a BigInt, because the
        // kernel declares it `u64` so that one import signature serves both a
        // wasm32 and a wasm64 guest.
        //
        // The width passed to `checkedWasmImportMemoryRange` below is
        // therefore 8, and that 8 describes HOW THE VALUE ARRIVED (an i64
        // import parameter), not how wide the target process's address space
        // is. It used to be a hardcoded 4, which was consistent only while the
        // kernel-side type was `u32`; left at 4 against an i64 parameter it
        // would reject every call, and "fixed" by narrowing the BigInt it
        // would alias a wasm64 address above 4 GiB onto its low 32 bits —
        // exactly the failure `checkHandwrittenProcessAddressArguments` warns
        // about in `kernel-worker.ts`.
        //
        // Width 8 needs no per-process width lookup, because it is not
        // standing in for one: the real bound is the target process's OWN
        // current buffer length, which `checkedRange` enforces against
        // `procMem` directly. A wasm32 process's buffer never exceeds 4 GiB,
        // so an out-of-range address is rejected by the buffer it misses
        // rather than by an assumed pointer width — a truer check, and one
        // that needs no new callback on this class.
        host_proc_publish_signal_work: (pid: number, tid: number, generation: bigint, work: number, holdForStop: number): number =>
          this.callbacks.publishOrdinarySignalWork?.(pid >>> 0, tid >>> 0, BigInt.asUintN(64, generation), work, holdForStop !== 0)
            ?? NEG_ERRNO_BY_NAME.ESRCH,
        host_proc_write_bytes: (
          pid: number,
          addr: bigint,
          src_ptr: KernelPointer,
          len: number,
        ): number => {
          let procMem: WebAssembly.Memory;
          try {
            const addressSpace = this.#resolveProcessAddressSpace(pid);
            if (!addressSpace) return -14;
            if (addressSpace instanceof IntrinsicWasmMemory) {
              procMem = addressSpace;
            } else {
              this.callbacks.onProcessMemoryChanged?.(pid);
              processAddressFromWasm(addr, len, addressSpace.byteLength);
              const source = this.#readKernelBytes(src_ptr, len);
              const pointer = processAddressFromWasm(addr, len, addressSpace.byteLength);
              addressSpace.writeBytes(pointer, source);
              return 0;
            }
          } catch (caught) {
            // A refused copy-on-write break means no frame was free.
            if (caught instanceof ProcessAddressFault && caught.reason === 'nomem') return -12;
            // Rust breaks copy-on-write before every copy-out it makes inside
            // a kernel entry (runtime_core::copy_out). Reaching an unbroken
            // alias here means a kernel copy-out site skipped that, and the
            // host may not re-enter the kernel to break it. Name the defect
            // instead of letting it pass as the guest's EFAULT.
            if (caught instanceof KernelReentrantEntryError) this.#reportUnroutedCopyOut(pid, addr, len);
            return -14;
          }
          // A host write into process memory is a mutation-epoch event, so a
          // quiescence proof taken before it cannot cover the bytes it leaves
          // (`CleanStamp` in crates/runtime-core/src/memory.rs).
          this.callbacks.onProcessMemoryChanged?.(pid);
          try {
            // WHY allowAddressZero: byte 0 of a guest's linear memory is an
            // ordinary addressable byte, and the range proof against `procMem`
            // -- not a null-pointer convention -- is what establishes that the
            // caller owns it. Refusing address zero here would make the host
            // impose a null-pointer meaning on caller memory, which the
            // `KernelDereferenced` contract explicitly reserves to the kernel:
            // the correct errno for a null pointer is per-syscall, and for the
            // IPC control calls per-command. The kernel-side destination above
            // stays strict, because there zero really does mean allocator
            // failure.
            checkedWasmImportMemoryRange(
              procMem,
              addr,
              len,
              8,
              "host_proc_write_bytes process destination",
              true,
            );
            const src = this.#readKernelBytes(src_ptr, len);
            // Reacquire the process buffer after copying the kernel source:
            // another process worker may have grown it in the meantime.
            const destination = checkedWasmImportMemoryRange(
              procMem,
              addr,
              len,
              8,
              "host_proc_write_bytes process destination",
              true,
            );
            intrinsicApply(
              intrinsicUint8ArraySet,
              new IntrinsicUint8Array(wasmMemoryBuffer(procMem)),
              [src, destination.pointer],
            );
            return 0;
          } catch {
            return -14;
          }
        },
        // Kernel-published wait result (crates/kernel `publish_transfer_directly`):
        // the same writes and wake as the worker's own publication.
        host_publish_wait_completion: (pid: number, channel: bigint, ret: bigint, errno: number): number => {
          let procMem: WebAssembly.Memory;
          try {
            const addressSpace = this.#resolveProcessAddressSpace(pid);
            if (!addressSpace) return -3;
            // The actual Rust grouped completion owner must retain and select
            // this publication. The direct transfer import is ordinary-only.
            if (addressSpace instanceof GroupProcessAddressSpace) return -3;
            if (addressSpace instanceof IntrinsicWasmMemory) {
              procMem = addressSpace;
            } else {
              this.callbacks.onProcessMemoryChanged?.(pid);
              const base = processAddressFromWasm(channel, CH_ERRNO + 4, addressSpace.byteLength);
              const bytes = new IntrinsicUint8Array(CH_ERRNO + 4 - CH_RETURN);
              const result = new IntrinsicDataView(bytes.buffer);
              intrinsicApply(intrinsicDataViewSetBigInt64, result, [0, ret, true]);
              intrinsicApply(intrinsicDataViewSetUint32, result, [CH_ERRNO - CH_RETURN, errno, true]);
              // A nonzero return leaves FLAG_PUBLISHED clear: Rust queues
              // this exact result for the normal host completion owner.
              // Never block a live kernel entry on a participant's queue.
              addressSpace.publishBytes(base + CH_RETURN, bytes,
                base + CH_STATUS, CHANNEL_STATUS_COMPLETE, 1);
              return 0;
            }
          } catch (caught) {
            if (caught instanceof MemoryGroupProtocolFault) {
              this.callbacks.onHostFault?.(caught);
              throw caught;
            }
            return -14;
          }
          // Guest code may run once the task wakes: an epoch event.
          this.callbacks.onProcessMemoryChanged?.(pid);
          try {
            const base = checkedWasmImportMemoryRange(procMem, channel, CH_ERRNO + 4, 8, "host_publish_wait_completion channel", true).pointer;
            const buffer = wasmMemoryBuffer(procMem), view = new IntrinsicDataView(buffer);
            intrinsicApply(intrinsicDataViewSetBigInt64, view, [base + CH_RETURN, ret, true]);
            intrinsicApply(intrinsicDataViewSetUint32, view, [base + CH_ERRNO, errno, true]);
            const status = new IntrinsicInt32Array(buffer, base + CH_STATUS, 1);
            intrinsicApply(intrinsicAtomicsStore, Atomics, [status, 0, CHANNEL_STATUS_COMPLETE]);
            return intrinsicApply(intrinsicAtomicsNotify, Atomics, [status, 0, 1]) >= 0 ? 0 : -14;
          } catch {
            return -14;
          }
        },
        // `addr` arrives as a BigInt and is checked at width 8 for the same
        // reason as `host_proc_write_bytes` above.
        // The immutable snapshot span is lent by Rust for this import only.
        // Equal is one observation. The kernel carries it forward only under
        // its own boundary proof (`BoundaryRecord` in runtime-core memory.rs).
        host_proc_compare_bytes: (
          pid: number,
          addr: bigint,
          snapshot_ptr: KernelPointer,
          len: number,
        ): number => this.#compareProcessSnapshot(pid, addr, snapshot_ptr, len),
        // -1 (never provably quiescent) unless the embedder tracks epochs.
        host_proc_quiescent_epoch: (pid: number): bigint =>
          this.callbacks.getProcessQuiescentEpoch?.(pid) ?? -1n,
        host_proc_validate_range: (pid: number, addr: bigint, len: number, access: number): number => {
          if (access !== PROCESS_MEMORY_ACCESS_READ && access !== PROCESS_MEMORY_ACCESS_WRITE) return -22;
          try {
            const memory = this.#resolveProcessAddressSpace(pid);
            if (!memory) return -14;
            if (memory instanceof IntrinsicWasmMemory) {
              checkedWasmImportMemoryRange(memory, addr, len, 8,
                "host_proc_validate_range process destination", true);
            } else {
              const pointer = processAddressFromWasm(addr, len, memory.byteLength);
              memory.checkAccessRange(pointer, len, access === PROCESS_MEMORY_ACCESS_READ ? 'read' : 'write');
            }
            return 0;
          } catch { return -14; }
        },
        host_proc_read_bytes: (
          pid: number,
          addr: bigint,
          dst_ptr: KernelPointer,
          len: number,
        ): number => {
          try {
            // Prove the Rust-owned destination before reading caller bytes so
            // an invalid kernel range cannot consume a source operation.
            const destination = this.#rustLentKernelDestination(
              dst_ptr,
              len,
              "host_proc_read_bytes destination",
            );
            const procMem = this.#resolveProcessAddressSpace(pid);
            if (!procMem) return -14;
            if (!(procMem instanceof IntrinsicWasmMemory)) {
              const pointer = processAddressFromWasm(addr, len, procMem.byteLength);
              const source = procMem.readBytes(pointer, len);
              this.#writeKernelBytes(destination, source);
              return 0;
            }
            // WHY allowAddressZero: byte 0 of a guest's linear memory is an
            // ordinary addressable byte, and the range proof against `procMem`
            // -- not a null-pointer convention -- is what establishes that the
            // caller owns it. Refusing address zero here would make the host
            // impose a null-pointer meaning on caller memory, which the
            // `KernelDereferenced` contract explicitly reserves to the kernel:
            // the correct errno for a null pointer is per-syscall, and for the
            // IPC control calls per-command. The kernel-side destination above
            // stays strict, because there zero really does mean allocator
            // failure.
            const source = checkedWasmImportMemoryRange(
              procMem,
              addr,
              len,
              8,
              "host_proc_read_bytes process source",
              true,
            );
            const processView = new IntrinsicUint8Array(
              wasmMemoryBuffer(procMem),
              source.pointer,
              source.length,
            );
            // WHY: this import consumes the authenticated Rust destination
            // synchronously. Copy straight into that allocation; a second
            // independent snapshot would duplicate every shared-mapping read.
            // The process view never escapes this disposable worker or call.
            this.#writeKernelBytes(destination, processView);
            return 0;
          } catch {
            return -14;
          }
        },
        host_kgpu_kick: (): void => {
          this.callbacks.onKgpuKick?.();
        },
      },
    };
  }

  /** Current kernel-memory size without exposing its mutable backing buffer. */
  getMemoryPageCount(): number | null {
    return this.#memory === null
      ? null
      : bufferByteLength(wasmMemoryBuffer(this.#memory)) / 65536;
  }

  // ---- Host import implementations ----

  #getMemoryBuffer(): Uint8Array {
    if (!this.#memory) {
      throw new Error("Kernel not initialized");
    }
    return new IntrinsicUint8Array(wasmMemoryBuffer(this.#memory));
  }

  /** Copy `len` bytes from kernel memory at `ptr` into a non-shared
   *  Uint8Array. Used by host imports that consume kernel-scratch
   *  payloads (e.g. host_fb_write).
   */
  #readKernelBytes(
    ptr: KernelPointer,
    len: number | bigint,
  ): Uint8Array {
    if (!this.#memory) throw new Error("Kernel not initialized");
    const range = checkedWasmImportMemoryRange(
      this.#memory,
      ptr,
      len,
      this.#kernelPtrWidth,
      "kernel import source",
    );
    return sliceUint8Array(
      this.#getMemoryBuffer(),
      range.pointer,
      range.end,
    );
  }

  /** Resolve once per import: a missing or retired explicit image must never
   * expose another source returned by the graphics/native callback. */
  /** A kernel copy-out reached a copy-on-write page Rust did not break. */
  #reportUnroutedCopyOut(pid: number, addr: bigint, len: number): void {
    const message = `Kernel copy-out of ${len} bytes to pid ${pid} at 0x${addr.toString(16)} ` +
      "reached a copy-on-write page the kernel did not break first; the syscall fails with EFAULT. " +
      "Route that copy-out through runtime_core::copy_out.";
    try {
      if (this.callbacks.onHostDiagnostic) this.callbacks.onHostDiagnostic({ pid, source: "copy-on-write", message });
      else console.error(message);
    } catch { /* Keep the guest's EFAULT if a diagnostic sink fails. */ }
  }

  #resolveProcessAddressSpace(pid: number): ProcessAddressSpace | WebAssembly.Memory | undefined {
    const explicit = this.callbacks.getProcessAddressSpace;
    return explicit
      ? intrinsicApply(explicit, this.callbacks, [pid]) as ProcessAddressSpace | WebAssembly.Memory | undefined
      : this.callbacks.getProcessMemory?.(pid);
  }

  /** Compare a Rust-lent initialized snapshot without copying either side.
   * Exact 0/1 is equal/different; 2 requests a separately checked owned read.
   * Invalid ranges return EFAULT. All native authority stays synchronous. */
  #compareProcessSnapshot(
    pid: number,
    addr: bigint,
    snapshotPointer: KernelPointer,
    length: number,
  ): number {
    try {
      const memory = this.#memory;
      const generation = this.#memoryGeneration;
      if (!memory) return -14;
      // These arguments are the Rust slice's allocation span, not permission
      // to inspect the rest of the kernel Memory. Prove it before callbacks.
      const snapshot = checkedWasmImportMemoryRange(
        memory, snapshotPointer, length, this.#kernelPtrWidth,
        "host_proc_compare_bytes Rust snapshot",
      );
      const processMemory = this.#resolveProcessAddressSpace(pid);
      if (!processMemory) return -14;
      if (!(processMemory instanceof IntrinsicWasmMemory)) {
        processAddressFromWasm(addr, length, processMemory.byteLength);
        if (memory !== this.#memory || generation !== this.#memoryGeneration) return -14;
        // Native comparator code interprets pointers as physical offsets. Ask
        // Rust for its owned-read path rather than lend a group's whole backing.
        return 2;
      }
      const process = checkedWasmImportMemoryRange(
        processMemory, addr, length, 8,
        "host_proc_compare_bytes process source", true,
      );
      // A provider may grow or replace memory. Revalidate this same borrow
      // after it returns, retaining the exact lent capacity and owner.
      if (memory !== this.#memory || generation !== this.#memoryGeneration)
        return -14;
      const liveSnapshot = checkedMemoryRange(
        memory, snapshot.pointer, snapshot.length, this.#kernelPtrWidth,
        "host_proc_compare_bytes live Rust snapshot",
      );
      if (process.length === 0) return 0;
      const module = getSnapshotComparatorModule(
        lookupComparisonMemoryShape(memory),
        lookupComparisonMemoryShape(processMemory),
      );
      // Unknown constructor metadata or unavailable native capability uses
      // Rust's separately checked owned read, never a partial comparison.
      if (!module) return 2;
      // WHY: only fixed read-only code borrows these two existing memories.
      // Keep the Instance and export synchronous and uncached: no JS reference
      // escapes this Rust borrow. Native reclamation needs separate evidence.
      const instance = new IntrinsicWasmInstance(module, {
        env: { kernel: memory, process: processMemory },
      });
      const exports = intrinsicApply(intrinsicWasmInstanceExports, instance, []) as WebAssembly.Exports;
      const result = intrinsicApply(exports.compare as Function, undefined, [
        intrinsicBigInt(liveSnapshot.pointer), intrinsicBigInt(process.pointer), process.length,
      ]);
      return result === 0 || result === 1 ? result : -5;
    } catch {
      return -14;
    }
  }

  /**
   * Bind one Rust-lent pointer/capacity pair to this exact Memory generation.
   *
   * WHY: fitting in the current WebAssembly Memory proves only addressability,
   * not ownership. The Rust import arguments name the allocation and its
   * capacity; keeping both in an authenticated token prevents a later caller
   * from substituting total Memory length for the allocation bound.
   */
  #rustLentKernelDestination(
    ptr: KernelPointer,
    capacity: number | bigint,
    label: string,
  ): RustLentKernelDestination {
    if (!this.#memory) throw new Error("Kernel not initialized");
    const range = checkedWasmImportMemoryRange(
      this.#memory,
      ptr,
      capacity,
      this.#kernelPtrWidth,
      label,
    );
    const destination = intrinsicObjectFreeze({
      capacity: range.length,
    }) as RustLentKernelDestination;
    intrinsicApply(
      intrinsicWeakMapSet,
      rustLentKernelDestinationRecords,
      [
        destination,
        {
          owner: this,
          generation: this.#memoryGeneration,
          memory: this.#memory,
          pointer: range.pointer,
          capacity: range.length,
          label,
          consumed: false,
        },
      ],
    );
    return destination;
  }

  /**
   * Publish bytes once through an authenticated Rust-lent destination.
   *
   * No live view survives this synchronous method. The current Memory range is
   * checked again because `memory.grow()` may replace its backing buffer after
   * an asynchronous backend operation staged the bytes.
   */
  #writeKernelBytes(
    destination: RustLentKernelDestination,
    bytes: Uint8Array,
  ): void {
    const record = intrinsicApply(
      intrinsicWeakMapGet,
      rustLentKernelDestinationRecords,
      [destination],
    ) as RustLentKernelDestinationRecord | undefined;
    if (
      record === undefined
      || record.owner !== this
      || record.generation !== this.#memoryGeneration
      || record.memory !== this.#memory
      || record.consumed
    ) {
      throw new Error("invalid or stale Rust-lent kernel destination");
    }
    if (!this.#memory) throw new Error("Kernel not initialized");
    const range = checkedMemoryRange(
      this.#memory,
      record.pointer,
      record.capacity,
      this.#kernelPtrWidth,
      record.label,
    );
    const exactBytes = intrinsicUint8ArrayView(
      bytes,
      `${record.label} output`,
    );
    const exactLength = typedArrayByteLength(exactBytes);
    if (exactLength > range.length) {
      throw new Error(
        `${record.label} output ${exactLength} exceeds capacity ${range.length}`,
      );
    }
    // WHY: one destination represents one Rust borrow. Consuming before the
    // intrinsic copy prevents nested/retried host code from partially replacing
    // bytes that a completed import may already expose to the kernel.
    record.consumed = true;
    intrinsicApply(
      intrinsicUint8ArraySet,
      this.#getMemoryBuffer(),
      [exactBytes, range.pointer],
    );
  }

  /**
   * host_close(handle: i64) -> i32
   */
  #hostClose(handle: bigint): number {
    const h = intrinsicNumber(handle);

    // The kernel released the last description of a program image.
    if (this.#programImages.delete(h)) return 0;

    // Check shared pipe registry
    const entry = this.sharedPipes.get(h);
    if (entry) {
      if (entry.end === "read") {
        entry.pipe.closeRead();
      } else {
        entry.pipe.closeWrite();
      }
      this.sharedPipes.delete(h);
      return 0;
    }

    // Handles 0, 1, 2 are pre-opened stdio (stdin, stdout, stderr).
    // These map to the host process's real fds and must NOT be closed
    // by the guest — doing so would close the host's own stdio streams
    // and can cause hangs (e.g., Node.js blocking on fs.closeSync(2)
    // when called from within a Wasm host import callback with shared memory).
    if (h >= 0 && h <= 2) {
      return 0;
    }

    const retained = this.retainedHostFileHandles.get(h);
    if (retained) {
      retained.descriptorClosePending = true;
      return 0;
    }

    try {
      return this.io.close(h);
    } catch (e) {
      return negErrno(e);
    } finally {
      // One import closes both files and directories now, so this is where a
      // directory's staged entry must be dropped. Backends reuse numeric
      // handles after close: leaving an entry staged would let the next
      // directory opened at the same number serve a record from the previous
      // one. The `finally` matters — a backend close that throws must still
      // clear the staged entry, or a failed close would strand it.
      this.pendingDirectoryEntries.delete(h);
    }
  }

  /**
   * host_read(handle: i64, buf_ptr, buf_len) -> i32
   *
   * For handle 0 (stdin): return 0 (no stdin support yet).
   * Other handles: delegate to PlatformIO.
   */
  #hostRead(
    handle: bigint,
    destination: RustLentKernelDestination,
  ): number {
    return this.#hostReadAt(handle, destination, null);
  }

  #hostPread(
    handle: bigint,
    destination: RustLentKernelDestination,
    offsetLo: number,
    offsetHi: number,
  ): number {
    return this.#hostReadAt(
      handle,
      destination,
      signedI64FromWords(offsetLo, offsetHi),
    );
  }

  #hostExchangeSourceRead(
    source: bigint,
    offset: bigint,
    destination: RustLentKernelDestination,
  ): number {
    const provider = this.#exchangeSourceProvider;
    if (provider === undefined) {
      return -5; // EIO: no exchange source was ever offered here.
    }
    const capacity = destination.capacity;
    let staged: Uint8Array;
    try {
      staged = new IntrinsicUint8Array(capacity);
    } catch {
      return -12; // ENOMEM
    }
    let result: number;
    try {
      result = provider(source, offset, staged);
    } catch {
      return -5; // EIO: the provider violated its byte-source contract.
    }
    if (!Number.isSafeInteger(result) || result > capacity) {
      return -5; // EIO
    }
    if (result > 0) {
      try {
        this.#writeKernelBytes(destination, subarrayUint8Array(staged, 0, result));
      } catch {
        return -14; // EFAULT
      }
    }
    return result;
  }

  /**
   * Read the resolved-resource store for the kernel. Bytes are staged outside
   * kernel memory and published once, as image reads are.
   */
  #resolvedStoreRead(offset: bigint, destination: RustLentKernelDestination): number {
    const store = this.#resolvedStore;
    if (store === undefined) return -38; // ENOSYS
    if (offset > BigInt(Number.MAX_SAFE_INTEGER)) return -75; // EOVERFLOW
    return this.#withStorageReadStaging("resolved store", offset, destination.capacity, staged => {
      let count: number;
      try {
        count = store.readAt(Number(offset), staged);
      } catch (error) {
        this.#reportStorageReadFailure("resolved store", offset, destination.capacity, error);
        return -5; // EIO
      }
      if (!Number.isSafeInteger(count) || count < 0 || count > destination.capacity) return -5;
      if (count > 0) {
        try { this.#writeKernelBytes(destination, subarrayUint8Array(staged, 0, count)); }
        catch { return -14; } // EFAULT
      }
      return count;
    });
  }

  /**
   * host_image_read(buf_ptr, buf_len, offset) -> i32
   *
   * Serve raw bytes of the VFS image this kernel booted from. The kernel parses
   * that image itself, so the host resolves no names and carries no id: there is
   * one image, and this is a positioned window onto it. Bytes are staged outside
   * kernel memory and published once (never lend a live view of Rust-owned
   * memory to the provider), as resolved-store reads are. Reports ENOSYS
   * when no image source is installed (a boot with no `/` image), so the
   * kernel's image load fails truthfully instead of reading nothing.
   */
  #hostImageRead(
    offset: bigint,
    destination: RustLentKernelDestination,
  ): number {
    if (this.#rootfsImageProvider === undefined) return -38;
    return this.#withStorageReadStaging("image", offset, destination.capacity,
      staged => this.#hostImageReadWithStaging(offset, destination, staged));
  }

  #withStorageReadStaging(stage: string, offset: bigint, capacity: number, read: (bytes: Uint8Array) => number): number {
    if (this.#storageReadStagingInUse) return -5;
    this.#storageReadStagingInUse = true;
    try {
      let bytes: Uint8Array;
      try {
        if (capacity <= 64 * 1024) {
          let scratch = this.#storageReadStaging;
          if (scratch === null || intrinsicApply(intrinsicTypedArrayByteLength, scratch, []) !== 64 * 1024) {
            scratch = new IntrinsicUint8Array(64 * 1024);
            this.#storageReadStaging = scratch;
          }
          intrinsicApply(intrinsicUint8ArrayFill, scratch, [0]);
          const backing = intrinsicApply(intrinsicTypedArrayBuffer, scratch, []) as ArrayBufferLike;
          bytes = new IntrinsicUint8Array(backing, 0, capacity);
        } else {
          bytes = new IntrinsicUint8Array(capacity);
        }
      } catch (error) {
        this.#reportStorageReadFailure(`${stage} staging allocation`, offset, capacity, error);
        return -12;
      }
      return read(bytes);
    } finally {
      this.#storageReadStagingInUse = false;
    }
  }

  #persistentWriteErrno(operation: string, error: unknown): number {
    const quota = typeof error === "object" && error !== null && "code" in error && error.code === "EDQUOT";
    const status = quota ? -28 : negErrno(error);
    if (status === -28 && !this.#reportedStorageSpaceFailure) {
      this.#reportedStorageSpaceFailure = true;
      const message = `Host storage refused a filesystem ${operation} because its available space or quota was exhausted.`;
      try {
        if (this.callbacks.onHostDiagnostic) this.callbacks.onHostDiagnostic({ pid: 0, source: "storage-capacity", message });
        else console.warn(message);
      } catch { /* Keep the original storage errno if a diagnostic sink fails. */ }
    }
    return status;
  }

  #readOverlayIntoDestination(stage: string, storage: PersistentOverlayStorage, offset: bigint, destination: RustLentKernelDestination): number {
    return this.#withStorageReadStaging(stage, offset, destination.capacity, bytes => {
      storage.readExactAt(offset, bytes);
      if (intrinsicApply(intrinsicTypedArrayByteLength, bytes, []) !== destination.capacity) {
        throw new KernelScratchError("persistent storage detached its read destination", 5);
      }
      this.#writeKernelBytes(destination, bytes);
      return 0;
    });
  }

  #hostImageReadWithStaging(
    offset: bigint,
    destination: RustLentKernelDestination,
    staged: Uint8Array,
  ): number {
    const provider = this.#rootfsImageProvider;
    if (provider === undefined) {
      return -38; // ENOSYS
    }
    const destinationCapacity = destination.capacity;
    let result: number;
    try {
      result = provider(offset, staged);
    } catch (error) {
      this.#reportStorageReadFailure("image provider", offset, destinationCapacity, error);
      return -5; // EIO: the provider violated its byte-source contract.
    }
    if (!Number.isSafeInteger(result) || result > destinationCapacity) {
      return -5; // EIO
    }
    if (result < 0) {
      return result; // provider-reported negative errno
    }
    if (result > 0) {
      try {
        this.#writeKernelBytes(
          destination,
          new IntrinsicUint8Array(intrinsicApply(intrinsicTypedArrayBuffer, staged, []) as ArrayBufferLike, 0, result),
        );
      } catch {
        return -14; // EFAULT
      }
    }
    return result;
  }

  #reportStorageReadFailure(stage: string, offset: bigint, capacity: number, error: unknown): void {
    if (this.#reportedStorageReadFailure) return;
    this.#reportedStorageReadFailure = true;
    try {
      console.warn(`[Kernel storage read] ${stage} failed at byte ${offset} for ${capacity} bytes: ${String(error).slice(0, 2000)}`);
    } catch {}
  }

  /**
   * Stage one scalar read outside kernel memory, then publish its validated
   * prefix once. A non-null offset is a true positioned operation and must
   * bypass stream-only stdin/shared-pipe behavior.
   */
  #hostReadAt(
    handle: bigint,
    destination: RustLentKernelDestination,
    offset: HostFileOffset | null,
  ): number {
    const h = Number(handle);
    const destinationCapacity = destination.capacity;
    // WHY: never lend a live view of Rust-owned memory to PlatformIO. A
    // backend can accidentally retain that view or reenter the kernel. Stage
    // into host memory, validate the producer count, then publish once through
    // the generation-bound pointer-plus-capacity token.
    let staged: Uint8Array;
    try {
      staged = new IntrinsicUint8Array(destinationCapacity);
    } catch {
      // WHY: one-operation transfers can legitimately exceed the ordinary
      // channel size. Expected host allocation failure is ENOMEM, not a
      // JavaScript exception allowed to trap Wasm while Rust owns an
      // Executing reservation that can no longer be recovered.
      return -12; // ENOMEM
    }
    const publish = (result: number): number => {
      if (
        !Number.isSafeInteger(result)
        || result < 0
        || result > destinationCapacity
      ) {
        return -5;
      }
      if (result > 0) {
        try {
          this.#writeKernelBytes(
            destination,
            subarrayUint8Array(staged, 0, result),
          );
        } catch {
          return -14;
        }
      }
      return result;
    };

    const image = this.#programImages.get(h);
    if (image !== undefined) {
      // The kernel owns a regular file's cursor and reads it positioned.
      if (offset === null) return -29; // ESPIPE
      const at = intrinsicNumber(offset);
      if (!intrinsicNumberIsSafeInteger(at) || at < 0) return -22; // EINVAL
      const n = Math.max(0, Math.min(destinationCapacity, image.byteLength - at));
      if (n > 0) staged.set(image.subarray(at, at + n));
      return publish(n);
    }

    if (offset === null) {
      // Check shared pipe registry
      const readEntry = this.sharedPipes.get(h);
      if (readEntry) {
        return publish(readEntry.pipe.read(staged));
      }

      // Host handle 0 is the stdin a process has when the host supplied
      // none. Host-supplied stdin is a kernel pipe installed at spawn
      // (kernel_install_host_stdin_pipe), so reads of it never reach here.
      if (h === 0) return 0; // EOF
    }

    try {
      return publish(
        this.io.read(h, staged, offset, destinationCapacity),
      );
    } catch (e) {
      return negErrno(e);
    }
  }

  /**
   * host_write(handle: i64, buf_ptr, buf_len) -> i32
   *
   * For handles 1 (stdout) and 2 (stderr): uses callback if provided,
   * falls back to process.stdout/stderr (Node.js), then console (browser).
   * Other handles: delegate to PlatformIO.
   */
  #hostWrite(
    handle: bigint,
    bufPtr: KernelPointer,
    bufLen: number,
  ): number {
    return this.#hostWriteAt(handle, bufPtr, bufLen, null);
  }

  #hostPwrite(
    handle: bigint,
    bufPtr: KernelPointer,
    bufLen: number,
    offsetLo: number,
    offsetHi: number,
  ): number {
    return this.#hostWriteAt(
      handle,
      bufPtr,
      bufLen,
      signedI64FromWords(offsetLo, offsetHi),
    );
  }

  /**
   * Append to a regular backing in one backend operation. Rust owns the live
   * O_APPEND bit and chooses this import per write; no persistent host flag is
   * changed when F_SETFL toggles.
   */
  #appendOutcomeLatch: {
    readonly handle: bigint;
    readonly written: number;
    readonly end: bigint;
  } | null = null;

  #hostAppend(
    handle: bigint,
    bufPtr: KernelPointer,
    bufLen: number,
    limitLo: number,
    limitHi: number,
  ): number {
    // WHY: a failed append attempt must invalidate any abandoned result from
    // an earlier call before Rust can ask for a position.
    this.#appendOutcomeLatch = null;
    const h = intrinsicNumber(handle);
    let data: Uint8Array;
    try {
      data = this.#readKernelBytes(bufPtr, bufLen);
    } catch (error) {
      return negErrno(error);
    }

    const encodedLimit = signedI64FromWords(limitLo, limitHi);
    if (encodedLimit < -1n) {
      throw new Error("kernel append limit is not -1 or a file position");
    }
    const limit: HostFileOffset | null = encodedLimit === -1n
      ? null
      : encodedLimit <= intrinsicBigInt(INTRINSIC_NUMBER_MAX_SAFE_INTEGER)
        ? intrinsicNumber(encodedLimit)
        : encodedLimit;

    let outcome: AppendOutcome;
    try {
      outcome = this.io.append(
        h,
        data,
        typedArrayByteLength(data),
        limit,
      );
    } catch (error) {
      if (isHostAppendContractError(error)) throw error;
      return negErrno(error);
    }

    // Backend contract violations are not ordinary I/O failures: the backing
    // may already have mutated. Throwing through the active Wasm export lets
    // the kernel entry gate poison this generation instead of returning EIO
    // and continuing with an unknowable cursor.
    const written = outcome.written;
    if (
      !intrinsicNumberIsSafeInteger(written)
      || written < 0
      || written > typedArrayByteLength(data)
    ) {
      throw new Error("backend returned an invalid append byte count");
    }
    const checkedEnd = checkedHostFileOffset(outcome.end);
    const end = intrinsicBigInt(checkedEnd);
    if (end < intrinsicBigInt(written)) {
      throw new Error("backend returned an append end before its written bytes");
    }
    if (encodedLimit >= 0n) {
      const start = end - intrinsicBigInt(written);
      if (start >= encodedLimit) {
        if (written !== 0) {
          throw new Error(
            "backend mutated an append that began at its size limit",
          );
        }
      } else if (end > encodedLimit) {
        throw new Error("backend append exceeded its exclusive size limit");
      }
    }

    this.#appendOutcomeLatch = { handle, written, end };
    return written;
  }

  /**
   * Consume the exact end paired with the immediately preceding append.
   *
   * A scalar one-shot latch avoids adding another host-to-kernel memory write
   * while still binding the result to the handle and byte count Rust saw.
   */
  #hostAppendPosition(handle: bigint, written: number): bigint {
    const outcome = this.#appendOutcomeLatch;
    this.#appendOutcomeLatch = null;
    if (
      outcome === null
      || outcome.handle !== handle
      || !intrinsicNumberIsSafeInteger(written)
      || written < 0
      || outcome.written !== written
    ) {
      throw new Error("missing or mismatched append outcome");
    }
    return outcome.end;
  }

  /**
   * Read one allocation-proved source and issue one scalar write. Positioned
   * writes bypass stream-only stdout/shared-pipe behavior and preserve the
   * open file description's current offset.
   */
  #hostWriteAt(
    handle: bigint,
    bufPtr: KernelPointer,
    bufLen: number,
    offset: HostFileOffset | null,
  ): number {
    const h = Number(handle);
    let data: Uint8Array;
    try {
      data = this.#readKernelBytes(bufPtr, bufLen);
    } catch (error) {
      return negErrno(error);
    }

    if (offset === null) {
      // Check shared pipe registry
      const writeEntry = this.sharedPipes.get(h);
      if (writeEntry) {
        return writeEntry.pipe.write(data);
      }

      // stdout / stderr — callback → process → console fallback chain
      if (h === 1) {
        if (this.callbacks.onStdout) {
          this.callbacks.onStdout(data);
        } else if (typeof process !== "undefined" && process.stdout) {
          process.stdout.write(data);
        } else {
          console.log(new TextDecoder().decode(data));
        }
        return bufLen;
      }
      if (h === 2) {
        if (this.callbacks.onStderr) {
          this.callbacks.onStderr(data);
        } else if (typeof process !== "undefined" && process.stderr) {
          process.stderr.write(data);
        } else {
          console.error(new TextDecoder().decode(data));
        }
        return bufLen;
      }
    }

    try {
      const dataLength = typedArrayByteLength(data);
      const written = this.io.write(h, data, offset, dataLength);
      return Number.isSafeInteger(written)
        && written >= 0
        && written <= dataLength
        ? written
        : -5;
    } catch (e) {
      return negErrno(e);
    }
  }

  /**
   * host_seek(handle: i64, offset_lo, offset_hi, whence) -> i64
   *
   * Combines the low and high 32-bit parts into a 64-bit offset.
   */
  #hostSeek(
    handle: bigint,
    offsetLo: number,
    offsetHi: number,
    whence: number,
  ): bigint {
    const h = Number(handle);
    const offset = signedI64FromWords(offsetLo, offsetHi);

    try {
      const result = checkedHostFileOffset(this.io.seek(h, offset, whence));
      const exactResult = BigInt(result);
      // WHY: negative i64 values on this import encode errno for Rust. A
      // backend seek result is a file position, so accepting one would let a
      // malformed backend forge an errno (and i64::MIN cannot be negated in
      // Rust). Collapse the broken backend contract to EIO.
      return exactResult < 0n ? -5n : exactResult;
    } catch (e) {
      return BigInt(negErrno(e));
    }
  }

  /**
   * host_fstat(handle: i64, stat_ptr) -> i32
   *
   * Writes a WasmStat structure into Wasm memory at stat_ptr.
   *
   */
  #hostFstat(
    handle: bigint,
    destination: RustLentKernelDestination,
  ): number {
    const h = Number(handle);

    const image = this.#programImages.get(h);
    if (image !== undefined) {
      // A read-only regular file with no name anywhere (`nlink` 0) and no
      // identity to share a page cache on (`ino` 0: see `StatResult.ino`).
      this.#writeStatToMemory(destination, {
        dev: 0, ino: 0, mode: 0o100555, nlink: 0, uid: 0, gid: 0,
        size: image.byteLength, atimeMs: 0, mtimeMs: 0, ctimeMs: 0,
      });
      return 0;
    }

    try {
      const stat = this.io.fstat(h);
      this.#writeStatToMemory(destination, stat);
      if (this.fstatHandleCapture) this.fstatHandleCapture.handle = h;
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  /**
   * Write a StatResult into the WasmStat struct at the given Wasm memory offset.
   */
  #writeStatToMemory(
    destination: RustLentKernelDestination,
    stat: StatResult,
  ): void {
    // Build the complete structure in host-owned memory, then publish it only
    // after the pointer and Rust-declared fixed capacity have both passed.
    const bytes = new IntrinsicUint8Array(WASM_STAT_SIZE);
    const dv = new IntrinsicDataView(typedArrayBuffer(bytes));
    encodeWasmStat(dv, stat);
    this.#writeKernelBytes(destination, bytes);
  }


  #writeStatfsToMemory(
    destination: RustLentKernelDestination,
    statfs: StatfsResult,
  ): void {
    const bytes = new IntrinsicUint8Array(WASM_STATFS_SIZE);
    const dv = new IntrinsicDataView(typedArrayBuffer(bytes));

    const u32 = (value: number): number => {
      if (!Number.isFinite(value)) return 0;
      return Math.max(0, Math.floor(value)) >>> 0;
    };
    const u64 = (value: number): bigint => {
      if (!Number.isFinite(value) || value <= 0) return 0n;
      return BigInt(Math.min(Math.floor(value), Number.MAX_SAFE_INTEGER));
    };

    dataViewSetUint32(dv, 0, u32(statfs.type), true);
    dataViewSetUint32(dv, 4, u32(statfs.bsize), true);
    dataViewSetBigUint64(dv, 8, u64(statfs.blocks), true);
    dataViewSetBigUint64(dv, 16, u64(statfs.bfree), true);
    dataViewSetBigUint64(dv, 24, u64(statfs.bavail), true);
    dataViewSetBigUint64(dv, 32, u64(statfs.files), true);
    dataViewSetBigUint64(dv, 40, u64(statfs.ffree), true);
    dataViewSetBigUint64(dv, 48, u64(statfs.fsid), true);
    dataViewSetUint32(dv, 56, u32(statfs.namelen), true);
    dataViewSetUint32(dv, 60, u32(statfs.frsize), true);
    dataViewSetUint32(dv, 64, u32(statfs.flags), true);
    this.#writeKernelBytes(destination, bytes);
  }

  // ---- Phase 2: Path-based and directory host imports ----

  /**
   * Read a single path component from Wasm memory.
   *
   * Under the handle-only kernel contract this is never a path: the kernel
   * resolves mount routing, `..`, and symlink chains itself and hands this
   * host exactly one component, relative to a directory handle this host
   * previously issued. `"."` names the directory itself, which is how a mount
   * root is addressed. The only exception is a symlink *target*, which is
   * opaque data stored verbatim and never resolved here.
   */
  #readComponentFromMemory(ptr: KernelPointer, len: number): string {
    return new TextDecoder().decode(this.#readKernelBytes(ptr, len));
  }

  // ---- The optional host-directory capability ----
  //
  // Every import below resolves ONE path component relative to a directory
  // handle this host issued. A host with no host-backed mount implements none
  // of them and the kernel never calls them, because no guest path can reach a
  // mount that does not exist.

  #hostOpenat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    flags: number,
    mode: number,
  ): bigint {
    try {
      const name = this.#readComponentFromMemory(namePtr, nameLen);
      const handle = this.io.openat(Number(dir), name, flags, mode);
      // Backends may reuse numeric handles after close. Never let an entry
      // staged for an older iterator leak into a new handle with the same id.
      this.pendingDirectoryEntries.delete(handle);
      return BigInt(handle);
    } catch (e) {
      return BigInt(negErrno(e));
    }
  }

  #hostFstatat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    flags: number,
    destination: RustLentKernelDestination,
  ): number {
    try {
      const name = this.#readComponentFromMemory(namePtr, nameLen);
      const stat = this.io.fstatat(Number(dir), name, flags);
      this.#writeStatToMemory(destination, stat);
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostLstatComponents(
    dir: bigint,
    namesPtr: KernelPointer,
    namesLen: number,
    statsDestination: RustLentKernelDestination,
    outcomeDestination: RustLentKernelDestination,
  ): number {
    try {
      const statsCap = Math.floor(statsDestination.capacity / WASM_STAT_SIZE);
      if (this.io.lstatComponents === undefined) return NEG_ERRNO_BY_NAME.ENOSYS!;
      // The one import that takes several components: plain names joined by
      // `/`, which `lstatComponents` checks and looks up without following
      // any symlink. See `HostIO::host_lstat_components`.
      const names = this.#readComponentFromMemory(namesPtr, namesLen).split("/");
      const walk = this.io.lstatComponents(Number(dir), names.slice(0, statsCap));
      const count = Math.min(walk.stats.length, statsCap);
      const stats = new IntrinsicUint8Array(count * WASM_STAT_SIZE);
      const statsView = new IntrinsicDataView(typedArrayBuffer(stats));
      for (let i = 0; i < count; i++) {
        encodeWasmStat(statsView, walk.stats[i]!, i * WASM_STAT_SIZE);
      }
      this.#writeKernelBytes(statsDestination, stats);
      const outcome = new IntrinsicUint8Array(HOST_COMPONENT_WALK_OUTCOME_SIZE);
      const outcomeView = new IntrinsicDataView(typedArrayBuffer(outcome));
      dataViewSetBigInt64(outcomeView, 0, BigInt(walk.anchor), true);
      dataViewSetInt32(
        outcomeView,
        8,
        walk.stopped === undefined ? 0 : -negErrno(walk.stopped),
        true,
      );
      this.#writeKernelBytes(outcomeDestination, outcome);
      return count;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostMkdirat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    mode: number,
  ): number {
    try {
      this.io.mkdirat(
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
        mode,
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostUnlinkat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    flags: number,
  ): number {
    try {
      this.io.unlinkat(
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
        flags,
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostRenameat(
    oldDir: bigint,
    oldPtr: KernelPointer,
    oldLen: number,
    newDir: bigint,
    newPtr: KernelPointer,
    newLen: number,
  ): number {
    try {
      this.io.renameat(
        Number(oldDir),
        this.#readComponentFromMemory(oldPtr, oldLen),
        Number(newDir),
        this.#readComponentFromMemory(newPtr, newLen),
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostLinkat(
    oldDir: bigint,
    oldPtr: KernelPointer,
    oldLen: number,
    newDir: bigint,
    newPtr: KernelPointer,
    newLen: number,
    _flags: number,
  ): number {
    try {
      this.io.linkat(
        Number(oldDir),
        this.#readComponentFromMemory(oldPtr, oldLen),
        Number(newDir),
        this.#readComponentFromMemory(newPtr, newLen),
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostSymlinkat(
    targetPtr: KernelPointer,
    targetLen: number,
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
  ): number {
    try {
      // The target is opaque data stored verbatim — never a path this host
      // resolves — while `name` is the entry to create.
      const target = this.#readComponentFromMemory(targetPtr, targetLen);
      this.io.symlinkat(
        target,
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostReadlinkat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    destination: RustLentKernelDestination,
  ): number {
    try {
      const name = this.#readComponentFromMemory(namePtr, nameLen);
      const target = this.io.readlinkat(Number(dir), name);
      const encoded = new TextEncoder().encode(target);
      const n = Math.min(encoded.length, destination.capacity);
      this.#writeKernelBytes(destination, subarrayUint8Array(encoded, 0, n));
      return n;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostFchmodat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    mode: number,
  ): number {
    try {
      this.io.fchmodat(
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
        mode,
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostFchownat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    uid: number,
    gid: number,
    flags: number,
  ): number {
    try {
      this.io.fchownat(
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
        uid,
        gid,
        flags,
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostUtimensat(
    dir: bigint,
    namePtr: KernelPointer,
    nameLen: number,
    atimeSec: bigint,
    atimeNsec: bigint,
    mtimeSec: bigint,
    mtimeNsec: bigint,
    flags: number,
  ): number {
    try {
      this.io.utimensatAt(
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
        Number(atimeSec),
        Number(atimeNsec),
        Number(mtimeSec),
        Number(mtimeNsec),
        flags,
      );
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostFstatfs(
    handle: bigint,
    destination: RustLentKernelDestination,
  ): number {
    const image = this.#programImages.get(Number(handle));
    if (image !== undefined) {
      this.#writeStatfsToMemory(destination, {
        type: 0x4b505247, bsize: 4096, blocks: Math.ceil(image.byteLength / 4096),
        bfree: 0, bavail: 0, files: 1, ffree: 0, fsid: 0,
        namelen: 0, frsize: 4096, flags: 1 | STATFS_FLAGS.ST_NOSUID,
      });
      return 0;
    }
    if (!this.io.fstatfs) return -38; // ENOSYS
    try {
      const statfs = this.io.fstatfs(Number(handle));
      this.#writeStatfsToMemory(destination, statfs);
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  #hostFpathconf(
    handle: bigint,
    name: number,
    destination: RustLentKernelDestination,
  ): number {
    try {
      const value = this.io.fpathconf(Number(handle), name);
      const bytes = new IntrinsicUint8Array(8);
      dataViewSetBigInt64(
        new IntrinsicDataView(typedArrayBuffer(bytes)),
        0,
        BigInt(value ?? -1),
        true,
      );
      this.#writeKernelBytes(destination, bytes);
      return 0;
    } catch (e) {
      return negErrno(e);
    }
  }

  /**
   * host_readdir(dir_handle: i64, dirent_ptr, name_ptr, name_len) -> i32
   *
   * Writes a WasmDirent struct and the entry name to Wasm memory.
   * Returns 1 if an entry was written, 0 at end-of-directory, -1 on error.
   */
  #hostReaddir(
    dirHandle: bigint,
    direntDestination: RustLentKernelDestination,
    nameDestination: RustLentKernelDestination,
  ): number {
    try {
      const h = Number(dirHandle);
      let dirEntry = this.pendingDirectoryEntries.get(h);
      if (dirEntry === undefined) {
        const next = this.io.readdir(h);
        if (next === null) return 0; // end of directory
        this.pendingDirectoryEntries.set(h, next);
        dirEntry = next;
      }

      // Write the generated WasmDirent layout. Rust owns these offsets so a
      // future layout change cannot silently desynchronize host copy-back.
      const encoded = new TextEncoder().encode(dirEntry.name);
      if (encoded.length > nameDestination.capacity) {
        // WHY: this legacy iterator consumes one complete entry per success.
        // Truncating the name would both publish a false result and lose the
        // entry. Leave it pending so an exact-capacity retry sees the same
        // bytes, and mutate neither caller-visible destination on failure.
        return NEG_ERRNO_BY_NAME.ERANGE;
      }
      const n = encoded.length;
      const dirent = new IntrinsicUint8Array(WASM_DIRENT_SIZE);
      const view = new IntrinsicDataView(typedArrayBuffer(dirent));
      dataViewSetBigUint64(
        view,
        WASM_DIRENT_INO_OFFSET,
        BigInt(dirEntry.ino),
        true,
      );
      dataViewSetUint32(view, WASM_DIRENT_TYPE_OFFSET, dirEntry.type, true);
      dataViewSetUint32(view, WASM_DIRENT_NAME_LENGTH_OFFSET, n, true);
      this.#writeKernelBytes(
        direntDestination,
        dirent,
      );
      this.#writeKernelBytes(
        nameDestination,
        subarrayUint8Array(encoded, 0, n),
      );

      this.pendingDirectoryEntries.delete(h);
      return 1;
    } catch (e) {
      return negErrno(e);
    }
  }

  // ---- Phase 7: Time host imports ----

  /**
   * host_clock_gettime(clock_id, sec_ptr, nsec_ptr) -> i32
   *
   * Writes the current time (seconds and nanoseconds) to Wasm memory
   * at the given pointers.
   */
  #hostClockGettime(
    clockId: number,
    secondsDestination: RustLentKernelDestination,
    nanosecondsDestination: RustLentKernelDestination,
  ): number {
    try {
      const result = this.io.clockGettime(clockId);
      const seconds = new IntrinsicUint8Array(8);
      const nanoseconds = new IntrinsicUint8Array(8);
      dataViewSetBigInt64(
        new IntrinsicDataView(typedArrayBuffer(seconds)),
        0,
        BigInt(result.sec),
        true,
      );
      dataViewSetBigInt64(
        new IntrinsicDataView(typedArrayBuffer(nanoseconds)),
        0,
        BigInt(result.nsec),
        true,
      );
      this.#writeKernelBytes(
        secondsDestination,
        seconds,
      );
      this.#writeKernelBytes(
        nanosecondsDestination,
        nanoseconds,
      );
      return 0;
    } catch (error) {
      return negErrno(error);
    }
  }

  // ---- Phase 11: ftruncate/fsync/fchmod/fchown host imports ----

  #hostFtruncate(handle: bigint, length: bigint): number {
    if (length < 0n) return -22; // EINVAL
    if (length > BigInt(Number.MAX_SAFE_INTEGER)) return -75; // EOVERFLOW
    try {
      this.io.ftruncate(Number(handle), Number(length));
      return 0;
    } catch {
      return -1;
    }
  }

  #hostFsync(handle: bigint): number {
    try {
      this.io.fsync(Number(handle));
      return 0;
    } catch {
      return -1;
    }
  }

  /**
   * host_fchmod(handle: i64, mode: u32) -> i32
   */
  #hostFchmod(handle: bigint, mode: number): number {
    try {
      this.io.fchmod(Number(handle), mode);
      return 0;
    } catch {
      return -1;
    }
  }

  /**
   * host_fchown(handle: i64, uid: u32, gid: u32) -> i32
   */
  #hostFchown(handle: bigint, uid: number, gid: number): number {
    try {
      this.io.fchown(Number(handle), uid, gid);
      return 0;
    } catch {
      return -1;
    }
  }

  // ---- Phase 14: Alarm ----

  #hostSetAlarm(delayMs: bigint): number {
    if (this.callbacks.onAlarm) {
      return this.callbacks.onAlarm(delayMs);
    }
    return 0;
  }

  #hostSetPosixTimer(timerId: number, signo: number, valueMs: number, intervalMs: number): number {
    if (this.callbacks.onPosixTimer) {
      return this.callbacks.onPosixTimer(timerId, signo, valueMs, intervalMs);
    }
    return 0;
  }

  // ---- Public API: Socket & Poll operations ----

  /**
   * Create a socket. Returns the fd or throws on error.
   */
  socket(domain: number, type: number, protocol: number): number {
    const fn = this.#instance!.exports.kernel_socket as (
      domain: number,
      type: number,
      protocol: number,
    ) => number;
    const result = fn(domain, type, protocol);
    if (result < 0) throw new Error(`socket failed: errno ${-result}`);
    return result;
  }

  /**
   * Create a connected pair of Unix domain stream sockets.
   * Returns [fd0, fd1].
   */
  socketpair(domain: number, type: number, protocol: number): [number, number] {
    return this.#requireApiScratch().withLease((scratch) => {
      const result = scratch.invokeKernelExport("kernel_socketpair", [
        domain,
        type,
        protocol,
        scratch.exportPointer(0, KERNEL_SCRATCH_FD_PAIR_BYTES),
        KERNEL_SCRATCH_FD_PAIR_BYTES,
      ]);
      if (result < 0) throw new Error(`socketpair failed: errno ${-result}`);
      const output = scratch.dataView(0, KERNEL_SCRATCH_FD_PAIR_BYTES);
      return [output.getInt32(0, true), output.getInt32(4, true)];
    });
  }

  /**
   * Shut down part of a full-duplex socket connection.
   */
  shutdown(fd: number, how: number): void {
    const fn = this.#instance!.exports.kernel_shutdown as (
      fd: number,
      how: number,
    ) => number;
    const result = fn(fd, how);
    if (result < 0) throw new Error(`shutdown failed: errno ${-result}`);
  }

  /**
   * Send data on a connected socket. Returns bytes sent.
   */
  send(fd: number, data: Uint8Array, flags: number = 0): number {
    const exactData = intrinsicUint8ArrayView(data, "socket send input");
    const exactLength = typedArrayByteLength(exactData);
    return this.#requireApiScratch().withLease((scratch) => {
      scratch.copyFrom(exactData);
      const result = scratch.invokeKernelExport("kernel_send", [
        fd,
        scratch.exportPointer(0, exactLength),
        exactLength,
        flags,
      ]);
      if (result < 0) throw new Error(`send failed: errno ${-result}`);
      if (!Number.isSafeInteger(result) || result > exactLength) {
        throw new Error(`send returned invalid byte count ${result}`);
      }
      return result;
    });
  }

  /**
   * Receive data from a connected socket. Returns the received data.
   */
  recv(fd: number, maxLen: number, flags: number = 0): Uint8Array {
    if (!Number.isSafeInteger(maxLen) || maxLen < 0) {
      throw new Error("recv length must be a non-negative safe integer");
    }
    return this.#requireApiScratch().withLease((scratch) => {
      const result = scratch.invokeKernelExport("kernel_recv", [
        fd,
        scratch.exportPointer(0, maxLen),
        maxLen,
        flags,
      ]);
      if (result < 0) throw new Error(`recv failed: errno ${-result}`);
      if (!Number.isSafeInteger(result) || result > maxLen) {
        throw new Error(`recv returned invalid byte count ${result}`);
      }
      return scratch.copyOut(0, result);
    });
  }

  /**
   * Poll file descriptors for I/O readiness.
   * Returns array of {fd, events, revents} with revents filled in.
   */
  poll(
    fds: Array<{ fd: number; events: number }>,
    timeout: number,
  ): Array<{ fd: number; events: number; revents: number }> {
    const nfds = fds.length;
    if (!Number.isSafeInteger(nfds) || nfds < 0) {
      throw new Error("poll descriptor count must be a non-negative safe integer");
    }
    const scratchRegion = this.#requireApiScratch();
    const descriptorCapacity = Math.floor(
      scratchRegion.capacity / STRUCT_SIZE_WASM_POLL_FD,
    );
    if (nfds > descriptorCapacity) {
      throw new Error(
        `poll descriptor count ${nfds} exceeds owned scratch capacity ` +
          String(descriptorCapacity),
      );
    }
    return scratchRegion.withLease((scratch) => {
      const byteLength = nfds * STRUCT_SIZE_WASM_POLL_FD;
      const view = scratch.dataView(0, byteLength);
      for (let index = 0; index < nfds; index++) {
        const offset = index * STRUCT_SIZE_WASM_POLL_FD;
        view.setInt32(
          offset + WASM_POLL_FD_FD_OFFSET,
          fds[index].fd,
          true,
        );
        view.setInt16(
          offset + WASM_POLL_FD_EVENTS_OFFSET,
          fds[index].events,
          true,
        );
        view.setInt16(offset + WASM_POLL_FD_REVENTS_OFFSET, 0, true);
      }
      const result = scratch.invokeKernelExport("kernel_poll", [
        scratch.exportPointer(0, byteLength),
        byteLength,
        nfds,
        timeout,
      ]);
      if (result < 0) throw new Error(`poll failed: errno ${-result}`);
      if (!Number.isSafeInteger(result) || result > nfds) {
        throw new Error(`poll returned invalid ready count ${result}`);
      }
      const resultView = scratch.dataView(0, byteLength);
      return fds.map((entry, index) => ({
        fd: entry.fd,
        events: entry.events,
        revents: resultView.getInt16(
          index * STRUCT_SIZE_WASM_POLL_FD
            + WASM_POLL_FD_REVENTS_OFFSET,
          true,
        ),
      }));
    });
  }

  /**
   * Get a socket option value.
   */
  getsockopt(fd: number, level: number, optname: number): number {
    return this.#requireApiScratch().withLease((scratch) => {
      const output = scratch.dataView(
        0,
        KERNEL_SCRATCH_SOCKLEN_BYTES * 2,
      );
      output.setUint32(
        KERNEL_SCRATCH_SOCKLEN_BYTES,
        KERNEL_SCRATCH_SOCKLEN_BYTES,
        true,
      );
      const result = scratch.invokeKernelExport("kernel_getsockopt", [
        fd,
        level,
        optname,
        scratch.exportPointer(0, KERNEL_SCRATCH_SOCKLEN_BYTES),
        KERNEL_SCRATCH_SOCKLEN_BYTES,
        scratch.exportPointer(
          KERNEL_SCRATCH_SOCKLEN_BYTES,
          KERNEL_SCRATCH_SOCKLEN_BYTES,
        ),
        KERNEL_SCRATCH_SOCKLEN_BYTES,
      ]);
      if (result < 0) throw new Error(`getsockopt failed: errno ${-result}`);
      const returnedLength = output.getUint32(
        KERNEL_SCRATCH_SOCKLEN_BYTES,
        true,
      );
      if (returnedLength !== KERNEL_SCRATCH_SOCKLEN_BYTES) {
        throw new Error(
          `getsockopt returned invalid scalar option length ${returnedLength}`,
        );
      }
      return output.getUint32(0, true);
    });
  }

  /**
   * Set a socket option value.
   */
  setsockopt(fd: number, level: number, optname: number, value: number): void {
    this.#requireApiScratch().withLease((scratch) => {
      // WHY: `value` is data, not a kernel address. Stage its complete scalar
      // representation in an allocator-owned region and pass the exact extent;
      // total Wasm memory size says nothing about this allocation's capacity.
      scratch.dataView(0, KERNEL_SCRATCH_SOCKLEN_BYTES).setUint32(
        0,
        value,
        true,
      );
      const result = scratch.invokeKernelExport("kernel_setsockopt", [
        fd,
        level,
        optname,
        scratch.exportPointer(0, KERNEL_SCRATCH_SOCKLEN_BYTES),
        KERNEL_SCRATCH_SOCKLEN_BYTES,
      ]);
      if (result < 0) throw new Error(`setsockopt failed: errno ${-result}`);
    });
  }

  // ---- Public API: Terminal operations ----

  /**
   * Get terminal attributes in musl's exact 60-byte struct termios layout.
   */
  tcgetattr(fd: number): Uint8Array {
    return this.#requireApiScratch().withLease((scratch) => {
      const result = scratch.invokeKernelExport("kernel_tcgetattr", [
        fd,
        scratch.exportPointer(0, 60),
        60,
      ]);
      if (result < 0) throw new Error(`tcgetattr failed: errno ${-result}`);
      return scratch.copyOut(0, 60);
    });
  }

  /**
   * Set terminal attributes.
   * action: 0=TCSANOW, 1=TCSADRAIN, 2=TCSAFLUSH
   */
  tcsetattr(fd: number, action: number, attrs: Uint8Array): void {
    const exactAttrs = intrinsicUint8ArrayView(
      attrs,
      "terminal attributes input",
    );
    this.#requireApiScratch().withLease((scratch) => {
      scratch.copyFrom(exactAttrs);
      const result = scratch.invokeKernelExport("kernel_tcsetattr", [
        fd,
        action,
        scratch.exportPointer(0, typedArrayByteLength(exactAttrs)),
        typedArrayByteLength(exactAttrs),
      ]);
      if (result < 0) throw new Error(`tcsetattr failed: errno ${-result}`);
    });
  }

  /**
   * Perform an ioctl operation.
   * For TIOCGWINSZ (0x5413): returns 8-byte buffer (ws_row, ws_col, ws_xpixel, ws_ypixel as u16 LE)
   * For TIOCSWINSZ (0x5414): pass 8-byte buffer to set window size
   */
  ioctl(
    fd: number,
    request: number,
    arg?: Uint8Array | number,
  ): Uint8Array {
    const fn = this.#instance!.exports.kernel_ioctl as (
      fd: number,
      request: number,
      bufPtr: KernelPointer,
      bufLen: number,
      processPointerWidth: number,
    ) => number;
    const contract = resolveIoctlContract(request);
    const wasm32Size = contract?.wasm32Size;
    if (contract && wasm32Size === null) {
      throw new Error(
        `ioctl 0x${(request >>> 0).toString(16)} has no wasm32 layout`,
      );
    }
    const expectedSize = wasm32Size ?? 0;
    return this.#requireApiScratch().withLease((scratch) => {
      let bufLen = 0;
      let scalarArgument = 0;
      if (contract?.argKind === "pointer") {
        if (typeof arg === "number") {
          throw new Error("pointer ioctl requires a byte buffer");
        }
        bufLen = expectedSize;
        if (arg && typedArrayByteLength(arg) !== bufLen) {
          throw new Error(
            `ioctl buffer is ${typedArrayByteLength(arg)} bytes; expected ${bufLen}`,
          );
        }
        if (!arg && contract.direction !== "out") {
          throw new Error("input ioctl requires a byte buffer");
        }
        if (arg) scratch.copyFrom(arg, 0, 0, bufLen);
        else scratch.fill(0, 0, bufLen);
      } else if (contract?.argKind === "scalar-i32") {
        if (!Number.isInteger(arg) || (arg as number) < -0x8000_0000 ||
            (arg as number) > 0xffff_ffff) {
          throw new Error("scalar ioctl argument must fit in 32 bits");
        }
        scalarArgument = (arg as number) >>> 0;
      }
      const result = contract?.argKind === "pointer"
        ? scratch.invokeKernelExport("kernel_ioctl", [
          fd,
          request,
          scratch.exportPointer(0, bufLen),
          bufLen,
          4,
        ])
        : fn(
          fd,
          request,
          this.toKernelPtr(scalarArgument),
          bufLen,
          4,
        );
      if (result < 0) throw new Error(`ioctl failed: errno ${-result}`);
      return bufLen === 0 ? new IntrinsicUint8Array(0) : scratch.copyOut(0, bufLen);
    });
  }

  /**
   * Set signal handler (legacy API). Returns previous handler value.
   * handler: 0=SIG_DFL, 1=SIG_IGN, or function pointer index
   */
  signal(signum: number, handler: number): number {
    const fn = this.#instance!.exports.kernel_signal as (
      signum: number,
      handler: number,
    ) => number;
    const result = fn(signum, handler);
    if (result < 0) throw new Error(`signal failed: errno ${-result}`);
    return result;
  }

  // ---- Public API: Phase 10 Extended POSIX ----

  /**
   * Set file creation mask. Returns previous mask.
   */
  umask(mask: number): number {
    const fn = this.#instance!.exports.kernel_umask as (mask: number) => number;
    return fn(mask);
  }

  /**
   * Get system identification. Returns object with sysname, nodename, release, version, machine.
   */
  uname(): { sysname: string; nodename: string; release: string; version: string; machine: string } {
    return this.#requireApiScratch().withLease((scratch) => {
      const result = scratch.invokeKernelExport("kernel_uname", [
        scratch.exportPointer(0, 325),
        325,
      ]);
      if (result < 0) throw new Error(`uname failed: errno ${-result}`);
      const bytes = scratch.copyOut(0, 325);
      const decoder = new TextDecoder();
      const readField = (offset: number): string => {
        let end = offset;
        while (end < offset + 65 && bytes[end] !== 0) end++;
        return decoder.decode(subarrayUint8Array(bytes, offset, end));
      };
      return {
        sysname: readField(0),
        nodename: readField(65),
        release: readField(130),
        version: readField(195),
        machine: readField(260),
      };
    });
  }

  /**
   * Get configurable system variable value.
   */
  sysconf(name: number): number {
    const fn = this.#instance!.exports.kernel_sysconf as (name: number) => bigint;
    const result = fn(name);
    return Number(result);
  }

  /**
   * Duplicate fd with flags. Unlike dup2, returns error if oldfd == newfd.
   */
  dup3(oldfd: number, newfd: number, flags: number): number {
    const fn = this.#instance!.exports.kernel_dup3 as (
      oldfd: number, newfd: number, flags: number
    ) => number;
    const result = fn(oldfd, newfd, flags);
    if (result < 0) throw new Error(`dup3 failed: errno ${-result}`);
    return result;
  }

  /**
   * Create pipe with flags (O_NONBLOCK, O_CLOEXEC). Returns [readFd, writeFd].
   */
  pipe2(flags: number): [number, number] {
    return this.#requireApiScratch().withLease((scratch) => {
      const result = scratch.invokeKernelExport("kernel_pipe2", [
        flags,
        scratch.exportPointer(0, KERNEL_SCRATCH_FD_PAIR_BYTES),
        KERNEL_SCRATCH_FD_PAIR_BYTES,
      ]);
      if (result < 0) throw new Error(`pipe2 failed: errno ${-result}`);
      const output = scratch.dataView(0, KERNEL_SCRATCH_FD_PAIR_BYTES);
      return [output.getInt32(0, true), output.getInt32(4, true)];
    });
  }

  /**
   * Truncate file to specified length.
   */
  ftruncate(fd: number, length: number): void {
    if (!Number.isSafeInteger(length) || length < 0) {
      throw new Error("ftruncate length must be a non-negative safe integer");
    }
    const fn = this.#instance!.exports.kernel_ftruncate as (
      fd: number, length: bigint
    ) => number;
    // WHY: direct Wasm i64 parameters are JavaScript BigInt values. Splitting
    // this scalar into i32 words changes the call shape and traps before Rust.
    const result = fn(fd, BigInt(length));
    if (result < 0) throw new Error(`ftruncate failed: errno ${-result}`);
  }

  /**
   * Synchronize file state to storage.
   */
  fsync(fd: number): void {
    const fn = this.#instance!.exports.kernel_fsync as (fd: number) => number;
    const result = fn(fd);
    if (result < 0) throw new Error(`fsync failed: errno ${-result}`);
  }

  // ---- Public API: Phase 11 Final Gaps ----

  /**
   * Truncate a file by path to specified length.
   */
  truncate(path: string, length: number): void {
    if (!Number.isSafeInteger(length) || length < 0) {
      throw new Error("truncate length must be a non-negative safe integer");
    }
    const encodedPath = new TextEncoder().encode(path);
    this.#requireApiScratch().withLease((scratch) => {
      scratch.copyFrom(encodedPath);
      const result = scratch.invokeKernelExport("kernel_truncate", [
        scratch.exportPointer(0, typedArrayByteLength(encodedPath)),
        typedArrayByteLength(encodedPath),
        BigInt(length),
      ]);
      if (result < 0) throw new Error(`truncate failed: errno ${-result}`);
    });
  }

  /**
   * Synchronize file data to storage (alias for fsync in Wasm).
   */
  fdatasync(fd: number): void {
    const fn = this.#instance!.exports.kernel_fdatasync as (fd: number) => number;
    const result = fn(fd);
    if (result < 0) throw new Error(`fdatasync failed: errno ${-result}`);
  }

  /**
   * Change file mode via fd.
   */
  fchmod(fd: number, mode: number): void {
    const fn = this.#instance!.exports.kernel_fchmod as (fd: number, mode: number) => number;
    const result = fn(fd, mode);
    if (result < 0) throw new Error(`fchmod failed: errno ${-result}`);
  }

  /**
   * Change file owner/group via fd.
   */
  fchown(fd: number, uid: number, gid: number): void {
    const fn = this.#instance!.exports.kernel_fchown as (
      fd: number, uid: number, gid: number
    ) => number;
    const result = fn(fd, uid, gid);
    if (result < 0) throw new Error(`fchown failed: errno ${-result}`);
  }

  /**
   * Get process group ID.
   */
  getpgrp(): number {
    const fn = this.#instance!.exports.kernel_getpgrp as () => number;
    return fn();
  }

  /**
   * Set process group ID.
   */
  setpgid(pid: number, pgid: number): void {
    const fn = this.#instance!.exports.kernel_setpgid as (
      pid: number, pgid: number
    ) => number;
    const result = fn(pid, pgid);
    if (result < 0) throw new Error(`setpgid failed: errno ${-result}`);
  }

  /**
   * Get session ID.
   */
  getsid(pid: number): number {
    const fn = this.#instance!.exports.kernel_getsid as (pid: number) => number;
    const result = fn(pid);
    if (result < 0) throw new Error(`getsid failed: errno ${-result}`);
    return result;
  }

  /**
   * Create new session.
   */
  setsid(): number {
    const fn = this.#instance!.exports.kernel_setsid as () => number;
    const result = fn();
    if (result < 0) throw new Error(`setsid failed: errno ${-result}`);
    return result;
  }

  // ---- Public API: Phase 12 Remaining Tractable ----

  /**
   * Set real and effective user ID.
   */
  setuid(uid: number): void {
    const fn = this.#instance!.exports.kernel_setuid as (uid: number) => number;
    const result = fn(uid);
    if (result < 0) throw new Error(`setuid failed: errno ${-result}`);
  }

  /**
   * Set real and effective group ID.
   */
  setgid(gid: number): void {
    const fn = this.#instance!.exports.kernel_setgid as (gid: number) => number;
    const result = fn(gid);
    if (result < 0) throw new Error(`setgid failed: errno ${-result}`);
  }

  /**
   * Set effective user ID.
   */
  seteuid(euid: number): void {
    const fn = this.#instance!.exports.kernel_seteuid as (euid: number) => number;
    const result = fn(euid);
    if (result < 0) throw new Error(`seteuid failed: errno ${-result}`);
  }

  /**
   * Set effective group ID.
   */
  setegid(egid: number): void {
    const fn = this.#instance!.exports.kernel_setegid as (egid: number) => number;
    const result = fn(egid);
    if (result < 0) throw new Error(`setegid failed: errno ${-result}`);
  }

  /**
   * Get resource usage. Returns 144-byte rusage struct.
   */
  getrusage(who: number): Uint8Array {
    return this.#requireApiScratch().withLease((scratch) => {
      const result = scratch.invokeKernelExport("kernel_getrusage", [
        who,
        scratch.exportPointer(0, 144),
        144,
      ]);
      if (result < 0) throw new Error(`getrusage failed: errno ${-result}`);
      return scratch.copyOut(0, 144);
    });
  }

  /**
   * select() — synchronous I/O multiplexing.
   * Takes fd arrays for read/write/except monitoring, returns arrays of ready fds.
   */
  select(
    nfds: number,
    readfds: number[] | null,
    writefds: number[] | null,
    exceptfds: number[] | null,
  ): { readReady: number[]; writeReady: number[]; exceptReady: number[] } {
    if (
      !Number.isSafeInteger(nfds) ||
      nfds < 0 ||
      nfds > SELECT_FD_SETSIZE
    ) {
      throw new Error(
        `select nfds must be between 0 and ${SELECT_FD_SETSIZE}`,
      );
    }
    const validateSet = (set: number[] | null): void => {
      for (const fd of set ?? []) {
        if (!Number.isSafeInteger(fd) || fd < 0 || fd >= nfds) {
          throw new Error(`select fd ${fd} is outside nfds ${nfds}`);
        }
      }
    };
    validateSet(readfds);
    validateSet(writefds);
    validateSet(exceptfds);

    return this.#requireApiScratch().withLease((scratch) => {
      const totalSetBytes = 3 * SELECT_FD_SET_BYTES;
      scratch.fill(0, 0, totalSetBytes);
      const readOffset = 0;
      const writeOffset = SELECT_FD_SET_BYTES;
      const exceptOffset = 2 * SELECT_FD_SET_BYTES;
      // WHY: keep every lease operation visibly inside withLease. A local
      // helper that closes over scratch could be retained during a refactor and
      // resume after another select has replaced the shared allocation bytes.
      if (readfds) {
        const bytes = scratch.dataView(readOffset, SELECT_FD_SET_BYTES);
        for (const fd of readfds) {
          const byteOffset = Math.floor(fd / 8);
          bytes.setUint8(
            byteOffset,
            bytes.getUint8(byteOffset) | (1 << (fd % 8)),
          );
        }
      }
      if (writefds) {
        const bytes = scratch.dataView(writeOffset, SELECT_FD_SET_BYTES);
        for (const fd of writefds) {
          const byteOffset = Math.floor(fd / 8);
          bytes.setUint8(
            byteOffset,
            bytes.getUint8(byteOffset) | (1 << (fd % 8)),
          );
        }
      }
      if (exceptfds) {
        const bytes = scratch.dataView(exceptOffset, SELECT_FD_SET_BYTES);
        for (const fd of exceptfds) {
          const byteOffset = Math.floor(fd / 8);
          bytes.setUint8(
            byteOffset,
            bytes.getUint8(byteOffset) | (1 << (fd % 8)),
          );
        }
      }
      const nullPointer = this.toKernelPtr(0);
      // WHY: each nullable pointer is immediately followed by the exact extent
      // Rust may access. This keeps capacity proof coupled to the pointer across
      // the host/kernel boundary and avoids eight subtly different call shapes.
      const result = scratch.invokeKernelExport("kernel_select", [
        nfds,
        readfds
          ? scratch.exportPointer(readOffset, SELECT_FD_SET_BYTES)
          : nullPointer,
        readfds ? SELECT_FD_SET_BYTES : 0,
        writefds
          ? scratch.exportPointer(writeOffset, SELECT_FD_SET_BYTES)
          : nullPointer,
        writefds ? SELECT_FD_SET_BYTES : 0,
        exceptfds
          ? scratch.exportPointer(exceptOffset, SELECT_FD_SET_BYTES)
          : nullPointer,
        exceptfds ? SELECT_FD_SET_BYTES : 0,
        0,
      ]);
      if (result < 0) throw new Error(`select failed: errno ${-result}`);
      const readReady: number[] = [];
      if (readfds) {
        const bytes = scratch.dataView(readOffset, SELECT_FD_SET_BYTES);
        for (const fd of readfds) {
          if (
            ((bytes.getUint8(Math.floor(fd / 8)) >> (fd % 8)) & 1) !== 0
          ) {
            readReady.push(fd);
          }
        }
      }
      const writeReady: number[] = [];
      if (writefds) {
        const bytes = scratch.dataView(writeOffset, SELECT_FD_SET_BYTES);
        for (const fd of writefds) {
          if (
            ((bytes.getUint8(Math.floor(fd / 8)) >> (fd % 8)) & 1) !== 0
          ) {
            writeReady.push(fd);
          }
        }
      }
      const exceptReady: number[] = [];
      if (exceptfds) {
        const bytes = scratch.dataView(exceptOffset, SELECT_FD_SET_BYTES);
        for (const fd of exceptfds) {
          if (
            ((bytes.getUint8(Math.floor(fd / 8)) >> (fd % 8)) & 1) !== 0
          ) {
            exceptReady.push(fd);
          }
        }
      }
      return {
        readReady,
        writeReady,
        exceptReady,
      };
    });
  }

  // ---- Networking host imports ----

  #hostNetConnect(
    handle: number,
    addrPtr: KernelPointer,
    addrLen: number,
    port: number,
    peer: GuestTcpPeer,
    source?: NetworkAddress,
  ): number {
    if (!this.io.network) return -111; // -ECONNREFUSED
    let addr: Uint8Array;
    try {
      addr = this.#readKernelBytes(addrPtr, addrLen);
    } catch {
      return -14; // EFAULT
    }
    try {
      this.io.network.connect(handle, addr, port, source, peer);
      return 0;
    } catch (error: any) {
      if (Number.isInteger(error?.errno) && error.errno > 0 && error.errno <= 4095) return -error.errno;
      return -111; // -ECONNREFUSED
    }
  }

  #hostNetConnectStatus(handle: number): number {
    if (!this.io.network) return -107; // -ENOTCONN
    try {
      // Backend returns positive errno on failure; kernel expects negative.
      const status = this.io.network.connectStatus(handle);
      return status > 0 ? -status : status;
    } catch {
      return -107; // -ENOTCONN
    }
  }

  #hostNetSend(
    handle: number,
    bufPtr: KernelPointer,
    bufLen: number,
    flags: number,
  ): number {
    if (!this.io.network) return -107; // -ENOTCONN
    let data: Uint8Array;
    try {
      data = this.#readKernelBytes(bufPtr, bufLen);
    } catch {
      return -14; // EFAULT
    }
    try {
      const sent = this.io.network.send(handle, data, flags);
      const dataLength = typedArrayByteLength(data);
      return Number.isSafeInteger(sent)
        && sent >= 0
        && sent <= dataLength
        ? sent
        : -5;
    } catch (e: any) {
      if (e?.errno === 11) return -11; // -EAGAIN
      // WHY: this used to answer -EPIPE for every backend failure, telling the
      // guest a specific TCP event had happened that no layer had determined.
      // `negErrno` reports what the backend actually said — a Node socket
      // error's `code` ("ECONNREFUSED", "ETIMEDOUT", …) or an explicit POSIX
      // `errno` — and falls back to EIO when nothing classified it, which is
      // the truthful answer for an unclassified failure.
      return negErrno(e);
    }
  }

  #hostNetRecv(
    handle: number,
    destination: RustLentKernelDestination,
    flags: number,
  ): number {
    if (!this.io.network) return -107; // -ENOTCONN
    try {
      const produced = this.io.network.recv(
        handle,
        destination.capacity,
        flags,
      );
      let data: Uint8Array;
      try {
        data = intrinsicUint8ArrayView(
          produced,
          "network receive output",
        );
      } catch {
        return -5; // EIO: the backend violated its byte-source contract.
      }
      const dataLength = typedArrayByteLength(data);
      if (dataLength > destination.capacity) {
        return -5; // EIO: backend violated the supplied capacity
      }
      if (dataLength > 0) {
        // Recheck after the backend callback in case memory grew while the
        // Rust import was suspended in host code.
        this.#writeKernelBytes(destination, data);
      }
      return dataLength;
    } catch (e: any) {
      if (e?.errno === 11) return -11; // -EAGAIN
      // WHY: this used to answer -ECONNRESET for every backend failure. See
      // the note in #hostNetSend — report what the backend determined.
      return negErrno(e);
    }
  }

  /**
   * Forward the backend's observable facts to the kernel, which decides
   * `revents` from them in `runtime_core::net_readiness`. Nothing here
   * interprets readiness.
   */
  #hostNetReadiness(handle: number): number {
    if (!this.io.network) return -107; // -ENOTCONN
    const network = this.io.network;
    // A backend with no readiness source. This used to answer
    // `events & (POLLIN | POLLOUT)` — a readiness claim the backend had not
    // made. Report the absence instead and let the kernel handle it.
    if (!network.readiness) return NET_READINESS.UNOBSERVABLE;
    try {
      return network.readiness(handle);
    } catch (e: any) {
      return negErrno(e);
    }
  }

  #hostNetClose(handle: number): number {
    if (!this.io.network) return 0;
    try {
      this.io.network.close(handle);
      return 0;
    } catch {
      return 0;
    }
  }

  #hostNetListen(fd: number, port: number, addrA: number, addrB: number, addrC: number, addrD: number): number {
    if (this.callbacks.onNetListen) {
      return this.callbacks.onNetListen(fd, port, [addrA, addrB, addrC, addrD]);
    }
    return 0;
  }

  #hostUdpBind(handle: number, addrA: number, addrB: number, addrC: number, addrD: number, port: number): number {
    if (!this.callbacks.onUdpBind) return (addrA | addrB | addrC | addrD) === 0 ? 0 : -99;
    return this.callbacks.onUdpBind(handle, [addrA, addrB, addrC, addrD], port);
  }

  #hostUdpUnbind(handle: number): number {
    if (!this.callbacks.onUdpUnbind) return 0;
    return this.callbacks.onUdpUnbind(handle);
  }

  #hostUdpSend(
    srcA: number,
    srcB: number,
    srcC: number,
    srcD: number,
    srcPort: number,
    dstA: number,
    dstB: number,
    dstC: number,
    dstD: number,
    dstPort: number,
    dataPtr: KernelPointer,
    dataLen: number,
  ): number {
    if (!this.io.network?.sendDatagram) return -101; // -ENETUNREACH
    let data: Uint8Array;
    try {
      data = this.#readKernelBytes(dataPtr, dataLen);
    } catch {
      return -14; // EFAULT
    }
    try {
      let srcAddr: Uint8Array<ArrayBufferLike> =
        new IntrinsicUint8Array([srcA, srcB, srcC, srcD]);
      if (
        srcAddr[0] === 0 &&
        srcAddr[1] === 0 &&
        srcAddr[2] === 0 &&
        srcAddr[3] === 0 &&
        this.io.network.localAddress
      ) {
        srcAddr = sliceUint8Array(this.io.network.localAddress);
      }
      const result = this.io.network.sendDatagram({
        srcAddr,
        srcPort,
        dstAddr: new IntrinsicUint8Array([dstA, dstB, dstC, dstD]),
        dstPort,
        data,
      });
      return result === 0 ? dataLen : -result;
    } catch (e: any) {
      if (typeof e?.errno === "number") return -Math.abs(e.errno);
      return -101; // -ENETUNREACH
    }
  }

  #hostGetaddrinfo(
    namePtr: KernelPointer,
    nameLen: number,
    destination: RustLentKernelDestination,
  ): number {
    if (!this.io.network) return -2; // -ENOENT
    try {
      const name = new TextDecoder().decode(
        this.#readKernelBytes(namePtr, nameLen),
      );
      // WHY: EAGAIN is the backend's asynchronous DNS handoff to the kernel
      // retry loop. Keep backend exceptions outside the producer-validation
      // catch so a valid retry signal is not mistaken for hostile bytes.
      const backendAddr = this.io.network.getaddrinfo(name);
      let addr: Uint8Array;
      try {
        addr = intrinsicUint8ArrayView(
          backendAddr,
          "getaddrinfo backend output",
        );
      } catch {
        return -5; // EIO: the backend violated its byte-source contract.
      }
      const addressLength = typedArrayByteLength(addr);
      if (addressLength > destination.capacity) return -22; // -EINVAL
      this.#writeKernelBytes(destination, addr);
      return addressLength;
    } catch (e: any) {
      if (e?.errno === 11) return -11; // -EAGAIN — kernel-worker retries
      return negErrno(e);
    }
  }

}

/** Encode `stat` as the kernel-host stat record at `offset` in `dv`. */
function encodeWasmStat(dv: DataView, stat: StatResult, offset = 0): void {
  dataViewSetBigUint64(dv, offset + 0, exactU64(stat.dev, "st_dev"), true);
  dataViewSetBigUint64(dv, offset + 8, exactU64(stat.ino, "st_ino"), true);
  dataViewSetUint32(dv, offset + 16, stat.mode, true);
  dataViewSetUint32(dv, offset + 20, stat.nlink, true);
  dataViewSetUint32(dv, offset + 24, stat.uid, true);
  dataViewSetUint32(dv, offset + 28, stat.gid, true);
  dataViewSetBigUint64(dv, offset + 32, BigInt(stat.size), true);

  const writeTimestamp = (field: number, milliseconds: number) => {
    const seconds = Math.floor(milliseconds / 1000);
    const nanoseconds = Math.floor((milliseconds - seconds * 1000) * 1_000_000);
    dataViewSetBigInt64(dv, offset + field, BigInt(seconds), true);
    dataViewSetUint32(dv, offset + field + 8, nanoseconds, true);
  };
  writeTimestamp(40, stat.atimeMs);
  writeTimestamp(56, stat.mtimeMs);
  writeTimestamp(72, stat.ctimeMs);
  dataViewSetBigUint64(dv, offset + WASM_STAT_RDEV_OFFSET, exactU64(stat.rdev ?? 0n, "st_rdev"), true);
  dataViewSetUint32(dv, offset + WASM_STAT_BLKSIZE_OFFSET, stat.blksize ?? WASM_STAT_BLKSIZE_UNKNOWN, true);
  dataViewSetBigUint64(dv, offset + WASM_STAT_BLOCKS_OFFSET,
    exactU64(stat.blocks ?? WASM_STAT_BLOCKS_UNKNOWN, "st_blocks"), true);
}
