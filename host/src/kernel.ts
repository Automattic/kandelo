import { GroupMemoryResources, GroupMemoryResourceError } from "./group-memory-resources";
import {prepareScalarState} from "./webgl/scalar-state.js";
import {validProgramJournalRequest,validProgramJournalBarrierRequest} from "./webgl/program-journal-query.js";
import { QOP_GET_ERROR } from "./webgl/ops.js";
import { withNativeBatch } from "./webgl/native-batch.js";
import type { HostDiagnostic } from "./host-diagnostic.js";
import { interruptUniformUpload } from "./webgl/uniform-upload.js";
import { recordComparisonMemoryShape, lookupComparisonMemoryShape, getSnapshotComparatorModule } from "./process-snapshot-comparator";
import { GroupProcessAddressSpace, ProcessAddressFault, processAddressFromWasm, type ProcessAddressSpace } from "./process-address-space";
import { MemoryGroupProtocolFault } from "./memory-group-protocol";
import { cpuImageKey, PLANAR_IMAGE_RECORD_BYTES, planarImageKey, planarImageRecord, type PlanarPlaneStorage } from "./webgl/cpu-image-storage.js";
import { drawGpuScanout, readGpuScanout, scanoutNeedsReduction, type GpuScanoutStorage } from "./webgl/kms-scanout.js";
import { KmsColorStage } from "./webgl/kms-color-stage.js";
import { captureNativeGlErrors } from "./webgl/errors.js";
import { observeRendererLoss, rendererLossCount, rendererLost, rendererResetScope, RENDERER_LOST } from "./webgl/renderer-loss.js";
import { contextWriteEpoch } from "./webgl/context-writes.js";
import type { HostScanout } from "./dri/kms-registry.js";
import { KMS_CURSOR_PROTOCOL_VERSION } from "./dri/kms-cursor-protocol.js";
import { prepareSurfaceCreation, validSurfaceCreation, GL_SURFACE_WIRE_BYTES } from "./webgl/surface-create.js";
import { querySurfaceCapabilities, surfaceCapabilityRenderer, validSurfaceCapabilitiesLength } from "./webgl/surface-capabilities.js";
import { QOP_ERROR_DRAIN_RECEIPT, GL_ERROR_DRAIN_RECEIPT_BYTES, QOP_PROGRAM_JOURNAL_BARRIER, QOP_PROGRAM_JOURNAL, QOP_PROGRAM_CAPTURE, QOP_CONTEXT_RESET_SCOPE, QOP_SURFACE_CAPABILITIES, QOP_FINISH, QOP_FLUSH, QOP_SERVER_WAIT, QOP_EXPORT_FENCE, QOP_RELEASE_FENCE } from "./webgl/ops.js";
import { validProgramCaptureRequest } from "./webgl/program-capture-query.js";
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

import { releaseSurfaceResources, prepareBorrowedSurfaceTarget } from "./webgl/surface-resources.js";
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
import { isHostAppendContractError } from "./append-contract";
import { SharedPipeBuffer } from "./shared-pipe-buffer";
import { FramebufferRegistry } from "./framebuffer/registry";
import { GbmBoRegistry, GbmMappingFault } from "./dri/registry";
import { KmsRegistry } from "./dri/kms-registry";
import { GlContextRegistry, type GlBinding } from "./webgl/registry";
import type { GlSurfaceResources } from "./webgl/surface-resources.js";
import { prepareDrawableTransition, applyCurrentDrawable, resolveDrawableSurfaces, validCurrentDrawable } from "./webgl/current";
import { getCanvasWebGl2Context } from "./webgl/canvas-context";
import { decodeAndDispatch, validateCommandBuffer } from "./webgl/bridge";
import { runGlQuery } from "./webgl/query";
import { isFenceQuery, validFenceQuery, prepareFenceQuery, runServerWait, runExportFence, type PreparedFenceQuery } from "./webgl/fence-query";
import type { GlFenceLease } from "./webgl/fences";
import { queryOperationKind } from "./webgl/operation-stream";
import { SubmitFrame, SubmitQueue } from "./webgl/submit-queue";
import { GlMuxer } from "./webgl/muxer";
import { drainSubmitQueue, glSubmitExecuting } from "./webgl/submit-drain";
import { configureGlAudit, glAuditEntry, glAuditOn, isGlAuditEntryName } from "./webgl/native-audit";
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
  STRUCT_SIZE_WASM_STATFS,
  STATFS_FLAGS,
  STRUCT_SIZE_WPK_DRM_MODE_MODEINFO,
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
import { copyGbmFront, readGbmFront, packGbmFront, validGbmFrontCopy, validGbmFrontRead } from "./webgl/gbm-front-copy";
import { exportedImageScanout, exportImageStorage, GL_IMAGE_EXPORT_BYTES, registerExportedSource, registerImageSource, WPK_IMAGE_SOURCE_TARGET } from "./webgl/image-storage";
import { hasNativeRepair, NativeGlFault, nativeGlFault, repairNativeState, retireNativeRetirement, rethrowNativeGlFault, setNativeGlFaultReporter } from "./webgl/native-recovery";
import { setGlDiagnosticReporter } from "./webgl/diagnostics.js";
import { allocateMultisampleTarget, resolveSurfaceMultisample } from "./webgl/multisample";
import { bindForeignTexture, bindGpuForeignTexture, gpuSourceStorage } from "./webgl/foreign-texture";
import { imageWriteAudit, noteStorageWrite, storageWrites } from "./webgl/image-writes";
import {
  blitPresentTarget,
  ensurePresentTarget,
} from "./webgl/present-target";
import { buildVirtualConnectorMode, connectorModeSize } from "./dri/kms-registry";
import { DEFAULT_KERNEL_MAX_PAGES, detectPtrWidth, WASM_PAGE_SIZE } from "./constants";
import {
  allocateKernelScratchRegion,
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
}

interface KernelGraphicsAccess {
  readonly withGraphicsState: <T>(gl: WebGL2RenderingContext, work: () => T) => T;
  /** `commits`: the CRTC's kernel commit count, part of what a reused
   *  direct presentation must match. */
  readonly gpuScanout: (fb: HostScanout, canvas: OffscreenCanvas, allowDirect: boolean, crtcId: number,
    commits?: number) => { direct: true } | { direct: false; pixels: Uint8Array<ArrayBuffer> } | null;
  /** Re-present a GL-owned CRTC's last window frame if its color stage or
   *  the cursor it blends changed since that frame was shown. */
  readonly presentCrtcOutput: (crtcId: number) => void;
  /** A dark CRTC (`KmsRegistry.isDark`): clear the native WebGL2 output it
   *  was last shown through (a GL session that owns the canvas, or direct
   *  GPU scanout) to black. Returns whether a context was cleared. */
  readonly blankCrtcOutput: (crtcId: number) => boolean;
}
const kernelGraphicsAccess = new WeakMap<WasmPosixKernel, KernelGraphicsAccess>();

/** A CRTC's last accepted direct GPU presentation and what it depended on. */
type DirectPresentation = {
  canvas: OffscreenCanvas; storage: GpuScanoutStorage; bo: number; fbId: number; commits: number | undefined;
  stage: string | null; x: number; y: number; width: number; height: number; loss: number; epoch: number;
};

/** Native graphics operations expose no Instance, Memory or kernel gate. */
export function getKernelGraphicsAccess(kernel: WasmPosixKernel): KernelGraphicsAccess {
  const access = intrinsicApply(intrinsicWeakMapGet, kernelGraphicsAccess, [kernel]) as KernelGraphicsAccess | undefined;
  if (!access) throw new Error("Unknown graphics device runtime");
  return access;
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
const intrinsicObjectKeys = Object.keys;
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

/** Size of the WasmStatfs struct in bytes (repr(C) layout). */
const WASM_STATFS_SIZE = STRUCT_SIZE_WASM_STATFS;

/** Size of the WasmDirent struct: d_ino(u64) + d_type(u32) + d_namlen(u32). */
const WASM_DIRENT_SIZE = STRUCT_SIZE_WASM_DIRENT;

/**
 * A KMS display as the embedder reports it: its size in device pixels, and
 * optionally its physical size in millimetres. A browser derives the physical
 * size from the CSS box (CSS defines 96 px per inch), so a client computing
 * DPI from it gets the page's device-pixel ratio — the scale a HiDPI screen
 * needs. Absent means unknown (a host with no display).
 */
export interface KmsDisplaySize {
  width: number;
  height: number;
  mmWidth?: number;
  mmHeight?: number;
}

export interface KernelCallbacks {
  onAlarm?: (seconds: number) => number;
  onPosixTimer?: (timerId: number, signo: number, valueMs: number, intervalMs: number) => number;
  onNetListen?: (fd: number, port: number, addr: [number, number, number, number]) => number;
  /** Packed IPv4 source in network byte order, or a negative errno. */
  onUdpSourceAddress?: (destination: [number, number, number, number]) => number;
  onUdpBind?: (handle: number, addr: [number, number, number, number], port: number) => number;
  onUdpUnbind?: (handle: number) => number;
  onStdout?: (data: Uint8Array) => void;
  onStderr?: (data: Uint8Array) => void;
  /**
   * Resolve the wasm `Memory` for `pid`. The GL bridge reads cmdbuf bytes
   * directly out of the process's Memory SAB on `host_gl_submit` and
   * `host_gl_query`, so the embedder must thread its per-pid memory map
   * through this callback. Returning `undefined` is interpreted as "the
   * process is gone" and turns the GL call into a silent no-op.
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
   * Resolve the KMS scanout canvas for `crtcId`, if one is registered.
   * Used by `host_gl_create_context` to auto-attach the canvas to the
   * DRM-master pid's GL binding so user programs that drive the modeset
   * stack (drmModeSetCrtc + eglCreateContext) don't have to call
   * `gl.attachCanvas` separately. Returning `undefined` keeps the
   * legacy "embedder must call attachCanvas manually" path alive.
   */
  getKmsCanvas?: (crtcId: number) => OffscreenCanvas | HTMLCanvasElement | undefined;
  /**
   * List the CRTC ids for which the embedder has registered a scanout
   * canvas. `host_gl_create_context` uses this to auto-attach when a
   * DRM-master pid creates its GL context *before* it has bound an FB
   * with `drmModeSetCrtc` — the ordering SDL2's KMSDRM backend uses
   * (it defers the first `drmModeSetCrtc` to the first `SwapWindow`,
   * after `eglCreateContext` and all shader compiles). Without this,
   * such a pid's context is built with no canvas and every GLES call
   * silently no-ops. Returning `[]` (or omitting the callback) keeps
   * the FB-binding-first behavior.
   */
  getKmsCrtcIds?: () => number[];
  /**
   * Notify the embedder that GL has claimed the canvas for `crtcId`.
   * The KMS vblank pump uses this to skip the CPU `putImageData` blit
   * for canvases now painted directly by WebGL2. Idempotent.
   */
  markKmsCanvasGlOwned?: (crtcId: number) => void;
  /** A canvas-backed GL frame has actually been presented on this CRTC. */
  onKmsGlPresented?: (crtcId: number) => void;
  onKmsCanvasUpdated?: (crtcId: number) => void;
  /**
   * Inverse of `markKmsCanvasGlOwned`: the GL session that claimed the
   * canvas is gone (context destroyed or renderD128 session terminated),
   * so the pump presenter should resume in its pre-claim mode. Fired on
   * a GPU compositor's runtime degrade to its CPU path. Idempotent.
   */
  markKmsCanvasGlReleased?: (crtcId: number) => void;
  /**
   * Embedder-reported display size (device pixels) for the KMS scanout,
   * if one has been registered via `setKmsDisplaySize`. Used by
   * `host_kms_mode_info` to advertise a connector mode matching the
   * display's aspect ratio, so mode-picking clients fill the pane
   * without letterboxing. `undefined` → the 1920x1080 default.
   */
  getKmsDisplaySize?: () => KmsDisplaySize | undefined;
  /**
   * A program has pointed a CRTC at a framebuffer (SETCRTC or PAGE_FLIP).
   * From here on its page flips retire at vblank, so the host must be
   * ticking kernel_vblank even with no canvas attached (a Node host, a
   * headless test). The worker starts its vblank pump on this signal rather
   * than running it on every kernel, most of which never touch KMS.
   */
  onKmsScanoutActive?: () => void;
  /**
   * A SETCRTC/PAGE_FLIP latched `fbId` onto `crtcId`; `width`/`height`
   * are that framebuffer's dimensions. This is scanout state only: the
   * absolute pointer device retains its fixed range across modesets.
   */
  onKmsScanoutFb?: (crtcId: number, width: number, height: number) => void;
}

export class WasmPosixKernel {
  private config: KernelConfig;
  private io: PlatformIO;
  private callbacks: KernelCallbacks;
  #instance: WebAssembly.Instance | null = null;
  #memory: WebAssembly.Memory | null = null;
  #memoryGeneration: object = intrinsicObjectFreeze({});
  readonly #kernelEntryGate = new KernelEntryGate();
  #kernelPtrWidth: 4 | 8 = 4;
  #deferredTransferSizeAddress: KernelPointer | undefined;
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
   * Deferred-resource byte provider: the host's one remaining job for the
   * kernel-owned `/`.
   *
   * The kernel owns the `/` tree and reads an image-backed file's CONTENT out
   * of the image itself (through `host_image_read`). What the host still
   * answers for is what the image does not carry, and the kernel names it by
   * the URI the image recorded — a complete address, not a number this host
   * would have to own a table to resolve. A URL-backed lazy file and a lazy
   * archive are the same request at different addresses: fetch a resource from
   * a host transport and serve positioned bytes of it, reporting `-EAGAIN`
   * while the fetch is in flight.
   *
   * Carrying the address authorises nothing. Whoever fetches decides whether a
   * URI may be fetched at all; this seam relays it.
   *
   * Fills `dest` from `offset` and returns the count, or a negative errno.
   * Wired by the worker at boot; until set, `host_fetch_deferred` reports
   * ENOSYS so the seam is truthfully unbacked.
   */
  #rootfsDeferredProvider:
    | ((
      uri: string,
      offset: bigint,
      dest: Uint8Array,
      size: number,
    ) => number)
    | undefined = undefined;
  /** Evict only the transport resource rejected by native validation. */
  #rootfsDeferredInvalidator: ((uri: string) => void) | undefined;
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
  /**
   * Live GBM buffer objects on `/dev/dri/renderD128` reported by the
   * kernel via `host_gbm_bo_*`. Pixel storage for the v1 CpuShared
   * tier lives in the process's wasm Memory at the bind range;
   * consumers read pixels by projecting that range onto the process
   * Memory SAB (same model as the mmap-based framebuffer binding).
   */
  // A mapping fault (a lost final writeback of a kernel-unmapped range, a
  // mapping that cannot detach) is a fatal host fault.
  readonly bos = new GbmBoRegistry({ onFault: fault => this.callbacks.onHostFault?.(fault) });
  readonly kms = new KmsRegistry(this.bos, (bo, width, height) => this.gpuCursor(bo, width, height));
  /**
   * Live `/dev/dri/renderD128` GLES sessions. The kernel reports
   * binds/unbinds via `host_gl_*`; the bridge in `webgl/bridge.ts`
   * decodes the cmdbuf TLV stream against a per-pid `WebGL2RenderingContext`
   * once the embedder has attached a canvas.
   */
  readonly gl = new GlContextRegistry();
  /**
   * Worker-side submit lanes. The compositor (current DRM_MASTER on
   * card0) jumps ahead of clients; clients round-robin. Drain runs
   * synchronously inside `host_gl_submit`. Frames own their validated bytes;
   * deferred execution still requires context/surface lifetime and ordering.
   *
   * Muxers keyed by `WebGL2RenderingContext` so pids sharing a canvas
   * share a muxer; `WeakMap` drops the muxer when the context is GC'd.
   */
  private gl_submit_queue = new SubmitQueue(
    binding => this.#isMasterGlBinding(binding),
    binding => binding.gl ? this.gl.retainSubmitExecution(binding, this.glMuxerFor(binding.gl)) : null,
  );
  private gl_muxers = new WeakMap<WebGL2RenderingContext, GlMuxer>();
  // Physical GPU resource ownership is device-wide, independent of DRM master
  // and of the first process that happens to create an EGL context.
  #deviceGl: WebGL2RenderingContext | null = null;
  // GL fences on a separate native context that the kernel exported as
  // sync_files, by kernel export id. Each lease pins its native fence until
  // the kernel releases the export (its last sync_file/syncobj reference).
  #exportedFences = new Map<number, GlFenceLease>();

  /** Exported separate-context GL fences the host retains for the kernel. */
  exportedFenceCount(): number { return this.#exportedFences.size; }

  /** The kernel dropped its last reference to export `id`. An id this host
   * never retained is a kernel/host protocol fault. */
  releaseExportedFence(id: number): void {
    const lease = this.#exportedFences.get(id);
    if (!lease) throw new Error(`kernel released unknown GL fence export ${id}`);
    this.#exportedFences.delete(id);
    this.gl_muxers.get(lease.context)?.captureCurrentErrors();
    lease.release();
  }

  /** Observe export `id`'s native status for a kernel waiter: true when
   * signaled, false while pending, "lost" when its context was lost (the
   * fence can then never signal; the kernel completes it with an error). A
   * failed observation on a live context is a host fault. */
  pollExportedFence(id: number): boolean | "lost" {
    const lease = this.#exportedFences.get(id);
    if (!lease) throw new Error(`kernel polled unknown GL fence export ${id}`);
    if (lease.context.isContextLost()) return "lost";
    this.gl_muxers.get(lease.context)?.captureCurrentErrors();
    const signaled = lease.poll(null);
    if (signaled === null) {
      if (lease.context.isContextLost()) return "lost";
      throw new Error(`GL fence export ${id} status could not be observed`);
    }
    return signaled;
  }

  private prepareForeignRetirements(b: GlBinding): boolean {
    if (b.gl) {
      const muxer = this.gl_muxers.get(b.gl);
      const repair = hasNativeRepair(b.gl);
      // A retirement's guard can own the renderer without owning this muxer.
      // Revoke its selection before any cleanup or pending inverse can run.
      if (repair) muxer?.invalidateCurrent();
      try {
        // Refuse before cleanup if the selected peer's flags cannot be read,
        // including when invalidation above retained that unread ownership.
        // Without a pending repair or retirement, repairNativeState issues no
        // native call, so nothing could absorb the selected owner's flags:
        // they stay native and owned until a switch, query or cleanup
        // captures them. WHY: every submit and query passes here, and a
        // capture is a synchronous renderer round trip.
        if (repair) muxer?.captureCurrentErrors();
        if (!repairNativeState(b.gl)) { muxer?.invalidateCurrent(); return false; }
      } catch (caught) { muxer?.invalidateCurrent(); rethrowNativeGlFault(caught); return false; }
    }
    return true;
  }

  private glMuxerFor(gl: WebGL2RenderingContext): GlMuxer {
    let muxer = this.gl_muxers.get(gl);
    if (!muxer) {
      muxer = new GlMuxer(gl);
      this.gl_muxers.set(gl, muxer);
    }
    return muxer;
  }

  private drainGlSubmits(maxFrames=Infinity):number {
    return drainSubmitQueue(this.gl_submit_queue,
      binding=>binding.gl ? this.glMuxerFor(binding.gl) : null,
      (binding,offset,length)=>{
        const capture=(gl:WebGL2RenderingContext)=>this.gl_muxers.get(gl)?.captureCurrentErrors();
        return decodeAndDispatch(binding,offset,length,{
          before:()=>{
            if(!this.gl.cpuImages.prepare(binding,this.bos,capture))return false;
            this.gl.cpuImages.begin(binding);return true;
          },
          after:()=>this.gl.cpuImages.publish(binding,this.bos,capture),
        });
      },maxFrames);
  }


  private withGraphicsState<T>(gl: WebGL2RenderingContext, work: () => T): T {
    const muxer = this.glMuxerFor(gl);
    // Generic native work may write constants absent every guest shadow.
    if (!muxer.prepareRetirement(true) || !repairNativeState(gl))
      throw new Error("Native graphics state is not ready for device presentation");
    try {
      const result = work();
      const errors: number[] = [];
      captureNativeGlErrors(gl, { errors });
      if (errors.length) throw new Error(`Device graphics operation failed: ${errors.join(",")}`);
      return result;
    } finally { muxer.invalidateCurrent(); }
  }

  /** GPU-tier storage of a YUV plane's bo: a GBM GPU buffer, or an exported
   * GLES image read through its scanout framebuffer. */
  #planarPlaneStorage(bo: number): PlanarPlaneStorage | undefined {
    const gpu = this.gl.gpuBo(bo);
    if (gpu) return { gl: gpu.gl, native: gpu.tex, read: gpu.fbo, w: gpu.w, h: gpu.h, internalFormat: gpu.internalFormat };
    const exported = this.gl.exportedImage(bo);
    if (!exported) return undefined;
    const scanout = this.scanoutStorage(bo);
    // Every format a plane can have (R8, RG8) is readable; a missing reader
    // is a renderer that failed or was lost, not a CPU-tier plane.
    if (!scanout) throw new Error(`Exported image of bo ${bo} has no reader`);
    return { gl: exported.gl, native: exported.native, read: scanout.fbo, w: exported.width, h: exported.height,
      internalFormat: exported.format };
  }

  /** A private native pass converting a YUV image (yuv-gpu-convert.ts),
   * entered from inside `b`'s command stream: the outgoing owner's errors are
   * captured first, the guest context is replayed in full afterwards, and
   * `b` is selected again before its next command. The pass runs host code
   * on validated objects, so a native error in it is a fatal host fault. */
  #planarConversionPass(b: GlBinding, work: () => void): boolean {
    const gl = b.gl;
    if (!gl || gl.isContextLost()) return false;
    const muxer = this.glMuxerFor(gl);
    if (!muxer.prepareRetirement(true) || !repairNativeState(gl)) {
      muxer.invalidateCurrent();
      return false;
    }
    try {
      work();
      const errors: number[] = [];
      captureNativeGlErrors(gl, { errors });
      if (errors.length && !gl.isContextLost())
        nativeGlFault(`YUV image conversion raised GL errors ${errors.map(e => `0x${e.toString(16)}`).join(",")}`);
    } catch (caught) {
      rethrowNativeGlFault(caught);
      muxer.invalidateCurrent();
      if (gl.isContextLost()) return false;
      nativeGlFault("YUV image conversion failed", caught);
    }
    muxer.invalidateCurrent();
    if (gl.isContextLost()) return false;
    muxer.switchTo(b);
    return true;
  }

  /** Only fixed scanout and GBM front helpers may borrow selected device state:
   * success proves their complete checked inverse, unlike a generic presenter. */
  private withRestoredGraphicsState<T>(gl: WebGL2RenderingContext, work: () => T): T {
    const muxer = this.glMuxerFor(gl);
    try {
      muxer.captureCurrentErrors();
      // WHY: pending native cleanup may change selectors independently of
      // this owner; invalidate before it can mutate.
      if (hasNativeRepair(gl)) muxer.invalidateCurrent();
      if (!repairNativeState(gl)) throw new Error("Native graphics restoration remains pending");
      const result = work();
      const errors: number[] = [];
      captureNativeGlErrors(gl, { errors });
      if (errors.length) throw new Error(`Device graphics operation failed: ${errors.join(",")}`);
      if (gl.isContextLost() || hasNativeRepair(gl))
        throw new Error("Device graphics state was not restored");
      return result;
    } catch (error) {
      muxer.invalidateCurrent();
      throw error;
    }
  }

  /** KMS reads a GBM GPU bo's framebuffer, or a framebuffer over an exported
   * GLES image made (once, with the selected owner's errors captured first)
   * on its first scanout. Undefined: not GPU-tier. Null: not presentable. */
  private scanoutStorage(bo: number): GpuScanoutStorage | null | undefined {
    const source = this.gl.scanoutSource(bo);
    if (!source || !("native" in source)) return source;
    if (source.scanout || source.gl.isContextLost()) return source.scanout ?? null;
    return this.withRestoredGraphicsState(source.gl, () => exportedImageScanout(source));
  }

  /** The native storage whose image write count (image-writes.ts) covers
   * every write to a GPU-tier scanout source: a GBM GPU bo's texture, or the
   * canonical storage of an exported GLES image. */
  #scanoutContent(bo: number): object | null {
    const source = this.gl.scanoutSource(bo);
    if (!source) return null;
    return "native" in source ? source.native : source.tex;
  }

  /** The last accepted GPU cursor readback (at most 64x64 RGBA). WHY: the
   * vblank pump observes the cursor plane 60 times a second, and a native
   * readback costs a readPixels plus the device state borrow around it
   * (dozens of synchronous GL calls). Every write to image storage advances
   * its write count (image-writes.ts, the same contract CPU-tier mirrors and
   * EGLImage siblings rely on), so while the bo, its native storage, the
   * renderer's loss count and the storage's write count are all unchanged,
   * a readback would return exactly these bytes. The bytes are an owned copy
   * the registry only reads; no guest view or native object is retained
   * beyond the identities compared here. */
  #cursorReadback: {
    bo: number; storage: GpuScanoutStorage; content: object; width: number; height: number;
    writes: number; loss: number; pixels: Uint8Array<ArrayBuffer>;
  } | null = null;

  private gpuCursor(bo: number, width: number, height: number): Uint8Array<ArrayBuffer> | null | undefined {
    const storage = this.scanoutStorage(bo);
    if (!storage) { this.#cursorReadback = null; return storage; }
    if (storage.gl.isContextLost()) {
      this.#cursorReadback = null;
      this.glMuxerFor(storage.gl).invalidateCurrent();
      return null;
    }
    if (!Number.isInteger(width) || !Number.isInteger(height) || width < 1 || height < 1
        || width > 64 || height > 64 || width > storage.w || height > storage.h)
      throw new Error("Invalid GPU cursor storage dimensions");
    const content = this.#scanoutContent(bo);
    const last = this.#cursorReadback;
    // A pending native repair keeps the full path, which performs it first.
    const reusable = !!content && !!last && last.bo === bo && last.storage === storage && last.content === content
      && last.width === width && last.height === height && last.writes === storageWrites(content).count
      && last.loss === rendererLossCount(storage.gl) && !hasNativeRepair(storage.gl);
    if (reusable && !imageWriteAudit()) return last.pixels;
    this.#cursorReadback = null;
    // Read before the readback: a write during it must not be reused as clean.
    const writes = content ? storageWrites(content).count : 0;
    const pixels = this.withRestoredGraphicsState(storage.gl, () => {
      const pixels = readGpuScanout(storage, width, height);
      if (!pixels) throw new Error("GPU cursor readback failed");
      return pixels;
    });
    // The audit (image-writes.ts) reads back anyway: changed pixels behind
    // an unchanged count are a write path that does not count its writes.
    if (reusable && last.pixels.some((value, i) => value !== pixels[i]))
      throw new Error(`GPU cursor storage of BO ${bo} changed without a counted write: an image write path ` +
        "does not advance its storage's write count (image-writes.ts)");
    if (content && storageWrites(content).count === writes)
      this.#cursorReadback = { bo, storage, content, width, height, writes, loss: rendererLossCount(storage.gl), pixels };
    return pixels;
  }

  /** The CRTC color stage on each GL-owned CRTC's canvas context while the
   * CRTC has a LUT (kms-color-stage.ts). It holds the CRTC's last frame
   * before the stage, so a changed LUT or a moved cursor can be shown on a
   * frame the guest does not present again, and the frame restored as it
   * was presented when the LUT is cleared. */
  #colorStages = new Map<number, KmsColorStage>();

  /** The CRTC's stage on `gl`, built on first use. Caller holds
   * `withGraphicsState(gl)`. Building fails loudly: a CRTC with a LUT must
   * not be shown without it. */
  #colorStage(crtcId: number, gl: WebGL2RenderingContext): KmsColorStage {
    const existing = this.#colorStages.get(crtcId);
    if (existing?.usable(gl)) return existing;
    // A stage on another (or a lost and restored) context has nothing left
    // to retain on this one; its objects die with their context.
    if (existing && existing.gl !== gl && !existing.gl.isContextLost()) existing.release();
    const stage = KmsColorStage.create(gl);
    this.#colorStages.set(crtcId, stage);
    return stage;
  }

  /** The LUT was cleared (or the CRTC left GL presentation): free the
   * stage's frame-sized textures. Must not run inside another graphics
   * scope. */
  #releaseColorStage(crtcId: number): void {
    const stage = this.#colorStages.get(crtcId);
    if (!stage) return;
    this.#colorStages.delete(crtcId);
    if (!stage.gl.isContextLost()) this.withGraphicsState(stage.gl, () => stage.release());
  }

  /** Copy a frame into the CRTC's stage and show it through the stage on
   * `gl`'s default framebuffer: cursor blended, then the LUT. `read` is the
   * frame's framebuffer (null: the default framebuffer itself); `topFirst`
   * says its rows are in KMS order; `opaque` that it is a primary plane;
   * `internalFormat` the frame's storage (a 10-bit or half-float frame is
   * reduced to 8 bits by the stage, as every presenter reduces it). */
  #presentThroughStage(crtcId: number, gl: WebGL2RenderingContext, read: WebGLFramebuffer | null,
      x: number, y: number, width: number, height: number, topFirst: boolean, opaque: boolean,
      internalFormat?: number): void {
    this.withGraphicsState(gl, () => {
      const stage = this.#colorStage(crtcId, gl);
      stage.capture(read, x, y, width, height, topFirst, opaque, internalFormat);
      stage.present(this.kms.gamma(crtcId), this.kms.currentCursor());
    });
  }

  /** A GL session presented its window (`surface`'s present target) to the
   * default framebuffer. On a KMS canvas that is the CRTC's output. */
  #presentWindowFrame(b: GlBinding, surface: GlSurfaceResources = b.drawSurface ?? b.surface): void {
    const crtcId = b.claimedKmsCrtc;
    // A dark CRTC shows black: the session's frame does not reach it.
    if (crtcId != null && this.kms.isDark(crtcId) && b.gl) {
      this.#clearToBlack(crtcId, b.gl);
      return;
    }
    const target = surface.presentTarget;
    if (crtcId == null || !this.kms.gamma(crtcId) || !b.gl || !target) {
      if (crtcId != null) this.#releaseColorStage(crtcId);
      blitPresentTarget(b, surface);
      return;
    }
    this.#presentThroughStage(crtcId, b.gl, target.fbo, 0, 0, target.w, target.h, false, false);
  }

  /** A GL session's frame went straight to the KMS canvas (its present
   * target did not exist yet): pass it through the CRTC color stage. */
  #presentDirectFrame(b: GlBinding): void {
    const crtcId = b.claimedKmsCrtc;
    if (crtcId == null) return;
    // The frame went straight to the canvas; a dark CRTC still shows black.
    if (this.kms.isDark(crtcId) && b.gl) {
      this.#clearToBlack(crtcId, b.gl);
      return;
    }
    if (!this.kms.gamma(crtcId) || !b.gl || !b.canvas) {
      this.#releaseColorStage(crtcId);
      return;
    }
    this.#presentThroughStage(crtcId, b.gl, null, 0, 0, b.canvas.width, b.canvas.height, false, false);
  }

  /** Re-present a GL-owned CRTC's frame when its color stage or the cursor
   * it blends changed since that frame was shown; restore the frame as it
   * was presented when the stage ends. A CRTC without a LUT or a stage has
   * nothing to do. */
  private presentCrtcOutput(crtcId: number): void {
    const gamma = this.kms.gamma(crtcId);
    const stage = this.#colorStages.get(crtcId);
    if (!gamma && !stage) return;
    const b = this.gl.list().find(other => other.claimedKmsCrtc === crtcId && other.gl && other.canvas);
    if (!b?.gl || !b.canvas) {
      this.#releaseColorStage(crtcId);
      return;
    }
    const gl = b.gl, canvas = b.canvas;
    if (gl.isContextLost()) {
      this.glMuxerFor(gl).invalidateCurrent();
      return;
    }
    const cursor = this.kms.currentCursor();
    if (stage?.usable(gl) && stage.hasFrame && stage.shown === KmsColorStage.key(gamma, cursor)) return;
    if (!gamma) {
      // The stage ended: show the retained frame as the session presented
      // it (the cursor is back on its overlay), then free the stage.
      if (stage?.usable(gl) && stage.hasFrame) {
        this.withGraphicsState(gl, () => stage.present(null, null));
        this.callbacks.onKmsCanvasUpdated?.(crtcId);
      }
      this.#releaseColorStage(crtcId);
      return;
    }
    if (stage?.usable(gl) && stage.hasFrame) {
      this.withGraphicsState(gl, () => stage.present(gamma, cursor));
      this.callbacks.onKmsCanvasUpdated?.(crtcId);
      return;
    }
    // The stage has just begun: the canvas still shows the session's last
    // frame as it presented it.
    this.#presentThroughStage(crtcId, gl, null, 0, 0, canvas.width, canvas.height, false, false);
    this.callbacks.onKmsCanvasUpdated?.(crtcId);
  }

  /** The WebGL2 context each CRTC's frames last reached the canvas
   *  through by direct GPU scanout, so a dark CRTC can be cleared there. */
  #directScanoutGl = new Map<number, WebGL2RenderingContext>();

  /** Clear `gl`'s default framebuffer (the canvas) to opaque black: the
   *  output of a CRTC that scans out nothing. The color stage, if any, has
   *  no frame to show until the CRTC lights again. */
  #clearToBlack(crtcId: number, gl: WebGL2RenderingContext): void {
    this.#releaseColorStage(crtcId);
    if (gl.isContextLost()) return;
    this.withGraphicsState(gl, () => {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.disable(gl.SCISSOR_TEST);
      gl.colorMask(true, true, true, true);
      gl.clearColor(0, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
    });
  }

  private blankCrtcOutput(crtcId: number): boolean {
    const owner = this.gl.list().find(b => b.claimedKmsCrtc === crtcId && b.gl && b.canvas);
    const gl = owner?.gl ?? this.#directScanoutGl.get(crtcId);
    if (!gl) return false;
    this.#clearToBlack(crtcId, gl);
    return true;
  }

  /** Each CRTC's last accepted direct presentation (see #presentedDirect). */
  #directPresentations = new Map<number, DirectPresentation>();

  /** Whether the canvas already shows exactly what presenting `fb` would
   * draw. WHY: the vblank pump presents every GPU-tier CRTC 60 times a
   * second, and each direct present borrows device state around a blit
   * (dozens of synchronous GL calls) even on an idle desktop. The canvas
   * keeps its last frame (preserveDrawingBuffer, checked on the context the
   * frame was drawn with), so a present is redundant while: the same storage
   * of the same bo is latched through the same framebuffer at the same
   * commit and viewport, the canvas has the framebuffer's size, the color
   * stage would show the same LUT and cursor, the renderer was not lost
   * since, no native repair is pending, and no call that can change pixels
   * has been made on the context since the presentation (context-writes.ts:
   * this covers writes to the source storage and every other writer of the
   * canvas, guest or host, without enumerating them). A canvas resize, even
   * to the same size, only happens below and changes the epoch's premise. */
  #presentedDirect(crtcId: number, fb: HostScanout, canvas: OffscreenCanvas, storage: GpuScanoutStorage,
      stage: string | null, commits: number | undefined): boolean {
    const last = this.#directPresentations.get(crtcId);
    return !!last && last.canvas === canvas && last.storage === storage && last.bo === fb.bo_id
      && last.fbId === fb.fb_id && last.commits === commits && last.stage === stage
      && last.x === fb.x && last.y === fb.y && last.width === fb.width && last.height === fb.height
      && canvas.width === fb.width && canvas.height === fb.height
      && last.loss === rendererLossCount(storage.gl) && !hasNativeRepair(storage.gl)
      && last.epoch === contextWriteEpoch(storage.gl);
  }

  /** Record an accepted direct presentation, taking the write epoch after it
   * (its own blit counts). A context that does not preserve its drawing
   * buffer is never recorded. */
  #recordDirectPresentation(crtcId: number, fb: HostScanout, canvas: OffscreenCanvas, storage: GpuScanoutStorage,
      stage: string | null, commits: number | undefined): void {
    this.callbacks.onKmsCanvasUpdated?.(crtcId);
    const gl = storage.gl;
    if (gl.isContextLost() || gl.getContextAttributes?.()?.preserveDrawingBuffer !== true) return;
    this.#directPresentations.set(crtcId, { canvas, storage, bo: fb.bo_id, fbId: fb.fb_id, commits, stage,
      x: fb.x, y: fb.y, width: fb.width, height: fb.height, loss: rendererLossCount(gl), epoch: contextWriteEpoch(gl) });
  }

  private gpuScanout(fb: HostScanout, canvas: OffscreenCanvas, allowDirect: boolean, crtcId: number, commits?: number):
      { direct: true } | { direct: false; pixels: Uint8Array<ArrayBuffer> } | null {
    const storage = this.scanoutStorage(fb.bo_id);
    if (!storage) { this.#directPresentations.delete(crtcId); return null; }
    // Context loss already reaches the guest through its EGL/GL failure
    // channel. A device tick must stand down rather than kill the machine.
    if (storage.gl.isContextLost()) {
      this.#directPresentations.delete(crtcId);
      this.glMuxerFor(storage.gl).invalidateCurrent();
      return null;
    }
    if (fb.x + fb.width > storage.w || fb.y + fb.height > storage.h)
      throw new Error("Invalid GPU scanout storage dimensions");
    const direct = allowDirect && canvas.getContext("webgl2") === storage.gl;
    if (direct) this.#directScanoutGl.set(crtcId, storage.gl);
    // A LUT, or a 10-bit/half-float buffer reduced to the 8-bit output,
    // needs the CRTC output stage; any other buffer blits as it is.
    const staged = direct && (!!this.kms.gamma(crtcId) || scanoutNeedsReduction(storage));
    const stage = staged ? KmsColorStage.key(this.kms.gamma(crtcId), this.kms.currentCursor()) : null;
    if (direct && this.#presentedDirect(crtcId, fb, canvas, storage, stage, commits)) return { direct: true };
    // Whatever happens below, the canvas no longer provably shows the record.
    this.#directPresentations.delete(crtcId);
    if (staged) {
      if (canvas.width !== fb.width || canvas.height !== fb.height) {
        canvas.width = fb.width; canvas.height = fb.height;
      }
      // KMS buffers hold the top row first; the primary plane is opaque.
      this.#presentThroughStage(crtcId, storage.gl, storage.fbo, fb.x, fb.y, fb.width, fb.height, true, true,
        storage.internalFormat);
      this.#recordDirectPresentation(crtcId, fb, canvas, storage, stage, commits);
      return { direct: true };
    }
    if (direct) this.#releaseColorStage(crtcId);
    const frame = this.withRestoredGraphicsState(storage.gl, () => {
      if (direct) {
        if (canvas.width !== fb.width || canvas.height !== fb.height) {
          // A drawing-buffer resize is outside the helper's selector inverse.
          this.glMuxerFor(storage.gl).invalidateCurrent();
          canvas.width = fb.width; canvas.height = fb.height;
        }
        if (!drawGpuScanout(storage, fb.width, fb.height, fb.x, fb.y)) throw new Error("GPU scanout blit failed");
        return { direct: true } as const;
      }
      const pixels = readGpuScanout(storage, fb.width, fb.height, fb.x, fb.y);
      if (!pixels) throw new Error("GPU scanout readback failed");
      return { direct: false, pixels } as const;
    });
    if (frame.direct) this.#recordDirectPresentation(crtcId, fb, canvas, storage, null, commits);
    return frame;
  }

  /**
   * Merge additional callbacks into the existing set.
   * Existing callbacks not specified in the argument are preserved.
   */
  mergeCallbacks(callbacks: Partial<KernelCallbacks>): void {
    this.callbacks = { ...this.callbacks, ...callbacks };
  }

  /**
   * Attach the KMS scanout canvas to `pid`'s GL binding and build its
   * WebGL2 context when its display file holds DRM master and the embedder has
   * registered a scanout canvas — independent of whether the pid has yet
   * bound an FB with `drmModeSetCrtc`.
   *
   * Two orderings must both work:
   *  - modeset.c: `drmModeSetCrtc` → `eglCreateContext`. A CRTC already
   *    has an FB bound, so `masterCrtcForFile` resolves the canvas.
   *  - SDL2 KMSDRM: `eglCreateContext` (+ every shader compile) →
   *    first `SDL_GL_SwapWindow` → first `drmModeSetCrtc`. At context
   *    creation no FB is bound, so we fall back to a registered scanout
   *    CRTC for the master pid. Without this the context is built with
   *    no canvas, `b.gl` stays null, and every GLES call silently
   *    no-ops (black screen; audio, on its own `/dev/dsp` path, is fine).
   *
   * Idempotent: returns early once `b.gl` exists. Called from
   * `host_gl_create_context` and `host_kms_set_fb`.
   */
  #isMasterGlBinding(binding: GlBinding): boolean {
    return this.kms.isMasterFile(binding.displayFileId);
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
    if (isKernelExportFailure(error) || error instanceof GbmMappingFault || error instanceof DriCleanupFault
      || error instanceof NativeGlFault) throw error;
    const fault = new DriCleanupFault(operation, pid, object, String((error as Error | null)?.message ?? error), error);
    try { this.callbacks.onHostFault?.(fault); }
    catch (callbackError) { if (isKernelExportFailure(callbackError)) throw callbackError; }
    throw fault;
  }

  /**
   * Retire GL sessions whose command memory is gone. Removing the session's
   * queued frames releases every execution that holds its context unless a
   * frame's own native cleanup was refused; a context still held after that
   * has no guaranteed later release, so it is a fatal host fault.
   */
  private retireGlSessions(pid: number, sessionId: number | undefined, operation: string, object: string): void {
    this.runDriCleanup(pid, operation, object, [
      () => this.releaseClaimedKmsCanvas(pid, sessionId),
      () => sessionId === undefined ? this.gl_submit_queue.removePid(pid)
        : this.gl_submit_queue.removeSession(pid, sessionId),
      () => this.invalidateGlRetirementContexts(pid, sessionId),
      () => {
        if (!(sessionId === undefined ? this.gl.unbind(pid) : this.gl.unbind(pid, sessionId)))
          throw new Error("an accepted execution whose native cleanup failed still holds a retired context");
      },
    ]);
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

  private tryAttachKmsGlCanvas(b: GlBinding): void {
    const pid = b.pid;
    if (!b) return;
    if (b.contextId == null) return; // GL context not created yet
    // A render-node context may already use the device's physical renderer.
    // Only an exact master file can additionally select the scanout canvas.
    if (b.gl && (b.canvas || !this.#isMasterGlBinding(b))) return;
    if (b.surface.kind === 2 && b.surface.gl) {
      // A previously created pbuffer already owns compatible offscreen
      // storage. Attaching it as a scanout window would resize the visible
      // canvas to the pbuffer's dimensions and unnecessarily claim KMS.
      const gl = b.surface.gl;
      this.gl_muxers.get(gl)?.captureCurrentErrors();
      gl.getExtension("EXT_color_buffer_float");
      gl.getExtension("OES_texture_float_linear");
      gl.getExtension("EXT_float_blend");
      b.gl = gl;
      return;
    }
    // The CRTC we attach in this call, if any — used to defer
    // `markKmsCanvasGlOwned` until a WebGL2 context is confirmed.
    let attachedCrtc: number | null = this.gl.list().find(other =>
      other !== b && other.canvas === b.canvas && b.canvas !== null
      && other.claimedKmsCrtc !== null)?.claimedKmsCrtc ?? null;
    if (!b.canvas) {
      // Prefer a CRTC that already has an FB bound (modeset order);
      // otherwise, if the binding's display file holds master, take a registered scanout
      // CRTC even without an FB binding yet (SDL2 order — the FB is bound
      // later, on the first SwapWindow). The kernel advertises a single
      // CRTC (see kms-registry.ts), so the first registered id is that
      // CRTC; multi-head would need explicit file-to-CRTC selection here.
      let crtc = this.kms.masterCrtcForFile(b.displayFileId);
      if (crtc == null && this.#isMasterGlBinding(b)) {
        const ids = this.callbacks.getKmsCrtcIds?.() ?? [];
        crtc = ids.length > 0 ? ids[0] : null;
      }
      if (crtc == null) return;
      const canvas = this.callbacks.getKmsCanvas?.(crtc);
      if (!canvas) return;
      // Match the OffscreenCanvas drawing buffer to the kernel-side FB
      // so glViewport and gl_FragCoord operate on the full surface rather
      // than the default 300×150 corner. With no FB yet (the SDL2
      // ordering above), size it to the mode the connector advertises —
      // the size the program is about to render at. Skipping that leaves
      // a HiDPI pane on the 1920x1080 default, so the guest renders below
      // the panel's device-pixel count and the browser upscales it.
      const fb = b.surfaceSize ?? this.kms.currentFb(crtc)
        ?? connectorModeSize(this.callbacks.getKmsDisplaySize?.());
      if (canvas.width !== fb.width || canvas.height !== fb.height) {
        canvas.width = fb.width;
        canvas.height = fb.height;
      }
      b.canvas = canvas;
      attachedCrtc = crtc;
    }
    if (!b.canvas) return;
    const ctx = getCanvasWebGl2Context(b.canvas);
    if (ctx?.isContextLost() || (b.gl && ctx !== b.gl)) {
      b.canvas = null;
      return;
    }
    if (ctx) {
      // Enable the WebGL2 float extensions (as #sharedGlContext does) so
      // RGBA16F framebuffers are renderable and float textures accept
      // LINEAR filtering. Without these, ping-pong sims (Pavel-style
      // fluid, GPU-side image processing) hit
      // GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT silently.
      ctx.getExtension("EXT_color_buffer_float");
      ctx.getExtension("OES_texture_float_linear");
      ctx.getExtension("EXT_float_blend");
      // Seed the shadow viewport with the actual WebGL2 default (the
      // canvas drawing-buffer size). Otherwise `defaultShadow()`'s
      // [0,0,0,0] reaches the context through `GlMuxer.switchTo` the
      // first time sessions share it and clobbers the implicit default
      // viewport, so a program that never calls glViewport (SDL2's
      // KMSDRM/OpenGLES backend) draws into a 0×0 region.
      b.shadow.viewport = [0, 0, b.canvas.width, b.canvas.height];
    }
    b.gl = ctx;
    // Claim the canvas for GL (disabling the vblank 2D-blit pump for this
    // CRTC) only once a WebGL2 context truly exists. Marking it earlier
    // would strand the canvas with neither GL nor the 2D blit if
    // getContext("webgl2") returned null (e.g. a prior 2D acquisition).
    if (ctx && attachedCrtc != null) {
      // Record the claim on the binding. releaseClaimedKmsCanvas reads it to
      // hand the CRTC back to the pump when this GL session ends; without it
      // that release is a no-op and the canvas freezes on the last GL frame.
      b.claimedKmsCrtc = attachedCrtc;
      if (this.#isMasterGlBinding(b)) this.kms.notePresenter(pid);
      if (!this.gl.list().some(other => other !== b && other.claimedKmsCrtc === attachedCrtc)) {
        this.callbacks.markKmsCanvasGlOwned?.(attachedCrtc);
      }
      // Render offscreen and flip on present, so the browser never
      // composites a cleared or half-drawn frame (see present-target.ts).
      // Failure is non-fatal: the session falls back to drawing straight
      // at the canvas.
      this.gl_muxers.get(ctx)?.captureCurrentErrors();
      ensurePresentTarget(b);
      // A recreated EGL context retains its per-pid binding object. Its
      // new default target must still be replayed on the shared context.
      this.gl_muxers.get(ctx)?.invalidateCurrent();
    }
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
    const object = "every GL session and GBM mapping";
    // Hand a GL-claimed CRTC back to the vblank pump BEFORE unbind, which
    // deletes the binding that holds `claimedKmsCrtc`. Afterwards the claim
    // is unreachable, `markKmsCanvasGlReleased` never fires, and both pump
    // presenters skip the CRTC — the canvas freezes on the dead process's
    // last GL frame. This backstop runs exactly when the guest-side release
    // hooks did not: exec, traps, forced termination. The address space is
    // gone either way, so a release that cannot finish is a fatal host fault.
    this.retireGlSessions(pid, undefined, operation, object);
    this.runDriCleanup(pid, operation, object, [
      () => this.framebuffers.unbind(pid),
      // WHY: on exec Rust already closed CLOEXEC descriptors. Remaining GEM
      // handles, scanout and cursor references belong to surviving open
      // descriptions, not to the old address space. Only their mappings
      // retire here. A mapping that cannot detach with its final writeback
      // is a fatal GbmMappingFault, on exec as on exit.
      () => transition === "exec" ? this.bos.releaseProcessMappings(pid) : this.bos.releaseProcess(pid),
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
   * Install the deferred-resource byte provider.
   * See {@link WasmPosixKernel.prototype} `#rootfsDeferredProvider`.
   */
  setRootfsDeferredProvider(
    provider: (
      uri: string,
      offset: bigint,
      dest: Uint8Array,
      size: number,
    ) => number,
  ): void {
    this.#rootfsDeferredProvider = provider;
  }

  /** Install native rejection feedback for the deferred transport cache. */
  setRootfsDeferredInvalidator(invalidator: ((uri: string) => void) | undefined): void {
    this.#rootfsDeferredInvalidator = invalidator;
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
    this.bos.setGroupObjectIO({
      read: (backing, offset, output) => this.#groupMemoryResources.readPages(backing.resource, backing.pages, offset, output),
      write: (backing, offset, input) => this.#groupMemoryResources.writePages(backing.resource, backing.pages, offset, input),
    });
    // A refused native GL deletion or restoration (native-recovery.ts) is a
    // fatal host fault. This kernel owns the renderers of its worker realm.
    setNativeGlFaultReporter(fault => this.callbacks.onHostFault?.(fault));
    // Emulation the GL host could not apply (webgl/diagnostics.ts) is a
    // non-fatal host diagnostic; without a callback it stays on the console.
    setGlDiagnosticReporter(diagnostic => {
      if (this.callbacks.onHostDiagnostic) this.callbacks.onHostDiagnostic(diagnostic);
      else console.warn(diagnostic.message);
    });
    // Test-only native-divergence audit (webgl/native-audit.ts). Records go
    // out as host diagnostics; a "fatal" divergence is a NativeGlFault, the
    // same fatal host fault a refused native cleanup is.
    if (config.glAudit) {
      configureGlAudit({
        mode: config.glAudit,
        sink: record => this.callbacks.onHostDiagnostic?.({
          pid: record.pid ?? 0, source: "gl-audit", message: JSON.stringify(record),
        }),
        fault: message => nativeGlFault(message),
      });
    }
    this.gl.cpuImages.attachPlanarGpu({
      plane: bo => this.#planarPlaneStorage(bo),
      pass: (b, work) => this.#planarConversionPass(b, work),
    });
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
      this.#bindDeferredTransferSize();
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
        },
      ],
    );
    intrinsicApply(intrinsicWeakMapSet, kernelGraphicsAccess, [this, intrinsicObjectFreeze({
      withGraphicsState: <T>(gl: WebGL2RenderingContext, work: () => T) => this.withGraphicsState(gl, work),
      gpuScanout: (fb: HostScanout, canvas: OffscreenCanvas, allowDirect: boolean, crtcId: number, commits?: number) =>
        this.gpuScanout(fb, canvas, allowDirect, crtcId, commits),
      presentCrtcOutput: (crtcId: number) => this.presentCrtcOutput(crtcId),
      blankCrtcOutput: (crtcId: number) => this.blankCrtcOutput(crtcId),
    })]);
    // Let the GBM bo registry reach per-pid wasm Memory so the
    // bind/unbind sync (parent writes → SAB → child reads after PRIME
    // export+import) actually moves bytes. The closure follows
    // `mergeCallbacks` because it reads `this.callbacks` at call time.
    this.bos.setProcessMemoryResolver((pid) =>
      this.callbacks.getProcessMemory?.(pid),
    );
    this.bos.setProcessMemoryCoherence(
      (pid, memory) => this.callbacks.getProcessMemory?.(pid) === memory
        ? this.callbacks.getProcessQuiescentEpoch?.(pid) ?? -1n : -1n,
      (pid, memory) => {
        if (this.callbacks.getProcessMemory?.(pid) === memory) this.callbacks.onProcessMemoryChanged?.(pid);
      },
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

  /** Hand a GL-claimed KMS canvas back to the vblank pump. Fired from
   *  context destruction and renderD128 session teardown so a GPU
   *  compositor that degrades to its CPU path (or exits) doesn't leave
   *  the canvas frozen on its last GL frame. */
  private releaseClaimedKmsCanvas(pid: number, sessionId?: number): void {
    if (sessionId !== undefined) sessionId >>>= 0;
    const released = new Set<number>();
    for (const b of this.gl.list()) {
      if (b.pid !== pid || (sessionId !== undefined && b.sessionId !== sessionId)) continue;
      if (b.claimedKmsCrtc === null) continue;
      released.add(b.claimedKmsCrtc);
      b.claimedKmsCrtc = null;
      b.canvas = null;
    }
    for (const crtc of released) {
      if (!this.gl.list().some(b => b.claimedKmsCrtc === crtc)) {
        this.callbacks.markKmsCanvasGlReleased?.(crtc);
      }
    }
  }

  /** A retained fence may use a native context after its EGL creator is gone.
   * Capture the selected peer's flags before internal fence deletion. */
  private invalidateGlRetirementContexts(pid: number, sessionId?: number): void {
    for (const b of this.gl.list()) {
      if (b.pid !== pid || (sessionId !== undefined && b.sessionId !== sessionId)) continue;
      const contexts = b.fences.contexts();
      if (b.gl) contexts.add(b.gl);
      for (const gl of contexts) this.gl_muxers.get(gl)?.invalidateCurrent();
    }
  }

  /** The one virtual GPU's native renderer. A render file permits resource
   * creation without DRM master. KMS control/presentation still follows exact
   * file authority and the framebuffer selected by authorized KMS operations. */
  #sharedGlContext(): WebGL2RenderingContext | null {
    if (this.#deviceGl && !this.#deviceGl.isContextLost()) return this.#deviceGl;
    const existing = this.gl.list().find(binding => binding.gl && !binding.gl.isContextLost())?.gl;
    if (existing) return this.#deviceGl = existing;
    const accept = (gl: WebGL2RenderingContext) => {
      gl.getExtension("EXT_color_buffer_float"); gl.getExtension("OES_texture_float_linear");
      gl.getExtension("EXT_float_blend");
      return this.#deviceGl = gl;
    };
    const options = { antialias: false, premultipliedAlpha: false,
      depth: true, stencil: true, preserveDrawingBuffer: true };
    for (const id of this.callbacks.getKmsCrtcIds?.() ?? []) {
      const canvas = this.callbacks.getKmsCanvas?.(id);
      const gl = canvas?.getContext("webgl2", options) as WebGL2RenderingContext | null;
      if (gl && !gl.isContextLost()) return accept(gl);
    }
    // An embedder can attach a renderer before any public EGL context
    // exists. Native-window BO allocation must be able to use that renderer,
    // including on hosts without a global OffscreenCanvas constructor.
    for (const binding of this.gl.list()) {
      if (!binding.canvas) continue;
      const gl = binding.canvas.getContext("webgl2", options) as WebGL2RenderingContext | null;
      if (gl && !gl.isContextLost()) return accept(gl);
    }
    if (typeof OffscreenCanvas !== "undefined") {
      const gl = new OffscreenCanvas(1, 1).getContext("webgl2", options);
      if (gl && !gl.isContextLost()) return accept(gl);
    }
    return null;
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
      // Test-only GL native-divergence audit: attribute each audited native
      // call to the GL/KMS/GBM import that made it. Only those function
      // entries are replaced; env.memory is never read here.
      if (glAuditOn) {
        const env = importObject.env as Record<string, unknown>;
        for (const name of intrinsicObjectKeys(env)) {
          if (!isGlAuditEntryName(name)) continue;
          const entry = env[name];
          if (typeof entry === "function") env[name] = glAuditEntry(name, entry as (...args: unknown[]) => unknown);
        }
      }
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
      this.#bindDeferredTransferSize();
      this.#initializationState = "initialized";
      const exports = this.#instance.exports;
      const configureCursor = exports.kernel_kms_cursor_configure;
      const readCursor = exports.kernel_kms_cursor_read;
      if (typeof configureCursor === "function" && typeof readCursor === "function") {
        if (configureCursor(KMS_CURSOR_PROTOCOL_VERSION) !== KMS_CURSOR_PROTOCOL_VERSION) {
          throw new Error(`Kernel rejected KMS cursor protocol ${KMS_CURSOR_PROTOCOL_VERSION}`);
        }
      } else if (configureCursor || readCursor) {
        throw new Error("Kernel has an incomplete KMS cursor transport");
      }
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
    this.#deferredTransferSizeAddress = undefined;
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
          try { this.#groupMemoryResources.drop(BigInt.asUintN(64, resource)); return 0; }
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
        host_discard_deferred: (uriPtr: KernelPointer, uriLen: number): void => {
          const uri = this.#readComponentFromMemory(uriPtr, uriLen);
          this.#rootfsDeferredInvalidator?.(uri);
          // WHY: libraries may recover from EIO with missing fonts or data.
          // Native integrity rejection must still be visible to the operator,
          // not remain a successful download followed by silent degradation.
          const message = `Lazy VFS asset rejected: size or SHA-256 mismatch for ${uri.split(/[?#]/, 1)[0]}; the read fails with EIO`;
          console.error(message);
          try { this.callbacks.onHostDiagnostic?.({ pid: 0, source: "vfs-integrity", message }); }
          catch (error) { console.error("VFS integrity diagnostic reporter failed", error); }
        },
        host_fetch_deferred: (
          uriPtr: KernelPointer,
          uriLen: number,
          bufPtr: KernelPointer,
          bufLen: number,
          offsetLo: number,
          offsetHi: number,
        ): number => {
          try {
            return this.#hostFetchDeferred(
              this.#readComponentFromMemory(uriPtr, uriLen),
              u64FromWords(offsetLo, offsetHi),
              this.#rustLentKernelDestination(
                bufPtr,
                bufLen,
                "host_fetch_deferred destination",
              ),
            );
          } catch {
            return -14; // EFAULT
          }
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
        host_set_alarm: (seconds: number): number => {
          return this.#hostSetAlarm(seconds);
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
        // /dev/dri/renderD128 hooks. v1 CpuShared tier: pixel storage
        // for a bo lives in the owning process's wasm Memory at the
        // bind range. The registry is pure metadata.
        host_gbm_bo_create: (
          pid: number,
          bo_id: number,
          size: bigint,
          w: number,
          h: number,
          stride: number,
        ): number => {
          let checkedSize: number;
          try {
            checkedSize = this.#checkedKernelIndex(
              size,
              "host_gbm_bo_create size",
            );
          } catch (caught) { rethrowNativeGlFault(caught);
            return -75; // EOVERFLOW
          }
          try {
            this.bos.create({ pid, bo_id, size: checkedSize, w, h, stride });
            return 0;
          } catch (caught) { rethrowNativeGlFault(caught);
            return -12; // ENOMEM
          }
        },
        // WPK_CREATE_GPU_BO: allocate a GPU-tier bo backed by a
        // WebGLTexture (+FBO) on the shared multiplexer context — no SAB,
        // unmappable, sampled through GPU views by the compositor and rendered
        // into by its producer (PR10).
        //
        // Render-file resource creation uses the device renderer and does
        // not require DRM master. A host with no rendering backend returns
        // ENOSYS before allocation; native allocation failures return ENOMEM.
        host_gbm_gpu_bo_create: (
          _pid: number,
          bo_id: number,
          width: number,
          height: number,
          _format: number,
          _usage: number,
        ): number => {
          let ctx: WebGL2RenderingContext | null;
          try {
            ctx = this.#sharedGlContext();
            if (!ctx) return -38; // No configured rendering backend.
            this.gl_muxers.get(ctx)?.captureCurrentErrors();
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
          const texId = this.gl.createGpuBo(bo_id, ctx, width, height, _format);
          if (texId == null) return -12; // -ENOMEM
          return 0;
        },
        host_gbm_bo_destroy: (pid: number, bo_id: number): number => {
          // Rust's last-reference callback is the lifetime authority for
          // both tiers. GPU allocations have no CPU registry entry, so a
          // CPU mirror's destroy event cannot drive native retirement.
          // The kernel BO is already gone, so a step that cannot finish is a
          // fatal host fault. Storage an accepted execution still holds is
          // released by that execution's lease, so retireForeignBo reports
          // it as retired; false means a native deletion was refused.
          this.runDriCleanup(pid, "gbm_bo_destroy", `BO ${bo_id}`, [
            () => this.bos.destroy(pid, bo_id),
            () => { this.kms.retireCursorBo(bo_id); },
            () => { for (const b of this.gl.list()) if (b.gl) this.gl_muxers.get(b.gl)?.invalidateCurrent(); },
            () => {
              if (!this.gl.retireForeignBo(bo_id))
                throw new Error("a native GL view or allocation of the buffer could not be deleted");
            },
          ]);
          return DRI_CLEANUP_COMPLETE;
        },
        host_gbm_bo_bind: (
          pid: number,
          bo_id: number,
          addr: KernelPointer,
          len: KernelPointer,
          boOffset: bigint,
        ): number => {
          try {
            if (typeof boOffset !== "bigint" || boOffset < 0n || boOffset > BigInt(Number.MAX_SAFE_INTEGER)) return -75;
            // The worker grows and primes process memory after this callback,
            // so current process-memory bounds are not yet meaningful. The
            // Rust BO owns this mapping contract; the registry caps later
            // copies to the BO's size and rechecks current memory bounds.
            const binding = this.#checkedKernelSpan(
              addr,
              len,
              Number.MAX_SAFE_INTEGER,
              "host_gbm_bo_bind BO range",
            );
            return this.bos.bind(
              pid,
              bo_id,
              binding.offset,
              binding.length,
              Number(boOffset),
              Math.ceil(binding.length / WASM_PAGE_SIZE) * WASM_PAGE_SIZE,
            );
          } catch (error) {
            // A retiring alias whose publication broke a mapping invariant
            // is fatal, not a refused mapping.
            if (error instanceof GbmMappingFault || isKernelExportFailure(error)) throw error;
            return -75; // EOVERFLOW
          }
        },
        host_gbm_bo_bind_group: (pid: number, bo: number, addr: KernelPointer, len: KernelPointer,
          boOffset: bigint, resource: bigint, pagesPtr: KernelPointer, pagesCount: number, objectLength: KernelPointer): number => {
          try {
            if (typeof boOffset !== "bigint" || boOffset < 0n || boOffset > BigInt(Number.MAX_SAFE_INTEGER)) return -75;
            const span = this.#checkedKernelSpan(addr, len, Number.MAX_SAFE_INTEGER, "group BO virtual mapping");
            const length = this.#checkedKernelIndex(objectLength, "group BO object length");
            if (!Number.isInteger(pagesCount) || pagesCount < 1 || pagesCount >= 16384 || pagesCount * WASM_PAGE_SIZE !== length) return -22;
            const bytes = this.#readKernelBytes(pagesPtr, pagesCount * 4);
            const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            const pages = Object.freeze(Array.from({length: pagesCount}, (_, at) => view.getUint32(at * 4, true)));
            const identity = BigInt.asUintN(64, resource), extent = this.#groupMemoryResources.pages(identity);
            if (pages.some(page => page === 0 || page >= extent)) return -14;
            return this.bos.bindGroup(pid, bo, span.offset, span.length, Number(boOffset),
              Math.ceil(span.length / WASM_PAGE_SIZE) * WASM_PAGE_SIZE, {resource: identity, pages, length});
          } catch (error) {
            if (error instanceof GbmMappingFault || isKernelExportFailure(error)) throw error;
            return -75;
          }
        },
        host_gbm_bo_unbind: (
          pid: number,
          bo_id: number,
          addr: KernelPointer,
          len: KernelPointer,
        ): number => {
          // The kernel has unmapped the range and will reuse it. A range that
          // is not an address span, a binding that cannot detach, or a lost
          // final writeback is a fatal host fault (the registry reports its
          // own faults as GbmMappingFault).
          this.runDriCleanup(pid, "gbm_bo_unbind", `BO ${bo_id}`, [() => {
            const range = this.#checkedKernelSpan(addr,len,Number.MAX_SAFE_INTEGER,"host_gbm_bo_unbind BO range");
            this.bos.unbind(pid, bo_id, range.offset, range.length);
          }]);
          return DRI_CLEANUP_COMPLETE;
        },
        // /dev/dri/renderD128 GL hooks. The cmdbuf lives in the process's
        // wasm Memory SAB; submit/query reach into it via the embedder-
        // supplied `getProcessMemory` callback. Session identities come
        // from the kernel's open-description state, not from guest pointers
        // or a process-only lookup that could select another context.
        host_gl_bind: (pid: number, addr: KernelPointer, len: KernelPointer, sessionId: number, displayFileId: bigint): void => {
          const binding = this.#checkedKernelSpan(
            addr,
            len,
            Number.MAX_SAFE_INTEGER,
            "host_gl_bind process range",
          );
          this.gl.bind({
            pid, sessionId,
            displayFileId: this.#kernelIdentity(displayFileId, "GL display file identity"),
            cmdbufAddr: binding.offset,
            cmdbufLen: binding.length,
          });
        },
        host_gl_unbind: (pid: number, sessionId?: number): number => {
          // The session's command memory is already gone and will be reused.
          this.retireGlSessions(pid, sessionId, "gl_unbind",
            sessionId === undefined ? "every GL session" : `GL session ${sessionId}`);
          return DRI_CLEANUP_COMPLETE;
        },
        host_gl_create_context: (
          pid: number, ctxId: number,
          attrsPtr: KernelPointer, attrsLen: KernelPointer, sessionId?: number,
        ): number => {
          const b = this.gl.get(pid, sessionId);
          if (!b) return -5;
          ctxId >>>= 0;
          if (b.contextId !== null) return -16;
          let shareContextId = 0, robustAccess = false;
          try {
            const length = this.#checkedKernelIndex(attrsLen, "context creation length");
            // Empty attributes remain the embedder's independent-context path.
            // Kernel ioctl creation always supplies the complete 16-byte wire.
            if (length !== 0) {
              if (length !== 16) return -22;
              const bytes = this.#readKernelBytes(attrsPtr, 16);
              const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
              // Word 2 is GlContextAttrs.flags: only CONTEXT_FLAG_ROBUST_ACCESS.
              if (![2,3].includes(view.getUint32(0,true)) || (view.getUint32(8,true) & ~1) !== 0
                  || view.getUint32(12,true) !== 0) return -22;
              shareContextId = view.getUint32(4,true);
              robustAccess = (view.getUint32(8,true) & 1) !== 0;
            }
          } catch (caught) { rethrowNativeGlFault(caught); return -22; }
          const source = shareContextId ? this.gl.getContext(pid, shareContextId) : undefined;
          if (shareContextId && (!source || source === b)) return -22;
          // A reset share group's objects are gone (EXT_robustness issue 6).
          if (source && rendererLost(source)) return RENDERER_LOST;
          const previousCanvas = b.canvas;
          let failure = -19;
          try {
            if (!b.canvas) {
              const shared = source?.gl ?? this.#sharedGlContext();
              if (shared && !shared.isContextLost()) {
                b.gl = shared;
                this.gl.applyRenderTarget(b);
              }
            }
            b.contextId = ctxId;
            // EGL robust buffer access: draws keep fetches in range (robust-access.ts).
            b.robustAccess = robustAccess;
            this.tryAttachKmsGlCanvas(b);
            if (b.gl && !b.gl.isContextLost() && (!b.surface.gl || b.surface.gl === b.gl)) {
              // Scalar prediction also applies without a program journal.
              // Reserve its receiver/capabilities before context success,
              // while CPU preparation can still refuse this cold admission.
              prepareScalarState(b,true);
              // Losses of this renderer before now belong to earlier owners.
              observeRendererLoss(b);
              if (!source) return 0;
              else if (b.gl === source.gl) {
                if (this.gl.shareObjects(pid,b.sessionId,source.sessionId)) return 0;
                failure = -22;
              }
            }
          } catch (caught) { rethrowNativeGlFault(caught);
            // An unacknowledged target must not retain membership or names.
          }
          this.releaseClaimedKmsCanvas(pid, b.sessionId);
          this.gl.destroyContext(pid, b.sessionId);
          b.canvas = previousCanvas;
          return failure;
        },
        host_gl_destroy_context: (pid: number, ctxId: number): void => {
          const b = this.gl.getContext(pid, ctxId);
          if (!b) return;
          this.releaseClaimedKmsCanvas(pid, b.sessionId);
          // Accepted commands retain their old context independently of the
          // revoked public slot; process/session unbind still cancels them.
          if (b.gl) this.gl_muxers.get(b.gl)?.invalidateCurrent();
          this.gl.destroyContext(pid, b.sessionId);
        },
        host_gl_create_surface: (
          pid: number, surfaceId: number,
          attrsPtr: KernelPointer, attrsLen: KernelPointer, sessionId?: number,
        ): number => {
          const b = this.gl.get(pid, sessionId);
          if (!b) return -5;
          try {
            if (this.#checkedKernelIndex(attrsLen, "surface creation length") !== GL_SURFACE_WIRE_BYTES) return -22;
            const destination = this.#rustLentKernelDestination(attrsPtr, GL_SURFACE_WIRE_BYTES, "surface creation reply");
            const bytes = this.#readKernelBytes(attrsPtr, GL_SURFACE_WIRE_BYTES);
            const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            if ([20,24,28,32].some(offset => view.getUint32(offset,true) !== 0)) return -22;
            const creation = {surfaceId, kind:view.getUint32(0,true), width:view.getUint32(4,true),
              height:view.getUint32(8,true), configId:view.getUint32(12,true), targetBoId:view.getUint32(16,true)};
            if (!validSurfaceCreation(creation)) return -22;
            if (b.surfaceId !== null || this.gl.getSurface(pid,surfaceId)) return -16;
            let canvas = b.canvas;
            if (!canvas && this.#isMasterGlBinding(b)) {
              const crtc = this.kms.masterCrtcForFile(b.displayFileId) ?? this.callbacks.getKmsCrtcIds?.()[0];
              if (crtc !== undefined && crtc !== null) canvas = this.callbacks.getKmsCanvas?.(crtc) ?? null;
            }
            const result = prepareSurfaceCreation(b, creation, this.gl.gpuBo(creation.targetBoId) ?? undefined, canvas, gl => {
              this.gl_muxers.get(gl)?.captureCurrentErrors();
            }, () => this.#sharedGlContext());
            const prepared = result.prepared;
            if (!prepared) return result.rc;
            try {
              view.setUint32(4,prepared.width,true); view.setUint32(8,prepared.height,true);
              this.#writeKernelBytes(destination, bytes);
              prepared.commit();
              if (b.gl) this.gl_muxers.get(b.gl)?.invalidateCurrent();
              return 0;
            } finally { prepared.cancel(); }
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
        },
        host_gl_update_surface: (
          pid: number, surfaceId: number, attrsPtr: KernelPointer, attrsLen: KernelPointer, sessionId: number,
        ): number => {
          const b = this.gl.get(pid, sessionId);
          if (!b || b.surfaceId !== (surfaceId >>> 0)) return -5;
          try {
            if (this.#checkedKernelIndex(attrsLen, "surface update length") !== 32) return -22;
            const bytes = this.#readKernelBytes(attrsPtr, 32);
            const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            if (view.getUint32(0, true) !== 1 || view.getUint32(12, true) !== 1) return -22;
            const targetId = view.getUint32(16, true);
            const copyId = view.getUint32(20, true);
            const format = view.getUint32(24,true), pitch = view.getUint32(28,true);
            if (copyId) {
              if (targetId || !b.pendingRenderTargetBoId || b.presentTarget) return -22;
              const copy = this.gl.gpuBo(copyId), size = b.surfaceSize, gl = b.surface.gl;
              if (!size || !gl || copyId === b.pendingRenderTargetBoId ||
                  view.getUint32(4,true) !== size.width || view.getUint32(8,true) !== size.height ||
                  (format !== 0 && format !== 0x34324241 && format !== 0x34325241) || (!format && pitch)) return -22;
              if (!this.prepareForeignRetirements(b)) return -5;
              const muxer = this.glMuxerFor(gl);
              const capture = () => { muxer.captureCurrentErrors(); };
              if (copy) {
                if (!validGbmFrontCopy(b.surface, copy)) return -22;
                let rc = -5;
                try {
                  this.withRestoredGraphicsState(gl, () => { rc = copyGbmFront(b.surface, copy, capture); });
                } catch (caught) { rethrowNativeGlFault(caught); if (rc === 0) rc = -5; }
                // The front buffer's EGLImage siblings copy it again.
                noteStorageWrite(copy.tex);
                if (rc !== 0) muxer.invalidateCurrent();
                return rc;
              }
              const dimensions = this.bos.dims(copyId), canonical = this.bos.readPixelView(copyId);
              const rowBytes = size.width * 4;
              if (!dimensions || !canonical || (format !== 0x34324241 && format !== 0x34325241) || pitch !== dimensions.stride ||
                  dimensions.w !== size.width || dimensions.h !== size.height ||
                  !Number.isSafeInteger(rowBytes) || pitch < rowBytes ||
                  !Number.isSafeInteger(pitch * size.height) || canonical.byteLength !== pitch * size.height)
                return -22;
              let linear: Uint8Array<ArrayBuffer>;
              try { linear = new Uint8Array(canonical.byteLength); } catch (caught) { rethrowNativeGlFault(caught); return -12; }
              if (!validGbmFrontRead(b.surface)) return -22;
              let read: ReturnType<typeof readGbmFront<Uint8Array<ArrayBuffer>>> = {rc: -5};
              try {
                read = this.withRestoredGraphicsState(gl, () => {
                  read = readGbmFront(b.surface, capture);
                  return read;
                });
              } catch (caught) {
                muxer.invalidateCurrent(); rethrowNativeGlFault(caught);
                return read.rc === 0 ? -5 : read.rc;
              }
              if (read.rc !== 0 || !read.pixels) { muxer.invalidateCurrent(); return read.rc || -5; }
              // Publication follows the wrapper's final loss/repair/error guard.
              // An unsuccessful export never authorizes selection reuse.
              let published = false;
              try {
                try { packGbmFront(read.pixels,linear,size.width,size.height,pitch,format); }
                catch (caught) { rethrowNativeGlFault(caught); return -12; }
                published = this.bos.publishDevicePixels(copyId, linear);
                return published ? 0 : -5;
              } finally { if (!published) muxer.invalidateCurrent(); }
            }
            if (format || pitch) return -22;
            const target = this.gl.gpuBo(targetId);
            if (!target || !b.pendingRenderTargetBoId || b.presentTarget
                || (b.contextId !== null && !b.gl) || target.gl.isContextLost()
                || (b.gl && b.gl !== target.gl)) return -5;
            const width = view.getUint32(4, true), height = view.getUint32(8, true);
            if ((width !== 0 && width !== target.w) || (height !== 0 && height !== target.h)) return -22;
            if (b.surface.gl && b.surface.gl !== target.gl) return -5;
            // A multisampled window keeps its multisampled storage while the
            // BO it resolves into keeps its size; a resized BO needs storage
            // of the new size, allocated before anything is published.
            const previous = b.surface.multisample;
            let multisample = previous;
            if (b.surface.samples && (!previous || previous.w !== target.w || previous.h !== target.h)) {
              this.glMuxerFor(target.gl).captureCurrentErrors();
              const owner = {gl:target.gl,errors:[] as number[]};
              multisample = allocateMultisampleTarget(owner,b.surface.samples,target.w,target.h);
              if (!multisample) return !hasNativeRepair(target.gl) && owner.errors.includes(0x505) ? -12 : -5;
            }
            let published = false;
            try {
              const commit = prepareBorrowedSurfaceTarget(b,target,targetId,multisample);
              this.gl_muxers.get(target.gl)?.invalidateCurrent();
              commit(); published = true;
            } finally {
              if (!published && multisample && multisample !== previous) retireNativeRetirement(multisample.retirement);
            }
            if (previous && previous !== multisample) retireNativeRetirement(previous.retirement);
            return 0;
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
        },
        host_gl_destroy_surface: (pid: number, surfaceId: number, sessionId?: number): void => {
          const b = this.gl.get(pid, sessionId);
          if (!b) return;
          if (b.surfaceId !== (surfaceId >>> 0)) return;
          if (b.gl) this.gl_muxers.get(b.gl)?.invalidateCurrent();
          this.gl.destroySurface(pid, b.sessionId);
        },
        host_gl_make_current: (
          pid: number, ctxId: number, drawId: number, readId: number, sessionId: number,
        ): number => {
          ctxId >>>= 0; drawId >>>= 0; readId >>>= 0;
          const b = this.gl.get(pid, sessionId);
          if (b?.gl && glSubmitExecuting(this.gl_muxers.get(b.gl))) return -5;
          const operation = b?.operations.tryBeginImmediate("make-current");
          if (b && !operation) return -5;
          try {
          if (b && interruptUniformUpload(b)) return -5;
          if (ctxId === 0) {
            if (drawId !== 0 || readId !== 0) return -22;
            // Revoking a kernel binding does not alter the cached native
            // context or wait on a renderer.
            try {
              if (b) {
                const muxer = b.gl ? this.glMuxerFor(b.gl) : null;
                const oldDraw = b.shadow.fbo, oldRead = b.shadow.readFbo;
                const drawableOnly = !!muxer && prepareDrawableTransition(b,muxer);
                releaseSurfaceResources(b); b.currentDrawable = null;
                if (drawableOnly && (oldDraw !== b.shadow.fbo || oldRead !== b.shadow.readFbo)) muxer!.invalidateFramebuffers(b);
              }
              return 0;
            } catch (caught) { if (b?.gl) this.glMuxerFor(b.gl).invalidateCurrent(); rethrowNativeGlFault(caught); return -5; }
          }
          if (!b || b.contextId !== ctxId || !b.gl) return -5;
          if ((drawId === 0) !== (readId === 0)) return -22;
          const surfaces = drawId === 0 ? null : resolveDrawableSurfaces(this.gl,b,drawId,readId);
          if (drawId !== 0 && !surfaces) return -22;
          // EGL 1.5 section 3.7.3: EGL_CONTEXT_LOST after a renderer loss.
          if (rendererLost(b)) return RENDERER_LOST;
          const size = surfaces?.draw.surfaceSize;
          const target = this.gl.gpuBo(surfaces?.draw.pendingRenderTargetBoId ?? 0);
          const drawable = {
            drawSurfaceId: drawId, readSurfaceId: readId,
            width: drawId === 0 ? 0 : size?.width ?? target?.w ?? b.canvas?.width ?? 0,
            height: drawId === 0 ? 0 : size?.height ?? target?.h ?? b.canvas?.height ?? 0,
          };
          if (!validCurrentDrawable(drawable)) return -22;
          try {
            const muxer = b.gl ? this.glMuxerFor(b.gl) : null;
            const oldDraw = b.shadow.fbo, oldRead = b.shadow.readFbo;
            const drawableOnly = !!muxer && prepareDrawableTransition(b,muxer,drawable);
            if (!applyCurrentDrawable(b, drawable, surfaces ?? undefined)) {
              muxer?.invalidateCurrent();
              return -12;
            }
            if (drawableOnly && (oldDraw !== b.shadow.fbo || oldRead !== b.shadow.readFbo)) muxer!.invalidateFramebuffers(b);
          } catch (caught) { if (b.gl) this.glMuxerFor(b.gl).invalidateCurrent(); rethrowNativeGlFault(caught); return -5; }
          return 0;
          } finally { operation?.finish(); }
        },
        host_gl_submit: (
          pid: number, offset: KernelPointer, length: KernelPointer, sessionId?: number,
        ): number => {
          const b = this.gl.get(pid, sessionId);
          if (!b) return -5; // EIO: kernel/host GL state diverged.
          if (!b.gl) return 0;
          // A reset context executes nothing; ENODEV lets the guest report
          // the reset (KHR_robustness 2.3.1rob) without a query of its own.
          if (rendererLost(b)) return RENDERER_LOST;
          let submission: { offset: number; length: number; end: number };
          try {
            submission = this.#checkedKernelSpan(
              offset,
              length,
              b.cmdbufLen,
              "host_gl_submit command range",
            );
          } catch (caught) { rethrowNativeGlFault(caught);
            return -22; // EINVAL
          }
          const source = this.#resolveProcessAddressSpace(pid);
          if (!source) return -5;
          let groupedCommands: Uint8Array | undefined;
          if (!(source instanceof IntrinsicWasmMemory)) {
            // A virtual address is never a physical offset into the group's
            // Memory. Detach only this submitted range for the existing queue.
            try { groupedCommands = source.readBytes(b.cmdbufAddr + submission.offset, submission.length); }
            catch (caught) { rethrowNativeGlFault(caught); return -14; }
          } else if (!b.cmdbufView) {
            const memory = this.callbacks.getProcessMemory?.(pid);
            if (!memory) return -5; // EIO
            try {
              b.cmdbufView = new IntrinsicUint8Array(
                wasmMemoryBuffer(memory),
                b.cmdbufAddr,
                b.cmdbufLen,
              );
              this.callbacks.onProcessMemoryTarget?.(
                memory,
                memory.buffer,
              );
              this.callbacks.onProcessMemoryTarget?.(
                memory,
                b.cmdbufView,
              );
              this.callbacks.onProcessMemoryTarget?.(memory, b);
            } catch (caught) { rethrowNativeGlFault(caught);
              return -5; // EIO
            }
          }
          let frame: SubmitFrame;
          try { frame = new SubmitFrame(groupedCommands ?? b.cmdbufView!,groupedCommands ? 0 : submission.offset,submission.length); }
          catch (caught) { rethrowNativeGlFault(caught); return -12; } // ENOMEM: no submission has been admitted.
          const validation = frame.validate(validateCommandBuffer);
          if (validation < 0) { frame.discard(); return validation; }
          if (!this.prepareForeignRetirements(b)) { frame.discard(); return -5; }
          try { this.gl_submit_queue.enqueue(b,frame); }
          catch (caught) { frame.discard(); rethrowNativeGlFault(caught); return -12; }
          return this.drainGlSubmits();
        },
        host_gl_present: (pid: number, sessionId?: number): number => {
          // A lost WebGL context silently no-ops every GL call, so a
          // present into it would report success while the canvas stays
          // frozen. ENODEV here fails the guest's `eglSwapBuffers` with
          // EGL_CONTEXT_LOST (EGL 1.5 section 3.10.1), its cue to recreate
          // its contexts or degrade to CPU compositing and hand the canvas
          // back to the vblank pump (`eglTerminate` →
          // `markKmsCanvasGlReleased`).
          const b = this.gl.get(pid, sessionId);
          if (!b) return sessionId !== undefined || this.gl.list().some(b => b.pid === pid) ? -5 : 0;
          if (b.gl && glSubmitExecuting(this.gl_muxers.get(b.gl))) return -5;
          const operation = b.operations.tryBeginImmediate("present");
          if (!operation) return -5;
          try {
          if (interruptUniformUpload(b)) return -5;
          return withNativeBatch(b, "present", () => {
          if (!b.gl) return -5;
          if (rendererLost(b)) return RENDERER_LOST;
          if (!this.prepareForeignRetirements(b)) return -5;
          try {
            this.glMuxerFor(b.gl!).switchTo(b);
            const selected = b.drawSurface ?? b.surface;
            if (selected.kind === 2) { b.gl!.flush(); return 0; }
            // EGL 1.5 section 3.10.1.2 posts the resolved color buffer. A
            // multisampled window resolves into its present target or
            // borrowed BO before a display or compositor can consume either.
            if (selected.multisample) {
              this.glMuxerFor(b.gl!).captureCurrentErrors();
              if (!resolveSurfaceMultisample(selected)) return -5;
            }
            if (selected.presentTarget && (selected !== b.surface || b.claimedKmsCrtc == null)) {
              try { this.#presentWindowFrame(b, selected); b.gl?.flush(); return 0; } catch (caught) { rethrowNativeGlFault(caught); return -5; }
            }
            // A GPU-tier producer renders into an offscreen bo FBO on the
            // shared context, so `eglSwapBuffers` must fence the queued GL
            // work: `flush()` guarantees the producer's draws are submitted
            // before the compositor samples the bo (their command order
            // through the one shared context then gives render-before-sample
            // for free — no explicit sync object in v1). Canvas-backed
            // sessions present via RAF and need no fence here.
            if (b?.renderTargetFbo) b.gl?.flush();
            // Canvas-backed session: the frame is complete, so flip the
            // offscreen target onto the default framebuffer. Re-ensure first
            // so a mode change that resized the canvas rebuilds the target
            // instead of blitting a stale size.
            //
            // Ensure rather than test for one. `host_gl_destroy_surface`
            // frees the present target, and only the first canvas claim in
            // `host_gl_create_context` ever built one, so a guest that
            // recreates its EGL window surface on the context it already has
            // never got another. ScummVM does exactly that when it leaves the
            // launcher for a game. Without a target the bind-0 redirect is
            // gone too, so every clear and half-drawn frame went straight to
            // the canvas for the browser to composite, and the picture
            // blinked for the rest of the session. `ensurePresentTarget`
            // still declines for a GPU-tier producer and for a canvas-less
            // session, so this widens nothing else.
            if (b && b.claimedKmsCrtc != null) {
              // A target this call had to create is empty, and the frame it
              // would present has already gone to the canvas directly. Blit
              // only when one was established before the frame.
              const established = b.presentTarget !== null;
              if (!ensurePresentTarget(b) || !repairNativeState(b.gl!)) return -5;
              if (established) this.#presentWindowFrame(b, selected);
              else this.#presentDirectFrame(b);
              if (b.gl && b.canvas && (b.presentTarget !== null || b.renderTargetFbo === null)) {
                this.callbacks.onKmsGlPresented?.(b.claimedKmsCrtc);
              }
            }
            return 0;
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
          });
          } finally { operation.finish(); }
        },
        host_gl_query: (
          pid: number, op: number,
          inPtr: KernelPointer, inLen: KernelPointer,
          outPtr: KernelPointer, outLen: KernelPointer, sessionId?: number,
        ): number => {
          const b = this.gl.get(pid, sessionId);
          if (!b || (!b.gl && op !== QOP_SURFACE_CAPABILITIES && !isFenceQuery(op)
            && op !== QOP_EXPORT_FENCE)) return -1;
          if (b.gl && glSubmitExecuting(this.gl_muxers.get(b.gl))) return -5;
          const operation = b.operations.tryBeginImmediate(queryOperationKind(op));
          if (!operation) return -5;
          try {
          let inputLength: number;
          let outputLength: number;
          let outputDestination: RustLentKernelDestination | null = null;
          try {
            inputLength = this.#checkedKernelIndex(
              inLen,
              "host_gl_query input length",
            );
            outputLength = this.#checkedKernelIndex(
              outLen,
              "host_gl_query output length",
            );
            if (outputLength > 0) {
              // Preflight before touching WebGL state. A bad Rust destination
              // must not execute a query and only then discover EFAULT.
              outputDestination = this.#rustLentKernelDestination(
                outPtr,
                outLen,
                "host_gl_query destination",
              );
            }
          } catch (caught) { rethrowNativeGlFault(caught);
            return -14; // EFAULT
          }
          if (op === QOP_SURFACE_CAPABILITIES && (inputLength !== 0 || !validSurfaceCapabilitiesLength(outputLength))) return -22;
          if ((op === QOP_FINISH || op === QOP_FLUSH) && (inputLength !== 0 || outputLength !== 0)) return -22;
          let inBuf: Uint8Array;
          try {
            inBuf = inputLength > 0
              ? this.#readKernelBytes(inPtr, inputLength)
              : new IntrinsicUint8Array(0);
          } catch (caught) { rethrowNativeGlFault(caught);
            return -14; // EFAULT
          }
          if (isFenceQuery(op) && !validFenceQuery(inBuf,outputLength)) return -22;
          if (op === QOP_CONTEXT_RESET_SCOPE && (inputLength !== 0 || outputLength !== 12)) return -22;
          if(op===QOP_PROGRAM_JOURNAL && !validProgramJournalRequest(inBuf,outputLength))return -22;
          if(op===QOP_PROGRAM_JOURNAL_BARRIER && !validProgramJournalBarrierRequest(inBuf,outputLength))return -22;
          const journalQuery=op===QOP_PROGRAM_JOURNAL || op===QOP_PROGRAM_JOURNAL_BARRIER;
          if(op===QOP_PROGRAM_JOURNAL_BARRIER && b.contextId===null)return -5;
          const errorReceiptRead=op===QOP_ERROR_DRAIN_RECEIPT;
          if(errorReceiptRead&&(inputLength!==4||outputLength!==GL_ERROR_DRAIN_RECEIPT_BYTES||b.contextId===null))return -22;
          const journalRead=journalQuery && (inBuf[0]===6 || inBuf[0]===7);
          let outBuf: Uint8Array;
          let written: number;
          let preparedFence: PreparedFenceQuery | undefined;
          try {
            outBuf = new IntrinsicUint8Array(outputLength);
            // Validate and reserve the complete result before interrupting an
            // API transfer. Journal metadata/recovery is not an upload barrier.
            if (op !== QOP_CONTEXT_RESET_SCOPE && !journalQuery && !errorReceiptRead && interruptUniformUpload(b)) return -5;
            if (op !== QOP_CONTEXT_RESET_SCOPE && !journalQuery && !errorReceiptRead && !this.prepareForeignRetirements(b)) return -5;
            // Fence creation/waits are guest execution too. Retained foreign
            // contexts keep their exact private checks, while native work on
            // this selected owner shares the same reset/sample policy.
            const queryWork = (): number => {
            if(errorReceiptRead)return runGlQuery(b,op,inBuf,outBuf);
            if(journalQuery){
              if(journalRead)return runGlQuery(b,op,inBuf,outBuf);
              if(rendererLost(b))return RENDERER_LOST;
              const muxer=this.glMuxerFor(b.gl!);muxer.switchTo(b);
              if(inBuf[0]===1){
                const execution=this.gl.retainContextExecution(b.pid,b.sessionId,muxer);
                try{return runGlQuery(b,op,inBuf,outBuf,execution??undefined);}finally{execution?.release();}
              }
              return runGlQuery(b,op,inBuf,outBuf);
            }
            if (op === QOP_CONTEXT_RESET_SCOPE) {
              // WHY: ENODEV alone cannot justify poisoning healthy shared
              // contexts after D-49/D-50's logical reset. Never replay this
              // reset owner or sample/consume native flags to answer scope.
              const view = new DataView(outBuf.buffer, outBuf.byteOffset, outBuf.byteLength);
              view.setUint32(0, 0, true);
              view.setUint32(4, rendererResetScope(b), true);
              view.setUint32(8, 0x47514c33, true);
              written = 12;
            } else if (isFenceQuery(op)) {
              preparedFence = prepareFenceQuery(b,op,inBuf,outBuf,
                gl => this.gl_muxers.get(gl)?.captureCurrentErrors(),
                () => { if (b.gl) this.glMuxerFor(b.gl).switchTo(b); });
              written = preparedFence.rc;
            } else if (op === QOP_SERVER_WAIT) {
              const view = inBuf.byteLength === 8
                ? new DataView(inBuf.buffer, inBuf.byteOffset, 8) : null;
              // Session 0 names a kernel-exported fence by its export id.
              const exported = view && view.getUint32(0, true) === 0
                ? this.#exportedFences.get(view.getUint32(4, true)) ?? null : undefined;
              const source = view && exported === undefined
                ? this.gl.get(pid, view.getUint32(0, true)) : undefined;
              written = runServerWait(b, source, inBuf, outBuf,
                gl => this.gl_muxers.get(gl)?.captureCurrentErrors(),
                () => { if (b.gl) this.glMuxerFor(b.gl).switchTo(b); }, exported);
            } else if (op === QOP_EXPORT_FENCE) {
              written = runExportFence(b, inBuf, outBuf, this.#sharedGlContext(),
                gl => this.gl_muxers.get(gl)?.captureCurrentErrors(),
                (exportId, lease) => {
                  if (this.#exportedFences.has(exportId)) return false;
                  this.#exportedFences.set(exportId, lease);
                  return true;
                });
            } else if (op === QOP_SURFACE_CAPABILITIES) {
              let canvas = b.canvas;
              if (!canvas && this.#isMasterGlBinding(b)) {
                const crtc = this.kms.masterCrtcForFile(b.displayFileId) ?? this.callbacks.getKmsCrtcIds?.()[0];
                if (crtc !== undefined && crtc !== null) canvas = this.callbacks.getKmsCanvas?.(crtc) ?? null;
              }
              const shared = !b.canvas ? this.#sharedGlContext() : null;
              const gl = b.gl ?? shared ?? surfaceCapabilityRenderer(b,canvas);
              // Capture the outgoing owner's flags without replaying or
              // publishing this not-yet-current configuration session.
              if (gl) this.gl_muxers.get(gl)?.captureCurrentErrors();
              written = querySurfaceCapabilities(gl,inBuf,outBuf);
            } else {
              // A reset context answers nothing; see host_gl_submit.
              if (rendererLost(b)) return RENDERER_LOST;
              // Empty command buffers still need to select their owner.
              this.glMuxerFor(b.gl!).switchTo(b);
              const capture = (gl: WebGL2RenderingContext) => this.gl_muxers.get(gl)?.captureCurrentErrors();
              if (!this.gl.cpuImages.prepare(b, this.bos, capture)) return -5;
              this.gl.cpuImages.begin(b);
              // Publish even when the query threw, but never let that
              // publication's result replace the exception (a NativeGlFault
              // must propagate; see the catch below).
              let failure: { error: unknown } | null = null;
              let reply = -5;
              try {
                if(op===QOP_PROGRAM_CAPTURE && validProgramCaptureRequest(inBuf,outputLength) && inBuf[0]===1) {
                  // Cold acquisition alone reserves execution custody. Other
                  // queries and unused features allocate no capture owner.
                  const execution=this.gl.retainContextExecution(b.pid,b.sessionId,this.glMuxerFor(b.gl!));
                  try {reply=runGlQuery(b,op,inBuf,outBuf,execution??undefined);}
                  finally {execution?.release();}
                } else reply = runGlQuery(b, op, inBuf, outBuf);
              }
              catch (error) { failure = { error }; }
              const published = this.gl.cpuImages.publish(b, this.bos, capture);
              if (failure) throw failure.error;
              if (!published) return -5;
              return reply;
            }
            return written;
            };
            const retainedCleanup = op === QOP_EXPORT_FENCE || op === QOP_RELEASE_FENCE;
            // Destroying/exporting a retained sync remains possible after its
            // guest context resets. These paths do not execute guest GL work.
            written = op === QOP_CONTEXT_RESET_SCOPE || journalRead || errorReceiptRead || retainedCleanup && rendererLost(b) ? queryWork()
              : withNativeBatch(b, `query 0x${op.toString(16)}`, queryWork,
                op !== QOP_GET_ERROR && !retainedCleanup);
          } catch (caught) {
            preparedFence?.candidate?.cancel();
            rethrowNativeGlFault(caught);
            return -5; // EIO: the renderer failed without a reply
          }
          try {
            if (!Number.isSafeInteger(written)) return -5;
            if (written < 0) return written;
            if (written > outputLength) return -5;
            if (written > 0) {
              if (outputDestination === null) return -5;
              try {
                if (written > typedArrayByteLength(outBuf)) return -5;
                this.#writeKernelBytes(
                  outputDestination,
                  subarrayUint8Array(outBuf, 0, written),
                );
              } catch (caught) { rethrowNativeGlFault(caught); return -5; }
            }
            if (preparedFence?.candidate && !preparedFence.candidate.publish()) return -5;
            return written;
          } finally { preparedFence?.candidate?.cancel(); }
          } finally { operation.finish(); }
        },
        // DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE: upload a CPU-tier bo's
        // pixels (canonical storage: the DRI registry SAB) into a
        // WebGLTexture in `pid`'s context. Returns the stable guest-
        // visible texture id, or negative errno — the kernel surfaces
        // any failure as EIO and callers degrade to their CPU path.
        host_gl_import_image: (pid: number, ctxId: number, boId: number,
          width: number, height: number, format: number, pitch: number, offset: number): number => {
          try {
          const b = this.gl.getContext(pid, ctxId >>> 0);
          if (!b?.gl || !this.prepareForeignRetirements(b)) return -5;
          const layout = {width: width >>> 0, height: height >>> 0, format: format >>> 0,
            pitch: pitch >>> 0, offset: offset >>> 0};
          this.glMuxerFor(b.gl).switchTo(b);
          const mirror = this.gl.cpuImages.acquire(b, boId >>> 0, this.bos, layout);
          if (!mirror || !this.gl.cpuImages.prepare(b, this.bos,
            gl => this.gl_muxers.get(gl)?.captureCurrentErrors())) return -5;
          return registerImageSource(b, boId >>> 0, mirror.tex, mirror.w, mirror.h, cpuImageKey(layout),
            gpuSourceStorage(mirror.storage));
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
        },
        // DRM_IOCTL_WPK_IMPORT_PLANAR_IMAGE: a YUV dma-buf image. `record`
        // is the kernel's 72-byte WpkDrmImportPlanarImage copy with the
        // planes' bo ids; the kernel has checked each plane against its
        // object: CPU-tier bytes, or GPU-tier storage of the plane's format.
        // The image is converted to RGBA (cpu-image-storage.ts, on the GPU
        // for GPU-tier planes) whenever a plane is written; the reply is the
        // share group's source token, sampled through external textures.
        host_gl_import_planar_image: (pid: number, ctxId: number, recordPtr: KernelPointer,
          recordLen: KernelPointer): number => {
          try {
            const b = this.gl.getContext(pid, ctxId >>> 0);
            if (!b?.gl || !this.prepareForeignRetirements(b)) return -5;
            if (this.#checkedKernelIndex(recordLen, "planar image length") !== PLANAR_IMAGE_RECORD_BYTES) return -22;
            const record = new DataView(this.#readKernelBytes(recordPtr, PLANAR_IMAGE_RECORD_BYTES).buffer);
            const layout = planarImageRecord(record);
            if (!layout) return -22;
            this.glMuxerFor(b.gl).switchTo(b);
            const image = this.gl.cpuImages.acquirePlanar(b, this.bos, layout);
            if (!image || !this.gl.cpuImages.prepare(b, this.bos,
              gl => this.gl_muxers.get(gl)?.captureCurrentErrors())) return -5;
            return registerImageSource(b, layout.planes[0].bo, image.tex, image.w, image.h, planarImageKey(layout),
              {...gpuSourceStorage(image.storage), bos: [...new Set(layout.planes.map(plane => plane.bo))]});
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
        },
        // DRM_IOCTL_WPK_EXPORT_IMAGE: publish one texture image or
        // renderbuffer of context `ctxId` as GPU-tier bo `boId`. `attrs` is
        // the kernel's 48-byte WpkDrmExportImage copy; the reply writes the
        // image extent, its sized GL internal format, the share group's source
        // token and the object's sibling revision. Negative errno otherwise.
        host_gl_export_image: (pid: number, ctxId: number, boId: number,
          attrsPtr: KernelPointer, attrsLen: KernelPointer): number => {
          try {
            ctxId >>>= 0;
            const b = this.gl.getContext(pid, ctxId);
            if (!b?.gl || b.contextId !== ctxId || !this.prepareForeignRetirements(b)) return -5;
            if (this.#checkedKernelIndex(attrsLen, "image export length") !== GL_IMAGE_EXPORT_BYTES) return -22;
            const destination = this.#rustLentKernelDestination(attrsPtr, GL_IMAGE_EXPORT_BYTES, "image export reply");
            const bytes = this.#readKernelBytes(attrsPtr, GL_IMAGE_EXPORT_BYTES);
            const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
            this.glMuxerFor(b.gl).switchTo(b);
            const result = exportImageStorage(b, boId >>> 0, view.getUint32(4, true),
              view.getUint32(8, true), view.getUint32(12, true));
            if (typeof result === "number") {
              this.gl_muxers.get(b.gl)?.invalidateCurrent();
              return result;
            }
            this.gl.publishExportedImage(result.record);
            const reply = new Uint8Array(GL_IMAGE_EXPORT_BYTES);
            reply.set(bytes);
            const out = new DataView(reply.buffer);
            out.setUint32(20, result.record.width, true);
            out.setUint32(24, result.record.height, true);
            out.setUint32(28, result.internalFormat, true);
            out.setUint32(32, result.token, true);
            out.setUint32(36, result.revision, true);
            this.#writeKernelBytes(destination, reply);
            return 0;
          } catch (caught) { rethrowNativeGlFault(caught); return -5; }
        },
        host_gl_bind_foreign_texture: (
          pid: number, ctxId: number, boId: number, glTarget: number,
        ): number => {
          ctxId >>>= 0;
          const b = this.gl.getContext(pid, ctxId);
          if (!b || !b.gl || b.contextId !== ctxId) return -5;  // EIO
          if (!this.prepareForeignRetirements(b)) return -5;
          if (glTarget !== 0x0de1 && glTarget !== WPK_IMAGE_SOURCE_TARGET) return -22;                  // EINVAL: TEXTURE_2D only
          // Canonical GPU pixels stay private. Public names own logical
          // views, preserving independent parameters and respecification.
          // The caller must share the native context; otherwise EIO.
          const gpu = this.gl.gpuBo(boId);
          if (gpu) {
            if (b.gl !== gpu.gl) return -5;                     // EIO
            if(glTarget===WPK_IMAGE_SOURCE_TARGET)return registerImageSource(b,boId,gpu.tex,gpu.w,gpu.h,undefined,gpuSourceStorage(gpu.storage));
            this.glMuxerFor(b.gl).switchTo(b);
            const name = bindGpuForeignTexture(b, boId, gpu);
            if (name <= 0) this.gl_muxers.get(b.gl)?.invalidateCurrent();
            return name;
          }
          // An exported GLES image is GPU storage too; it is only ever an
          // image source, never a raw foreign texture.
          const exported = this.gl.exportedImage(boId);
          if (exported) {
            if (glTarget !== WPK_IMAGE_SOURCE_TARGET) return -22;
            if (b.gl !== exported.gl) return -5;
            return registerExportedSource(b, exported);
          }
          if (glTarget === WPK_IMAGE_SOURCE_TARGET) return -22;
          const dims = this.bos.dims(boId);
          const bytes = this.bos.readPixelView(boId);
          if (!dims || !bytes) return -2;                       // ENOENT
          // Publish all writers at this submission boundary. Allocation
          // identity does not tell us which process wrote the pixels.
          this.bos.syncToSab(boId);
          this.glMuxerFor(b.gl).switchTo(b);
          const name = bindForeignTexture(b, boId, bytes, dims);
          if (name <= 0) this.gl_muxers.get(b.gl)?.invalidateCurrent();
          return name;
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
          } catch (caught) { rethrowNativeGlFault(caught);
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
          } catch (caught) { rethrowNativeGlFault(caught);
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
            rethrowNativeGlFault(caught);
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
          } catch (caught) { rethrowNativeGlFault(caught);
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
          } catch (caught) { rethrowNativeGlFault(caught); return -14; }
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
          } catch (caught) { rethrowNativeGlFault(caught);
            return -14;
          }
        },
        host_kms_mode_info: (
          connector_id: number,
          out_ptr: KernelPointer,
        ): void => {
          const destination = this.#rustLentKernelDestination(
            out_ptr,
            STRUCT_SIZE_WPK_DRM_MODE_MODEINFO,
            "host_kms_mode_info destination",
          );
          const bytes = buildVirtualConnectorMode(
            connector_id,
            this.callbacks.getKmsDisplaySize?.(),
          );
          this.#writeKernelBytes(destination, bytes);
        },
        host_kms_connector_mm: (
          _connector_id: number,
          out_ptr: KernelPointer,
        ): void => {
          const destination = this.#rustLentKernelDestination(
            out_ptr,
            8,
            "host_kms_connector_mm destination",
          );
          const display = this.callbacks.getKmsDisplaySize?.();
          const bytes = new Uint8Array(8);
          const view = new DataView(bytes.buffer);
          view.setUint32(0, display?.mmWidth ?? 0, true);
          view.setUint32(4, display?.mmHeight ?? 0, true);
          this.#writeKernelBytes(destination, bytes);
        },
        host_kms_addfb: (
          _pid: number,
          fb_id: number,
          bo_id: number,
          width: number,
          height: number,
          pixel_format: number,
          pitch: number,
          offset: number,
        ): number => {
          this.kms.addFb({ fb_id, bo_id, width, height, pixel_format, pitch, offset: offset >>> 0 });
          return 0;
        },
        host_kms_rmfb: (pid: number, fb_id: number): number => {
          // No step list here: RMFB can follow every client buffer swap.
          try { this.kms.rmFb(fb_id); }
          catch (error) { this.driCleanupFailed(error, pid, "kms_rmfb", `framebuffer ${fb_id}`); }
          return DRI_CLEANUP_COMPLETE;
        },
        host_kms_set_gamma: (crtc_id: number, lut_ptr: KernelPointer, entries: number): void => {
          // The LUT the CRTC's output passes through (GAMMA_LUT): `entries`
          // red, then green, then blue 16-bit values, or none at all.
          if (entries === 0) {
            this.kms.setGamma(crtc_id, null);
            return;
          }
          if (entries !== 256) throw new Error(`Invalid KMS gamma LUT size ${entries}`);
          const bytes = this.#readKernelBytes(lut_ptr, entries * 6);
          const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
          const lut = new Uint16Array(entries * 3);
          for (let i = 0; i < lut.length; i++) lut[i] = view.getUint16(i * 2, true);
          this.kms.setGamma(crtc_id, lut);
        },
        host_kms_set_fb: (
          pid: number,
          crtc_id: number,
          fb_id: number,
          x: number,
          y: number,
          width: number,
          height: number,
        ): void => {
          // The kernel passes the CRTC's mode-sized viewport at its panning
          // offset; every presenter shows exactly that framebuffer region.
          this.kms.setFb(crtc_id, fb_id, { x: x >>> 0, y: y >>> 0, width: width >>> 0, height: height >>> 0 });
          this.kms.notePresenter(pid);
          this.callbacks.onKmsScanoutActive?.();
          // SDL2's KMSDRM backend creates its GL context before the first
          // drmModeSetCrtc (deferred to the first SwapWindow). The
          // create-context attach normally already ran via the master +
          // registered-canvas fallback, but complete it here too in case
          // the canvas was registered late, and — whether or not the
          // context was already built — size the drawing buffer to the
          // freshly-bound FB so glViewport(fb.w, fb.h) isn't clipped.
          const bindings = this.gl.list().filter(b => b.pid === pid);
          for (const binding of bindings) this.tryAttachKmsGlCanvas(binding);
          const b = bindings.find(b => b.claimedKmsCrtc === crtc_id && b.gl);
          const fb = this.kms.currentFb(crtc_id);
          if (fb) this.callbacks.onKmsScanoutFb?.(crtc_id, fb.width, fb.height);
          if (
            b?.canvas && fb &&
            (b.canvas.width !== fb.width || b.canvas.height !== fb.height)
          ) {
            b.canvas.width = fb.width;
            b.canvas.height = fb.height;
          }
          // A GPU-tier buffer has no CPU bytes for the vblank pump to show.
          // The GL session that claimed this CRTC's canvas rendered it on
          // the same context, so the flip presents it from there.
          const gpu = fb ? this.gl.gpuBo(fb.bo_id) : undefined;
          if (
            fb && gpu && b?.gl && gpu.gl === b.gl &&
            b.claimedKmsCrtc === crtc_id && !b.gl.isContextLost()
          ) {
            if (!this.kms.gamma(crtc_id) && !scanoutNeedsReduction(gpu)) {
              this.#releaseColorStage(crtc_id);
              // WHY: immediate flips and vblank must expose the same opaque
              // primary plane. Copying BO alpha directly reveals the page
              // between pumps; the checked helper changes only canvas alpha
              // and restores native state without consuming the owner's errors.
              this.withRestoredGraphicsState(gpu.gl, () => {
                if (!drawGpuScanout(gpu, fb.width, fb.height, fb.x, fb.y))
                  throw new Error("GPU scanout blit failed");
              });
            } else {
              try {
                this.#presentThroughStage(crtc_id, b.gl, gpu.fbo, fb.x, fb.y, fb.width, fb.height, true, true,
                  gpu.internalFormat);
              } catch (caught) { rethrowNativeGlFault(caught);
                // The vblank pump presents this framebuffer again on its next
                // tick, through the same color stage, and reports a failure.
              }
            }
          }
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

  #bindDeferredTransferSize(): void {
    const address = this.#instance?.exports.kernel_rootfs_deferred_transfer_size_address;
    if (typeof address !== "function") return;
    const pointer = this.toKernelPtr(address());
    if (pointer === 0 || pointer === 0n) {
      throw new Error("Kernel returned a null deferred transfer descriptor");
    }
    this.#readKernelBytes(pointer, 8);
    this.#deferredTransferSizeAddress = pointer;
  }

  /**
   * Serve positioned bytes using the URI and resource length recorded in the
   * filesystem. The provider decides whether it can serve that URI and uses
   * the length to bound its storage. Stage provider output outside Rust-owned
   * memory and copy the result after validating the count. An absent provider
   * reports ENOSYS.
   */
  #hostFetchDeferred(
    uri: string,
    offset: bigint,
    destination: RustLentKernelDestination,
  ): number {
    const provider = this.#rootfsDeferredProvider;
    if (provider === undefined) {
      return -38; // ENOSYS
    }
    const sizeAddress = this.#deferredTransferSizeAddress;
    if (sizeAddress === undefined) return -38; // ENOSYS
    const sizeBytes = this.#readKernelBytes(sizeAddress, 8);
    const sizeView = new IntrinsicDataView(typedArrayBuffer(sizeBytes));
    const low = dataViewGetUint32(sizeView, 0, true);
    const high = dataViewGetUint32(sizeView, 4, true);
    // MAX marks the idle descriptor. Snapshot it before entering the provider.
    if (low === 0xffff_ffff && high === 0xffff_ffff) return -5; // EIO
    const size = high * 2 ** 32 + low;
    if (!intrinsicNumberIsSafeInteger(size)) return -75; // EOVERFLOW
    const destinationCapacity = destination.capacity;
    let staged: Uint8Array;
    try {
      staged = new IntrinsicUint8Array(destinationCapacity);
    } catch {
      return -12; // ENOMEM
    }
    let result: number;
    try {
      result = provider(uri, offset, staged, size);
    } catch {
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
          subarrayUint8Array(staged, 0, result),
        );
      } catch {
        return -14; // EFAULT
      }
    }
    return result;
  }

  /**
   * host_image_read(buf_ptr, buf_len, offset) -> i32
   *
   * Serve raw bytes of the VFS image this kernel booted from. The kernel parses
   * that image itself, so the host resolves no names and carries no id: there is
   * one image, and this is a positioned window onto it. Bytes are staged outside
   * kernel memory and published once (never lend a live view of Rust-owned
   * memory to the provider), mirroring `#hostFetchDeferred`. Reports ENOSYS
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
   * WasmStat layout (repr(C), 88 bytes total):
   *   0:  st_dev        u64
   *   8:  st_ino        u64
   *   16: st_mode       u32
   *   20: st_nlink      u32
   *   24: st_uid        u32
   *   28: st_gid        u32
   *   32: st_size       u64
   *   40: st_atime_sec  u64
   *   48: st_atime_nsec u32
   *   52: (pad)         u32
   *   56: st_mtime_sec  u64
   *   64: st_mtime_nsec u32
   *   68: (pad)         u32
   *   72: st_ctime_sec  u64
   *   80: st_ctime_nsec u32
   *   84: _pad          u32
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

    dataViewSetBigUint64(dv, 0, exactU64(stat.dev, "st_dev"), true);
    dataViewSetBigUint64(dv, 8, exactU64(stat.ino, "st_ino"), true);
    dataViewSetUint32(dv, 16, stat.mode, true);
    dataViewSetUint32(dv, 20, stat.nlink, true);
    dataViewSetUint32(dv, 24, stat.uid, true);
    dataViewSetUint32(dv, 28, stat.gid, true);
    dataViewSetBigUint64(dv, 32, BigInt(stat.size), true);

    // Convert millisecond timestamps to seconds + nanoseconds.
    const atimeSec = Math.floor(stat.atimeMs / 1000);
    const atimeNsec = Math.floor((stat.atimeMs % 1000) * 1_000_000);
    dataViewSetBigUint64(dv, 40, BigInt(atimeSec), true);
    dataViewSetUint32(dv, 48, atimeNsec, true);

    const mtimeSec = Math.floor(stat.mtimeMs / 1000);
    const mtimeNsec = Math.floor((stat.mtimeMs % 1000) * 1_000_000);
    dataViewSetBigUint64(dv, 56, BigInt(mtimeSec), true);
    dataViewSetUint32(dv, 64, mtimeNsec, true);

    const ctimeSec = Math.floor(stat.ctimeMs / 1000);
    const ctimeNsec = Math.floor((stat.ctimeMs % 1000) * 1_000_000);
    dataViewSetBigUint64(dv, 72, BigInt(ctimeSec), true);
    dataViewSetUint32(dv, 80, ctimeNsec, true);
    // _pad at offset 84 already zeroed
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
    _flags: number,
  ): number {
    try {
      this.io.utimensatAt(
        Number(dir),
        this.#readComponentFromMemory(namePtr, nameLen),
        Number(atimeSec),
        Number(atimeNsec),
        Number(mtimeSec),
        Number(mtimeNsec),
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

  #hostSetAlarm(seconds: number): number {
    if (this.callbacks.onAlarm) {
      return this.callbacks.onAlarm(seconds);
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
