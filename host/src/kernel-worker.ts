import { bytesToHex } from "@noble/hashes/utils.js";
import { copyProcessMetadataEntry, processMetadataBytes, type ProcessMetadataEntry } from "./process-metadata-entry";
import type { ProgramBytes } from "./program-bytes";
import { GROUPED_WORKER_EXTENSIONS } from "./program-extensions";
import { compileSyscallSubmitModules, type SyscallSubmitModules } from "./syscall-submit";
import { ForkResumeModuleCache, type ForkResumeModuleEntry } from "./fork-on-demand-resume";
import {
  FORK_RESUME_RESPONSE_BYTES,
  ForkResumeServiceHost,
  type ForkResumeConnectMessage,
} from "./fork-resume-service";
import { CERT_BYTES, importsStatCache, StatLeasePublisher, type StatLeaseBinding } from "./stat-lease";
import type { ImportSignature } from "./direct/wasm-import-signatures";
import { RECORD_COMPLETION_EXIT } from "./generated/abi";
import { encodeMemoryGroupCreate, encodeMemoryGroupName, type MemoryGroupAttributes } from './memory-group-launch';
import { sharedMemoryProgramPath, MemoryGroupSourceDigests } from './shared-memory-program';
import type { HostDiagnostic } from "./host-diagnostic.js";
import { readRecordFields } from "./kernel-record";
import { decodeThreadLaunch, type KernelThreadLaunch, type KernelThreadSlot } from './thread-slots';
import { decodeProcessLayout, type ProcessLayout, type ProcessMemoryLimits } from './process-layout';
import { retryKernelEntryResult } from './kernel-entry-retry';
import { GroupProcessAddressSpace, ProcessAddressFault, type NativeI32Observation } from "./process-address-space";
import { captureProcessRead, processDataView, readProcessBytes, writeProcessBytes,
  fillProcessBytes, checkProcessWriteRange, prepareProcessNativeObservationI32, type CapturedProcessRead,
  type ProcessMemorySource } from "./process-memory-views";
import {
  decodeMemoryGroupReceipt, decodeMemoryGroupSnapshot, memoryGroupU32,
  MemoryGroupProtocolFault, type MemoryGroupSnapshot, type MemoryGroupTaskReceipt,
} from "./memory-group-protocol";
import { MEMORY_GROUP_PROTOCOL, PROGRAM_CONTROL } from "./generated/abi";
import {
  hostProcessFailureCode,
  type HostProcessFailureCause,
  type WasmIndirectCallTrap,
} from "./trap-signals";
import { validateMemoryGroupLedgerUsage, type MemoryGroupLedgerUsage } from './memory-group-usage';
import { GroupMemoryTransport, GroupMemoryStorageRefusal, type GroupReplicaLaunch,
  type PreparedGroupReplica, type GroupOperationEffect, type GroupCompletionEffect } from "./group-memory-transport";
import { decodeReservedPlace, GroupPlace, type OpenGroupPlace, type PlacedProgram } from "./group-place";
import { hostFilePositionToSafeNumber } from "./file-offset";
import { assertVfsWatchPrefix, MAX_VFS_WATCH_PREFIXES } from "./vfs/vfs";
import type { VfsChangeEvent } from "./vfs/types";
/**
 * CentralizedKernelWorker — Manages a single kernel Wasm instance that
 * services syscalls from multiple process workers via channel IPC.
 *
 * Architecture:
 *   - One kernel Wasm instance with its own Memory
 *   - Multiple process workers, each with their own shared Memory
 *   - Each thread (including main thread) in each process has a channel
 *     region in the process's Memory
 *   - JS event loop polls channels via Atomics.waitAsync
 *   - On syscall: copy args from process Memory → kernel scratch,
 *     call kernel_handle_channel, copy result back, notify process
 *
 * Channel layout in process Memory (matches wasm_posix_shared::channel):
 *   Offset  Size  Field
 *   0       4B    status (IDLE=0, PENDING=1, COMPLETE=2, ERROR=3)
 *   4       4B    syscall number
 *   8       48B   arguments (6 x i64)
 *   56      8B    return value (i64)
 *   64      4B    errno
 *   68      4B    request flags
 *   72      64KB  data transfer buffer
 *
 * The generated `CH_*` constants below are authoritative; this summary is
 * explanatory only and generated-file drift tests cover the live values.
 */
import { ABI_VERSION, ERRNO, KGPU_OUTBOX_CAPACITY } from "./generated/abi";
import type { KgpuReadback } from "./kgpu/protocol";
import { KgpuHost, type GpuDeviceState, type KgpuFrameStats, type KgpuHostStatus } from "./kgpu/kgpu-host";
import { isProcessMemoryCreatorAdmissionClosed } from "./process-memory-creator-gate";
import { selectRootfsHostMetadataBytes, selectRootfsIoBytes, selectRootfsMetadataBytes, selectVfsFileReadBytes } from "./runtime-memory-profile";
import { StorageMemoryBudget, type StorageMetadataMap } from "./vfs/storage-memory-budget";
import { isImageIntegrity, sha256Words, type ImageIntegrity } from "./vfs/image-integrity";
import { NoValidOverlayGenerationError, OlderComputerError, type SavedComputerOptions, UnconfirmedDiskError, UnfinishedDiskError } from "./vfs/saved-computer";
import { type DiskDirectory, DiskFiles } from "./vfs/disk-files";
import { decodeInspectionDirectory, decodeInspectionStat, decodeInspectionResourceLimits } from "./vfs/rootfs-inspection";
import {
  materializeTemporaryImage, memoryImageStorage, reportImageHashing, reportImageWrites,
  type StagedRootfsImageStorage, type StagedRootfsImageProgress, type TemporaryImageStorage,
} from "./vfs/staged-rootfs-image";
import type { VfsDirEntrySnapshot, VfsPathStat } from "./vfs/vfs";
import { assertVfsFileRange } from "./vfs/file-range";
import { FileReadBuffer, FileReadBufferError } from "./vfs/file-read-buffer";

import { LongTimeouts, MAX_ENGINE_TIMER_DELAY_MS } from "./long-timeout";
import {
  getWasmPosixKernelRuntimeAccess,
  storageErrno,
  WasmPosixKernel,
  type KernelPointer,
  type KmsDisplayGrid,
  type KmsDisplayReportResult,
  type KmsDisplaySize,
} from "./kernel";
import { resolveIoctlContract } from "./ioctl-contract";
import {
  createKernelEntryScopedInstance,
  hasValidatedKernelEntryExport,
  isKernelExportFailure,
  KernelEntryGate,
  KernelReentrantEntryError,
  type KernelEntryEffectRegistrar,
  type KernelVoidIngressScope,
  validateKernelEntryGateOwnership,
} from "./kernel-entry-gate";
import {
  allocateKernelScratchRegion,
  checkedKernelExportPointer,
  checkedMemoryRange,
  checkedWasmAddressRange,
  checkedWasmPointer,
  plainUint8Array,
  KernelScratchError,
  reserveKernelScratchRegion,
  validateKernelScratchRegionOwnership,
  type KernelScratchExportName,
  type KernelScratchExportPointer,
  type KernelScratchLease,
  type KernelScratchRegion,
} from "./kernel-scratch";
import {
  canonicalGuestUnsignedScalar,
  CHANNEL_SCALAR_SLOT_CONTRACTS,
  channelDiagnosticArguments,
  channelResultKind,
  normalizeChannelScalarArguments,
  DIRECT_READINESS_ADDRESS_SLOTS,
  type ChannelScalarValue,
} from "./channel-scalar-contract";
import {
  reapHostOwnedExitedProcess as reapHostOwnedExitedProcessFromKernel,
  reapOwnedJobExitedProcesses as reapOwnedJobExitedProcessesFromKernel,
  type HostOwnedProcessReapResult,
} from "./host-owned-process-reap";
import {
  awaitContent,
  copyPreparedExecTarget,
  prepareProgram,
  type PreparedProgram,
  prepareSdkGroupImage,
  PreparedExecTargetError,
  type PreparedExecKernel,
  type ExecRequestArguments,
} from "./exec-target";
import { decodeProgramRecords, type ProgramRecord } from "./program-records";
import {
  type ResolutionKernel,
  type RootfsResolution,
} from "./vfs/deferred-fetch";
import type { ResolvedStore } from "./vfs/resolved-store";
import {
  decodeNotifications,
  encodeEntryRecord,
  EXCHANGE_ID_BYTES,
  ExchangeSourceCache,
  runExchangeRequest,
  type ExchangeActivation,
  type ExchangeConsumerState,
  type ExchangeEntryRecord,
  type ExchangeNotification,
  type ExchangeRangeRequester,
  type ExchangeWorkerRequest,
} from "./exchange-host";
import { type KernelExecContentIdentity, WasmModuleCache } from "./wasm-module-cache";
import { RetirementChecksService } from "./retirement-checks-service";
import { SharedLibraries } from "./shared-libraries";
import { readRootfsFileWithRetry } from "./process-lifecycle";
import {
  BoundedHttpResponseChunks,
  buildRawHttpRequest,
  parseRawHttpResponse,
  type HttpRequest,
  type HttpResponse,
  type SendHttpRequestOptions,
} from "./networking/in-kernel-http";
import { HttpRequestAdmission } from "./networking/http-request-admission";
import { WaitAsyncDeliveryBound } from "./wait-async-delivery-bound";
import { workerEventLoopTurns } from "./worker-event-loop-turns";
import {
  ABI_KERNEL_EXPORT,
  ABI_SYSCALL_NAMES,
  SYSCALL_TRACE_ARGS_OFFSET,
  SYSCALL_TRACE_HEADER_BYTES,
  SYSCALL_TRACE_NR_OFFSET,
  SYSCALL_TRACE_PID_OFFSET,
  SYSCALL_TRACE_TEXT_LEN_OFFSET,
  SYSCALL_TRACE_T_NS_OFFSET,
  ABI_SYSCALLS,
  ENTROPY_READ_PENDING,
  IMAGE_REQUEST_EXEC_RETIRED,
  AT_FLAGS,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_TEARDOWN,
  CH_ARG_SIZE,
  CH_ARGS,
  CH_ARGS_COUNT,
  CH_DATA,
  CH_DATA_SIZE,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY,
  CH_RETURN,
  CH_SIG_AREA_SIZE,
  CH_SIG_BASE,
  CH_SIG_FLAGS,
  CH_SIG_HANDLER,
  CH_SIG_SI_CODE,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  RETIREMENT_IMAGE_REPLACED,
  RETIREMENT_PROCESS_ENDED,
  RETIREMENT_REASON_OFFSET,
  RETIREMENT_WORD_OFFSET,
  CHANNEL_REQUEST_FLAG_CANCELLATION_POINT,
  CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED,
  CHANNEL_REQUEST_FLAGS_KNOWN_MASK,
  FILE_MODES,
  CHANNEL_REQUEST_FLAG_OPAQUE_RECORD,
  HOST_INTERCEPTED_SYSCALLS,
  HOST_RAW_SYSCALLS,
  POLL_EVENTS,
  KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES,
  KERNEL_SCRATCH_SOCKADDR_STORAGE_BYTES,
  KERNEL_SCRATCH_SOCKET_OPTION_INPUT_MAX_BYTES,
  KERNEL_SCRATCH_SOCKET_OPTION_MAX_BYTES,
  KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES,
  SOCKET_MSG_TRUNC,
  PROCESS_STATE_EXITED,
  PROCESS_STATE_RUNNING,
  PROCESS_STATE_STOPPED,
  POSIX_ARG_MAX_BYTES,
  POSIX_NAME_MAX_BYTES,
  XATTR_SIZE_MAX_BYTES,
  POSIX_NGROUPS_MAX,
  POSIX_PATH_MAX_BYTES,
  PROCESS_FORK_MODE_FORK,
  PROCESS_FORK_MODE_VFORK,
  MAX_REPORTABLE_TRANSFER_BYTES,
  MAX_TRANSFER_ALLOCATION_BYTES,
  PROCESS_METADATA_ENTRY_MAX_BYTES,
  PROCESS_METADATA_KIND_ARGV,
  PROCESS_METADATA_KIND_ENVIRONMENT,
  PROCESS_METADATA_KIND_EXEC_NAME,
  PROCESS_METADATA_KIND_EXEC_REFUSAL,
  PROCESS_LAYOUT_RECORD_BYTES,
  PROCESS_MEMORY_DEFAULT_MAX_PAGES,
  PROCESS_MEMORY_DEFAULT_THREAD_SLOTS,
  FORK_LAUNCH_RECORD_BYTES,
  THREAD_SLOT_LAUNCH_RECORD_BYTES,
  DISK_DONE_INSTALL_FAILED,
  DISK_DONE_OLDER_FORMAT,
  DISK_DONE_MOUNTED,
  DISK_DONE_MOUNT_FAILED,
  DISK_DONE_NO_GENERATION,
  DISK_DONE_STOPPED,
  DISK_DONE_UNCONFIRMED,
  DISK_DONE_UNFINISHED,
  DISK_OPEN_HAS_BASE,
  DISK_OPEN_INSTALL,
  DISK_OPEN_NOSUID,
  DISK_OPEN_REQUIRE_EXISTING,
  DISK_OPEN_WITHOUT_IMAGE,
  PROCESS_STARTUP_MAX_ARGV_COUNT,
  PROCESS_STARTUP_MAX_ENVP_COUNT,
  PROCESS_SNAPSHOT_CMDLINE_LEN_OFFSET,
  PROCESS_SNAPSHOT_COMM_LEN_OFFSET,
  PROCESS_SNAPSHOT_COUNT_BYTES,
  PROCESS_SNAPSHOT_COUNT_OFFSET,
  PROCESS_SNAPSHOT_GID_OFFSET,
  PROCESS_SNAPSHOT_HEADER_BYTES,
  PROCESS_SNAPSHOT_PID_OFFSET,
  PROCESS_SNAPSHOT_PPID_OFFSET,
  PROCESS_SNAPSHOT_RECORDS_OFFSET,
  PROCESS_SNAPSHOT_STATE_OFFSET,
  PROCESS_SNAPSHOT_UID_OFFSET,
  PROCESS_SNAPSHOT_VSIZE_OFFSET,
  type ProcessForkMode,
  PRCTL_NAME_BYTES,
  PR_GET_NAME,
  PR_SET_NAME,
  SCHED_AFFINITY_MASK_SIZE,
  SELECT_FD_SET_BYTES,
  SELECT_MAX_NFDS,
  SELECT_RETRY_BITMAP_BUDGET_BYTES,
  SIGNAL_ACTION_RESTART,
  SIGNAL_MASK_BYTES,
  STRUCT_SIZE_WASM_POLL_FD,
  STRUCT_SIZE_WASM_STAT,
  SYSCALL_ARGS,
  kernelRetryResultIsFinal,
  WASM_POLL_FD_EVENTS_OFFSET,
  WASM_POLL_FD_FD_OFFSET,
  WAKEUP_EVENT_FIELDS,
  WAKEUP_EVENT_RECORD_BYTES,
  WAKEUP_EVENT_RESERVED_INDICES,
  WAKEUP_EVENT_TYPES,
  WAKEUP_SETTLED_NOT_SHARED,
  WAKEUP_SETTLED_STOPPED,
  KERNEL_FINAL_EAGAIN_ERRNO,
  KERNEL_WAIT_PARKED_ERRNO,
  DEVICE_NOTICE_WIRE,
  KGPU_EXTENT_SIZE,
  KGPU_HOST_CONTRACT,
  KGPU_RECORD_FIELDS,
  WAIT_COMPLETION_FIELDS,
  WAIT_COMPLETION_FLAGS,
  WAIT_COMPLETION_RECORD_BYTES,
  type SyscallArgDesc,
  KANDELO_CLIPBOARD_MAX_TEXT_BYTES,
  RECORD_HEADER_BYTES,
  RECORD_INLINE_BUDGET,
  RECORD_LEN_OFFSET,
} from "./generated/abi";
import {
  clipboardAckFailure,
  clipboardOfferFailure,
  type ClipboardOfferResult,
  type GuestClipboardResult,
} from "./clipboard";
import {
  readKernelEmbeddedModuleBytes,
  validateKernelHostAdapterManifest,
} from "./host-adapter-manifest";
import {
  ABI_CONTRACT_SECTION,
  DEFAULT_KERNEL_MAX_PAGES,
  detectPtrWidth,
  inspectWasmArtifactPolicy,
  readWasmCustomSectionPayload,
  WASM_PAGE_SIZE,
  type WasmArtifactPolicyInspection,
} from "./constants";
import {
  growMemoryToCover,
} from "./process-memory";
import { EXEC_RETIRE_SIGNAL_CODE, EXIT_RETIRE_SIGNAL_CODE, type ForkResumeModuleMessage } from "./worker-protocol";
import {
  PCM_CONTROL,
  PCM_CONTROL_BYTES,
  PcmTransportMode,
  pcmControlWords,
  readEffectiveConsumerPosition,
  readProducerPosition,
  validatePcmTransport,
  type PcmStreamState,
  type PcmTransportDescriptor,
} from "./audio/pcm-transport";

import type { KernelConfig, NetworkAddress, PlatformIO, TcpConnectionPeer, UdpDatagram } from "./types";
import type { RealtimeClockBinding } from "./vfs/time";

const KERNEL_ENTRY_I32_BYTES = 4;

function kernelEntryEffectFailure(
  message: string,
  cause: unknown,
): Error {
  const error = new Error(message);
  Object.defineProperty(error, "cause", {
    configurable: true,
    enumerable: false,
    writable: true,
    value: cause,
  });
  return error;
}

function concatChunksLocal(chunks: Uint8Array[]): Uint8Array {
  if (chunks.length === 0) return new Uint8Array(0);
  if (chunks.length === 1) return chunks[0]!;
  const total = chunks.reduce((s, c) => s + c.length, 0);
  const out = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    out.set(c, off);
    off += c.length;
  }
  return out;
}

/** @internal Exact process-generation guard for async worker-entry continuations. */
export function isCurrentProcessGeneration<T extends { memory: WebAssembly.Memory }>(
  registry: ReadonlyMap<number, T>,
  pid: number,
  expected: T,
  memory: WebAssembly.Memory,
  execHandoffActive: boolean = false,
): boolean {
  return !execHandoffActive
    && registry.get(pid) === expected
    && expected.memory === memory;
}

/** Channel status values */
const CH_PENDING = CHANNEL_STATUS_PENDING;
/** How long the kernel gets to take a group's program out of its memory while
 * something still uses it. A place is worth a wait: nobody else gets it. */
const GROUP_PLACE_PATIENCE_MS = 5000;
const CH_IDLE = CHANNEL_STATUS_IDLE;
const CH_COMPLETE = CHANNEL_STATUS_COMPLETE;

/** SIGEV_NONE crosses the host timer boundary as signal number zero. */
export function shouldDeliverPosixTimerSignal(signo: number): boolean {
  return Number.isInteger(signo) && signo > 0 && signo <= 64;
}

/** Errno values */
const E2BIG = 7;
const ESRCH = 3;
const EAGAIN = 11;
const EPIPE = 32;
const ECONNRESET = 104;
const EADDRNOTAVAIL = 99;
const ENETUNREACH = 101;
const EFAULT = 14;
const EIO = 5;
const EINVAL = 22;
const EMSGSIZE = 90;
const EOVERFLOW = 75;
const ENOMEM = 12;
const ERANGE = 34;
const ENAMETOOLONG = 36;
const ENOENT = 2;
const ENOSYS = 38;
const ENOTSUP = 95;
const EHOSTUNREACH = 113;
const EALREADY = 114;
const EINPROGRESS = 115;
const EINTR_ERRNO = 4;
const MAX_KERNEL_TASK_ID = 0x7fff_ffff;

class KernelTaskBindingError extends Error {
  constructor(
    readonly pid: number,
    readonly tid: number | undefined,
    readonly errno: number,
    detail?: string,
  ) {
    super(detail ?? `Kernel rejected tid ${tid} for process ${pid}: errno ${errno}`);
    this.name = "KernelTaskBindingError";
  }
}

/**
 * A JavaScript exception escaped while Rust held the global transfer
 * reservation in Executing state.
 *
 * This error must escape the syscall entry point. Rust deliberately retains
 * ownership of the Vec, but a trap prevents its Executing state and active
 * borrow from reaching the normal Ready transition. Neither cancellation nor
 * process-local teardown can prove that the kernel-wide token is reusable.
 */
class KernelTransferExecuteTrapError extends Error {
  constructor(message: string, readonly trappedCause?: unknown) {
    // Keep the native cause chain as well as the stable named field. Node and
    // browser consoles then expose the actual missing export/Wasm trap in the
    // normal fatal diagnostic instead of printing only this ownership wrapper.
    super(message, { cause: trappedCause });
    this.name = "KernelTransferExecuteTrapError";
  }
}

/**
 * Rust returned from the process-exit commit boundary without proving the
 * exact state the host is about to publish.
 *
 * The process table may already have closed descriptors and recorded a
 * zombie, so converting this to one process's EIO would re-enter a generation
 * whose host/kernel lifecycle views disagree. The complete generation must
 * stop.
 */
class KernelExitCommitProtocolError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "KernelExitCommitProtocolError";
  }
}

/**
 * Rust returned EAGAIN but the host cannot recover or consume the exact
 * kernel-owned target that must be retained for the retry.
 *
 * Continuing this generation would either replay against a reused numeric
 * descriptor/IPC id or leak the unreachable target pin. Both are kernel-wide
 * protocol failures rather than one guest's recoverable I/O error.
 */
class KernelBlockingRetryProtocolError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "KernelBlockingRetryProtocolError";
  }
}

function cstringCopySize(
  memory: CapturedProcessRead,
  ptr: number,
  capacity: number,
  tooLongErrno: number,
): { size: number } | { errno: number } {
  if (!Number.isSafeInteger(ptr) || ptr <= 0 || ptr >= memory.byteLength) {
    return { errno: EFAULT };
  }
  if (capacity <= 0) return { errno: tooLongErrno };

  const memoryAvailable = memory.byteLength - ptr;
  const scanLength = Math.min(memoryAvailable, capacity);
  let nul: number;
  try { nul = memory.findZero(ptr, scanLength); }
  catch { return { errno: EFAULT }; }
  if (nul >= 0) return { size: nul + 1 };

  return {
    errno: memoryAvailable < capacity ? EFAULT : tooLongErrno,
  };
}

/**
 * Validate caller bytes against the exact process-memory view that supplied
 * the syscall notification.
 *
 * WHY: growing a shared WebAssembly.Memory replaces `memory.buffer` while old
 * views retain the original length. Validating against a later buffer and then
 * copying from this earlier view could silently stage a truncated prefix.
 */
function checkedProcessMemoryViewRange(
  memory: Pick<Uint8Array, "byteLength">,
  pointerValue: number | bigint,
  lengthValue: number | bigint,
  pointerWidth: 4 | 8,
  field: string,
  allowAddressZero = false,
): { pointer: number; length: number; end: number } {
  const pointer = canonicalGuestUnsignedScalar(
    BigInt(pointerValue),
    pointerWidth,
    `${field} pointer`,
  );
  const length = canonicalGuestUnsignedScalar(
    BigInt(lengthValue),
    pointerWidth,
    `${field} length`,
  );
  const range = checkedWasmAddressRange(
    pointer,
    length,
    pointerWidth,
    field,
  );
  if (!allowAddressZero && range.pointer === 0 && range.length !== 0) {
    throw new KernelScratchError(`${field} uses a null pointer`);
  }
  if (range.end > memory.byteLength) {
    throw new KernelScratchError(
      `${field} is outside its captured process-memory generation`,
    );
  }
  return range;
}

function checkedAlignUp(
  value: number,
  alignment: number,
  field: string,
): number {
  if (
    !Number.isSafeInteger(value)
    || value < 0
    || !Number.isSafeInteger(alignment)
    || alignment <= 0
  ) {
    throw new KernelScratchError(`${field} is not a safe nonnegative integer`, EINVAL);
  }
  const remainder = value % alignment;
  const aligned = remainder === 0 ? value : value + alignment - remainder;
  if (!Number.isSafeInteger(aligned) || aligned < value) {
    throw new KernelScratchError(`${field} alignment overflows`, EINVAL);
  }
  return aligned;
}

/**
 * Complete-result operations whose public caller capacity can exceed the
 * largest result Kandelo can produce. This is not permission to return a
 * prefix: the generated platform maximum proves the complete result fits.
 */
function boundedChannelArgumentSize(
  syscallNr: number,
  argIndex: number,
): number | undefined {
  if (syscallNr === ABI_SYSCALLS.Readdir && argIndex === 2) {
    return POSIX_NAME_MAX_BYTES;
  }
  if (syscallNr === ABI_SYSCALLS.GetEnv && argIndex === 1) {
    return PROCESS_METADATA_ENTRY_MAX_BYTES;
  }
  // Linux clamps an xattr value or name-list buffer to XATTR_SIZE_MAX
  // (XATTR_LIST_MAX for lists, the same 64 KiB): no result can be longer.
  if (
    (
      (
        syscallNr === ABI_SYSCALLS.Getxattr
        || syscallNr === ABI_SYSCALLS.Lgetxattr
        || syscallNr === ABI_SYSCALLS.Fgetxattr
      )
      && argIndex === 2
    )
    || (
      (
        syscallNr === ABI_SYSCALLS.Listxattr
        || syscallNr === ABI_SYSCALLS.Llistxattr
        || syscallNr === ABI_SYSCALLS.Flistxattr
      )
      && argIndex === 1
    )
  ) {
    return XATTR_SIZE_MAX_BYTES;
  }
  if (
    (
      syscallNr === ABI_SYSCALLS.Recv
      || syscallNr === ABI_SYSCALLS.Recvfrom
      || syscallNr === ABI_SYSCALLS.MqTimedreceive
    )
    && argIndex === 1
  ) {
    return MAX_REPORTABLE_TRANSFER_BYTES;
  }
  return undefined;
}

/** The only generic operations for which an internal short count is legal. */
function shortChannelArgumentSize(
  syscallNr: number,
  argIndex: number,
): number | undefined {
  if (
    (syscallNr === ABI_SYSCALLS.Getrandom && argIndex === 0)
    || (syscallNr === ABI_SYSCALLS.Getdents64 && argIndex === 1)
  ) {
    return CH_DATA_SIZE;
  }
  return undefined;
}

/**
 * Return a proven ceiling for a process-size scalar before projecting it to a
 * JavaScript Number. A wasm64 caller may supply a capacity above 2^53 even
 * though the complete result is bounded by a much smaller platform maximum.
 */
function semanticChannelProcessSizeCeiling(
  syscallNr: number,
  sizeArgIndex: number,
): number | undefined {
  const descriptors = SYSCALL_ARGS[syscallNr];
  if (!descriptors) return undefined;

  let ceiling: number | undefined;
  for (const descriptor of descriptors) {
    if (
      descriptor.size.type !== "arg"
      || descriptor.size.argIndex !== sizeArgIndex
      || (descriptor.size.multiplier ?? 1) !== 1
      || (descriptor.size.add ?? 0) !== 0
    ) {
      continue;
    }
    const candidate =
      shortChannelArgumentSize(syscallNr, descriptor.argIndex)
      ?? boundedChannelArgumentSize(syscallNr, descriptor.argIndex);
    if (candidate === undefined) {
      return undefined;
    }
    ceiling = ceiling === undefined ? candidate : Math.min(ceiling, candidate);
  }
  return ceiling;
}

function dereferencedChannelOutputMaximum(
  syscallNr: number,
  argIndex: number,
): number | undefined {
  if (
    (
      syscallNr === SYS_ACCEPT
      || syscallNr === SYS_ACCEPT4
      || syscallNr === SYS_RECVFROM
      || syscallNr === ABI_SYSCALLS.Getsockname
      || syscallNr === ABI_SYSCALLS.Getpeername
    )
    && (argIndex === 1 || argIndex === 4)
  ) {
    return KERNEL_SCRATCH_SOCKADDR_STORAGE_BYTES;
  }
  if (syscallNr === ABI_SYSCALLS.Getsockopt && argIndex === 3) {
    return KERNEL_SCRATCH_SOCKET_OPTION_MAX_BYTES;
  }
  return undefined;
}

function isInputChannelByteCountResult(
  syscallNr: number,
  argIndex: number,
): boolean {
  return argIndex === 1
    && (
      syscallNr === ABI_SYSCALLS.Write
      || syscallNr === ABI_SYSCALLS.Pwrite
      || syscallNr === ABI_SYSCALLS.Send
      || syscallNr === ABI_SYSCALLS.Sendto
    );
}

function applyNullableDereferencePairPresence(
  descriptors: SyscallArgDesc[],
  rawArgs: readonly bigint[],
  adjustedArgs: ChannelScalarValue[],
): SyscallArgDesc[] {
  let ignoredLengthArgs: number[] | undefined;
  for (const descriptor of descriptors) {
    if (
      descriptor.size.type !== "deref"
      || descriptor.nullable !== true
      || rawArgs[descriptor.argIndex] !== 0n
    ) {
      continue;
    }
    const lengthArgIndex = descriptor.size.argIndex;
    const hasPresentConsumer = descriptors.some((candidate) =>
      candidate.size.type === "deref"
      && candidate.size.argIndex === lengthArgIndex
      && rawArgs[candidate.argIndex] !== 0n
    );
    if (!hasPresentConsumer) {
      ignoredLengthArgs ??= [];
      if (!ignoredLengthArgs.includes(lengthArgIndex)) {
        ignoredLengthArgs.push(lengthArgIndex);
      }
    }
  }
  if (ignoredLengthArgs === undefined) return descriptors;

  for (const index of ignoredLengthArgs) {
    // WHY: a nullable value-result buffer controls whether its paired length
    // pointer participates at all. Canonicalize the absent pair before either
    // side can read ignored caller memory; Rust then validates the same null
    // pair without learning a process-space pointer.
    adjustedArgs[index] = 0;
  }
  return descriptors.filter(
    (descriptor) => !ignoredLengthArgs.includes(descriptor.argIndex),
  );
}

function validateCompleteChannelInputSize(
  syscallNr: number,
  argIndex: number,
  size: number,
): void {
  const isSocketAddress =
    (syscallNr === ABI_SYSCALLS.Bind || syscallNr === SYS_CONNECT)
      && argIndex === 1
    || syscallNr === SYS_SENDTO && argIndex === 4;
  if (isSocketAddress) validateSocketAddressInputSize(size);
  if (
    (
      syscallNr === ABI_SYSCALLS.Setxattr
      || syscallNr === ABI_SYSCALLS.Lsetxattr
      || syscallNr === ABI_SYSCALLS.Fsetxattr
    )
    && argIndex === 2
    && size > XATTR_SIZE_MAX_BYTES
  ) {
    // Linux XATTR_SIZE_MAX. Refusing here avoids copying a value no
    // filesystem could accept.
    throw new KernelScratchError("xattr value exceeds XATTR_SIZE_MAX", E2BIG);
  }
  if (
    syscallNr === ABI_SYSCALLS.Setsockopt
    && argIndex === 3
    && size > KERNEL_SCRATCH_SOCKET_OPTION_INPUT_MAX_BYTES
  ) {
    throw new KernelScratchError(
      "socket option exceeds the supported native maximum",
      EINVAL,
    );
  }
  // setgroups must refuse a list longer than NGROUPS_MAX (EINVAL);
  // getgroups instead bounds its buffer (see boundedChannelArgumentSize).
  if (
    syscallNr === ABI_SYSCALLS.Setgroups
    && argIndex === 1
    && size > POSIX_NGROUPS_MAX * 4
  ) {
    throw new KernelScratchError(
      "supplementary group count exceeds NGROUPS_MAX",
      EINVAL,
    );
  }
  if (
    (
      syscallNr === ABI_SYSCALLS.Send
      || syscallNr === ABI_SYSCALLS.Sendto
    )
    && (
      argIndex === 1
      || (
        syscallNr === ABI_SYSCALLS.Sendto
        && argIndex === 1
      )
    )
    && size > MAX_REPORTABLE_TRANSFER_BYTES
  ) {
    throw new KernelScratchError(
      "transfer byte count exceeds the channel result domain",
      EINVAL,
    );
  }
  if (
    syscallNr === ABI_SYSCALLS.MqTimedsend
    && argIndex === 1
    && size > MAX_REPORTABLE_TRANSFER_BYTES
  ) {
    throw new KernelScratchError(
      "message exceeds the maximum reportable queue message size",
      EMSGSIZE,
    );
  }
}

function validateSocketAddressInputSize(size: number): void {
  if (size > KERNEL_SCRATCH_SOCKADDR_STORAGE_BYTES) {
    throw new KernelScratchError(
      "socket address exceeds sockaddr_storage capacity",
      EINVAL,
    );
  }
}

/**
 * Maximum combined exec argv + environment representation: UTF-8 strings,
 * their terminating NUL bytes, and one source-width pointer per entry plus
 * each list's terminating null pointer. This matches the advertised 4 MiB
 * _SC_ARG_MAX boundary without imposing a separate argument-count ceiling.
 */
/** `host_kernel_wake` and `kernel_background_step` bits. */
const KERNEL_WAKE_BACKGROUND = 1;
const KERNEL_WAKE_SETTLED = 2;
const KERNEL_WAKE_QUIET = 4;

const SYS_FUTEX = ABI_SYSCALLS.Futex;
const SYS_POLL = ABI_SYSCALLS.Poll;
const SYS_PPOLL = ABI_SYSCALLS.Ppoll;
const SYS_PSELECT6 = ABI_SYSCALLS.Pselect6;
const SYS_SELECT = ABI_SYSCALLS.Select;
const SYS_SCHED_GETAFFINITY = ABI_SYSCALLS.SchedGetaffinity;
const SYS_PRCTL = ABI_SYSCALLS.Prctl;

/** Syscall numbers for signals */
const SYS_KILL = ABI_SYSCALLS.Kill;
const SYS_TKILL = ABI_SYSCALLS.Tkill;
const SYS_RT_SIGQUEUEINFO = ABI_SYSCALLS.RtSigqueueinfo;

/** Syscall numbers for fork/exec/clone */
const SYS_EXECVE = HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE;
const SYS_EXECVEAT = HOST_INTERCEPTED_SYSCALLS.SYS_EXECVEAT;
const SYS_FORK = HOST_INTERCEPTED_SYSCALLS.SYS_FORK;
const SYS_VFORK = HOST_INTERCEPTED_SYSCALLS.SYS_VFORK;
const SYS_SPAWN = HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN;
const SYS_CLONE = ABI_SYSCALLS.Clone;
const SYS_EXIT = ABI_SYSCALLS.Exit;
const SYS_EXIT_GROUP = ABI_SYSCALLS.ExitGroup;
const SYS_WAIT4 = ABI_SYSCALLS.Wait4;
const SYS_WAITID = ABI_SYSCALLS.Waitid;
/** SYS_THREAD_CANCEL: host-side wake-up for deferred pthread cancellation.
 * See libc/musl-overlay/src/thread/wasm32posix/pthread_cancel.c for the design. */
const SYS_THREAD_CANCEL = ABI_SYSCALLS.ThreadCancel;

/** waitid idtype */

/** SIGCHLD */
const SIGCHLD = 17;
const SIGALRM = 14;
/** SIGKILL — used as the host-owned "exit now" marker handed to the guest
 *  glue after Rust has already committed process death (see
 *  killAllBlockedForTeardown and borrowed-process completion below). It is never
 *  delivered as a catchable guest signal, so the glue treats it unambiguously.
 *  [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
 *  Part of the workaround; see docs/jsc-terminate-atomics-wait-workaround.md. */
const SIGKILL = 9;

/** Ioctl syscall number */
const SYS_IOCTL = ABI_SYSCALLS.Ioctl;
const DRM_IOCTL_WPK_OWNED_RESOURCE = 0xc14064e7;
const OWNED_RESOURCE_BYTES = 320;
const OWNED_RESOURCE_POLL = 11;
const OWNED_RESOURCE_MMAP = 4;
const OWNED_RESOURCE_MMAP_EXACT = 13;
const OWNED_RESOURCE_UNMAP_EXACT = 14;

/** Syscall numbers for memory management */
const SYS_MMAP = ABI_SYSCALLS.Mmap;
const SYS_MUNMAP = ABI_SYSCALLS.Munmap;
const SYS_MPROTECT = ABI_SYSCALLS.Mprotect;
const SYS_BRK = ABI_SYSCALLS.Brk;
const SYS_MREMAP = ABI_SYSCALLS.Mremap;
const SYS_MADVISE = ABI_SYSCALLS.Madvise;
const SYS_MSYNC = ABI_SYSCALLS.Msync;
const SYS_MLOCK = ABI_SYSCALLS.Mlock;
const SYS_MLOCK2 = ABI_SYSCALLS.Mlock2;
const SYS_MUNLOCK = ABI_SYSCALLS.Munlock;
const SYS_WRITE = ABI_SYSCALLS.Write;
const SYS_READ = ABI_SYSCALLS.Read;
const SYS_PREAD = ABI_SYSCALLS.Pread;
const SYS_PWRITE = ABI_SYSCALLS.Pwrite;
const SYS_SENDFILE = ABI_SYSCALLS.Sendfile;
const SYS_COPY_FILE_RANGE = ABI_SYSCALLS.CopyFileRange;
const SYS_SPLICE = ABI_SYSCALLS.Splice;
const SYS_SEND = ABI_SYSCALLS.Send;
const SYS_RECV = ABI_SYSCALLS.Recv;
const SYS_SENDTO = ABI_SYSCALLS.Sendto;
const SYS_RECVFROM = ABI_SYSCALLS.Recvfrom;
const SYS_SENDMSG = ABI_SYSCALLS.Sendmsg;
const SYS_RECVMSG = ABI_SYSCALLS.Recvmsg;
const SYS_ACCEPT = ABI_SYSCALLS.Accept;
const SYS_ACCEPT4 = ABI_SYSCALLS.Accept4;
const SYS_CONNECT = ABI_SYSCALLS.Connect;

const MSG_DONTWAIT = 0x0040;

/** mmap flags */
const MREMAP_FIXED = 0x02;
const AT_FDCWD = AT_FLAGS.AT_FDCWD;

/** clone flags whose corresponding channel slots are process pointers. */
const CLONE_PARENT_SETTID = 0x00100000;
const CLONE_CHILD_CLEARTID = 0x00200000;
const CLONE_CHILD_SETTID = 0x01000000;

/** Futex commands whose overloaded argument slots have pointer meaning. */
const FUTEX_WAIT = 0;
const FUTEX_REQUEUE = 3;
const FUTEX_CMP_REQUEUE = 4;
const FUTEX_WAKE_OP = 5;
const FUTEX_WAIT_BITSET = 9;
const FUTEX_PRIVATE_FLAG = 128;
const FUTEX_CLOCK_REALTIME = 256;

function alignWasmPageLength(len: number): number {
  return Math.ceil(len / WASM_PAGE_SIZE) * WASM_PAGE_SIZE;
}

/** Syscall numbers for scatter/gather I/O */
const SYS_WRITEV = ABI_SYSCALLS.Writev;
const SYS_READV = ABI_SYSCALLS.Readv;
const SYS_PREADV = ABI_SYSCALLS.Preadv;
const SYS_PWRITEV = ABI_SYSCALLS.Pwritev;
const SYS_PREADV2 = ABI_SYSCALLS.Preadv2;
const SYS_PWRITEV2 = ABI_SYSCALLS.Pwritev2;
/** fcntl commands that take a struct flock pointer */
const SYS_FCNTL = ABI_SYSCALLS.Fcntl;

const SYS_SEMOP = ABI_SYSCALLS.Semop;
const IPC_NOWAIT = 0x800;
const SPLICE_F_NONBLOCK = 0x02;
const RWF_NOWAIT = 0x08;

/** POSIX message queue syscall numbers */
const SYS_MQ_TIMEDSEND = ABI_SYSCALLS.MqTimedsend;
const SYS_MQ_TIMEDRECEIVE = ABI_SYSCALLS.MqTimedreceive;

const SYS_OPEN = ABI_SYSCALLS.Open;
const SYS_OPENAT = ABI_SYSCALLS.Openat;

const F_GETLK = 5;
const F_SETLK = 6;
const F_SETLKW = 7;
const F_GETLK64 = 12;
const F_SETLK64 = 13;
const F_SETLKW64 = 14;
const F_OFD_GETLK = 36;
const F_OFD_SETLK = 37;
const F_OFD_SETLKW = 38;

/** The kernel's synthetic init (`process_table::SYNTHETIC_INIT_PID`). */
const SYNTHETIC_INIT_PID = 1;

/** Profiling: enabled via WASM_POSIX_PROFILE env var. Zero-cost when disabled. */
const PROFILING = typeof process !== 'undefined' && !!process.env?.WASM_POSIX_PROFILE;

/**
 * In-kernel tmpfs: the scratch mounts (`/tmp`, `/run`,
 * `/dev/shm`) are served by the Rust kernel, not by a host
 * filesystem. This is the unconditional authority.
 */
function enableKernelTmpfs(instance: WebAssembly.Instance): void {
  const fn = instance.exports.kernel_set_tmpfs_enabled as
    | ((enabled: number) => number)
    | undefined;
  if (typeof fn === 'function') {
    fn(1);
  }
}

/**
 * Wait kinds passed to `kernel_wait_deadline_open`.
 *
 * Must match `wait_kind_from_u32` in `crates/kernel/src/wasm_api.rs`, which
 * refuses an unknown value rather than defaulting it: a new blocking family
 * has to name itself on both sides.
 */
const WAIT_KIND_POLL = 1;
const WAIT_KIND_SELECT = 2;

/**
 * `kernel_wait_deadline_remaining_ns` sentinel for "this wait is live and has
 * no deadline". Deliberately not -1, which is -EPERM.
 */
const WAIT_NO_DEADLINE = -(2n ** 63n);

/** `waitRemainingMs` answer for a wait with no deadline. */
const WAIT_REMAINING_INFINITE = -1;

/**
 * Hand deadline authority for blocking waits to the kernel.
 *
 * Timeouts used to be wall-clock: the host computed `Date.now() + timeoutMs`
 * and compared `Date.now()` against it, so an NTP correction or a DST change
 * moved every pending timeout in the machine at once — `poll(fds, n, 100)`
 * could return early, late, or (for `sigtimedwait`) never. The kernel holds
 * them on `CLOCK_MONOTONIC` instead.
 *
 * A kernel without the export is an ABI-mismatched artifact, not an older
 * peer to fall back for: it would silently restore the wall-clock bug. Fail
 * loudly and let it be rebuilt.
 */
function enableKernelWaitQueue(instance: WebAssembly.Instance): void {
  const fn = instance.exports.kernel_set_wait_queue_enabled as
    | ((enabled: number) => number)
    | undefined;
  if (typeof fn !== 'function') {
    throw new Error(
      "kernel.wasm does not export kernel_set_wait_queue_enabled; "
      + "this kernel predates kernel-owned wait deadlines and must be rebuilt",
    );
  }
  const previous = fn(1);
  if (previous < 0) {
    throw new Error(
      `kernel_set_wait_queue_enabled failed with errno ${-previous}`,
    );
  }
}

/** Read-like syscalls that may block on pipe/socket data */
const READ_LIKE_SYSCALLS = new Set<number>([
  ABI_SYSCALLS.Read,
  ABI_SYSCALLS.Recv,
  ABI_SYSCALLS.Recvfrom,
  ABI_SYSCALLS.Pread,
  ABI_SYSCALLS.Readv,
  ABI_SYSCALLS.Recvmsg,
]);
/** Write-like syscalls that may produce pipe/socket data */
const WRITE_LIKE_SYSCALLS = new Set<number>([
  ABI_SYSCALLS.Write,
  ABI_SYSCALLS.Send,
  ABI_SYSCALLS.Sendto,
  ABI_SYSCALLS.Pwrite,
  ABI_SYSCALLS.Writev,
  ABI_SYSCALLS.Sendmsg,
  ABI_SYSCALLS.Sendfile,
]);

/**
 * Persistent namespace mutations also arrive as records from existing
 * program binaries. Keep that wire valid and replay its detached bytes
 * if the kernel needs a journal checkpoint.
 */
export const RECORD_COMPACTION_SYSCALLS: ReadonlySet<number> = new Set([
  ABI_SYSCALLS.Mkdir,
  ABI_SYSCALLS.Rmdir,
  ABI_SYSCALLS.Unlink,
  ABI_SYSCALLS.Rename,
  ABI_SYSCALLS.Link,
  ABI_SYSCALLS.Symlink,
  ABI_SYSCALLS.Chmod,
  ABI_SYSCALLS.Chown,
  ABI_SYSCALLS.Unlinkat,
  ABI_SYSCALLS.Mkdirat,
  ABI_SYSCALLS.Renameat,
  ABI_SYSCALLS.Fchmodat,
  ABI_SYSCALLS.Fchownat,
  ABI_SYSCALLS.Linkat,
  ABI_SYSCALLS.Symlinkat,
  ABI_SYSCALLS.Utimensat,
  ABI_SYSCALLS.Mknod,
  ABI_SYSCALLS.Mknodat,
  ABI_SYSCALLS.Renameat2,
  ABI_SYSCALLS.Fchmodat2,
]);

/**
 * Generic-channel data transfers whose complete request must survive a host
 * EAGAIN park. Vector/message transfers have dedicated snapshot kinds below.
 */
export const GENERIC_BLOCKING_SNAPSHOT_SYSCALLS = new Set<number>([
  ABI_SYSCALLS.Open,
  ABI_SYSCALLS.Read,
  ABI_SYSCALLS.Write,
  ABI_SYSCALLS.Pread,
  ABI_SYSCALLS.Pwrite,
  ABI_SYSCALLS.Recv,
  ABI_SYSCALLS.Send,
  ABI_SYSCALLS.Recvfrom,
  ABI_SYSCALLS.Sendto,
  ABI_SYSCALLS.Accept,
  ABI_SYSCALLS.Connect,
  ABI_SYSCALLS.Poll,
  ABI_SYSCALLS.Openat,
  ...RECORD_COMPACTION_SYSCALLS,
  ABI_SYSCALLS.Truncate,
  ABI_SYSCALLS.Ftruncate,
  ABI_SYSCALLS.Fchmod,
  ABI_SYSCALLS.Fchown,
  ABI_SYSCALLS.Fallocate,
  ABI_SYSCALLS.Ppoll,
  ABI_SYSCALLS.MqTimedsend,
  ABI_SYSCALLS.MqTimedreceive,
  ABI_SYSCALLS.Semop,
  ABI_SYSCALLS.Sendfile,
  ABI_SYSCALLS.CopyFileRange,
  ABI_SYSCALLS.Splice,
  ABI_SYSCALLS.Accept4,
  // Every syscall whose argument is `SyscallArgSize::KernelDereferenced` and
  // which can block. They reach the kernel through the ordinary descriptor
  // path, so a blocked one takes an ordinary generic-channel snapshot; without
  // an entry here it would arrive at `handleBlockingRetry` with no frozen
  // disposition, and a syscall that names a descriptor treats that as a fatal
  // protocol error rather than a retry.
  ABI_SYSCALLS.Writev,
  ABI_SYSCALLS.Readv,
  ABI_SYSCALLS.Preadv,
  ABI_SYSCALLS.Pwritev,
  ABI_SYSCALLS.Preadv2,
  ABI_SYSCALLS.Pwritev2,
  ABI_SYSCALLS.Sendmsg,
  ABI_SYSCALLS.Recvmsg,
]);

/**
 * Read semop's public IPC_NOWAIT policy only from the already-detached wire.
 *
 * WHY: the guest may mutate either the semid or any sembuf while parked. The
 * first channel plan is the logical request; mailbox/process memory is never a
 * policy source after Rust has returned EAGAIN and pinned the target.
 */
function plannedSemopHasNowait(
  writes: readonly PlannedScratchWrite[],
): boolean {
  const operations = writes.find((write) => write.argIndex === 1);
  if (
    !operations
    || operations.inputBytes === null
    || operations.inputBytes.byteLength !== operations.size
    || operations.size % 6 !== 0
  ) {
    throw new KernelScratchError(
      "semop plan does not contain a complete detached sembuf array",
      EIO,
    );
  }
  for (let offset = 4; offset < operations.size; offset += 6) {
    const flags =
      operations.inputBytes[offset]!
      | (operations.inputBytes[offset + 1]! << 8);
    if ((flags & IPC_NOWAIT) !== 0) return true;
  }
  return false;
}

/**
 * Resolve request-local nonblocking policy from the first detached plan.
 *
 * A retry cannot consult the guest mailbox again: doing so would let a parked
 * caller turn a blocking operation into a different terminal request (or vice
 * versa). Descriptor-level O_NONBLOCK is handled separately while the first
 * exact kernel entry is still active.
 */
function plannedRequestForbidsEagainRetry(
  syscallNr: number,
  adjustedArgs: readonly ChannelScalarValue[],
  writes: readonly PlannedScratchWrite[],
): boolean {
  if (syscallNr === SYS_SEMOP) {
    // A zero-operation semop is a valid no-op and intentionally has no staged
    // sembuf record. Rust returns success, so there is no EAGAIN policy to
    // derive from bytes that do not exist.
    if (adjustedArgs[2] === 0 || adjustedArgs[2] === 0n) return false;
    return plannedSemopHasNowait(writes);
  }
  if (syscallNr !== SYS_SPLICE) return false;
  const rawFlags = adjustedArgs[5] ?? 0;
  const flags = typeof rawFlags === "bigint"
    ? Number(BigInt.asUintN(32, rawFlags))
    : rawFlags >>> 0;
  return (flags & SPLICE_F_NONBLOCK) !== 0;
}

function syscallHasMsgDontwait(syscallNr: number, args: number[]): boolean {
  let flags: number | undefined;
  switch (syscallNr) {
    case SYS_SEND:
    case SYS_RECV:
    case SYS_SENDTO:
    case SYS_RECVFROM:
      flags = args[3];
      break;
    case SYS_SENDMSG:
    case SYS_RECVMSG:
      flags = args[2];
      break;
    default:
      return false;
  }
  return flags !== undefined && (flags & MSG_DONTWAIT) !== 0;
}

/**
 * `preadv2`/`pwritev2` with `RWF_NOWAIT` must not park on a blocking retry.
 *
 * Argument 5 is the caller's own `flags` word. The host used to overwrite that
 * slot with the calling process's pointer width, so this had to read it before
 * the overwrite; the width is registered per process now, and the slot carries
 * nothing but what the guest passed. The kernel refuses any RWF_* bit it does
 * not implement, so a request that reaches here asked only for behaviour that
 * exists.
 */
function vectorRequestForbidsEagainRetry(
  syscallNr: number,
  args: readonly number[],
): boolean {
  return (
    syscallNr === SYS_PREADV2
    || syscallNr === SYS_PWRITEV2
  ) && ((args[5] ?? 0) & RWF_NOWAIT) !== 0;
}
/** Scratch area layout in kernel Memory for kernel_handle_channel.
 * Same as channel layout but used as the kernel-side buffer. */
const SCRATCH_SIZE = CH_TOTAL_SIZE;

interface PlannedChannelScratchArg {
  desc: SyscallArgDesc;
  processPointer: number;
  scratchOffset: number;
  size: number;
  inputBytes: Uint8Array | null;
}

interface PlannedScratchWrite {
  argIndex: number;
  scratchOffset: number;
  size: number;
  inputBytes: Uint8Array | null;
}

interface PlannedChannelDispatchResult {
  retVal: number;
  publicationRetVal: ChannelScalarValue;
  rawRetVal: bigint;
  errVal: number;
  outputWrites: ChannelOutputWrite[];
  /** The kernel decided this EAGAIN is the caller's answer
   * (`KERNEL_FINAL_EAGAIN_ERRNO`): publish it, never retry it. */
  eagainFinal?: boolean;
}

/**
 * A complete, host-owned channel plan for a syscall whose first kernel pass
 * may park on EAGAIN.
 *
 * WHY: the guest mailbox and every nested pointer it names remain mutable
 * while the issuing thread sleeps. A retry must therefore stage only these
 * detached values and bytes; re-reading either the mailbox or process tables
 * would silently turn one logical syscall into a different operation.
 */
interface PlannedBlockingChannelDispatch {
  readonly syscallNr: number;
  readonly adjustedArgs: readonly ChannelScalarValue[];
  readonly plannedZeroLengthScratchArgMask: number;
  readonly plannedScratchWrites: readonly PlannedScratchWrite[];
  readonly plannedChannelScratchArgs: readonly PlannedChannelScratchArg[];
  readonly plannedChannelCapacity: number;
  readonly schedGetaffinityOutputInvalid: boolean;
  readonly retryForbiddenByCallFlags: boolean;
  /**
   * Full caller timeout before any bounded per-attempt conversion.
   * Present only for readiness syscalls whose public timeout lives outside
   * the generated pointer descriptors.
   */
  readonly readinessTimeoutMs?: number;
}

function isOwnedResourceDispatch(plan: PlannedBlockingChannelDispatch): boolean {
  return plan.syscallNr === SYS_IOCTL
    && Number(plan.adjustedArgs[1]) === DRM_IOCTL_WPK_OWNED_RESOURCE;
}

function ownedResourceInput(plan: PlannedBlockingChannelDispatch): DataView {
  const arg = plan.plannedChannelScratchArgs.find(
    (arg) => arg.desc.argIndex === 2,
  );
  if (!arg?.inputBytes || arg.inputBytes.byteLength !== OWNED_RESOURCE_BYTES) {
    throw new Error("owned-resource retry has no complete immutable input");
  }
  return new DataView(
    arg.inputBytes.buffer,
    arg.inputBytes.byteOffset,
    arg.inputBytes.byteLength,
  );
}

/** Read only detached receipt bytes; guest memory is mutable while parked. */
function ownedPollRemainingMs(
  plan: PlannedBlockingChannelDispatch,
  output: readonly ChannelOutputWrite[],
): number | undefined {
  if (!isOwnedResourceDispatch(plan)) return undefined;
  const input = ownedResourceInput(plan);
  if (input.getUint32(4, true) !== OWNED_RESOURCE_POLL) return undefined;
  const arg = plan.plannedChannelScratchArgs.find(
    (arg) => arg.desc.argIndex === 2,
  )!;
  const bytes = output.find((write) => write.ptr === arg.processPointer)?.bytes;
  if (bytes?.byteLength !== OWNED_RESOURCE_BYTES) {
    throw new Error("owned-resource poll has no complete detached receipt");
  }
  const receipt = new DataView(
    bytes.buffer,
    bytes.byteOffset,
    bytes.byteLength,
  );
  if (
    receipt.getUint32(0, true) !== 1
    || receipt.getUint32(4, true) !== OWNED_RESOURCE_POLL
    || receipt.getBigUint64(8, true) !== input.getBigUint64(8, true)
    || receipt.getBigUint64(16, true) !== input.getBigUint64(16, true)
    || receipt.getUint32(24, true) !== input.getUint32(24, true)
    || receipt.getUint32(28, true) !== 0
    || receipt.getInt32(32, true) !== -1
    || receipt.getUint32(36, true) !== 0
    || receipt.getUint32(40, true) !== 16
    || receipt.getUint32(44, true) !== 0
    || receipt.getInt32(48, true) !== -EAGAIN
    || receipt.getUint32(52, true) !== 3
    || receipt.getUint32(56, true) !== 0x4f574e31
    || receipt.getUint32(60, true) !== 0
    || receipt.getUint32(64, true) !== input.getUint32(64, true)
    || receipt.getUint32(68, true) !== 0
    || receipt.getInt32(72, true) !== input.getInt32(72, true)
    || bytes.subarray(80).some((byte) => byte !== 0)
  ) throw new Error("owned-resource poll returned a mismatched pending receipt");
  const timeout = input.getInt32(72, true);
  const remaining = receipt.getInt32(76, true);
  if (
    timeout === 0
    || (timeout < 0 ? remaining !== -1 : remaining <= 0 || remaining > timeout)
  ) {
    throw new Error("owned-resource poll returned an invalid remaining budget");
  }
  return remaining;
}

/**
 * One captured syscall, surfaced by the opt-in trace ring buffer
 * (enableSyscallTrace + drainSyscallTrace). Used by Kandelo Inspector →
 * Syscalls and any tooling that wants a live `strace`-equivalent.
 */
export interface SyscallTraceEvent {
  /** The call's `CLOCK_MONOTONIC` time on the kernel's clock, in milliseconds. */
  t: number;
  pid: number;
  /** Linux syscall number from `shared::Syscall`. */
  nr: number;
  /** Raw arg values as the wasm program saw them. 6 entries, undefined slots are 0. */
  args: [
    ChannelScalarValue,
    ChannelScalarValue,
    ChannelScalarValue,
    ChannelScalarValue,
    ChannelScalarValue,
    ChannelScalarValue,
  ];
  /** Human-readable syscall entry, including decoded pointer arguments when available. */
  decoded?: string;
}

/** Bytes leased per kernel syscall-trace drain and history read. */
const SYSCALL_TRACE_DRAIN_BYTES = 32 * 1024;
const SYSCALL_HISTORY_BYTES = 16 * 1024;

/** Decode `count` `syscall_trace_wire` records from a kernel trace drain. */
function parseSyscallTraceRecords(bytes: Uint8Array, count: number): SyscallTraceEvent[] {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const decoder = new TextDecoder();
  const events: SyscallTraceEvent[] = [];
  let at = 0;
  for (let i = 0; i < count; i++) {
    const textStart = at + SYSCALL_TRACE_HEADER_BYTES;
    const end = textStart + (textStart <= bytes.byteLength
      ? view.getUint32(at + SYSCALL_TRACE_TEXT_LEN_OFFSET, true)
      : 0);
    if (textStart > bytes.byteLength || end > bytes.byteLength) {
      throw new Error(`kernel syscall trace record ${i} of ${count} overruns the drain buffer`);
    }
    const arg = (index: number): ChannelScalarValue => {
      const value = view.getBigInt64(at + SYSCALL_TRACE_ARGS_OFFSET + index * 8, true);
      return value >= BigInt(Number.MIN_SAFE_INTEGER) && value <= BigInt(Number.MAX_SAFE_INTEGER)
        ? Number(value)
        : value;
    };
    events.push({
      t: Number(view.getBigUint64(at + SYSCALL_TRACE_T_NS_OFFSET, true)) / 1e6,
      pid: view.getUint32(at + SYSCALL_TRACE_PID_OFFSET, true),
      nr: view.getUint32(at + SYSCALL_TRACE_NR_OFFSET, true),
      args: [arg(0), arg(1), arg(2), arg(3), arg(4), arg(5)],
      decoded: decoder.decode(bytes.subarray(textStart, end)),
    });
    at = (end + 7) & ~7;
  }
  return events;
}

/**
 * A snapshot of one process from the kernel's table. Mirrors the binary
 * record kernel_enum_procs writes. The generated PROCESS_SNAPSHOT_* values
 * come from crates/shared/src/lib.rs::process_snapshot_wire.
 */
export interface ProcessSnapshot {
  pid: number;
  ppid: number;
  /** Effective user/group IDs for ps-style USER display. */
  uid: number;
  gid: number;
  /** Sum of mmap-region sizes for this process, in bytes. */
  vsizeBytes: number;
  /** Current WebAssembly.Memory buffer size for this process, in bytes. */
  memoryBytes?: number;
  /** Process state code exposed through procfs-style snapshots. */
  state: "R" | "Z" | "S" | "D" | "T" | "I";
  /** Basename of argv[0], or "[kernel]" for an empty argv. */
  comm: string;
  /** Space-separated argv (we decode the kernel's null-separated bytes). */
  cmdline: string;
}

function parseProcSnapshots(mem: Uint8Array): ProcessSnapshot[] {
  const malformed = (reason: string): never => {
    throw new KernelScratchError(
      `malformed kernel process snapshot: ${reason}`,
      EIO,
    );
  };
  if (mem.byteLength < PROCESS_SNAPSHOT_RECORDS_OFFSET) {
    malformed("missing count prefix");
  }
  const dv = new DataView(mem.buffer, mem.byteOffset, mem.byteLength);
  const count = dv.getUint32(PROCESS_SNAPSHOT_COUNT_OFFSET, true);
  if (
    PROCESS_SNAPSHOT_COUNT_OFFSET + PROCESS_SNAPSHOT_COUNT_BYTES
      !== PROCESS_SNAPSHOT_RECORDS_OFFSET
    || count * PROCESS_SNAPSHOT_HEADER_BYTES
      > mem.byteLength - PROCESS_SNAPSHOT_RECORDS_OFFSET
  ) {
    malformed("record count exceeds the returned byte range");
  }
  let off = PROCESS_SNAPSHOT_RECORDS_OFFSET;
  const out: ProcessSnapshot[] = [];
  const dec = new TextDecoder("utf-8", { fatal: false });
  for (let i = 0; i < count; i++) {
    if (PROCESS_SNAPSHOT_HEADER_BYTES > mem.byteLength - off) {
      malformed(`record ${i} has a truncated header`);
    }
    const headerOffset = off;
    const pid = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_PID_OFFSET,
      true,
    );
    const ppid = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_PPID_OFFSET,
      true,
    );
    const uid = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_UID_OFFSET,
      true,
    );
    const gid = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_GID_OFFSET,
      true,
    );
    const vsize = dv.getBigUint64(
      headerOffset + PROCESS_SNAPSHOT_VSIZE_OFFSET,
      true,
    );
    if (vsize > BigInt(Number.MAX_SAFE_INTEGER)) {
      malformed(`record ${i} has an unrepresentable virtual size`);
    }
    const vsizeBytes = Number(vsize);
    const stateCode = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_STATE_OFFSET,
      true,
    );
    const state = ((): ProcessSnapshot["state"] => {
      switch (stateCode) {
        case 0x52:
          return "R";
        case 0x5a:
          return "Z";
        case 0x53:
          return "S";
        case 0x44:
          return "D";
        case 0x54:
          return "T";
        case 0x49:
          return "I";
        default:
          return malformed(`record ${i} has an invalid process state`);
      }
    })();
    const commLen = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_COMM_LEN_OFFSET,
      true,
    );
    const cmdLen = dv.getUint32(
      headerOffset + PROCESS_SNAPSHOT_CMDLINE_LEN_OFFSET,
      true,
    );
    off += PROCESS_SNAPSHOT_HEADER_BYTES;
    if (commLen > mem.byteLength - off) {
      malformed(`record ${i} has a truncated command name`);
    }
    const comm = dec.decode(mem.subarray(off, off + commLen));
    off += commLen;
    if (cmdLen > mem.byteLength - off) {
      malformed(`record ${i} has a truncated command line`);
    }
    const cmdRaw = mem.subarray(off, off + cmdLen);
    off += cmdLen;
    // /proc/<pid>/cmdline is null-separated; convert to space-separated.
    const cmdline = dec.decode(cmdRaw).replace(/\0/g, " ").trimEnd();
    out.push({ pid, ppid, uid, gid, vsizeBytes, state, comm, cmdline: cmdline || `[${comm}]` });
  }
  if (off !== mem.byteLength) {
    malformed("trailing bytes follow the declared records");
  }
  return out;
}

/** Syscall number → name mapping for logging */
export const SYSCALL_NAMES: Record<number, string> = ABI_SYSCALL_NAMES;

/** Errno number → name mapping for logging */
const ERRNO_NAMES: Record<number, string> = {
  1: "EPERM", 2: "ENOENT", 3: "ESRCH", 4: "EINTR", 5: "EIO",
  6: "ENXIO", 7: "E2BIG", 8: "ENOEXEC", 9: "EBADF", 10: "ECHILD",
  11: "EAGAIN", 12: "ENOMEM", 13: "EACCES", 14: "EFAULT", 16: "EBUSY",
  17: "EEXIST", 19: "ENODEV", 20: "ENOTDIR", 21: "EISDIR", 22: "EINVAL",
  28: "ENOSPC", 29: "ESPIPE", 30: "EROFS", 36: "ENAMETOOLONG",
  38: "ENOSYS", 39: "ENOTEMPTY", 61: "ENODATA", 75: "EOVERFLOW",
  88: "ENOTSOCK", 90: "EMSGSIZE", 92: "ENOPROTOOPT", 93: "EPROTONOSUPPORT",
  95: "EOPNOTSUPP", 97: "EAFNOSUPPORT", 98: "EADDRINUSE",
  99: "EADDRNOTAVAIL", 100: "ENETDOWN", 103: "ECONNABORTED",
  104: "ECONNRESET", 106: "EISCONN", 107: "ENOTCONN",
  110: "ETIMEDOUT", 111: "ECONNREFUSED", 114: "EALREADY",
  115: "EINPROGRESS",
};

/** Info about a registered thread channel. */
interface ChannelInfo {
  pid: number;
  /** Exact image source captured at channel attachment, never re-resolved by PID. */
  readonly source: ProcessMemorySource;
  memory: WebAssembly.Memory;
  channelOffset: number;
  /** Legacy native-only view; virtual channels never expose a physical view. */
  i32View?: Int32Array;
  /** @deprecated Kept for compat — no longer used after relistenChannel simplification. */
  consecutiveSyscalls: number;
  /** True while this channel is being handled by handleSyscall or an async
   *  retry/sleep/fork/exec path. Prevents the poller from re-entering a
   *  channel that is already in flight. Only used when usePolling=true. */
  handling?: boolean;
  /**
   * Handle for this channel's kernel-owned wait deadline, or undefined when
   * no wait is armed. Minted by `kernel_wait_deadline_open` and never reused,
   * so a timer armed before an `exec` cannot complete a request issued after
   * it.
   */
  waitHandle?: bigint;
  /** Force the next readiness dispatch to perform a zero-time final check. */
  readinessFinalCheck?: boolean;
  /**
   * Generation of the kernel-owned park holding this channel's request, or
   * undefined. The kernel decides the result; the host publishes a completion
   * record only into the channel that still carries its generation.
   */
  kernelWaitGeneration?: number;
  /**
   * The result this thread does not know of yet, because its process was
   * stopped when it was ready (`kernel_hold_if_stopped`).
   */
  heldResult?: PreparedChannelCompletion;
  /**
   * Exec generation of the image this channel served, set when exec replaces
   * that image while the channel's thread is running guest code. The thread's
   * next request still comes from the replaced image, so the host keeps
   * delivering it to the kernel (`kernel_image_request`) until it is answered
   * or the thread's Worker is fenced.
   */
  replacedImageGeneration?: bigint;
}

/**
 * Host-owned identity captured once from one PENDING mailbox request.
 *
 * The syscall number cannot encode whether libc entered through
 * `__syscall_cp`: public and internal callers can issue the same number. This
 * detached identity therefore travels with every host-owned park until
 * completion. Cancellation-wake authority is independent: a cancellation
 * point entered under PTHREAD_CANCEL_DISABLE must remain blocked normally.
 */
interface FrozenCancellationPointIdentity {
  readonly cancellationPoint: boolean;
  readonly cancellationWakeAllowed: boolean;
}

interface FrozenChannelRequest extends FrozenCancellationPointIdentity {
  readonly executed?: { value: bigint; errno: number };
  readonly requestFlags: number;
  readonly syscallNr: number;
}

function decodePieces(pieces: readonly Uint8Array[]): string {
  const decoder = new TextDecoder();
  return pieces.map((piece) => decoder.decode(piece, { stream: true })).join("") + decoder.decode();
}
function isWakeableCancellationPoint<
  T extends FrozenCancellationPointIdentity,
>(
  identity: T | undefined,
): identity is T {
  return identity?.cancellationPoint === true
    && identity.cancellationWakeAllowed === true;
}

/** Info about a registered process. */
interface ProcessRegistration {
  pid: number;
  /** Exact Rust exec generation captured before publishing this registration. */
  readonly execGeneration: bigint;
  /** Guest pointer source, distinct from the group's physical instantiation Memory. */
  readonly source: ProcessMemorySource;
  readonly grouped?: {
    readonly store: GroupMemoryTransport;
    readonly handle: PreparedGroupReplica;
    readonly receipt: MemoryGroupTaskReceipt;
  };
  memory: WebAssembly.Memory;
  /** Whether the console already heard that it may have no more threads. */
  reportedThreadLimit?: true;
  /** None between the commit of an exec and the start of the new program. */
  channels: ChannelInfo[];
  /** Set once the process has ended: its exit status, or 128 and the signal
   * that ended it. */
  ended?: number;
  /** True only while a vfork child borrows its suspended parent's Memory. */
  borrowedAddressSpace: boolean;
  /** Pointer width: 4 for wasm32, 8 for wasm64. */
  ptrWidth: 4 | 8;
  /**
   * True when the host registered a compact/dynamic process layout with an
   * explicit address-space ceiling. Legacy high-address thread channels lower
   * max_addr as channels are added; dynamic pthread control slots must not.
   */
  /**
   * The host is ending this process and woke a thread of it that slept in an
   * in-thread call. The thread makes the call again on its channel, where it
   * is answered by ending the program (`#completeTerminalTeardownChannel`).
   */
  endingInThreadSleep?: boolean;
}

interface RegisterProcessOptions {
  argv?: ProcessMetadataEntry[];
  env?: ProcessMetadataEntry[];
  ptrWidth?: 4 | 8;
  /** Exec replaces an existing image without resetting process-level stop state. */
  preserveProcessState?: boolean;
  /** The process is a vfork child borrowing another process's Memory. */
  borrowedAddressSpace?: boolean;
}

type RegisterProcessStdioKind = "pipe" | "terminal";

interface RegisterProcessStdio {
  stdin: RegisterProcessStdioKind;
  stdout: RegisterProcessStdioKind;
  stderr: RegisterProcessStdioKind;
}

export const CAPTURED_STDIO: RegisterProcessStdio = {
  stdin: "pipe",
  stdout: "pipe",
  stderr: "pipe",
};

export const TERMINAL_STDIO: RegisterProcessStdio = {
  stdin: "terminal",
  stdout: "terminal",
  stderr: "terminal",
};

function encodeStdioKind(kind: RegisterProcessStdioKind): number {
  switch (kind) {
    case "pipe": return 0;
    case "terminal": return 1;
  }
}

type ChannelOutputWrite = { ptr: number; bytes: Uint8Array };

interface StatLeaseRequest {
  token: bigint;
  tid: number;
}

interface PreparedChannelCompletion {
  statLease?: { token: bigint; ticket: object; bytes: Uint8Array };
  kind: "marshalled" | "raw";
  outputWrites: ChannelOutputWrite[];
  retVal: ChannelScalarValue;
  errVal: number;
  /** Output bytes/shared backing have reached guest-visible memory. */
  materialized: boolean;
  /** Normal completions relisten themselves; raw callers opt in explicitly. */
  relistenRequested: boolean;
  /** Rust already exited; only the exact old transport may unwind, without
   * dispatching another syscall or granting any storage-retirement proof. */
  exitHandshake?: boolean | 'thread';
}

/** Exact disposable platform bindings and opaque Rust call/observation IDs.
 * No result, stop/retry phase, terminal permit or publication policy lives here. */
interface GroupChannelPlatformBinding {
  readonly store: GroupMemoryTransport;
  readonly receipt: MemoryGroupTaskReceipt;
  token?: bigint;
  observation?: { readonly id: bigint; readonly call: bigint; native?: NativeI32Observation };
  timer?: { native?: ReturnType<typeof setTimeout> };
}

interface OwnedKernelWakeEvent {
  wakeIdx: number;
  wakeType: number;
}

/** What the kernel says about a `fork` child (`fork_launch_contract`). */
export interface ForkLaunch {
  /** Where its parent saved the stack that it goes on with. */
  readonly continuation: number;
  /** The start routine of the thread that forked, and its argument, if that
   * was not the main one. */
  readonly root?: { readonly function: number; readonly argument: number };
  /** Where a `vfork` child works in its parent's memory, and what its parent
   * measured that it needs there. */
  readonly slot?: { readonly address: number; readonly prefixBytes: number; readonly scratchBytes: number };
}

const threadChannelAttachmentBrand: unique symbol = Symbol(
  "ThreadChannelAttachment",
);

/**
 * One clone allocation event that may attach exactly one host syscall channel.
 *
 * The Rust kernel chose `tid`. Host launch code may read these immutable values
 * to initialize the thread Worker, but it cannot supply or replace the task
 * identity when attaching the channel. Object identity is validated at runtime;
 * copying these fields does not create another attachment authority.
 */
export interface ThreadChannelAttachment {
  readonly [threadChannelAttachmentBrand]: true;
  readonly pid: number;
  readonly tid: number;
  readonly fnPtr: number;
  readonly argPtr: number;
  readonly stackPtr: number;
  readonly tlsPtr: number;
  readonly ctidPtr: number;
  readonly memory: WebAssembly.Memory;
  /** The thread's own part of that memory. The kernel has made it ready. */
  readonly slot: KernelThreadSlot;
  /** In a memory group, what the thread's Worker needs to find its pages. */
  readonly place?: GroupReplicaLaunch;
}

interface PendingThreadChannelAttachment {
  readonly owner: CentralizedKernelWorker;
  readonly pid: number;
  readonly tid: number;
  readonly memory: WebAssembly.Memory;
  readonly source: ProcessMemorySource;
  attachedChannelOffset?: number;
  attachedChannel?: ChannelInfo;
  readonly creatorChannel: ChannelInfo;
  readonly creatorRequest: FrozenChannelRequest | undefined;
}

interface CloneRollbackState {
  readonly launch: KernelThreadLaunch;
  readonly registration: ProcessRegistration | undefined;
  readonly request: FrozenChannelRequest | undefined;
  readonly memory: WebAssembly.Memory;
  readonly source: ProcessMemorySource;
  readonly origArgs: number[];
  transferred?: boolean;
  readonly cloneAttachment: ThreadChannelAttachment;
  readonly pendingAttachment: PendingThreadChannelAttachment;
}

// Module-private authority store: neither a caller nor a subclass can mint a
// capability or install a forged WeakMap record through the public object.
const pendingThreadChannelAttachments =
  new WeakMap<ThreadChannelAttachment, PendingThreadChannelAttachment>();

function createThreadChannelAttachment(
  owner: CentralizedKernelWorker,
  pid: number,
  tid: number,
  launch: KernelThreadLaunch,
  place: GroupReplicaLaunch | undefined,
  memory: WebAssembly.Memory,
  source: ProcessMemorySource,
  creatorChannel: ChannelInfo,
  creatorRequest: FrozenChannelRequest | undefined,
): {
  attachment: ThreadChannelAttachment;
  pending: PendingThreadChannelAttachment;
} {
  const { slot, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr } = launch;
  const attachment: ThreadChannelAttachment = Object.freeze({
    [threadChannelAttachmentBrand]: true as const, pid, tid, memory, slot, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, place,
  });
  const pending: PendingThreadChannelAttachment = {
    owner, pid, tid, memory, source, creatorChannel, creatorRequest,
  };
  pendingThreadChannelAttachments.set(attachment, pending);
  return { attachment, pending };
}

interface ReservedTransferScratch {
  // A token exists before its pointer/capacity can be validated. Retain it so
  // every non-trapping path can settle the Rust reservation exactly once.
  region: KernelScratchRegion | null;
  token: bigint;
}

interface PendingEntropyRead {
  token: bigint;
  tid: number;
  registration: ProcessRegistration;
  request: object;
  timer: ReturnType<typeof setTimeout> | null;
}
/** A promise, and what settles it. */
function settlement(): { readonly promise: Promise<void>; readonly settle: () => void } {
  let settle!: () => void;
  return { promise: new Promise<void>((resolve) => { settle = resolve; }), settle: () => settle() };
}

interface PendingGroupImageOperation {
  readonly channel: ChannelInfo;
  readonly registration: ProcessRegistration;
  readonly request: FrozenChannelRequest;
  readonly receipt: MemoryGroupTaskReceipt;
  operation?: bigint;
  readonly store: GroupMemoryTransport;
  readonly finished: Promise<void>;
  readonly finish: () => void;
  done: boolean;
}
interface PendingGroupMapping extends PendingGroupImageOperation {
  readonly syscall: number;
  readonly args: readonly bigint[];
  cancel?: number;
  scheduled: boolean;
  ownedMapping?: { dispatch: PlannedBlockingChannelDispatch };
}
interface BlockingRetryDisposition extends FrozenCancellationPointIdentity {
  readonly persistenceBackpressure?: boolean;
  /** Request-local flags such as MSG_DONTWAIT forbid a host-owned park. */
  readonly retryForbiddenByCallFlags: boolean;
  /** Exact first-attempt descriptor policy; never re-resolve after fd reuse. */
  readonly fdWasNonblocking: boolean;
  /** Exact first-attempt socket timeout, captured only for a blocking retry. */
  readonly applicableSocketTimeoutMs: number;
}

interface GenericBlockingRetrySnapshot extends BlockingRetryDisposition {
  readonly kind: "generic-channel";
  readonly syscallNr: number;
  readonly origArgs: number[];
  readonly argDescs: SyscallArgDesc[] | undefined;
  readonly dispatch: PlannedBlockingChannelDispatch;
  readonly retryToken: bigint;
}

/** Original guest addresses; Rust owns any admitted payload and pinned OFD. */
interface GuestIoRequest {
  readonly syscallNr: number;
  readonly origArgs: number[];
  readonly adjustedArgs: readonly ChannelScalarValue[];
}

interface GuestIoBlockingRetrySnapshot extends BlockingRetryDisposition {
  readonly kind: "guest-io";
  readonly syscallNr: number;
  readonly origArgs: number[];
  readonly request: GuestIoRequest;
  readonly retryToken: bigint;
}

interface SelectBlockingRetrySnapshot
  extends FrozenCancellationPointIdentity {
  readonly kind: "select";
  readonly syscallNr: typeof SYS_SELECT | typeof SYS_PSELECT6;
  readonly origArgs: number[];
  readonly nfds: number;
  readonly readPointer: number;
  readonly writePointer: number;
  readonly exceptPointer: number;
  readonly readBytes: Uint8Array | null;
  readonly writeBytes: Uint8Array | null;
  readonly exceptBytes: Uint8Array | null;
  readonly timeoutMs: number;
  readonly maskBytes: Uint8Array | null;
  readonly retryToken: bigint;
}

interface RecordCompactionRetrySnapshot extends FrozenCancellationPointIdentity {
  readonly kind: "record-compaction";
  readonly syscallNr: number;
  readonly origArgs: number[];
  readonly record: Uint8Array;
  readonly retryToken: 0n;
}

type BlockingRetrySnapshot =
  | GenericBlockingRetrySnapshot
  | SelectBlockingRetrySnapshot
  | GuestIoBlockingRetrySnapshot
  | RecordCompactionRetrySnapshot;

interface BlockingRetryWakeTargets {
  readonly readPipeIndex?: number;
  readonly writePipeIndex?: number;
  readonly acceptIndex?: number;
  readonly pollPipeIndices?: readonly number[];
  readonly pollAcceptIndices?: readonly number[];
}

/** Callbacks for fork/exec/exit handling. */
export interface CentralizedKernelCallbacks {
  /**
   * Observe an object in the persistent kernel realm that can retain one
   * process-memory generation. The allocator uses this only for bounded weak
   * retirement telemetry; explicit generation teardown remains authoritative.
   */
  onProcessMemoryTarget?: (
    memory: WebAssembly.Memory,
    target: object,
  ) => void;
  /** Kernel-realm host diagnostics a guest cannot observe through a syscall. */
  onHostDiagnostic?: (diagnostic: HostDiagnostic) => void;
  /** The kgpu device's state after a reset, as the kernel decided it
   * (`GpuDeviceState`, Rust GPU slice 6 ruling H9). */
  onGpuDeviceState?: (state: GpuDeviceState) => void;
  /**
   * Called exactly once when the kernel instance can no longer be used
   * safely by any process.
   *
   * The entry layer must terminate the dedicated kernel Worker. A transfer
   * import trap can strand a Rust-owned global reservation in Executing state,
   * so neither completing one guest with EIO nor continuing to dispatch other
   * channels is a valid recovery boundary.
   */
  onKernelFatal?: (error: Error) => void;

  /** The kernel began to launch a program, for `posix_spawn` or by itself.
   * It answers the host's next program report with what there is to do. */
  onLaunch?: () => void;

  /** The kernel gave up the memory of a memory group, of this size. */
  onGroupMemoryDropped?: (bytes: number) => void;

  /**
   * Called when a process calls clone (thread creation). The callback should
   * spawn a thread Worker sharing the parent's Memory. The Rust kernel has
   * already allocated the task identity. The host creates a one-shot transport
   * proof bound to that exact clone result; the callback may read its fields
   * for Worker initialization, then must consume it with
   * `attachThreadChannel`. It cannot supply or replace the PID/TID.
   * Resolve only after its started or job-control-deferred Worker and memory
   * owners are published in the exact host generation. Success transfers
   * lifetime custody there before the caller's result can be published;
   * rejection retains clone rollback responsibility here.
   */
  onClone?: (attachment: ThreadChannelAttachment) => Promise<void>;

  /**
   * The kernel's kgpu outbox went from empty to non-empty. Called from
   * inside a kernel entry: it must not re-enter the kernel, only schedule a
   * later `drainKgpu()` loop. Without a GPU adapter there is nothing to do:
   * no renderer is set, so no record is ever queued.
   */
  onKgpuKick?: () => void;

  /** Scalar observation after an actual kernel park or host wait registration.
   * Neither a completion nor an execution-stop fence; delivered outside entry. */
  onSyscallBlocked?: (pid: number, tid: number, syscallNr: number, firstArgument: ChannelScalarValue,
    owner: 'kernel' | 'pipe-read' | 'pipe-write') => void;

  /**
   * Called when a process exits. Grouped images first join every exact
   * execution-stop receipt.
   */
  onExit?: (pid: number, exitStatus: number) => void;

  /**
   * Called when a process calls exit_group (terminate all threads).
   * The callback should forcefully terminate all thread workers for the process.
   * Called BEFORE the process exit is processed.
   */
  onExitGroup?: (pid: number) => void;
}

interface TcpListenerBridge {
  server: import("net").Server;
  pid: number;
  port: number;
  connections: Set<import("net").Socket>;
}

interface TcpListenerTarget {
  pid: number;
  fd: number;
  /** Stable kernel accept-queue identity retained even if this fd is closed. */
  acceptWakeIdx?: number;
}

interface TcpListenerRegistrationPlan {
  readonly liveWakeIdx: number;
  readonly oldAlias:
    | Readonly<{ fd: number; acceptWakeIdx?: number }>
    | null;
}

interface ExecFdMirrorPrunePlan {
  readonly tcpListenerTargets: Map<number, TcpListenerTarget[]>;
  readonly tcpListeners: Map<string, TcpListenerBridge>;
  readonly tcpVirtualListenerKeys: Map<number, string>;
  readonly virtualListenerKeysToClose: readonly string[];
  readonly listenerServersToClose: readonly import("net").Server[];
}

interface UdpBindingCleanupPlan {
  readonly udpBindings: Set<string>;
  readonly endpointKeysToUnbind: readonly string[];
}

interface TcpListenerCleanupPlan {
  readonly tcpListenerTargets: Map<number, TcpListenerTarget[]>;
  readonly tcpListeners: Map<string, TcpListenerBridge>;
  readonly tcpVirtualListenerKeys: Map<number, string>;
  readonly virtualListenerKeysToClose: readonly string[];
  readonly listenerServersToClose: readonly import("net").Server[];
}

interface ProcessHostTimerCleanupPlan {
  readonly cancelAlarm: boolean;
  readonly posixTimerIds: readonly number[];
  /** Coherence failure to raise only after every named host handle is retired. */
  readonly mismatch: string | null;
}

/**
 * Module-private observation seams for the legacy scratch-boundary suite.
 *
 * WHY: these callbacks deliberately receive only value-level syscall state,
 * never a KernelWorkerEntryContext. Keeping them in one frozen private record
 * avoids installing mutable method shadows on the authority-bearing worker.
 */
interface ScratchBoundaryTestHooks {
  readonly getPtrWidth?: (pid: number) => 4 | 8;
  readonly guestTidForChannel?: (channel: ChannelInfo) => number;
  readonly afterProcessMemorySnapshot?: (channel: ChannelInfo) => void;
  readonly handleBlockingRetry?: (
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
  ) => void;
  readonly getReadinessDeadline?: (
    channel: ChannelInfo,
    timeoutMs: number,
  ) => number;
  readonly isRegisteredChannel?: (channel: ChannelInfo) => boolean;
  readonly completeChannel?: (
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    argDescs: SyscallArgDesc[] | undefined,
    retVal: ChannelScalarValue,
    errVal: number,
    detachedOutput?: ChannelOutputWrite[],
  ) => void;
  readonly completeChannelRaw?: (
    channel: ChannelInfo,
    retVal: number,
    errVal: number,
  ) => void;
  readonly relistenChannel?: (channel: ChannelInfo) => void;
  readonly sendSignalToProcess?: (
    targetPid: number,
    signum: number,
    queueSignal?: boolean,
  ) => void;
  readonly scheduleWakeBlockedRetries?: () => void;
  readonly retrySyscall?: (channel: ChannelInfo) => void;
}

type DetachedCopybackTestOptions =
  | {
    readonly pid: number;
    readonly registrationWitness: ChannelInfo;
    readonly operation: "read";
    readonly fd: number;
    readonly destination: number;
    readonly requestedLength: number;
    readonly returnValue: number;
    readonly outputBytes?: Uint8Array;
  }
  | {
    readonly pid: number;
    readonly registrationWitness: ChannelInfo;
    readonly operation: "fstat";
    readonly fd: number;
    readonly destination: number;
    readonly outputBytes: Uint8Array;
  }
  | {
    readonly pid: number;
    readonly registrationWitness: ChannelInfo;
    readonly operation: "sched-getparam";
    readonly targetPid: number;
    readonly destination: number;
    readonly outputBytes: Uint8Array;
  };

interface ImmediatePollTimeoutCopybackTestOptions {
  readonly pid: number;
  readonly registrationWitness: ChannelInfo;
  readonly pollfdPointer: number;
  readonly outputBytes: Uint8Array;
}

type CapacityProbeDestination = "null" | "guarded";

interface KernelCapacityProbeResult {
  readonly result: number;
  readonly guardedBytes: Uint8Array;
}

interface MqueueNotificationCapacityProbeTestOptions {
  readonly registrationWitness: ChannelInfo;
  readonly descriptor: number;
  readonly triggerNotification: boolean;
  readonly destination: CapacityProbeDestination;
  readonly capacity: number;
}

interface ThreadTransportStateTestResult {
  readonly channelTidEntries: number;
  readonly activeThreadChannels: number;
}

interface CentralizedKernelWorkerTestAuthority {
  initializeKernelForTest(options: {
    readonly instance: WebAssembly.Instance;
    readonly gate: KernelEntryGate;
    readonly mainScratch: KernelScratchRegion;
    readonly tcpScratch?: KernelScratchRegion;
  }): void;
  configureScratchBoundaryHooksForTest(
    options: ScratchBoundaryTestHooks,
  ): void;
  /** What `host_proc_quiescent_epoch` answers for `pid` now. */
  processQuiescentEpochForTest(pid: number): bigint;
  completeDetachedCopybackForTest(
    options: DetachedCopybackTestOptions,
  ): void;
  completeImmediatePollTimeoutForCopybackTest(
    options: ImmediatePollTimeoutCopybackTestOptions,
  ): void;
  sendSignalForTest(
    targetPid: number,
    signum: number,
    queueSignal?: boolean,
  ): void;
  dequeueSignalForDeliveryForTest(channel: ChannelInfo): number;
  drainWakeupEventsForTest(): void;
  dispatchRegisteredMainChannelForAdvisoryLockTest(pid: number): void;
  probeMqueueNotificationCapacityForTest(
    options: MqueueNotificationCapacityProbeTestOptions,
  ): KernelCapacityProbeResult;
  inspectThreadTransportStateForLifecycleTest(
    pid: number,
  ): ThreadTransportStateTestResult;
  dispatchUntrackedForkForTaskAuthorityTest(
    pid: number,
    registrationWitness: ChannelInfo,
    channelOffset: number,
    origArgs: number[],
  ): void;
  dispatchUntrackedExecForTaskAuthorityTest(
    pid: number,
    registrationWitness: ChannelInfo,
    channelOffset: number,
    origArgs: number[],
  ): void;
  dispatchUntrackedExecveatForTaskAuthorityTest(
    pid: number,
    registrationWitness: ChannelInfo,
    channelOffset: number,
    origArgs: number[],
  ): void;
  dispatchUntrackedThreadExitForTaskAuthorityTest(
    pid: number,
    registrationWitness: ChannelInfo,
    channelOffset: number,
    exitStatus: number,
  ): void;
  dispatchScratchBoundarySyscallForTest(channel: ChannelInfo): void;
  dispatchSpawnForTest(channel: ChannelInfo, origArgs: number[]): void;
  replaceProcessRegistrationForLifecycleTest(options: {
    readonly pid: number;
    readonly memory: WebAssembly.Memory;
    readonly channelOffsets: readonly number[];
    readonly pointerWidth?: 4 | 8;
    readonly tcpListener?: Readonly<{
      readonly fd: number;
      readonly port: number;
    }>;
  }): readonly ChannelInfo[];
  replaceKernelForScratchBoundaryTest(kernel: WasmPosixKernel): void;
  replaceTcpScratchForScratchBoundaryTest(
    scratch: KernelScratchRegion,
  ): void;
}

type CentralizedKernelWorkerTestDouble = CentralizedKernelWorker & {
  readonly testAuthority: CentralizedKernelWorkerTestAuthority;
};

interface KernelWorkerEntryContext {
  readonly instance: WebAssembly.Instance;
  readonly scope: KernelVoidIngressScope;
  /**
   * Schedule protocol work that must complete before any observer or later
   * ingress can run. A throw or non-undefined return poisons this kernel
   * generation, and the remainder of the detached batch is discarded.
   */
  readonly deferProtocolEffect:
    (operation: () => undefined) => undefined;
  /**
   * Start host-owned asynchronous work only after this scope is revoked.
   * Continuations receive no retained entry authority and must validate their
   * exact channel/generation through a fresh ingress before touching Wasm.
   */
  readonly deferProtocolTransactionStart:
    (operation: () => undefined) => undefined;
  /**
   * Reserve one transaction start that the ingress root appends only after
   * every nested helper has returned and ordinary detached effects are known.
   *
   * WHY: a process-resume helper can run inside another syscall's wake drain,
   * before that outer syscall registers its own mailbox publication. Keeping
   * this finalizer lexical to the ingress makes the gate's "transaction start
   * is final" invariant automatic without lending the callback any Wasm
   * authority or reordering ordinary effects.
   */
  readonly deferFinalProtocolTransactionStart:
    (operation: () => undefined) => undefined;
  /**
   * Schedule an observer-only host effect in exact registration order. An
   * observer failure is reported and later records continue; a protocol
   * failure latches the generation fatal and discards the remainder. The
   * callback must not retain kernel scratch or attempt to use this context.
   */
  readonly deferObserverEffect:
    (operation: () => undefined) => undefined;
}

const centralizedKernelWorkerTestCapability = {};

interface CentralizedKernelWorkerTestOptions {
  readonly config?: KernelConfig;
  readonly io?: PlatformIO;
  readonly callbacks?: CentralizedKernelCallbacks;
}

/**
 * @internal Create a private-branded, package-private test double.
 *
 * WHY: focused unit tests exercise private syscall stages without compiling a
 * complete kernel module. A module-secret constructor capability installs one
 * frozen method-only companion while every production instance keeps direct
 * JavaScript `#private` fields and has no test authority property. This helper is
 * deliberately absent from every supported package entry point.
 */
export function createCentralizedKernelWorkerTestDouble(
  options: CentralizedKernelWorkerTestOptions = {},
): CentralizedKernelWorkerTestDouble {
  return Reflect.construct(
    CentralizedKernelWorker,
    [
      options.config ?? {
        maxWorkers: 1,
        dataBufferSize: 65_536,
        useSharedMemory: true,
      },
      options.io ?? ({} as PlatformIO),
      options.callbacks,
      centralizedKernelWorkerTestCapability,
    ],
  ) as CentralizedKernelWorkerTestDouble;
}

function refusedVolume(errno: number): Error {
  const reason = errno === ERRNO.EOPNOTSUPP
    ? "the volume uses the retired SHA-256 format from a development build"
    : errno === ERRNO.EPROTO ? OTHER_ABI_IMAGE
    : `errno ${errno}`;
  return Object.assign(new Error(`kernel refused the KIFS v3 root volume (${reason})`), { errno });
}

const OTHER_ABI_IMAGE = `the image was built for a different kernel ABI than this build runs (ABI ${ABI_VERSION}); rebuild the image`;

export class CentralizedKernelWorker {
  #rootfsCompactionHandler: (() => Promise<void>) | null = null;
  #rootfsCompactionWait: Promise<number> | null = null;

  setRootfsCompactionHandler(handler: () => Promise<void>): void {
    this.#rootfsCompactionHandler = handler;
  }

  #takeRootfsCompactionRequest(entry: KernelWorkerEntryContext): boolean {
    const take = this.#kernelInstanceForEntry(entry).exports.kernel_rootfs_take_compaction_request as (() => number) | undefined;
    return take?.() === 1 && this.#rootfsCompactionHandler !== null;
  }

  /** Run the requested persistent checkpoint once for every waiter; resolves
   * with 0 or the errno the checkpoint failed with. */
  #awaitRootfsCompaction(): Promise<number> {
    let wait = this.#rootfsCompactionWait;
    if (wait === null) {
      let resolve!: (errno: number) => void;
      wait = new Promise<number>(done => { resolve = done; });
      this.#rootfsCompactionWait = wait;
      const finish = (errno: number) => { this.#rootfsCompactionWait = null; resolve(errno); };
      void Promise.resolve().then(() => {
        if (this.#rootfsCompactionHandler === null) throw new Error("The saved computer has no compactor");
        return this.#rootfsCompactionHandler();
      }).then(() => finish(0), error => {
        const errno = typeof error === "object" && error !== null
          ? "code" in error && error.code === "ENOSPC" ? ERRNO.ENOSPC
            : "errno" in error && typeof error.errno === "number" && error.errno > 0 && error.errno !== EAGAIN
              ? error.errno : ERRNO.EIO
          : ERRNO.EIO;
        finish(errno);
      });
    }
    return wait;
  }

  /** The compaction an exec target waits for, when its mapped-file fence or
   * its read met a full persistent journal. */
  storageCompaction(): Promise<number> | null {
    let requested = false;
    this.#runImmediateKernelEntry("take KIFS compaction request", entry => {
      requested = this.#takeRootfsCompactionRequest(entry);
      return undefined;
    });
    return requested ? this.#awaitRootfsCompaction() : null;
  }

  #waitForRootfsCompaction(channel: ChannelInfo, syscallNr: number, origArgs: number[], entry: KernelWorkerEntryContext): void {
    const pending = { ...this.#cancellationPointIdentity(channel), timer: null, channel, pipeIndices: [] };
    this.pendingPollRetries.set(channel, pending);
    // The detached effect only schedules a fresh host microtask. Promise
    // construction and I/O begin after entry/scratch revocation, before an
    // ordinary readiness wake can retire this maintenance wait.
    entry.deferProtocolEffect(() => {
      this.#scheduleMicrotaskListenerRoot("persistent compaction", () => {
        if (this.pendingPollRetries.get(channel) !== pending || this.#kernelFatalError !== null) return;
        void this.#awaitRootfsCompaction().then(errno => {
          // A signal, cancellation or teardown may have retired this exact wait.
          if (this.pendingPollRetries.get(channel) !== pending) return;
          this.pendingPollRetries.delete(channel);
          if (!this.isRegisteredChannel(channel) || this.#kernelFatalError !== null) return;
          if (errno === 0) this.retrySyscall(channel);
          else this.#runOrDeferChannelKernelEntry(channel, "persistent compaction failure", failureEntry => {
            this.completeChannel(channel, syscallNr, origArgs, SYSCALL_ARGS[syscallNr], -1, errno, [], failureEntry);
          });
        });
      });
    });
  }

  #kernel: WasmPosixKernel;
  #kernelEntryGate: KernelEntryGate;
  #statLeasePublisher?: StatLeasePublisher;
  #statLeaseSupported = false;
  #statLeaseToken = 0n;
  #statLeaseBindings = new WeakMap<WebAssembly.Memory, { pid: number; token: bigint }>();

  #statLeaseTokenFor(pid: number, memory: WebAssembly.Memory): bigint | undefined {
    const binding = this.#statLeaseBindings.get(memory);
    return binding?.pid === pid ? binding.token : undefined;
  }

  #revokeStatLeaseBinding(pid: number, memory: WebAssembly.Memory): void {
    if (this.#statLeaseTokenFor(pid, memory) === undefined) return;
    this.#statLeaseBindings.delete(memory);
    this.#statLeasePublisher?.close();
  }

  createStatLeaseBinding(
    pid: number,
    memory: WebAssembly.Memory,
    ptrWidth: 4 | 8,
    module: WebAssembly.Module | undefined,
  ): StatLeaseBinding | undefined {
    if (!this.#statLeaseSupported || ptrWidth !== 4 || !module || !importsStatCache(module)
        || this.#statLeaseToken >= (1n << 64n) - 1n) return;
    // In-thread kernel: direct syscalls change files without this Worker
    // seeing them, so it cannot close a published lease in time.
    if (this.#directSyscallsEnabled
        && getWasmPosixKernelRuntimeAccess(this.#kernel).directTls() !== null) return;
    if (!this.#statLeasePublisher) {
      try {
        this.#statLeasePublisher = new StatLeasePublisher();
      } catch (error) {
        if (!(error instanceof RangeError)) throw error;
        this.#statLeaseSupported = false;
        return;
      }
      this.#kernelEntryGate.setStatLeaseFence(() => this.#statLeasePublisher?.close());
    }
    this.#statLeasePublisher.close();
    const token = ++this.#statLeaseToken;
    this.#statLeaseBindings.set(memory, { pid, token });
    return { buffer: this.#statLeasePublisher.buffer, token };
  }

  #kernelInstance: WebAssembly.Instance | null = null;

  /**
   * Give the kernel the host's current memory and load
   * (`KernelConfig.machineUsage`), which `sysinfo` returns. A host that
   * reports none, or a kernel without `kernel_set_machine_usage`, leaves
   * `sysinfo` failing with ENOSYS.
   */
  #reportMachineUsage(instance: WebAssembly.Instance): void {
    const usage = this.config.machineUsage?.();
    const setUsage = instance.exports.kernel_set_machine_usage as
      | ((totalRam: bigint, freeRam: bigint, load1: number, load5: number, load15: number) => number)
      | undefined;
    if (usage === undefined || typeof setUsage !== "function") return;
    const bytes = (value: number) => BigInt.asUintN(64, BigInt(Math.max(0, Math.floor(value))));
    // Linux's fixed point: the load times 1 << SI_LOAD_SHIFT (16).
    const load = (value: number) => Math.max(0, Math.min(Math.round(value * 65536), 0xffff_ffff)) >>> 0;
    setUsage(
      bytes(usage.totalRam),
      bytes(usage.freeRam),
      load(usage.loads[0]),
      load(usage.loads[1]),
      load(usage.loads[2]),
    );
  }
  #kernelMemory: WebAssembly.Memory | null = null;
  #kernelPointerWidth: 4 | 8 = 4;
  /** The kernel's syscall submit modules, compiled at initialization. */
  #syscallSubmitModules: SyscallSubmitModules | null = null;
  #forkResumeModule: WebAssembly.Module | null = null;
  /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Set on a host whose
   * engine needs retirement checks (retirement-checks.ts). */
  #retirementChecks: {
    readonly module: WebAssembly.Module;
    readonly service: RetirementChecksService;
  } | undefined;
  /** The kernel's fork resume generator Worker, started at the first connection. */
  readonly #forkResumeService: ForkResumeServiceHost;
  /**
   * Compiled fork-resume modules by program (its compiled program module,
   * which fork children inherit) and stack shape. Process Workers report
   * what they compile, and each launch of the program starts with them, so
   * a fork child resuming its parent's stack need not generate. The weak key
   * drops a program's modules with the program.
   */
  readonly #forkResumeModules = new WeakMap<WebAssembly.Module, ForkResumeModuleCache>();
  /**
   * Deferred-resource resolution: the host half of what the `/` image does not
   * carry, addressed by the URI the image recorded, and the scratch store the
   * kernel keeps resolved bytes in. The worker entry hands both in via
   * {@link configureRootfsOverlay} before `init()`; `#maybeLoadKernelRootfs`
   * installs them once the kernel instance exists. The kernel owns the bytes
   * from the first one (`runtime-core::resolved`). Null until configured.
   */
  #rootfsResolution: { resolution: RootfsResolution; store: ResolvedStore } | null = null;
  /**
   * Whether a deferred file or its check is under way, as the kernel last
   * said: work or an alarm begins it, and `KERNEL_WAKE_QUIET` ends it. What
   * the work is and how big a step is are the kernel's.
   */
  #deferredPending = false;
  #backgroundStepScheduled = false;
  #kernelAlarm: ReturnType<typeof setTimeout> | undefined;
  /** Called when something a parked reader waits on settles. */
  readonly #deferredWaiters = new Set<() => void>();
  /**
   * Whether the overlay's `/` mount was configured `nosuid`. Handed in via
   * {@link configureRootfsOverlay}; `#maybeLoadKernelRootfs` publishes it to the
   * kernel (`kernel_set_rootfs_nosuid`) before enabling rootfs authority so an
   * overlay-served setuid/setgid exec target elevates (or, on a nosuid mount,
   * does not) exactly as one on any other mount would. Defaults set-ID
   * honoring.
   */
  #rootfsNosuid = false;
  /**
   * Length of the `/` VFS image, whose positioned reader supplies its bytes.
   *
   * `#maybeLoadKernelRootfs` installs the positioned byte reader and
   * asks the kernel to parse the image itself (`kernel_rootfs_load_image`). The
   * host resolves no names: the kernel mounts the image's own filesystem, walks
   * it, and reads where the image's deferred files are. What the host still
   * supplies is bytes the image does not carry — a URL-backed lazy file's and a
   * lazy archive's — through `#rootfsResolution`. The kernel refuses an image
   * from before KIFS v3; the fix is to rebuild the image.
   *
   * Zero when the entry supplied no image, which is the no-`/` boot. The
   * reader remains available after load for image-backed file content.
   */
  #rootfsImageLength = 0;
  #rootfsFormatVersion: number | undefined;
  /** What the image must be. The kernel checks it before it loads the image. */
  #rootfsImageIntegrity: ImageIntegrity | null = null;
  #rootfsWritebackTimer?: ReturnType<typeof setInterval>;
  /**
   * [RUNTIME-WORKAROUND: WEBKIT-WORKER-WAITASYNC-LOST-WAKE] Every channel
   * listener is an unbounded `Atomics.waitAsync`, and WebKit can strand its
   * result in an idle worker until an unrelated event runs there; this timer
   * is that event.
   *
   * It runs while a channel listener is armed. That also covers the direct
   * syscall doorbell: only a thread that runs guest or kernel code rings it,
   * and such a thread's channel is idle, so its listener is armed. The PCM
   * wake observer needs no bound: in a browser its notify comes from this
   * same Worker (`BrowserPcmMirror`).
   */
  readonly #waitAsyncDeliveryBound = new WaitAsyncDeliveryBound({
    setTimeout: (callback, delayMs) => this.#registerTimeout(callback, delayMs),
    clearTimeout: (timer) => {
      this.#cancelRegisteredTimeout(timer as ReturnType<typeof setTimeout>);
    },
  }, {
    hasWaiters: () => this.pendingChannelListenerCounts.size > 0,
    // [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] The timer kept
    // this Worker's event loop turning; syscalls are no messages, so nothing
    // else has counted them as activity.
    onQuiet: () => { workerEventLoopTurns().noteActivity(); },
  });
  /**
   * A positioned reader over the `/` image, in container coordinates. The
   * worker entry backs it with memory or a positioned storage handle.
   *
   * KERNEL_IMAGE_WINDOW. The kernel reads base-file CONTENT out of the image
   * for the life of the session, so `host_image_read` stays installed after
   * boot. Two properties make that correct:
   *
   *  - *One authority.* The host never decodes the image into a filesystem of
   *    its own; the kernel's in-memory tree holds metadata and copy-on-written
   *    data, and unmodified file content stays in the image source.
   *  - *Immutable bytes.* Nothing on the host writes to the image after boot.
   *    Guest writes land in the kernel's copy-on-write overlay, and a
   *    URL-backed lazy file's bytes are resolved by the host
   *    (`host_resolve_resource`) because the image does not carry them.
   */
  #rootfsImageRead: ((offset: number, dest: Uint8Array) => number) | null = null;
  readonly #rootfsTransportMetadata: StorageMemoryBudget;
  #rootfsTransportDispose: (() => void) | undefined;
  #scratchBoundaryTestHooks: ScratchBoundaryTestHooks | null = null;
  /** ABI version read from the kernel wasm at startup. */
  private kernelAbiVersion: number = 0;
  /**
   * ABI-contract digest read from the kernel wasm's own
   * `kandelo.abi.contract` custom section at startup, or null if the kernel
   * build predates the stamp. Threaded to worker processes so a guest's stamp
   * can be compared against the running kernel's at exec.
   */
  private kernelAbiContractDigest: Uint8Array | null = null;
  private processes = new Map<number, ProcessRegistration>();
  /**
   * Each guest thread's estimated CPU time, kept per syscall channel in
   * milliseconds (`host_task_cpu_time`, `runtime_core::cpu_time`). User time
   * runs from a request's completion to the thread's next request; system
   * time is this worker's kernel entries for the channel. Time parked in a
   * blocking request counts as neither. A thread is counted from its first
   * syscall, which musl makes at once, so Worker startup is not counted.
   */
  #taskCpu = new WeakMap<ChannelInfo, { userMs: number; systemMs: number; runningSince: number | undefined }>();
  /** The kernel entry in progress, whose time is the channel's system time. */
  #cpuSlice: { channel: ChannelInfo; start: number } | undefined = undefined;
  private pendingEntropyReads = new Map<ChannelInfo, PendingEntropyRead>();
  private pendingGroupMappings = new Map<ChannelInfo, PendingGroupMapping>();
  private pendingGroupImageOperations = new Map<ChannelInfo, PendingGroupMapping>();
  /** Detached cleanup remains owned even after its exact channel is removed. */
  private retiringGroupMappings = new Set<PendingGroupMapping>();
  private activeChannels: ChannelInfo[] = [];
  /**
   * Exact channel generations detached from dispatch but whose engine-owned
   * Atomics.waitAsync listener may still need to be woken after its guest
   * Worker has stopped.
   */
  private retiredChannelListeners = new Set<ChannelInfo>();
  private pendingChannelListenerCounts = new Map<ChannelInfo, number>();
  private pendingChannelNativeObservations = new Map<ChannelInfo, Set<NativeI32Observation>>();
  private retiredChannelSettlements = new Map<
    ChannelInfo,
    { promise: Promise<void>; resolve: () => void; notified: boolean }
  >();
  /** Complete old-image transition captured by the successful exec entry. */
  private committedExecTransitions = new Map<number, {
    readonly secureExec: boolean;
    readonly space: ProcessMemorySource;
    readonly retiredChannelOffsets: Set<number>;
  }>();
  /**
   * The one compiler for program and thread modules on this host. Spawn and
   * exec use it here; the host entry uses it for top-level launches and
   * thread modules, and fork children inherit their parent's module.
   */
  readonly wasmModules = new WasmModuleCache({
    rewrite: async (image) => await this.#retirementChecks?.service.rewrite(image),
  });
  /** Compiled shared libraries, one per file version. */
  readonly sharedLibraries = new SharedLibraries({
    version: (path) => retryKernelEntryResult(() => this.rootfsFileVersion(path)),
    // Without the allowance for whole-file reads, as for programs: the process
    // that loads the library has read the same file.
    read: (path) => readRootfsFileWithRetry(this, path),
    admitTranslation: (digest) => retryKernelEntryResult(() => this.admitLibraryTranslation(digest)),
  }, async (library) => await this.#retirementChecks?.service
    .rewrite(library, { wide: detectPtrWidth(library) === 8 }));
  /** Capacity travels with the allocator-owned pointer. */
  #scratchRegion: KernelScratchRegion | null = null;
  #pcmTransportDescriptor: PcmTransportDescriptor | null = null;
  #terminalProcessTeardown = false;
  #pcmWakeObserverGeneration = 0;
  /**
   * Host-side half of the Rust reservation state machine.
   *
   * WHY: kernel imports can reenter JavaScript while an export is running.
   * Keep the complete begin/copy/commit interval exclusive even after Rust
   * has parsed the bytes and released its own reservation lock.
   */
  /**
   * Serialize the global Rust transfer reservation across host reentrancy.
   *
   * A trapped execute intentionally leaves this set. `handleSyscall` latches
   * the whole instance fatal and asks the entry layer to terminate its
   * dedicated Worker; process-local recovery cannot make a global Executing
   * token safe.
   */
  #largeTransferScratchInUse = false;
  /**
   * A fatal latch is stronger than throwing from one waitAsync continuation.
   *
   * WHY: promise and timer callbacks can turn a thrown exception into only an
   * unhandled rejection while other channel listeners remain live. Once set,
   * every dispatch/relisten path becomes inert and the entry callback tears
   * down the dedicated Worker.
   */
  #kernelFatalError: Error | null = null;
  #initialized = false;
  // Dedicated kernel-Worker custody. Public proxies never receive these
  // stores, their capabilities, or their complete physical guest backings.
  #memoryGroupStores = new Map<number, GroupMemoryTransport>();
  #memoryGroupSourceDigests = new MemoryGroupSourceDigests();
  async #prepareMemoryGroupProgram(ownerPid: number, request: number, target: number,
    bytes: ArrayBuffer): Promise<Uint8Array<ArrayBuffer> | null> {
    const identity = await retryKernelEntryResult(() => this.execTargetContentIdentity(ownerPid, target));
    const path = sharedMemoryProgramPath(await this.#memoryGroupSourceDigests.digest(bytes, identity));
    return prepareSdkGroupImage(this as PreparedExecKernel, ownerPid,
      () => this.#execRequestResolveImage(ownerPid, request, path), image => {
      let status = -EIO;
      this.#runImmediateKernelEntry('bind descriptor-backed SDK group image', entry => {
        const previousPid = this.currentHandlePid;
        this.currentHandlePid = ownerPid;
        try {
          // The kernel binds for the group its own launch decision names.
          const bind = this.#kernelInstanceForEntry(entry).exports.kernel_launch_exec_target_bind_image;
          if (typeof bind !== 'function') throw new PreparedExecTargetError('Kernel lacks SDK group image binding', ERRNO.EOPNOTSUPP);
          status = (bind as CallableFunction)(ownerPid, target, image) as number;
        } finally { this.currentHandlePid = previousPid; }
      });
      return status;
    });
  }

  #memoryGroupReplicas = new WeakMap<PreparedGroupReplica, GroupMemoryTransport>();
  #registeredMemoryGroupReplicas = new WeakSet<PreparedGroupReplica>();
  /**
   * Maps a pthread syscall mailbox to its kernel/libc thread id.
   *
   * Each pthread gets a distinct `channelOffset` range inside the process
   * WebAssembly.Memory/SharedArrayBuffer. That offset identifies the host-side
   * transport mailbox; it is enough for the host to find the pending syscall,
   * but it is not the POSIX thread identity the Rust kernel exposes to musl.
   * Before entering `kernel_handle_channel`, the host uses this map to bind the
   * selected mailbox to the current TID so gettid, set_tid_address, per-thread
   * signal masks, directed signals, and thread cleanup apply to the right
   * pthread. A live non-leader TID may own exactly one mailbox;
   * `attachThreadChannel` enforces that one-to-one transport mapping from a
   * host-side, one-shot proof of the kernel's exact clone result.
   */
  /** What this host allows a process. */
  processLimits: Readonly<ProcessMemoryLimits>;
  private channelTids = new Map<string, number>();
  /** Tracks the pid currently being serviced by kernel_handle_channel */
  private currentHandlePid = 0;
  /**
   * Bind the kernel's view of "which thread is executing this syscall" to the
   * already-selected channel. The channel offset is the transport identity; TID
   * is the guest-visible pthread identity used by the kernel/libc ABI.
   *
   * This ambient current-TID value is correct while this host serializes calls
   * into one kernel instance. If kernel dispatch ever becomes concurrent or
   * reentrant for the same instance, this must move into the syscall header or
   * become an explicit `kernel_handle_channel` argument.
   *
   * The exact first channel binds the process leader TID (`pid`). Every other
   * channel must retain the kernel-allocated TID recorded when that channel
   * was attached.
   */
  #bindKernelTidForChannel(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
  ): void {
    const tid = this.channelTids.get(
      `${channel.pid}:${channel.channelOffset}`,
    );
    if (tid !== undefined) {
      this.#bindKernelTid(channel.pid, tid, entry);
      return;
    }
    if (this.isMainProcessChannel(channel)) {
      this.#bindKernelTid(channel.pid, channel.pid, entry);
      return;
    }
    throw this.missingChannelTidError(channel);
  }

  /**
   * Bind host transport metadata to a task identity already owned by Rust.
   * The kernel rejects unknown/mismatched TIDs; accepting a channel mapping
   * never grants the host authority to create an observable thread identity.
   */
  #bindKernelTid(
    pid: number,
    tid: number,
    entry?: KernelWorkerEntryContext,
  ): void {
    const setTid = this.#kernelInstanceIfAvailableForEntry(entry)?.exports
      .kernel_set_current_tid as
      ((pid: number, tid: number) => number) | undefined;
    if (!setTid) {
      throw new Error("Kernel missing kernel_set_current_tid export");
    }
    const result = setTid(pid, tid);
    if (result < 0) {
      throw new KernelTaskBindingError(pid, tid, -result);
    }
  }

  private validateKernelTid(
    pid: number,
    tid: number,
    entry?: KernelWorkerEntryContext,
  ): void {
    const validateTask = this.#kernelInstanceIfAvailableForEntry(entry)?.exports.kernel_validate_task as
      ((pid: number, tid: number) => number) | undefined;
    if (!validateTask) {
      throw new Error("Kernel missing kernel_validate_task export");
    }
    const result = validateTask(pid, tid);
    if (result < 0) {
      throw new KernelTaskBindingError(pid, tid, -result);
    }
  }

  private guestTidForChannel(channel: ChannelInfo): number {
    const testHook = this.#scratchBoundaryTestHooks?.guestTidForChannel;
    if (testHook) return testHook(channel);
    const tid = this.channelTids.get(
      `${channel.pid}:${channel.channelOffset}`,
    );
    if (tid !== undefined) return tid;
    if (this.isMainProcessChannel(channel)) return channel.pid;
    throw this.missingChannelTidError(channel);
  }

  private isMainProcessChannel(channel: ChannelInfo): boolean {
    return this.processes.get(channel.pid)?.channels[0] === channel;
  }

  private missingChannelTidError(channel: ChannelInfo): KernelTaskBindingError {
    return new KernelTaskBindingError(
      channel.pid,
      undefined,
      ESRCH,
      `No kernel-validated TID for non-main channel ${channel.channelOffset} of process ${channel.pid}`,
    );
  }
  /** Alarm timers per process: pid → NodeJS.Timeout */
  private alarmTimers = new Map<number, ReturnType<typeof setTimeout>>();
  /** POSIX timers: "pid:timerId" → {timeout, interval?, signo} */
  private posixTimers = new Map<
    string,
    {
      timeout: ReturnType<typeof setTimeout>;
      interval?: ReturnType<typeof setInterval>;
      /** Re-armed one-shot for an interval longer than an engine timer. */
      longInterval?: ReturnType<typeof setTimeout>;
      signo: number;
    }
  >();
  /** TCP listeners: "pid:fd" → { server, pid, port, connections } */
  private tcpListeners = new Map<string, TcpListenerBridge>();
  /** TCP listener targets: port → listener aliases for round-robin dispatch.
   *  When multiple processes share a listening socket (e.g., nginx master forks
   *  workers), incoming connections are distributed among them. */
  private tcpListenerTargets = new Map<number, TcpListenerTarget[]>();
  /** Virtual-network listener registration key for each shared TCP port. */
  private tcpVirtualListenerKeys = new Map<number, string>();
  /** UDP virtual-network endpoint bindings: "pid:sockIdx" */
  private udpBindings = new Set<string>();
  /** Separate scratch buffer for TCP data pumping */
  #tcpScratchRegion: KernelScratchRegion | null = null;
  /** The kgpu drain/complete staging region, allocated by the first kgpu
   * entry: most kernels never render, and the region is a whole outbox. */
  #kgpuScratchRegion: KernelScratchRegion | null = null;
  /** The kgpu GPU worker's host side, when the embedder configured one
   * (`KernelConfig.kgpu`). It starts its worker on the first kick. */
  readonly #kgpuHost: KgpuHost | null;
  /** Node.js net module (loaded dynamically for browser compatibility) */
  private netModule: typeof import("net") | null = null;
  /**
   * Exact request identity detached before any host-owned park can occur.
   *
   * The guest mailbox flag is cleared as it is captured. Keeping the frozen
   * value here lets unsnapshotted retries retain the first request's identity
   * without rereading bytes that now belong to host/guest handshaking.
   */
  private activeChannelRequests = new Map<
    ChannelInfo,
    FrozenChannelRequest
  >();
  readonly #groupChannelBindings = new Map<ChannelInfo, GroupChannelPlatformBinding>();
  /** Cached kernel memory typed array view (invalidated on memory.grow) */
  /** Pending poll/ppoll retries keyed by exact channel generation. */
  private pendingPollRetries = new Map<ChannelInfo, {
    cancellationPoint: boolean;
    cancellationWakeAllowed: boolean;
    timer: any;  // setImmediate or setTimeout handle
    channel: ChannelInfo;
    pipeIndices: number[];
    acceptIndices?: number[];
    /** Generic write-like fallback that has no targetable pipe token. */
    isWriteRetry?: boolean;
  }>();
  /**
   * Immutable request state for retryable data-transfer syscalls.
   *
   * ChannelInfo object identity is the execution-generation key: exec may
   * reuse both pid and mailbox offset, but it cannot inherit this entry. No
   * value in this map retains a process-memory or kernel-scratch view.
   */
  private blockingRetrySnapshots = new Map<
    ChannelInfo,
    BlockingRetrySnapshot
  >();
  /**
   * Kernel readiness identities captured synchronously beside the first
   * EAGAIN. Retries reuse them instead of resolving a possibly closed/reused
   * numeric descriptor.
   */
  private blockingRetryWakeTargets = new Map<
    ChannelInfo,
    BlockingRetryWakeTargets
  >();
  /** Pending pselect6/select retries keyed by exact channel generation. */
  private pendingSelectRetries = new Map<ChannelInfo, {
    cancellationPoint: boolean;
    cancellationWakeAllowed: boolean;
    timer: any;  // setTimeout or setImmediate handle
    channel: ChannelInfo;
    origArgs: number[];
    /** SYS_SELECT (103) or SYS_PSELECT6 (252). Determines retry-dispatch
     *  target when a wake fires; the two have different time-struct shapes. */
    syscallNr?: number;
  }>();
  /** Flag to coalesce cross-process wakeup microtasks */
  private wakeScheduled = false;
  /** Pending pipe/socket readers: pipeIdx → array of waiting channels.
   * When a read-like syscall returns EAGAIN on a pipe/socket fd, the reader
   * is registered here instead of using a blind setImmediate retry.
   * When a write completes to the same pipe, readers are woken immediately. */
  private pendingPipeReaders = new Map<
    number,
    Array<{
      channel: ChannelInfo;
      pid: number;
      cancellationPoint: boolean;
      cancellationWakeAllowed: boolean;
    }>
  >();
  /** Pending pipe/socket writers: sendPipeIdx → array of waiting channels.
   * When a write-like syscall returns EAGAIN on a pipe/socket fd (buffer full),
   * the writer is registered here. When a read drains the pipe, writers wake. */
  private pendingPipeWriters = new Map<
    number,
    Array<{
      channel: ChannelInfo;
      pid: number;
      cancellationPoint: boolean;
      cancellationWakeAllowed: boolean;
    }>
  >();
  /** Socket timeout timers: channel → timer. When a socket read/write
   * blocks and has SO_RCVTIMEO/SO_SNDTIMEO set, a timer is scheduled
   * to complete the syscall with EAGAIN. Cleared when the operation
   * completes before the timeout. */
  private socketTimeoutTimers = new Map<ChannelInfo, ReturnType<typeof setTimeout>>();
  /** The one host timer that re-enters the kernel at its next park
   * deadline (`kernel_wait_next_timeout_ns`), and when it is due. */
  #kernelWaitTimer: ReturnType<typeof setTimeout> | undefined;
  #kernelWaitDueAt = 0;
  /** Exact channel generations with a cancellation request pending. Set by
   * SYS_THREAD_CANCEL as the pre-enqueue race guard for every host-owned
   * cancellation-point registration. Already-tracked sleep/signal/readiness/
   * advisory/pipe/futex/wait blockers are interrupted immediately; a plain
   * syscall or otherwise untracked target leaves this armed until the thread's
   * next marked cancellation point (the guest pthread bit remains authoritative). */
  private pendingCancels = new Set<ChannelInfo>();
  /** Profiling data: syscallNr → {count, totalTimeMs, retries} */
  private profileData: Map<
    number,
    { count: number; totalTimeMs: number; retries: number }
  > | null = PROFILING ? new Map() : null;
  /**
   * Host-supplied stdin. fd 0 of a spawned (non-PTY) process is the read end
   * of a kernel pipe whose write end the host owns, so a forked child shares
   * the parent's stdin and read offset as POSIX requires. The pipe is bounded;
   * `pending` holds bytes it has not accepted yet, fed as readers drain it.
   * Keyed by pipe, because the pipe outlives the process that created it.
   */
  #hostStdinPipes = new Map<
    number,
    { pending: Uint8Array[]; closeWhenDrained: boolean }
  >();
  readonly #httpAdmission = new HttpRequestAdmission();
  readonly #httpRequests = new Set<(error: Error) => void>();
  /** pid → its host stdin pipe; only routes setStdinData/appendStdinData. */
  #hostStdinPipeByPid = new Map<number, number>();
  /** Pids whose host stdin was fully delivered and its write end closed. */
  #hostStdinDelivered = new Set<number>();
  /** Active TCP connections per process for piggyback flushing */
  private tcpConnections = new Map<
    number,
    Array<{
      sendPipeIdx: number;
      clientSocket: import("net").Socket;
      recvPipeIdx: number;
      schedulePump: () => void;
    }>
  >();
  /**
   * Per process memory, its mutation epoch: changed (from
   * `#memoryRunEpochCounter`) at every event that can release guest code
   * onto the memory or write it on the host's side -- a published or
   * materialized completion, a registered process (including a vfork child
   * borrowing the memory), an attached thread channel, a kernel-published
   * wait completion, and `host_proc_write_bytes`. The kernel reads it
   * through `host_proc_quiescent_epoch` (`#processQuiescentEpoch`) to prove
   * a shared-mapping comparison redundant; see `CleanStamp` in
   * crates/runtime-core/src/memory.rs.
   */
  #memoryRunEpochs = new WeakMap<ProcessMemorySource, number>();
  /**
   * Source of `#memoryRunEpochs` values. One counter for every memory, so an
   * epoch is never reused, even by a memory that replaces another (exec).
   */
  #memoryRunEpochCounter = 0;

  /** PTY index → pid mapping (for draining output after syscalls) */
  private ptyIndexByPid = new Map<number, number>();
  /** Set of active PTY indices to drain after each syscall */
  private activePtyIndices = new Set<number>();
  /** PTY output callbacks: ptyIdx → callback */
  private ptyOutputCallbacks = new Map<number, (data: Uint8Array) => void>();

  private networkListenObserver:
    | ((pid: number, fd: number, port: number) => void)
    | undefined;
  /** KMS stats SAB per CRTC. Slots [0..4] are the GPU worker's presented
   *  frames (frame count, timestamp, width, height, draw µs); slots [5,6]
   *  come from kernel-side `kernel_kms_commit_count` /
   *  `kernel_kms_last_frame_us`; slot 7 = active presenter (4 = the kgpu
   *  presenter, 0 = none); slot 8 = DRM master pid; slot 9 = scanout state
   *  (1 = the CRTC scans out a framebuffer, 0 = it shows nothing: never lit,
   *  or dark); slots 10-15 the presented mode and the rectangle it fills. */
  private kmsStatsViews = new Map<number, Int32Array>();
  /** Embedder-reported display size (device pixels) per CRTC, fed by
   *  `setKmsDisplaySize`. The webgl2-scanout presenter sizes the canvas
   *  drawing buffer to this and lets the GPU scale the framebuffer
   *  texture, instead of scaling an fb-sized bitmap in CSS. Absent →
   *  the canvas tracks the framebuffer size. */
  private kmsDisplaySizes = new Map<number, KmsDisplaySize>();
  /** The connector's preferred mode per CRTC, as the kernel derived it
   *  from the last display report (`kernel_kms_report_display`). Sizes a
   *  drawing buffer that has no framebuffer yet, so it and the mode the
   *  guest reads can never disagree by a pixel. */
  private kmsModeSizes = new Map<number, KmsDisplaySize>();
  constructor(
    private config: KernelConfig,
    private io: PlatformIO,
    private callbacks: CentralizedKernelCallbacks = {},
  ) {
    this.processLimits = {
      maximumPages: config.maxProcessPages ?? PROCESS_MEMORY_DEFAULT_MAX_PAGES,
      threads: config.defaultThreadSlots ?? PROCESS_MEMORY_DEFAULT_THREAD_SLOTS,
    };
    if (new.target !== CentralizedKernelWorker) {
      throw new TypeError(
        "CentralizedKernelWorker does not permit subclass dispatch overrides",
      );
    }
    this.#rootfsTransportMetadata = new StorageMemoryBudget(selectRootfsHostMetadataBytes(config.kernelMaxPages));
    this.#forkResumeService = new ForkResumeServiceHost(
      config.forkResumeServiceWorker,
      () => this.forkResumeModule(),
      () => this.retirementChecksModule(),
    );
    this.#kgpuHost = config.kgpu === undefined ? null : new KgpuHost({
      ...config.kgpu,
      kernel: {
        drain: generation => this.drainKgpu(generation),
        complete: (generation, records) => this.completeKgpu(generation, records),
        readback: (generation, readback) => this.#kgpuReadback(generation, readback),
        workerEvent: (generation, event) => this.#kgpuWorkerEvent(generation, event),
        restart: () => this.#restartKgpuDevice(),
      },
      onDiagnostic: message => this.callbacks.onHostDiagnostic?.({ pid: 0, source: "kgpu", message }),
      onFrame: frame => this.#kgpuFrameStats(frame),
      onDeviceState: state => this.callbacks.onGpuDeviceState?.(state),
    });
    this.#kernel = new WasmPosixKernel(config, io, {
      // Process-lifecycle callbacks are handled by the kernel worker: the
      // kernel returns EAGAIN and JS performs the host-side action.
      getProcessMemory: (pid: number): WebAssembly.Memory | undefined => {
        const registration = this.processes.get(pid);
        // Graphics consumers still interpret offsets natively. Do not lend
        // them a group's physical backing as though it were a guest image.
        return registration?.source instanceof GroupProcessAddressSpace
          ? undefined : registration?.memory;
      },
      getProcessAddressSpace: (pid: number): ProcessMemorySource | undefined =>
        this.processes.get(pid)?.source,
      getProcessQuiescentEpoch: (pid: number): bigint =>
        this.#processQuiescentEpoch(pid),
      onProcessMemoryChanged: (pid: number): void => {
        const source = this.processes.get(pid)?.source;
        if (source) this.#noteGuestMayRun(source);
      },
      growProcessMemory: (pid: number, end: number): number => this.#growProcessMemory(pid, end),
      onProcessMemoryTarget: (
        memory: WebAssembly.Memory,
        target: object,
      ): void => {
        this.callbacks.onProcessMemoryTarget?.(memory, target);
      },
      onHostDiagnostic: (diagnostic: HostDiagnostic): void => {
        this.callbacks.onHostDiagnostic?.(diagnostic);
      },
      // A host-internal fault (for example a DRI release the host could not
      // finish after Rust retired the object) means host state no longer
      // matches the kernel's. Latch the same fatal shutdown a trapped export
      // gets, before the reporter throws: a catch between the fault and the
      // kernel boundary cannot then turn it into a recoverable result.
      onHostFault: (fault: Error): void => {
        this.#failKernelInstance(fault);
      },
      onKgpuKick: (): void => {
        this.#kgpuHost?.onKick();
        this.callbacks.onKgpuKick?.();
      },
      onAlarm: (seconds: number): number => {
        const pid = this.currentHandlePid;
        if (pid === 0) return 0;

        this.cancelAlarmTimerForProcess(pid);

        if (seconds > 0) {
          const timer = this.#registerTimeout(() => {
            if (this.alarmTimers.get(pid) !== timer) return;
            this.alarmTimers.delete(pid);
            // WHY: the timer runs after the syscall import and its Rust entry
            // have both returned. Open a fresh lexical scope instead of
            // letting an asynchronous callback recover ambient Wasm authority.
            this.#runOrDeferKernelEntry(
              `alarm expiry pid=${pid}`,
              (entry) => {
                this.sendSignalToProcess(pid, SIGALRM, true, entry);
                return undefined;
              },
            );
          }, seconds * 1000);
          this.alarmTimers.set(pid, timer);
        }
        return 0;
      },
      onNetListen: (fd: number, port: number, addr: [number, number, number, number]): number => {
        const pid = this.currentHandlePid;
        if (pid === 0) return 0;
        // addr is currently informational; reserved for future per-iface filtering.
        const exactAddr = [...addr] as [number, number, number, number];
        this.#runOrDeferKernelEntry(
          "TCP listener registration",
          (entry) => {
            if (!this.#kernelInstance) {
              throw new Error(
                "Kernel is not initialized for TCP listener registration",
              );
            }
            const preparedPlan = this.#prepareTcpListenerRegistration(
              pid,
              fd,
              port,
              entry,
            );
            // Binding the transport is required for the accepted listen
            // result to remain live; an unexpected throw poisons the batch.
            entry.deferProtocolEffect(() => {
              this.#startTcpListenerHostPhase(
                pid,
                fd,
                port,
                exactAddr,
                preparedPlan,
              );
            });
            entry.deferObserverEffect(() => {
              this.networkListenObserver?.(pid, fd, port);
            });
          },
        );
        return 0;
      },
      onUdpSourceAddress: (destination: [number, number, number, number]): number => {
        const selected = this.io.network?.udpSourceAddress?.(new Uint8Array(destination));
        if (typeof selected === "number") return -selected;
        const address = selected;
        if (address?.length !== 4 || address.every((octet) => octet === 0)) return -ENETUNREACH;
        return ((address[0] << 24) | (address[1] << 16) | (address[2] << 8) | address[3]) >>> 0;
      },
      onUdpBind: (handle: number, addr: [number, number, number, number], port: number): number => {
        const pid = this.currentHandlePid;
        if (pid === 0) return -EINVAL;
        if (!this.io.network?.bindUdp) {
          // An absent external adapter still permits the kernel's wildcard
          // loopback sockets; it cannot authenticate a nonlocal address.
          return addr.every((octet) => octet === 0) ? 0 : -EADDRNOTAVAIL;
        }
        const key = `${pid}:${handle}`;
        const result = this.io.network.bindUdp(
          key,
          new Uint8Array(addr),
          port,
          {
            kernelReceiver: String(pid),
            receive: (datagram) => this.injectUdpDatagram(pid, datagram),
          },
        );
        if (result === 0) this.udpBindings.add(key);
        return result === 0 ? 0 : -result;
      },
      onUdpUnbind: (handle: number): number => {
        const pid = this.currentHandlePid;
        if (pid === 0 || !this.io.network?.unbindUdp) return 0;
        const key = `${pid}:${handle}`;
        this.io.network.unbindUdp(key);
        this.udpBindings.delete(key);
        return 0;
      },
      onPosixTimer: (timerId: number, signo: number, valueMs: number, intervalMs: number): number => {
        const pid = this.currentHandlePid;
        if (pid === 0) return 0;
        const key = `${pid}:${timerId}`;

        // Cancel any existing timer for this slot
        const existing = this.posixTimers.get(key);
        if (existing) {
          this.#cancelRegisteredTimeout(existing.timeout);
          if (existing.interval) clearInterval(existing.interval);
          if (existing.longInterval) {
            this.#cancelRegisteredTimeout(existing.longInterval);
          }
          this.posixTimers.delete(key);
        }

        if (valueMs > 0 || intervalMs > 0) {
          // valueMs > 0 means armed (0 = disarm, kernel ensures >= 1ms for armed timers)
          const delay = Math.max(0, valueMs);
          // #registerTimeout, not setTimeout: an expiry or interval past an
          // engine timer's 2^31-1 ms limit must still fire on time.
          const timeout = this.#registerTimeout(() => {
            const current = this.posixTimers.get(key);
            if (!current || current.timeout !== timeout) return;
            if (!this.processes.has(pid)) {
              this.posixTimers.delete(key);
              return;
            }
            this.firePosixTimer(pid, timerId, signo);

            // Set up repeating interval if needed
            if (intervalMs > MAX_ENGINE_TIMER_DELAY_MS) {
              const rearm = (): void => {
                const next = this.#registerTimeout(() => {
                  const intervalEntry = this.posixTimers.get(key);
                  if (!intervalEntry || intervalEntry.longInterval !== next) {
                    return;
                  }
                  if (!this.processes.has(pid)) {
                    this.posixTimers.delete(key);
                    return;
                  }
                  this.firePosixTimer(pid, timerId, signo);
                  rearm();
                }, intervalMs);
                const entry = this.posixTimers.get(key);
                if (entry?.timeout === timeout) entry.longInterval = next;
                else this.#cancelRegisteredTimeout(next);
              };
              rearm();
            } else if (intervalMs > 0) {
              const iv = setInterval(() => {
                const intervalEntry = this.posixTimers.get(key);
                if (!intervalEntry || intervalEntry.interval !== iv) {
                  clearInterval(iv);
                  return;
                }
                if (!this.processes.has(pid)) {
                  clearInterval(iv);
                  this.posixTimers.delete(key);
                  return;
                }
                this.firePosixTimer(pid, timerId, signo);
              }, intervalMs);
              const entry = this.posixTimers.get(key);
              if (entry?.timeout === timeout) {
                entry.interval = iv;
              } else {
                clearInterval(iv);
              }
            } else {
              this.posixTimers.delete(key);
            }
          }, delay);
          this.posixTimers.set(key, { timeout, signo });
        }
        return 0;
      },
    });
    this.#kernel.setKernelWake((events) => this.#onKernelWake(events), (ms) => this.#onKernelAlarm(ms));
    this.#kernel.setTaskCpuTime((pid, tid) => this.#taskCpuTime(pid, tid));
    // A display machine writes the panes' master slot (8) after each
    // vblank (#afterDisplayVblank). Its GPU worker's clock stops when no
    // flip is pending, so a master that exits is followed by no vblank:
    // publish the kernel's release (and every other change) at once, or
    // the app, which waits for the slot to clear before it hands the
    // display to another program, waits out its deadline (slice 6 Task 8,
    // Task 5 review I1).
    if (config.kgpu !== undefined) {
      this.#kernel.kms.onMasterPidChange = pid => {
        for (const stats of this.kmsStatsViews.values()) if (stats.length > 8) Atomics.store(stats, 8, pid ?? 0);
      };
    }
    const runtimeAccess = getWasmPosixKernelRuntimeAccess(this.#kernel);
    this.#kernelEntryGate = runtimeAccess.gate;
    this.#kernelEntryGate.setFatalHandler((error) => {
      this.#failKernelInstance(error);
    });
    runtimeAccess.setDirectLockHolderName((owner) => this.#directOwnerName(owner));
    runtimeAccess.onGroupMemoryDropped((resource, bytes) => {
      this.#forgetDroppedMemoryGroupStore(resource);
      this.callbacks.onGroupMemoryDropped?.(bytes);
    });

    if (arguments[3] === centralizedKernelWorkerTestCapability) {
      Object.defineProperty(this, "testAuthority", {
        configurable: false,
        enumerable: false,
        writable: false,
        value: this.#createTestAuthority(),
      });
    }
  }

  #createTestAuthority(): CentralizedKernelWorkerTestAuthority {
    const methods: CentralizedKernelWorkerTestAuthority = {
      initializeKernelForTest: (options: {
        readonly instance: WebAssembly.Instance;
        readonly gate: KernelEntryGate;
        readonly mainScratch: KernelScratchRegion;
        readonly tcpScratch?: KernelScratchRegion;
      }): void => {
        if (this.#initialized || this.#kernelInstance !== null) {
          throw new Error("test kernel generation is already initialized");
        }
        const mainOwner = validateKernelScratchRegionOwnership(
          options.mainScratch,
          options.instance,
          "test main scratch",
        );
        let tcpOwner:
          | ReturnType<typeof validateKernelScratchRegionOwnership>
          | undefined;
        if (options.tcpScratch !== undefined) {
          tcpOwner = validateKernelScratchRegionOwnership(
            options.tcpScratch,
            options.instance,
            "test TCP scratch",
          );
          if (
            tcpOwner.memory !== mainOwner.memory
            || tcpOwner.pointerWidth !== mainOwner.pointerWidth
          ) {
            throw new KernelScratchError(
              "test scratch regions do not share one kernel Memory and pointer width",
            );
          }
        }
        validateKernelEntryGateOwnership(options.instance, options.gate);
        options.gate.setFatalHandler((error) => {
          this.#failKernelInstance(error);
        });
        this.#kernelEntryGate = options.gate;
        this.#kernelInstance = options.instance;
        this.#kernelMemory = mainOwner.memory;
        this.#kernelPointerWidth = mainOwner.pointerWidth;
        this.#scratchRegion = mainOwner.region;
        this.#tcpScratchRegion = tcpOwner?.region ?? null;
        this.#largeTransferScratchInUse = false;
        this.#kernelFatalError = null;
        this.#initialized = true;
      },
      processQuiescentEpochForTest: (pid: number): bigint =>
        this.#processQuiescentEpoch(pid),
      configureScratchBoundaryHooksForTest: (options): void => {
        const previous = this.#scratchBoundaryTestHooks;
        // WHY: make replacement atomic and immutable. A test can refine one
        // observation seam without exposing a generic property-name mutation
        // primitive or replacing any method on the sealed worker.
        this.#scratchBoundaryTestHooks = Object.freeze({
          getPtrWidth:
            options.getPtrWidth ?? previous?.getPtrWidth,
          guestTidForChannel:
            options.guestTidForChannel ?? previous?.guestTidForChannel,
          afterProcessMemorySnapshot:
            options.afterProcessMemorySnapshot
              ?? previous?.afterProcessMemorySnapshot,
          handleBlockingRetry:
            options.handleBlockingRetry ?? previous?.handleBlockingRetry,
          getReadinessDeadline:
            options.getReadinessDeadline ?? previous?.getReadinessDeadline,
          isRegisteredChannel:
            options.isRegisteredChannel ?? previous?.isRegisteredChannel,
          completeChannel:
            options.completeChannel ?? previous?.completeChannel,
          completeChannelRaw:
            options.completeChannelRaw ?? previous?.completeChannelRaw,
          relistenChannel:
            options.relistenChannel ?? previous?.relistenChannel,
          sendSignalToProcess:
            options.sendSignalToProcess ?? previous?.sendSignalToProcess,
          scheduleWakeBlockedRetries:
            options.scheduleWakeBlockedRetries
              ?? previous?.scheduleWakeBlockedRetries,
          retrySyscall:
            options.retrySyscall ?? previous?.retrySyscall,
        });
      },
      completeDetachedCopybackForTest: (options): void => {
        // WHY: the options and byte view belong to the test caller. Select an
        // immediate entry before reading either, and consume the detached
        // bytes synchronously in completeChannel so rejection can never leave
        // a queued operation holding caller-owned state.
        this.#runImmediateKernelEntry(
          "detached syscall copy-back test",
          (entry) => {
            const operation = options.operation;
            const channel =
              this.#registeredPendingMainChannelForCopybackTest(
                options.pid,
                options.registrationWitness,
                "detached syscall copy-back test",
              );
            if (operation === "read") {
              const fd = options.fd;
              const destination = options.destination;
              const requestedLength = options.requestedLength;
              const returnValue = options.returnValue;
              const outputValue = options.outputBytes;
              if (
                !Number.isSafeInteger(fd)
                || fd < 0
                || !Number.isSafeInteger(destination)
                || destination < 0
                || !Number.isSafeInteger(requestedLength)
                || requestedLength < 0
                || !Number.isSafeInteger(returnValue)
                || returnValue < 0
                || returnValue > requestedLength
              ) {
                throw new TypeError(
                  "read copy-back test arguments are invalid",
                );
              }
              const destinationRange = this.checkedProcessRange(
                channel,
                destination,
                requestedLength,
                "read copy-back test destination",
              );
              let outputWrites: ChannelOutputWrite[] = [];
              if (returnValue === 0) {
                if (
                  outputValue !== undefined
                  && plainUint8Array(
                    outputValue,
                    "read copy-back test output",
                  ).byteLength !== 0
                ) {
                  throw new TypeError(
                    "EOF copy-back test must not carry output bytes",
                  );
                }
              } else {
                if (outputValue === undefined) {
                  throw new TypeError(
                    "successful read copy-back test requires output bytes",
                  );
                }
                const outputBytes = plainUint8Array(
                  outputValue,
                  "read copy-back test output",
                );
                if (outputBytes.byteLength !== returnValue) {
                  throw new TypeError(
                    "read copy-back test output length does not match return value",
                  );
                }
                outputWrites = [{
                  ptr: destinationRange.pointer,
                  bytes: outputBytes,
                }];
              }
              this.completeChannel(
                channel,
                SYS_READ,
                [fd, destinationRange.pointer, requestedLength],
                SYSCALL_ARGS[SYS_READ],
                returnValue,
                0,
                outputWrites,
                entry,
              );
              return undefined;
            }

            let syscallNr: number;
            let sourceId: number;
            if (operation === "fstat") {
              syscallNr = ABI_SYSCALLS.Fstat;
              sourceId = options.fd;
              if (!Number.isSafeInteger(sourceId) || sourceId < 0) {
                throw new TypeError("fstat copy-back test fd is invalid");
              }
            } else if (operation === "sched-getparam") {
              syscallNr = ABI_SYSCALLS.SchedGetparam;
              sourceId = options.targetPid;
              if (
                !Number.isSafeInteger(sourceId)
                || sourceId < 0
                || sourceId > MAX_KERNEL_TASK_ID
              ) {
                throw new TypeError(
                  "sched_getparam copy-back test pid is invalid",
                );
              }
            } else {
              throw new TypeError(
                "detached copy-back test operation is invalid",
              );
            }

            const destination = options.destination;
            const outputBytes = plainUint8Array(
              options.outputBytes,
              "fixed-record copy-back test output",
            );
            const descriptors = SYSCALL_ARGS[syscallNr];
            const outputDescriptor = descriptors?.[0];
            if (
              descriptors?.length !== 1
              || outputDescriptor === undefined
              || outputDescriptor.argIndex !== 1
              || outputDescriptor.direction !== "out"
              || outputDescriptor.size.type !== "fixed"
              || outputDescriptor.required !== true
            ) {
              throw new Error(
                "generated fixed-record copy-back contract drifted",
              );
            }
            if (
              !Number.isSafeInteger(destination)
              || destination < 0
              || outputBytes.byteLength !== outputDescriptor.size.size
            ) {
              throw new TypeError(
                "fixed-record copy-back test output is invalid",
              );
            }
            const destinationRange = this.checkedProcessRange(
              channel,
              destination,
              outputBytes.byteLength,
              "fixed-record copy-back test destination",
            );
            this.completeChannel(
              channel,
              syscallNr,
              [sourceId, destinationRange.pointer],
              descriptors,
              0,
              0,
              [{
                ptr: destinationRange.pointer,
                bytes: outputBytes,
              }],
              entry,
            );
            return undefined;
          },
        );
      },
      completeImmediatePollTimeoutForCopybackTest: (options): void => {
        // WHY: this seam names exactly poll(2), one pollfd, and timeout zero.
        // It cannot become an arbitrary retry dispatcher, and immediate-only
        // entry prevents a rejected call from replaying caller bytes later.
        this.#runImmediateKernelEntry(
          "immediate poll timeout copy-back test",
          (entry) => {
            const channel =
              this.#registeredPendingMainChannelForCopybackTest(
                options.pid,
                options.registrationWitness,
                "immediate poll timeout copy-back test",
              );
            const pollfdPointer = options.pollfdPointer;
            const outputBytes = plainUint8Array(
              options.outputBytes,
              "immediate poll timeout test output",
            );
            if (
              !Number.isSafeInteger(pollfdPointer)
              || pollfdPointer < 0
              || outputBytes.byteLength !== STRUCT_SIZE_WASM_POLL_FD
            ) {
              throw new TypeError(
                "immediate poll timeout copy-back test output is invalid",
              );
            }
            const pollfdRange = this.checkedProcessRange(
              channel,
              pollfdPointer,
              STRUCT_SIZE_WASM_POLL_FD,
              "immediate poll timeout test pollfd",
            );
            const origArgs = [pollfdRange.pointer, 1, 0];
            const argDescs = SYSCALL_ARGS[SYS_POLL];
            const pollfdDesc = argDescs?.find(
              (desc) => desc.argIndex === 0,
            );
            if (!pollfdDesc) {
              throw new TypeError(
                "immediate poll timeout test has no pollfd descriptor",
              );
            }
            const inputBytes = new Uint8Array(
              channel.memory.buffer,
              pollfdRange.pointer,
              pollfdRange.length,
            ).slice();
            const plannedPollfd = {
              argIndex: 0,
              desc: pollfdDesc,
              processPointer: pollfdRange.pointer,
              scratchOffset: CH_DATA,
              size: pollfdRange.length,
              inputBytes,
            };
            // WHY: production reaches handleBlockingRetry only after the
            // first EAGAIN pass has detached a complete generic-channel plan.
            // This narrow seam must model that same ownership boundary; a
            // timeout-zero shortcut with no snapshot would accidentally
            // bless later retries that reread a mutable guest mailbox.
            this.blockingRetrySnapshots.set(channel, {
              kind: "generic-channel",
              syscallNr: SYS_POLL,
              origArgs: origArgs.slice(),
              argDescs,
              dispatch: {
                syscallNr: SYS_POLL,
                adjustedArgs: [0, 1, 0],
                plannedZeroLengthScratchArgMask: 0,
                plannedScratchWrites: [plannedPollfd],
                plannedChannelScratchArgs: [plannedPollfd],
                plannedChannelCapacity: CH_TOTAL_SIZE,
                schedGetaffinityOutputInvalid: false,
                retryForbiddenByCallFlags: false,
                readinessTimeoutMs: 0,
              },
              retryToken: 0n,
              cancellationPoint: false,
              cancellationWakeAllowed: false,
              retryForbiddenByCallFlags: false,
              fdWasNonblocking: false,
              applicableSocketTimeoutMs: 0,
            });
            this.handleBlockingRetry(
              channel,
              SYS_POLL,
              origArgs,
              [{
                ptr: pollfdRange.pointer,
                bytes: outputBytes,
              }],
              entry,
            );
            return undefined;
          },
        );
      },
      sendSignalForTest: (
        targetPid,
        signum,
        queueSignal = true,
      ): void => {
        this.sendSignalToProcess(targetPid, signum, queueSignal);
      },
      dequeueSignalForDeliveryForTest: (channel): number => {
        if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
        let result: number | undefined;
        this.#runImmediateKernelEntry(
          "signal dequeue test",
          (entry) => {
            result = this.#dequeueSignalForDelivery(channel, entry);
            return undefined;
          },
        );
        if (result === undefined) {
          throw new Error("signal dequeue test did not return a result");
        }
        return result;
      },
      drainWakeupEventsForTest: (): void => {
        // WHY: wake-stream tests must exercise the real Rust event decoder
        // under one exact generation scope. Expose only this argument-free
        // operation; returning the instance, scratch, or a target-bearing
        // dispatcher would reopen the authority boundary that the sealed
        // worker is meant to protect.
        this.#runImmediateKernelEntry(
          "kernel wake-event drain test",
          (entry) => {
            this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
            return undefined;
          },
        );
      },
      dispatchRegisteredMainChannelForAdvisoryLockTest: (pid): void => {
        if (
          !Number.isSafeInteger(pid)
          || pid <= 0
          || pid > MAX_KERNEL_TASK_ID
        ) {
          throw new TypeError(
            "advisory-lock test process ID is invalid",
          );
        }
        const registration = this.processes.get(pid);
        const channel = registration?.channels[0];
        if (
          registration === undefined
          || registration.channels.length !== 1
          || channel === undefined
          || channel.pid !== pid
          || channel.i32View === undefined
          || Atomics.load(channel.i32View, CH_STATUS / KERNEL_ENTRY_I32_BYTES) !== CH_PENDING
        ) {
          throw new Error(
            "advisory-lock test requires one exact pending main channel",
          );
        }
        // WHY: the test owns process Memory but receives no registered channel,
        // kernel instance, export namespace, or scratch lease. Immediate-only
        // entry means a busy generation rejects without retaining `pid` or
        // dispatching the caller's mailbox later.
        this.#runImmediateKernelEntry(
          "advisory-lock registered main-channel test dispatch",
          (entry) => {
            const current = this.processes.get(pid);
            if (
              current !== registration
              || current.channels.length !== 1
              || current.channels[0] !== channel
              || channel.i32View === undefined
              || Atomics.load(channel.i32View, CH_STATUS / KERNEL_ENTRY_I32_BYTES) !== CH_PENDING
            ) {
              throw new Error(
                "advisory-lock test main channel changed before dispatch",
              );
            }
            this.#handleSyscallInner(channel, entry);
            return undefined;
          },
        );
      },
      probeMqueueNotificationCapacityForTest: (options) => {
        const outcome: {
          inputError?: TypeError;
          value?: KernelCapacityProbeResult;
        } = {};
        // WHY: this test seam names one fixed producer and one fixed consumer.
        // Select immediate ingress before reading caller-owned options so a
        // busy rejection neither retains nor later replays their witness.
        this.#runImmediateKernelEntry(
          "mqueue notification capacity probe",
          (entry) => {
            let registrationWitness: ChannelInfo;
            let descriptor: number;
            let triggerNotification: boolean;
            let destination: CapacityProbeDestination;
            let capacity: number;
            try {
              registrationWitness = options.registrationWitness;
              descriptor = options.descriptor;
              triggerNotification = options.triggerNotification;
              destination = options.destination;
              capacity = options.capacity;
            } catch {
              outcome.inputError = new TypeError(
                "mqueue notification capacity probe options are invalid",
              );
              return undefined;
            }
            const channelSnapshot =
              this.#snapshotCapacityProbeMainChannel(
                registrationWitness,
                "mqueue notification capacity probe",
              );
            if (channelSnapshot.inputError !== undefined) {
              outcome.inputError = channelSnapshot.inputError;
              return undefined;
            }
            const validCapacity = destination === "null"
              ? capacity === KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES
              : destination === "guarded"
                && (
                  capacity
                    === KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES - 1
                  || capacity
                    === KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES
                  || capacity
                    === KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES + 1
                );
            if (
              !Number.isSafeInteger(descriptor)
              || descriptor < 0
              || descriptor > MAX_KERNEL_TASK_ID
              || (
                triggerNotification !== true
                && triggerNotification !== false
              )
              || !Number.isSafeInteger(capacity)
              || !validCapacity
            ) {
              outcome.inputError = new TypeError(
                "mqueue notification capacity probe arguments are invalid",
              );
              return undefined;
            }
            const { channel, pointerWidth } = channelSnapshot;

            if (triggerNotification) {
              // WHY the message byte goes in the CALLER's memory:
              // `mq_timedsend`'s buffer is declared KernelDereferenced, so
              // arg 1 is a guest address the kernel reads through the
              // cross-memory primitives. Staging it in kernel scratch and
              // passing a scratch offset — which this probe used to do, back
              // when the host marshalled the message — would now make the
              // kernel read the guest's memory at that offset instead.
              //
              // The channel's own data area is guest memory this host already
              // owns for this channel, so it is the natural place to put one
              // byte without inventing an allocation.
              const messageAddress = channel.channelOffset + CH_DATA;
              new Uint8Array(channel.memory.buffer)[messageAddress] = 0x51;
              const sent = this.#requireMainScratchRegion().withLease(
                (lease) => {
                  lease.fill(0, 0, CH_TOTAL_SIZE);
                  const view = lease.dataView(0, CH_TOTAL_SIZE);
                  view.setUint32(CH_STATUS, CH_PENDING, true);
                  view.setUint32(CH_SYSCALL, SYS_MQ_TIMEDSEND, true);
                  view.setBigInt64(CH_ARGS, BigInt(descriptor), true);
                  view.setBigInt64(
                    CH_ARGS + CH_ARG_SIZE,
                    BigInt(messageAddress),
                    true,
                  );
                  view.setBigInt64(
                    CH_ARGS + 2 * CH_ARG_SIZE,
                    1n,
                    true,
                  );
                  view.setBigInt64(
                    CH_ARGS + 3 * CH_ARG_SIZE,
                    0n,
                    true,
                  );
                  view.setBigInt64(
                    CH_ARGS + 4 * CH_ARG_SIZE,
                    0n,
                    true,
                  );
                  view.setBigInt64(
                    CH_ARGS + 5 * CH_ARG_SIZE,
                    BigInt(pointerWidth),
                    true,
                  );
                  this.#bindKernelTidForChannel(channel, entry);
                  const previousHandlePid = this.currentHandlePid;
                  this.currentHandlePid = channel.pid;
                  try {
                    this.#invokeEntryScratchExport(
                      entry,
                      lease,
                      "kernel_handle_channel",
                      [
                        lease.exportPointer(0, CH_TOTAL_SIZE),
                        CH_TOTAL_SIZE,
                        channel.pid,
                        0n,
                      ],
                    );
                  } finally {
                    this.currentHandlePid = previousHandlePid;
                  }
                  return {
                    value: Number(view.getBigInt64(CH_RETURN, true)),
                    errno: view.getUint32(CH_ERRNO, true),
                  };
                },
              );
              if (sent.value !== 0 || sent.errno !== 0) {
                throw new Error(
                  "mqueue notification capacity probe trigger failed",
                );
              }
            }

            const guardedLength =
              KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES + 2;
            const probe = this.#requireMainScratchRegion().withLease(
              (lease) => {
                lease.fill(0xa5, 0, guardedLength);
                let result: number;
                if (destination === "null") {
                  const drain = this.#kernelInstanceForEntry(entry).exports
                    .kernel_mq_drain_notification as (
                      outPtr: KernelPointer,
                      outCapacity: number,
                    ) => number;
                  result = drain(
                    this.#kernelPointerWidth === 8 ? 0n : 0,
                    capacity,
                  );
                } else {
                  result = this.#invokeEntryScratchExport(
                    entry,
                    lease,
                    "kernel_mq_drain_notification",
                    [
                      lease.exportPointer(1, capacity),
                      capacity,
                    ],
                  );
                }
                return {
                  result,
                  guardedBytes: lease.copyOut(0, guardedLength),
                };
              },
            );
            outcome.value = Object.freeze(probe);
            return undefined;
          },
        );
        if (outcome.inputError !== undefined) throw outcome.inputError;
        if (outcome.value === undefined) {
          throw new Error(
            "mqueue notification capacity probe returned no result",
          );
        }
        return outcome.value;
      },
      inspectThreadTransportStateForLifecycleTest: (pid) => {
        const outcome: {
          inputError?: TypeError;
          value?: ThreadTransportStateTestResult;
        } = {};
        // WHY: unregister cleanup has no public observer for its two
        // host-only pthread ownership indexes. Return only their per-PID
        // aggregate counts so the test can prove retirement without learning
        // or mutating any channel, continuation, or Map. Rust owns clear-TID
        // pointers, so they are intentionally absent from this host observer.
        this.#runImmediateKernelEntry(
          "pthread transport state lifecycle inspection",
          () => {
            if (
              !Number.isSafeInteger(pid)
              || pid <= 0
              || pid > MAX_KERNEL_TASK_ID
            ) {
              outcome.inputError = new TypeError(
                "pthread transport lifecycle pid is invalid",
              );
              return undefined;
            }
            const prefix = `${pid}:`;
            let channelTidEntries = 0;
            let activeThreadChannels = 0;
            for (const [key, tid] of this.channelTids) {
              if (key.startsWith(prefix) && tid !== pid) {
                channelTidEntries++;
              }
            }
            for (const channel of this.activeChannels) {
              if (channel.pid !== pid) continue;
              const tid = this.channelTids.get(
                `${pid}:${channel.channelOffset}`,
              );
              if (tid !== undefined && tid !== pid) {
                activeThreadChannels++;
              }
            }
            outcome.value = Object.freeze({
              channelTidEntries,
              activeThreadChannels,
            });
            return undefined;
          },
        );
        if (outcome.inputError !== undefined) throw outcome.inputError;
        if (outcome.value === undefined) {
          throw new Error(
            "pthread transport lifecycle inspection returned no result",
          );
        }
        return outcome.value;
      },
      dispatchUntrackedForkForTaskAuthorityTest: (
        pid,
        registrationWitness,
        channelOffset,
        origArgs,
      ): void => {
        const outcome: { inputError?: TypeError } = {};
        this.#runImmediateKernelEntry(
          "untracked fork task-authority test",
          (entry) => {
            const channelSnapshot =
              this.#snapshotUntrackedTaskAuthorityChannel(
                pid,
                registrationWitness,
                channelOffset,
              );
            if (channelSnapshot.inputError !== undefined) {
              outcome.inputError = channelSnapshot.inputError;
              return undefined;
            }
            const argsSnapshot =
              this.#snapshotTaskAuthorityTestArgs(origArgs, 1);
            if (argsSnapshot.inputError !== undefined) {
              outcome.inputError = argsSnapshot.inputError;
              return undefined;
            }
            this.handleFork(
              channelSnapshot.channel,
              SYS_FORK,
              argsSnapshot.args,
              PROCESS_FORK_MODE_FORK,
              entry,
            );
            return undefined;
          },
        );
        if (outcome.inputError !== undefined) throw outcome.inputError;
      },
      dispatchUntrackedExecForTaskAuthorityTest: (
        pid,
        registrationWitness,
        channelOffset,
        origArgs,
      ): void => {
        const outcome: { inputError?: TypeError } = {};
        this.#runImmediateKernelEntry(
          "untracked exec task-authority test",
          (entry) => {
            const channelSnapshot =
              this.#snapshotUntrackedTaskAuthorityChannel(
                pid,
                registrationWitness,
                channelOffset,
              );
            if (channelSnapshot.inputError !== undefined) {
              outcome.inputError = channelSnapshot.inputError;
              return undefined;
            }
            const argsSnapshot =
              this.#snapshotTaskAuthorityTestArgs(origArgs, 3);
            if (argsSnapshot.inputError !== undefined) {
              outcome.inputError = argsSnapshot.inputError;
              return undefined;
            }
            this.#handleExec(
              channelSnapshot.channel,
              SYS_EXECVE,
              argsSnapshot.args,
              entry,
            );
            return undefined;
          },
        );
        if (outcome.inputError !== undefined) throw outcome.inputError;
      },
      dispatchUntrackedExecveatForTaskAuthorityTest: (
        pid,
        registrationWitness,
        channelOffset,
        origArgs,
      ): void => {
        const outcome: { inputError?: TypeError } = {};
        this.#runImmediateKernelEntry(
          "untracked execveat task-authority test",
          (entry) => {
            const channelSnapshot =
              this.#snapshotUntrackedTaskAuthorityChannel(
                pid,
                registrationWitness,
                channelOffset,
              );
            if (channelSnapshot.inputError !== undefined) {
              outcome.inputError = channelSnapshot.inputError;
              return undefined;
            }
            const argsSnapshot =
              this.#snapshotTaskAuthorityTestArgs(origArgs, 5);
            if (argsSnapshot.inputError !== undefined) {
              outcome.inputError = argsSnapshot.inputError;
              return undefined;
            }
            this.#handleExec(
              channelSnapshot.channel,
              SYS_EXECVEAT,
              argsSnapshot.args,
              entry,
            );
            return undefined;
          },
        );
        if (outcome.inputError !== undefined) throw outcome.inputError;
      },
      dispatchUntrackedThreadExitForTaskAuthorityTest: (
        pid,
        registrationWitness,
        channelOffset,
        exitStatus,
      ): void => {
        const outcome: { inputError?: TypeError } = {};
        this.#runImmediateKernelEntry(
          "untracked pthread exit task-authority test",
          (entry) => {
            const channelSnapshot =
              this.#snapshotUntrackedTaskAuthorityChannel(
                pid,
                registrationWitness,
                channelOffset,
              );
            if (channelSnapshot.inputError !== undefined) {
              outcome.inputError = channelSnapshot.inputError;
              return undefined;
            }
            if (!Number.isSafeInteger(exitStatus)) {
              outcome.inputError = new TypeError(
                "task-authority pthread exit status is invalid",
              );
              return undefined;
            }
            this.handleExit(
              channelSnapshot.channel,
              SYS_EXIT,
              [exitStatus],
              entry,
            );
            return undefined;
          },
        );
        if (outcome.inputError !== undefined) throw outcome.inputError;
      },
      dispatchScratchBoundarySyscallForTest: (channel): void => {
        // WHY: the boundary suite needs to exercise the exact private
        // dispatch stage, including failures that the outer channel listener
        // normally catches. Consume the same request-header identity as
        // production, but deliberately bypass stopped-process deferral and
        // outer fatal conversion so those independent lifecycle contracts
        // remain directly observable in this test seam.
        this.#runImmediateKernelEntry(
          "scratch-boundary test syscall",
          (entry) => {
            if (!this.#captureChannelRequest(channel, entry)) return undefined;
            this.#handleSyscallInner(channel, entry);
            return undefined;
          },
        );
      },
      dispatchSpawnForTest: (channel, origArgs): void => {
        this.#runImmediateKernelEntry("spawn test", (entry) => {
          this.#handleSpawn(channel, origArgs, entry);
          return undefined;
        });
      },
      replaceProcessRegistrationForLifecycleTest: (options) => {
        // WHY: this companion mutates the exact process-registration
        // generation observed by lifecycle callbacks. Read and validate every
        // caller-owned property only while the host-operation barrier is held,
        // then publish the replacement in one synchronous commit.
        let registeredPid = 0;
        let listener:
          | Readonly<{ fd: number; port: number }>
          | undefined;
        const staged = this.#kernelEntryGate.runSerializedHostOperation(
          "lifecycle test process registration replacement",
          () => {
            if (!this.#initialized || this.#kernelInstance === null) {
              throw new Error("test kernel generation is not initialized");
            }
            const pid = options.pid;
            const memory = options.memory;
            const pointerWidth = options.pointerWidth ?? 4;
            const channelOffsets = [...options.channelOffsets];
            const requestedListener = options.tcpListener;
            if (
              !Number.isSafeInteger(pid)
              || pid <= 0
              || pid > MAX_KERNEL_TASK_ID
            ) {
              throw new TypeError("lifecycle test pid is invalid");
            }
            if (pointerWidth !== 4 && pointerWidth !== 8) {
              throw new TypeError(
                "lifecycle test pointer width is invalid",
              );
            }
            if (
              requestedListener !== undefined
              && (
                !Number.isSafeInteger(requestedListener.fd)
                || requestedListener.fd < 0
                || !Number.isSafeInteger(requestedListener.port)
                || requestedListener.port < 0
                || requestedListener.port > 0xffff
              )
            ) {
              throw new TypeError(
                "lifecycle test TCP listener identity is invalid",
              );
            }
            if (memory === this.#kernelMemory) {
              throw new TypeError(
                "lifecycle process Memory must not be kernel Memory",
              );
            }
            const memoryBuffer = memory.buffer;
            const memoryBytes = new Uint8Array(memoryBuffer);
            const channels: ChannelInfo[] = [];
            for (
              let index = 0;
              index < channelOffsets.length;
              index++
            ) {
              const channelOffset = channelOffsets[index]!;
              if (
                !Number.isSafeInteger(channelOffset)
                || channelOffset < 0
                || channelOffset % KERNEL_ENTRY_I32_BYTES !== 0
                || channelOffset
                  > memoryBytes.byteLength - CH_TOTAL_SIZE
              ) {
                throw new TypeError(
                  "lifecycle test channel is outside process memory",
                );
              }
              channels.push({
                  pid,
                  memory,
                  source: memory,
                  channelOffset,
                  i32View: new Int32Array(
                    memoryBuffer,
                    channelOffset,
                  ),
                  consecutiveSyscalls: 0,
                } satisfies ChannelInfo);
            }
            const exposedChannels: ChannelInfo[] = [];
            for (let index = 0; index < channels.length; index++) {
              exposedChannels.push(channels[index]!);
            }
            registeredPid = pid;
            listener = requestedListener === undefined
              ? undefined
              : Object.freeze({
                  fd: requestedListener.fd,
                  port: requestedListener.port,
                });
            return {
              pid, memory, pointerWidth, channels,
              exposedChannels: Object.freeze(exposedChannels),
            };
          },
        );
        let generationError: Error | undefined;
        this.#runImmediateKernelEntry(
          "lifecycle test process generation registration",
          (entry) => {
            const execGeneration = this.#processExecGenerationWithinKernelEntry(
              staged.pid, entry,
            );
            if (execGeneration instanceof Error) {
              generationError = execGeneration;
              return undefined;
            }
            const registration: ProcessRegistration = {
              pid: staged.pid, memory: staged.memory, source: staged.memory, channels: staged.channels,
              execGeneration, borrowedAddressSpace: false,
              ptrWidth: staged.pointerWidth,
            };
            Object.defineProperty(registration, "execGeneration", {
              value: execGeneration,
              writable: false, configurable: false, enumerable: true,
            });
            entry.deferProtocolEffect(() => {
              const previous = this.processes.get(staged.pid);
              for (const channel of previous?.channels ?? []) {
                this.channelTids.delete(`${channel.pid}:${channel.channelOffset}`);
              }
              this.processes.set(staged.pid, registration);
              for (const channel of staged.channels) {
                this.channelTids.set(`${channel.pid}:${channel.channelOffset}`, staged.pid);
              }
            });
          },
        );
        if (generationError !== undefined) throw generationError;
        const channels = staged.exposedChannels;
        if (listener !== undefined) {
          const exactListener = listener;
          // WHY: the optional listener setup carries only validated scalars
          // out of the host-registration barrier and then follows the exact
          // production entry/host-phase split. No test receives a listener
          // map, kernel view, or generic mutation primitive.
          this.#runImmediateKernelEntry(
            "TCP listener fork lifecycle test registration",
            (entry) => {
              const plan = this.#prepareTcpListenerRegistration(
                registeredPid,
                exactListener.fd,
                exactListener.port,
                entry,
              );
              entry.deferProtocolEffect(() => {
                this.#startTcpListenerHostPhase(
                  registeredPid,
                  exactListener.fd,
                  exactListener.port,
                  [0, 0, 0, 0],
                  plan,
                );
                return undefined;
              });
              return undefined;
            },
          );
        }
        return channels;
      },
      replaceKernelForScratchBoundaryTest: (kernel): void => {
        if (!(kernel instanceof WasmPosixKernel)) {
          throw new TypeError(
            "scratch-boundary test kernel must be a WasmPosixKernel",
          );
        }
        this.#kernel = kernel;
      },
      replaceTcpScratchForScratchBoundaryTest: (scratch): void => {
        if (this.#kernelInstance === null || this.#kernelMemory === null) {
          throw new Error("test kernel generation is not initialized");
        }
        const owner = validateKernelScratchRegionOwnership(
          scratch,
          this.#kernelInstance,
          "replacement test TCP scratch",
        );
        if (
          owner.memory !== this.#kernelMemory
          || owner.pointerWidth !== this.#kernelPointerWidth
        ) {
          throw new KernelScratchError(
            "replacement test TCP scratch belongs to another kernel generation",
          );
        }
        this.#tcpScratchRegion = owner.region;
      },
    };
    const authority = Object.create(
      null,
    ) as CentralizedKernelWorkerTestAuthority;
    const methodEntries = Object.entries(methods);
    for (let index = 0; index < methodEntries.length; index++) {
      const [name, value] = methodEntries[index]!;
      Object.defineProperty(authority, name, {
        configurable: false,
        enumerable: true,
        writable: false,
        value,
      });
    }
    return Object.freeze(authority);
  }

  /**
   * Permanently stop dispatch through an instance whose global Rust state can
   * no longer be proven reusable.
   */
  failPersistenceWriter(error: Error): void {
    this.#failKernelInstance(error);
  }

  #failKernelInstance(error: Error): void {
    this.#statLeasePublisher?.close();
    if (this.#kernelFatalError !== null) return;
    this.#kernelEntryGate.fail(error);
    this.#kernelFatalError = error;
    this.stopRootfsWriteback();
    // [RUNTIME-WORKAROUND: WEBKIT-WORKER-WAITASYNC-LOST-WAKE] A failed
    // instance dispatches nothing, so no listener needs bounded delivery.
    this.#waitAsyncDeliveryBound.stop();
    this.#httpAdmission.close(error);
    for (const refuse of this.#httpRequests) refuse(error);
    this.#initialized = false;
    for (const { reject } of this.#diskWaiters.splice(0)) reject(error);
    for (const store of this.#memoryGroupStores.values()) store.close();
    // The GPU worker may still hold views of group memory; stop it. No
    // device reset follows: the kernel generation is gone.
    void this.#kgpuHost?.terminate().catch(() => {});
    this.#forkResumeService.terminate();
    this.#retirementChecks?.service.terminate();
    // A poisoned generation can never execute or explicitly settle a parked
    // request again. Drop every detached snapshot synchronously so neither
    // guest memory nor a future kernel generation remains retained.
    this.blockingRetrySnapshots.clear();
    this.blockingRetryWakeTargets.clear();
    this.activeChannelRequests.clear();
    this.stopPolling();
    for (const channel of this.activeChannels) {
      channel.handling = true;
    }
    // WHY: this method is reachable from an export catch while the exact
    // void-ingress scope is still unwinding. The fatal latch is synchronous,
    // but the host observer must run only after every entry token is revoked.
    this.#scheduleMicrotaskListenerRoot(
      "kernel fatal observer",
      () => {
        try {
          this.callbacks.onKernelFatal?.(error);
        } catch (callbackError) {
          // The latch already prevents further dispatch. Keep an entry-layer
          // reporting failure visible without reopening the poisoned instance.
          console.error(
            "[kernel-worker] onKernelFatal callback failed:",
            callbackError,
          );
        }
      },
      true,
    );
  }

  /**
   * Hand the kernel's rootfs the `/` image and its deferred resolution. Called by the
   * worker entry, which owns the image byte source, before {@link init}.
   * `#maybeLoadKernelRootfs` applies them once the kernel instance exists. A no-op path when there is no `/` image (the
   * entry simply never calls this).
   *
   * The kernel parses the image itself. The host supplies bytes, not a tree.
   */
  configureRootfsOverlay(
    resolution: RootfsResolution,
    store: ResolvedStore,
    rootNosuid: boolean | undefined,
    imageLength: number,
    /** Read at a CONTAINER offset; `0` at or past the end. Positioned rather
     *  than a whole-body callback, so a backend need not hold the body as one
     *  addressable buffer. */
    imageRead: (offset: number, dest: Uint8Array) => number,
    deferredDispose?: () => void,
    integrity?: ImageIntegrity,
  ): void {
    if (integrity !== undefined && !isImageIntegrity(integrity)) throw new Error("rootfs image integrity metadata is invalid");
    this.configureRootfsTransport(resolution, store, rootNosuid, deferredDispose);
    if (!Number.isSafeInteger(imageLength) || imageLength <= 0) {
      throw new Error("rootfs image length must be a positive safe integer");
    }
    this.#rootfsImageLength = imageLength;
    this.#rootfsImageRead = imageRead;
    this.#rootfsImageIntegrity = integrity ?? null;
  }

  /** Whether the kernel serves `/`, rather than a directory of the host. */
  get servesRoot(): boolean {
    return this.#rootfsResolution !== null;
  }

  configureRootfsTransport(
    resolution: RootfsResolution,
    store: ResolvedStore,
    rootNosuid: boolean | undefined,
    deferredDispose?: () => void,
  ): void {
    this.#rootfsTransportDispose?.();
    this.#rootfsTransportDispose = deferredDispose;
    this.#rootfsResolution = { resolution, store };
    this.#rootfsNosuid = rootNosuid === true;
  }

  setRootfsExportLazyResolver(resolve: (uri: string) => URL): void {
    this.#kernel.setRootfsExportLazyResolver(resolve);
  }

  /**
   * The kernel calls a deferred-resource resolution feeds: resolved bytes,
   * restarts and outcomes. Each call is one kernel entry, run on a later task
   * of this Worker and in order with the kernel's other ingress.
   *
   * WHY: a transfer runs on its own schedule, between syscalls, audio frames
   * and timers. A direct call from it would enter the kernel while other
   * ingress is queued, which the entry gate refuses, and the transfer would
   * fail with bytes the kernel never saw. Taking a later task also bounds the
   * work: a resource that arrives as one giant chunk is handed over in small
   * pieces with other work between them.
   */
  rootfsResolutionKernel(): ResolutionKernel {
    return {
      resolveData: (request, bytes) => this.#resolutionEntry(
        "deferred resolution data",
        (entry) => {
          return this.#requireMainScratchRegion().withLease((lease) => {
            lease.copyFrom(bytes, 0, 0, bytes.byteLength);
            return this.#invokeEntryScratchExport(entry, lease, "kernel_resolve_data", [
              request, lease.exportPointer(0, bytes.byteLength), bytes.byteLength,
            ]);
          });
        },
      ),
      resolveEnd: (request, status, retryAfterMs) => this.#resolutionEntry(
        "deferred resolution end",
        (entry) => {
          const end = this.#kernelInstanceForEntry(entry).exports
            .kernel_resolve_end as (request: number, status: number, retryAfterMs: number) => number;
          const retryAfter = retryAfterMs ?? 0xffff_ffff;
          return end(request, status, retryAfter);
        },
      ),
    };
  }

  /**
   * Run `call` as one kernel entry on a later task, settling with its result.
   * After a fatal kernel failure the entry never runs and the result never
   * settles: the kernel generation is gone, and its teardown ends transfers.
   */
  #resolutionEntry(
    label: string,
    call: (entry: KernelWorkerEntryContext) => number,
  ): Promise<number> {
    return new Promise((resolve, reject) => {
      setImmediate(() => {
        this.#runOrDeferKernelEntry(label, (entry) => {
          try {
            resolve(call(entry));
          } catch (error) {
            reject(error);
            this.#rethrowKernelEntryFatal(error);
          }
          return undefined;
        });
      });
    });
  }

  /**
   * `host_kernel_wake`. This runs inside a kernel call, so it only records
   * the events and schedules; steps run later, on their own tasks.
   */
  #onKernelWake(events: number): void {
    if ((events & KERNEL_WAKE_BACKGROUND) !== 0) {
      this.#deferredPending = true;
      this.#scheduleBackgroundStep();
    }
    if ((events & KERNEL_WAKE_QUIET) !== 0) this.#deferredPending = false;
    if ((events & (KERNEL_WAKE_SETTLED | KERNEL_WAKE_QUIET)) !== 0) this.#settleDeferredWaiters();
  }

  /** `host_kernel_alarm`, under the same limits as {@link #onKernelWake}. */
  #onKernelAlarm(milliseconds: number): void {
    this.#deferredPending = true;
    this.#cancelRegisteredTimeout(this.#kernelAlarm);
    this.#kernelAlarm = this.#registerTimeout(
      () => this.#scheduleBackgroundStep(), Math.min(milliseconds, 0x7fff_ffff));
  }

  /**
   * Run one kernel background step as its own kernel entry, on its own task,
   * and schedule the next while the kernel reports more. Yielding between
   * steps is the host's part of the bound: each step is small, and other work
   * runs between them. Each step is ordinary ingress, queued behind any other.
   */
  #scheduleBackgroundStep(): void {
    if (this.#backgroundStepScheduled) return;
    this.#backgroundStepScheduled = true;
    setImmediate(() => {
      this.#runOrDeferKernelEntry("kernel background step", (entry) => {
        this.#backgroundStepScheduled = false;
        try {
          const step = this.#kernelInstanceForEntry(entry).exports
            .kernel_background_step as () => number;
          this.#onKernelWake(step());
        } catch (error) {
          this.#rethrowKernelEntryFatal(error);
          this.#onKernelWake(KERNEL_WAKE_QUIET);
          console.error("Kernel background step failed", error);
        }
        return undefined;
      });
    });
  }

  #settleDeferredWaiters(): void {
    for (const settle of [...this.#deferredWaiters]) settle();
  }

  rootfsTransportMetadataBudget(): StorageMemoryBudget {
    return this.#rootfsTransportMetadata;
  }

  /** Whether the kernel keeps `/` in the files of a saved computer. */
  get hasSavedDisk(): boolean {
    return this.#savedDisk !== null;
  }

  #savedDisk: { journaled: boolean } | null = null;
  #diskWaiters: { resolve(): void; reject(error: Error): void }[] = [];

  /** Open the saved computer in `directory`, or make one. */
  async openSavedComputer(directory: DiskDirectory, options: SavedComputerOptions): Promise<void> {
    const { disk, report } = options;
    const files = new DiskFiles(this.#kernel.openFiles, directory, {
      name: (request, name) => this.#resolutionEntry("disk file name", (entry) => {
        const bytes = new TextEncoder().encode(name);
        return this.#requireMainScratchRegion().withLease((lease) => {
          lease.copyFrom(bytes, 0, 0, bytes.byteLength);
          return this.#invokeEntryScratchExport(entry, lease, "kernel_disk_name",
            [request, lease.exportPointer(0, bytes.byteLength), bytes.byteLength]);
        });
      }),
      reply: (request, answer) => this.#resolutionEntry("disk file answer", (entry) => {
        const reply = this.#kernelInstanceForEntry(entry).exports.kernel_disk_reply as
          (request: number, answer: number) => number;
        return reply(request, answer);
      }),
    }, storageErrno);
    let failure: Error | undefined;
    this.#kernel.setDisk({
      files,
      loadImage: () => {
        try {
          this.loadConfiguredRootfs();
          options.imageLoaded?.();
        } catch (error) { failure = error as Error; throw error; }
      },
      note: report,
      done: (operation, how, detail) => this.#onDiskDone(operation, how, detail),
    });
    const digest = disk?.installImageSha256;
    const flags = (disk?.installImageSha256 !== undefined ? DISK_OPEN_INSTALL : disk !== undefined ? DISK_OPEN_WITHOUT_IMAGE : 0)
      | (options.requireExisting ? DISK_OPEN_REQUIRE_EXISTING : 0)
      | (digest !== undefined ? DISK_OPEN_HAS_BASE : 0)
      | (this.#rootfsNosuid ? DISK_OPEN_NOSUID : 0);
    const base = sha256Words(digest ?? "0".repeat(64));
    await this.#diskOperation("open the saved computer", () => {
      let status = -EIO;
      this.#runImmediateKernelEntry("open the saved computer", (entry) => {
        const instance = this.#kernelInstanceForEntry(entry);
        failure = this.#configureRootfs(instance);
        if (failure !== undefined) return;
        const open = instance.exports.kernel_disk_open as (...args: number[]) => number;
        status = open(flags, ...base);
      });
      return status;
    }).catch((error: unknown) => { throw failure ?? error; });
    this.setRootfsCompactionHandler(() => this.compactSavedDisk());
  }

  /** Compact the disk now, or wait for the compaction under way. */
  compactSavedDisk(): Promise<void> {
    return this.#diskOperation("compact the saved computer", () => {
      let status = -EIO;
      this.#runImmediateKernelEntry("compact the saved computer", (entry) => {
        const compact = this.#kernelInstanceForEntry(entry).exports.kernel_disk_compact as () => number;
        status = compact();
      });
      return status;
    });
  }

  /** Start no compaction any more, and wait for the one under way. */
  async stopSavedDisk(): Promise<void> {
    if (this.#savedDisk === null || this.#kernelFatalError !== null) return;
    let running = 0;
    this.#runImmediateKernelEntry("stop compacting", (entry) => {
      const stop = this.#kernelInstanceForEntry(entry).exports.kernel_disk_stop as () => number;
      running = stop();
    });
    // Its end was reported already.
    if (running === 1) await this.#diskDone().catch(() => {});
  }

  #diskDone(): Promise<void> {
    return new Promise((resolve, reject) => { this.#diskWaiters.push({ resolve, reject }); });
  }

  /** `start` gives 0 or a negated errno. */
  #diskOperation(label: string, start: () => number): Promise<void> {
    // It can end before the call that starts it returns.
    const done = this.#diskDone();
    const waiter = this.#diskWaiters[this.#diskWaiters.length - 1]!;
    let status = -EIO;
    try {
      status = start();
      if (status !== 0) waiter.reject(new KernelScratchError(`Could not ${label} (errno ${-status})`, -status));
    } catch (error) {
      waiter.reject(error instanceof Error ? error : new Error(String(error)));
    }
    if (status !== 0) this.#diskWaiters = this.#diskWaiters.filter((other) => other !== waiter);
    return done;
  }

  /** `host_disk_done`. This runs inside a kernel call, so everything that follows waits for a later turn. */
  #onDiskDone(operation: number, how: number, detail: number): void {
    const waiters = this.#diskWaiters;
    this.#diskWaiters = [];
    const opening = operation === 0;
    const ended = how === DISK_DONE_MOUNTED;
    if (ended) this.#savedDisk = { journaled: detail === 1 };
    const failure = ended ? null : this.#diskFailure(how, detail);
    void Promise.resolve().then(() => {
      if (failure instanceof UnconfirmedDiskError) this.failPersistenceWriter(failure);
      if (opening && ended) {
        this.#runImmediateKernelEntry("adopt the mounted filesystem", (entry) => {
          this.#adoptRootfs(this.#kernelInstanceForEntry(entry));
        });
      }
      if (!opening && failure !== null && how !== DISK_DONE_STOPPED) {
        this.callbacks.onHostDiagnostic?.({ pid: 0, source: "Persistent rootfs", message: `The disk could not be compacted: ${failure}` });
      }
      for (const { resolve, reject } of waiters) failure === null ? resolve() : reject(failure);
    });
  }

  #diskFailure(how: number, errno: number): Error {
    const cause = this.#kernel.openFiles.failure;
    if (how === DISK_DONE_NO_GENERATION) return new NoValidOverlayGenerationError({ cause });
    if (how === DISK_DONE_OLDER_FORMAT) return new OlderComputerError();
    if (how === DISK_DONE_UNFINISHED) return new UnfinishedDiskError();
    if (how === DISK_DONE_UNCONFIRMED) return new UnconfirmedDiskError(cause ?? new Error(`errno ${errno}`));
    if (how === DISK_DONE_MOUNT_FAILED) return refusedVolume(errno);
    const what = how === DISK_DONE_STOPPED ? "The computer stopped before its disk was compacted"
      : how === DISK_DONE_INSTALL_FAILED ? `Filesystem installation failed (errno ${errno})`
      : errno === ERRNO.ENOMEM ? `The kernel has too little memory for this computer's disk (errno ${errno})`
      : `The computer's disk could not be read or written (errno ${errno})`;
    const error = new KernelScratchError(what, how === DISK_DONE_STOPPED ? ERRNO.ESHUTDOWN : errno);
    return Object.assign(error, cause === undefined ? {} : { cause }, errno === ERRNO.ENOSPC ? { code: "ENOSPC" } : {});
  }

  loadConfiguredRootfs(): void {
    let failure: Error | undefined;
    this.#runImmediateKernelEntry("mount selected boot filesystem", entry => {
      failure = this.#maybeLoadKernelRootfs(this.#kernelInstanceForEntry(entry));
    });
    if (failure !== undefined) throw failure;
  }

  /** `/` is a KIFS volume that the kernel writes changes to. */
  get #volumeMounted(): boolean {
    return this.#savedDisk !== null;
  }

  hasRootfs(): boolean {
    return this.#rootfsImageLength !== 0 || this.#volumeMounted;
  }

  getRootfsFormatVersion(): number | undefined {
    return this.#rootfsFormatVersion;
  }

  getRootfsJournalEnabled(): boolean {
    return this.#savedDisk?.journaled === true;
  }

  startRootfsWriteback(): void {
    if (!this.#volumeMounted || this.#rootfsWritebackTimer !== undefined) return;
    this.#rootfsWritebackTimer = setInterval(() => {
      let status = 0;
      try {
        this.#runImmediateKernelEntry("write the disk's changes back", (entry) => {
          const maintain = this.#kernelInstanceForEntry(entry).exports.kernel_disk_maintain as () => number;
          status = maintain();
        });
        if (status !== 0) throw new Error(`errno ${-status}`);
      } catch (error) {
        this.callbacks.onHostDiagnostic?.({ pid: 0, source: "Persistent rootfs", message: `rootfs writeback failed: ${error}` });
      }
    }, 2_000);
  }

  stopRootfsWriteback(): void {
    if (this.#rootfsWritebackTimer !== undefined) clearInterval(this.#rootfsWritebackTimer);
    this.#rootfsWritebackTimer = undefined;
  }

  disposeRootfsDeferredTransport(): void {
    this.#rootfsTransportDispose?.();
    this.#rootfsTransportDispose = undefined;
    this.#cancelRegisteredTimeout(this.#kernelAlarm);
    // What waits for its next try gets its error now.
    if (this.#deferredPending) this.#scheduleBackgroundStep();
  }

  syncRootfsPersistence(): void {
    if (!this.hasRootfs()) return;
    let status: number | undefined;
    this.#runImmediateKernelEntry("sync rootfs persistence", (entry) => {
      const sync = this.#kernelInstanceForEntry(entry).exports
        .kernel_rootfs_sync_persistence as (() => number) | undefined;
      if (typeof sync !== "function") throw new Error("kernel lacks rootfs persistence sync export");
      status = sync();
      return undefined;
    });
    if (status !== 0) throw new Error(`rootfs persistence sync failed (errno ${-(status ?? 5)})`);
  }

  rootfsIoMemory(): { used: number; limit: number } {
    let result: { used: number; limit: number } | undefined;
    this.#runImmediateKernelEntry("read rootfs I/O memory", (entry) => {
      const exports = this.#kernelInstanceForEntry(entry).exports;
      const used = exports.kernel_rootfs_io_used_bytes as (() => number) | undefined;
      const limit = exports.kernel_rootfs_io_limit_bytes as (() => number) | undefined;
      if (typeof used !== "function" || typeof limit !== "function") {
        throw new Error("kernel lacks I/O memory exports");
      }
      result = { used: used(), limit: limit() };
      return undefined;
    });
    if (result === undefined) throw new Error("kernel did not report I/O memory");
    return result;
  }

  /**
   * Tell the kernel how much it may keep for pipes, sockets, shared mappings
   * and file caches. This is a limit of the machine, whether or not it has a
   * `/` image.
   */
  #setKernelIoBudget(instance: WebAssembly.Instance): void {
    const setIoBudget = instance.exports.kernel_rootfs_set_io_budget_bytes as ((limit: number) => number) | undefined;
    if (typeof setIoBudget !== "function") throw new Error("kernel lacks I/O budget export");
    const ioBudgetBytes = selectRootfsIoBytes(this.config.kernelMaxPages);
    const ioBudgetStatus = setIoBudget(ioBudgetBytes);
    if (ioBudgetStatus !== 0) {
      throw Object.assign(new Error(`kernel refused I/O budget ${ioBudgetBytes} bytes (errno ${-ioBudgetStatus})`), { errno: -ioBudgetStatus });
    }
  }

  /**
   * If a rootfs overlay image was configured, have the kernel parse it and
   * install the byte provider before any guest filesystem op runs: publish the
   * wall clock (so base entries are not epoch-stamped), install the image byte
   * window, ask the kernel to load the image, wire the provider, then enable
   * rootfs authority.
   *
   * There is no host-walked fallback. The host no longer builds a tree, so a
   * failure here has no second opinion to fall back to and must not silently
   * become a `/`-less boot: it throws, and the boot fails at the real cause.
   */
  #maybeLoadKernelRootfs(instance: WebAssembly.Instance): Error | undefined {
    this.#statLeaseSupported = false;
    this.#rootfsFormatVersion = undefined;
    const imageLength = this.#rootfsImageLength;
    const imageRead = this.#rootfsImageRead;
    const resolution = this.#rootfsResolution;
    if (imageLength === 0 || resolution === null) return;
    if (imageRead === null) throw new Error("rootfs image has no byte reader");
    const memory = this.#kernelMemory;
    if (memory === null) return;

    const enable = instance.exports.kernel_set_rootfs_enabled as
      | ((enabled: number) => number)
      | undefined;
    const loadImage = instance.exports.kernel_rootfs_load_image as
      | ((lenLo: number, lenHi: number) => number)
      | undefined;
    if (typeof enable !== "function" || typeof loadImage !== "function") {
      throw new Error("kernel wasm is missing the rootfs overlay exports required to own `/`");
    }
    const refused = this.#configureRootfs(instance);
    if (refused !== undefined) return refused;

    // The image byte window is installed FIRST, because
    // `kernel_rootfs_load_image` calls straight back out through it.
    this.#kernel.setRootfsImageProvider((offset, dest) => {
      const start = Number(offset);
      if (!Number.isSafeInteger(start) || start < 0) return -22; // EINVAL
      if (start >= imageLength) return 0; // end of image
      return imageRead(start, dest);
    });
    const imageLenLo = imageLength >>> 0;
    const imageLenHi = Math.floor(imageLength / 0x1_0000_0000);
    const integrity = this.#rootfsImageIntegrity;
    if (integrity !== null) {
      const checkImage = instance.exports.kernel_rootfs_check_image as
        ((...args: number[]) => number) | undefined;
      if (typeof checkImage !== "function") return new Error("kernel lacks image integrity checks");
      const [digest0, digest1, digest2, digest3, digest4, digest5, digest6, digest7] =
        sha256Words(integrity.imageSha256);
      const intact = integrity.length !== imageLength ? 0
        : checkImage(imageLenLo, imageLenHi, digest0, digest1, digest2, digest3, digest4, digest5, digest6, digest7);
      if (intact < 0) return Object.assign(new Error(`rootfs image could not be verified (errno ${-intact})`), { errno: -intact });
      if (intact !== 1) return Object.assign(new Error("rootfs image is damaged; refusing to boot"), { errno: ERRNO.EIO });
    }
    const loaded = loadImage(imageLenLo, imageLenHi);
    if (loaded < 0) {
      // An image that must be built again gets a hint: a bare errno is none.
      const hint = loaded === -ERRNO.ENOMEM
        ? `; rootfs metadata budget is ${selectRootfsMetadataBytes(this.config.rootfsMetadataBytes, this.config.kernelMaxPages)} bytes (kernel ceiling is ${this.config.kernelMaxPages ?? DEFAULT_KERNEL_MAX_PAGES} pages)`
        : loaded === -ERRNO.EOPNOTSUPP ? "; it is in a format from before KIFS v3 and must be rebuilt"
        : loaded === -ERRNO.EPROTO ? `; ${OTHER_ABI_IMAGE}`
        : "";
      return Object.assign(new Error(`kernel refused the \`/\` VFS image (errno ${-loaded})${hint}`), { errno: -loaded });
    }
    // Publish the `/` mount's set-ID policy before enabling authority. A kernel
    // that predates the export keeps its built-in default (set-ID honoring),
    // visible as the real behavior it is rather than silently patched. Only a
    // `nosuid` mount needs the call; the honoring default matches the kernel's.
    const setNosuid = instance.exports.kernel_set_rootfs_nosuid as
      | ((nosuid: number) => number)
      | undefined;
    if (typeof setNosuid === "function") {
      setNosuid(this.#rootfsNosuid ? 1 : 0);
    }
    enable(1);
    this.#adoptRootfs(instance);

    // The positioned reader remains installed for image-backed files.
  }

  /** What the kernel needs before it mounts any `/`. */
  #configureRootfs(instance: WebAssembly.Instance): Error | undefined {
    const setNow = instance.exports.kernel_set_rootfs_now as
      | ((secLo: number, secHi: number, nsec: number) => number)
      | undefined;
    const setMetadataBudget = instance.exports.kernel_rootfs_set_metadata_budget_bytes as
      | ((limit: number) => number)
      | undefined;
    if (
      typeof setNow !== "function" ||
      typeof setMetadataBudget !== "function"
    ) {
      throw new Error(
        "kernel wasm is missing the rootfs overlay exports required to own `/`",
      );
    }

    const metadataBudgetBytes = selectRootfsMetadataBytes(this.config.rootfsMetadataBytes, this.config.kernelMaxPages);
    const budgetStatus = setMetadataBudget(metadataBudgetBytes);
    if (budgetStatus !== 0) {
      return Object.assign(new Error(`kernel refused rootfs metadata budget ${metadataBudgetBytes} bytes (errno ${-budgetStatus})`), { errno: -budgetStatus });
    }

    const nowMs = Date.now();
    const nowSec = Math.floor(nowMs / 1000);
    // Hoist the clock control scalars so the kernel-export call site carries
    // only reviewed scalar identifiers (no arithmetic operators), matching the
    // scratch-contract audit's exact-key convention for kernel_* export calls.
    const rootfsNowSecLo = nowSec >>> 0;
    const rootfsNowSecHi = Math.floor(nowSec / 0x1_0000_0000);
    const rootfsNowNsec = (nowMs % 1000) * 1_000_000;
    setNow(rootfsNowSecLo, rootfsNowSecHi, rootfsNowNsec);
    const resolution = this.#rootfsResolution;
    if (resolution !== null) this.#kernel.setRootfsResolution(resolution.resolution, resolution.store);
  }

  /** Ask what the kernel mounted. */
  #adoptRootfs({ exports }: WebAssembly.Instance): void {
    const rootfsFormatVersion = exports.kernel_rootfs_format_version;
    if (typeof rootfsFormatVersion === "function") {
      this.#rootfsFormatVersion = rootfsFormatVersion() >>> 0 || undefined;
    }
    const supportsStatLease = exports.kernel_rootfs_supports_stat_lease;
    this.#statLeaseSupported = typeof supportsStatLease === "function"
      && typeof exports.kernel_rootfs_stat_lease === "function"
      && supportsStatLease() === 1;
  }

  /**
   * The next settlement of a deferred `/` resource, or `null` when the kernel
   * has nothing under way. A host-side reader that got `EAGAIN` from
   * {@link rootfsReadFile} or an exec-target read awaits this instead of
   * polling a timer. The wait ends by itself: the kernel gives up on a silent
   * source, and checking runs in bounded steps. `withinMs` ends it earlier,
   * for a caller that has something else to look after.
   */
  deferredFetchSettled(withinMs?: number): Promise<void> | null {
    if (!this.#deferredPending) return null;
    return new Promise((resolve) => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      const settle = () => {
        this.#deferredWaiters.delete(settle);
        this.#cancelRegisteredTimeout(timer);
        resolve();
      };
      this.#deferredWaiters.add(settle);
      if (withinMs !== undefined) timer = this.#registerTimeout(settle, withinMs);
    });
  }

  /**
   * Read the entire rootfs file at `path` through the in-kernel overlay. The
   * host has no `/` mount, so this is how it reads authoritative `/` bytes:
   * copy-on-written bytes come straight from the overlay, an unmodified base
   * file's bytes from the image window (or, for a deferred file, the deferred
   * provider).
   * Runs in one kernel entry, reading region-sized chunks. Throws
   * `KernelScratchError` (POSIX errno) on failure, or `KernelReentrantEntryError`
   * if a kernel entry is already active (the RPC caller retries).
   */
  rootfsReadFile(path: string): Uint8Array<ArrayBuffer> {
    return this.#rootfsReadFileExport(path, 0, Number.POSITIVE_INFINITY, MAX_REPORTABLE_TRANSFER_BYTES, ERRNO.EFBIG);
  }

  rootfsInspectFile(path: string): Uint8Array<ArrayBuffer> {
    return this.#rootfsReadFileExport(path);
  }

  rootfsInspectFileRange(path: string, offset: number, length: number): Uint8Array<ArrayBuffer> {
    assertVfsFileRange(offset, length);
    return this.#rootfsReadFileExport(path, offset, length, length);
  }

  #rootfsReadFileExport(
    path: string,
    initialOffset = 0,
    maxBytes = Number.POSITIVE_INFINITY,
    resultLimit = selectVfsFileReadBytes(this.config.maxVfsFileReadBytes, this.config.kernelMaxPages),
    overflowErrno: number = ENOMEM,
  ): Uint8Array<ArrayBuffer> {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (path.length > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs read path too long", ENAMETOOLONG);
    }
    const encodedPath = new TextEncoder().encode(path);
    const pathLen = encodedPath.byteLength;
    if (pathLen > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs read path too long", ENAMETOOLONG);
    }
    let output = new Uint8Array(0);
    // A routine errno (ENOENT/EISDIR) must NOT throw inside the ingress — a
    // throw there is treated as a fatal kernel fault. Capture it and raise it
    // after the entry returns.
    let failErrno = 0;
    let failureMessage = "";
    this.#runImmediateKernelEntry(
      "kernel rootfs read file",
      (entry) => {
        if (
          typeof entry.instance.exports.kernel_rootfs_inspect_read_file !== "function"
        ) {
          failErrno = ENOSYS;
          return undefined;
        }
        const region = this.#requireMainScratchRegion();
        const bufferCap = region.capacity - pathLen;
        if (bufferCap <= 0) {
          failErrno = ENAMETOOLONG;
          return undefined;
        }
        let hint = 0;
        if (!Number.isFinite(maxBytes)) {
          const statOffset = Math.ceil(pathLen / 8) * 8;
          if (statOffset + STRUCT_SIZE_WASM_STAT > region.capacity) {
            failErrno = ENAMETOOLONG;
            return undefined;
          }
          region.withLease(lease => {
            lease.copyFrom(encodedPath, 0, 0, pathLen);
            const result = this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_inspect_stat", [
              lease.exportPointer(0, pathLen), pathLen,
              lease.exportPointer(statOffset, STRUCT_SIZE_WASM_STAT), STRUCT_SIZE_WASM_STAT,
            ]);
            if (result !== 0) {
              failErrno = Number.isSafeInteger(result) && result < 0 ? -result : EIO;
              return;
            }
            try {
              const stat = decodeInspectionStat(lease.dataView(statOffset, STRUCT_SIZE_WASM_STAT));
              if ((stat.mode & FILE_MODES.S_IFMT) !== FILE_MODES.S_IFREG) {
                failErrno = (stat.mode & FILE_MODES.S_IFMT) === FILE_MODES.S_IFDIR ? ERRNO.EISDIR : EINVAL;
                return;
              }
              hint = stat.size;
            } catch (error) {
              if (!(error instanceof KernelScratchError)) throw error;
              failErrno = error.errno;
            }
          });
          if (failErrno !== 0) return undefined;
        }
        let destination: FileReadBuffer;
        try { destination = new FileReadBuffer(resultLimit, hint, overflowErrno); }
        catch (error) {
          if (!(error instanceof FileReadBufferError)) throw error;
          failErrno = error.errno;
          failureMessage = error.message;
          return undefined;
        }
        let fileOffset = initialOffset;
        let total = 0;
        for (;;) {
          const remaining = maxBytes - total;
          if (remaining <= 0) break;
          const chunkCap = Math.min(bufferCap, remaining, resultLimit - total + 1);
          const res: { errno: number; bytes: Uint8Array | null } =
            region.withLease((lease) => {
              lease.copyFrom(encodedPath, 0, 0, pathLen);
              const pathPtr = lease.exportPointer(0, pathLen);
              const bufPtr = lease.exportPointer(pathLen, chunkCap);
              const result = this.#invokeEntryScratchExport(
                entry,
                lease,
                "kernel_rootfs_inspect_read_file",
                [
                  pathPtr,
                  pathLen,
                  fileOffset >>> 0,
                  Math.floor(fileOffset / 0x1_0000_0000),
                  bufPtr,
                  chunkCap,
                ],
              );
              if (!Number.isSafeInteger(result) || result > chunkCap) return { errno: EIO, bytes: null };
              if (result < 0) return { errno: -result, bytes: null };
              try { return { errno: 0, bytes: result === 0 ? null : lease.copyOut(pathLen, result) }; }
              catch (error) {
                if (!(error instanceof RangeError)) throw error;
                return { errno: ENOMEM, bytes: null };
              }
            });
          if (res.errno !== 0) {
            failErrno = res.errno;
            break;
          }
          if (res.bytes === null) break;
          try { destination.append(res.bytes); }
          catch (error) {
            if (!(error instanceof FileReadBufferError)) throw error;
            failErrno = error.errno;
            failureMessage = error.message;
            break;
          }
          fileOffset += res.bytes.byteLength;
          total += res.bytes.byteLength;
        }
        if (failErrno === 0) {
          output = destination.finish();
        }
        return undefined;
      },
    );
    if (failErrno !== 0) {
      // The path and errno are in the message because this error crosses the
      // worker boundary as text: without them every failed read looks alike.
      // The message still begins "rootfs read failed" for callers matching it.
      throw new KernelScratchError(
        `rootfs read failed: ${path} (errno ${failErrno})${failureMessage ? `: ${failureMessage}` : ""}`,
        failErrno,
      );
    }
    return output;
  }

  /** The image as bytes. Nothing may run meanwhile. */
  async exportRootfsImageBytes(openTemporary: () => TemporaryImageStorage | Promise<TemporaryImageStorage>) {
    // An unsaved computer may have no place for files.
    const file = !this.#volumeMounted ? memoryImageStorage() : await openTemporary();
    return materializeTemporaryImage(file, storage => this.#writeRootfsImage(storage).length);
  }

  /** Write an image that starts on another deployment. Programs may stay alive. */
  stageBootableRootfsImage(storage: StagedRootfsImageStorage, onProgress?: (progress: StagedRootfsImageProgress) => void): number {
    return this.#writeRootfsImage(storage, { portable: true, onProgress }).length;
  }

  /** Write an image for this deployment. Nothing may run meanwhile. */
  writeRootfsImageTo(
    storage: StagedRootfsImageStorage, onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): ImageIntegrity {
    return this.#writeRootfsImage(storage, { digest: true, onProgress });
  }

  /**
   * Have the kernel write its live `/` as an image. It writes a volume at
   * positions of its own and reads parts back, so this needs storage and not a
   * stream. With `digest`, the kernel then reads the whole image once more, and
   * the result names its bytes.
   */
  #writeRootfsImage(
    destination: StagedRootfsImageStorage,
    { portable = false, digest = false, onProgress }: {
      portable?: boolean; digest?: boolean; onProgress?: (progress: StagedRootfsImageProgress) => void;
    } = {},
  ): ImageIntegrity {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (destination.getSize() !== 0) throw new Error("rootfs export requires an empty staging file");
    let storage = onProgress === undefined ? destination : reportImageWrites(destination, onProgress);
    let imageSha256 = "";
    let status: number = -EIO;
    const { openFiles } = this.#kernel;
    openFiles.failure = undefined;
    const handle = openFiles.add({
      len: () => storage.getSize(),
      readExactAt: (offset, bytes) => storage.readExactAt(hostFilePositionToSafeNumber(offset), bytes),
      writeAllAt: (offset, bytes) => storage.writeAllAt(hostFilePositionToSafeNumber(offset), bytes),
      truncate: length => storage.setSize(hostFilePositionToSafeNumber(length)),
      flush: () => storage.flush(),
      close() {}, // The caller owns the staging file.
    });
    try {
      this.#runImmediateKernelEntry("write rootfs image", entry => {
        const write = this.#kernelInstanceForEntry(entry).exports.kernel_rootfs_export_image;
        if (typeof write !== "function") throw new Error("kernel lacks rootfs image export");
        status = write(handle, portable ? 1 : 0);
        if (status !== 0 || !digest) return;
        if (onProgress !== undefined) {
          const total = destination.getSize();
          onProgress({ phase: "writing", completed: total, total });
          storage = reportImageHashing(destination, onProgress);
        }
        this.#requireMainScratchRegion().withLease(lease => {
          status = this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_storage_digest",
            [handle, lease.exportPointer(0, 32), 32]);
          imageSha256 = bytesToHex(lease.copyOut(0, 32));
        });
      });
    } finally {
      openFiles.release(handle);
    }
    if (openFiles.failure !== undefined) throw openFiles.failure;
    if (status !== 0) {
      throw new KernelScratchError(portable && status === -ENOTSUP
        ? "A file is not in the image and has no HTTP or HTTPS address that works elsewhere"
        : `rootfs export failed (errno ${-status})`, -status);
    }
    const length = destination.getSize();
    if (!digest) onProgress?.({ phase: "writing", completed: length, total: length });
    return { length, imageSha256 };
  }

  /**
   * Write `data` to the rootfs file at `path` through the in-kernel overlay,
   * creating or replacing it so the write is visible to live guests.
   * "Replace whole file" semantics: the first crossing truncates and sets
   * `mode`; the remainder are positioned continuations. Runs in one kernel entry.
   * Throws `KernelScratchError` (POSIX errno) on failure, or
   * `KernelReentrantEntryError` if a kernel entry is already active.
   * A caller that can wait uses {@link rootfsWriteFileWaitingForCompaction},
   * which this fails with `EAGAIN` where that one would wait.
   */
  rootfsWriteFile(path: string, data: Uint8Array, mode: number): void {
    const stopped = this.#rootfsWriteFileFrom(path, data, mode, 0);
    if (stopped !== null) {
      throw new KernelScratchError(`rootfs write failed: ${path} (errno ${EAGAIN})`, EAGAIN);
    }
  }

  /**
   * {@link rootfsWriteFile} for a host request that can wait, such as an
   * Activity installing its assets (`write_vfs_file`). A saved computer's
   * disk whose redo journal is full refuses the next chunk with `EAGAIN`
   * and asks for compaction, having accepted none of that chunk. A guest
   * syscall waits for the compactor and retries
   * (`#waitForRootfsCompaction`); this does the same for the host's write,
   * and resumes at the refused chunk. WHY resume rather than restart: a
   * file larger than the tail bound could never be written from its start
   * in one entry. Without this, a 4 MiB WAD written after a busy boot failed
   * with "rootfs write failed (errno 11)" (slice 7 round 12b). A refusal
   * at the same offset after a compaction is reported, not retried again.
   */
  async rootfsWriteFileWaitingForCompaction(path: string, data: Uint8Array, mode: number): Promise<void> {
    let from = 0;
    let compactedAt: number | null = null;
    for (;;) {
      const stopped = this.#rootfsWriteFileFrom(path, data, mode, from);
      if (stopped === null) return;
      const handler = this.#rootfsCompactionHandler;
      if (handler === null || compactedAt === stopped) {
        throw new KernelScratchError(`rootfs write failed: ${path} (errno ${EAGAIN})`, EAGAIN);
      }
      await handler();
      compactedAt = stopped;
      from = stopped;
    }
  }

  /**
   * The chunks of {@link rootfsWriteFile} from byte `from` on (truncating
   * only when `from` is 0), in one kernel entry. Returns null when every
   * chunk landed, or the offset of the chunk the overlay refused with
   * `EAGAIN` while requesting compaction; throws for any other failure.
   */
  #rootfsWriteFileFrom(path: string, data: Uint8Array, mode: number, from: number): number | null {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encodedPath = new TextEncoder().encode(path);
    const pathLen = encodedPath.byteLength;
    if (pathLen > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs write path too long", ENAMETOOLONG);
    }
    // A routine errno must NOT throw inside the ingress (that is a fatal kernel
    // fault); capture it and raise it after the entry returns.
    let failErrno = 0;
    let compactionAt: number | null = null;
    this.#runImmediateKernelEntry(
      "kernel rootfs write file",
      (entry) => {
        if (
          typeof entry.instance.exports.kernel_rootfs_write_file !== "function"
        ) {
          failErrno = ENOSYS;
          return undefined;
        }
        const region = this.#requireMainScratchRegion();
        const chunkCap = region.capacity - pathLen;
        if (chunkCap <= 0) {
          failErrno = ENAMETOOLONG;
          return undefined;
        }
        let dataOffset = from;
        let first = from === 0;
        // A single crossing even for empty data: the truncating first write
        // creates/empties the file.
        for (;;) {
          const chunkLen = Math.min(chunkCap, data.byteLength - dataOffset);
          const errno: number = region.withLease((lease) => {
            lease.copyFrom(encodedPath, 0, 0, pathLen);
            if (chunkLen > 0) {
              // dest = after the path in scratch; source = into `data` at the
              // current file offset.
              lease.copyFrom(data, pathLen, dataOffset, chunkLen);
            }
            const pathPtr = lease.exportPointer(0, pathLen);
            const bufPtr = lease.exportPointer(pathLen, chunkLen);
            const result = this.#invokeEntryScratchExport(
              entry,
              lease,
              "kernel_rootfs_write_file",
              [
                pathPtr,
                pathLen,
                dataOffset >>> 0,
                Math.floor(dataOffset / 0x1_0000_0000),
                bufPtr,
                chunkLen,
                mode & 0o7777,
                first ? 1 : 0,
              ],
            );
            if (!Number.isSafeInteger(result)) return EIO;
            if (result < 0) return -result;
            if (result !== chunkLen) return EIO; // short write
            return 0;
          });
          if (errno !== 0) {
            if (errno === EAGAIN && this.#takeRootfsCompactionRequest(entry)) compactionAt = dataOffset;
            else failErrno = errno;
            break;
          }
          dataOffset += chunkLen;
          first = false;
          if (dataOffset >= data.byteLength) break;
        }
        return undefined;
      },
    );
    if (failErrno !== 0) {
      throw new KernelScratchError(`rootfs write failed: ${path} (errno ${failErrno})`, failErrno);
    }
    return compactionAt;
  }

  /**
   * Remove the non-directory rootfs entry at `path` through the kernel, for a
   * host that staged it there (the browser's `unlinkFileFromVfs`). Returns
   * false when nothing was at `path`; any other failure throws
   * `KernelScratchError` with its POSIX errno.
   */
  rootfsUnlinkFile(path: string): boolean {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encodedPath = new TextEncoder().encode(path);
    const pathLen = encodedPath.byteLength;
    if (pathLen > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs unlink path too long", ENAMETOOLONG);
    }
    let failErrno = 0;
    let removed = false;
    this.#runImmediateKernelEntry("kernel rootfs unlink file", (entry) => {
      if (
        typeof entry.instance.exports.kernel_rootfs_unlink_file !== "function"
      ) {
        failErrno = ENOSYS;
        return undefined;
      }
      const region = this.#requireMainScratchRegion();
      if (pathLen > region.capacity) {
        failErrno = ENAMETOOLONG;
        return undefined;
      }
      const result = region.withLease((lease) => {
        lease.copyFrom(encodedPath, 0, 0, pathLen);
        const pathPtr = lease.exportPointer(0, pathLen);
        return this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_rootfs_unlink_file",
          [pathPtr, pathLen],
        );
      });
      if (!Number.isSafeInteger(result)) {
        failErrno = EIO;
      } else if (result === -ENOENT) {
        removed = false;
      } else if (result < 0) {
        failErrno = -result;
      } else {
        removed = true;
      }
      return undefined;
    });
    if (failErrno !== 0) {
      throw new KernelScratchError("rootfs unlink failed", failErrno);
    }
    return removed;
  }

  /**
   * Give the rootfs directory at `path` an owner and a mode, making it and the
   * directories above it if they are missing. Throws `KernelScratchError` with
   * the POSIX errno.
   */
  rootfsPrepareDirectory(path: string, mode: number, uid: number, gid: number): void {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encodedPath = new TextEncoder().encode(path);
    if (encodedPath.byteLength > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs directory path too long", ENAMETOOLONG);
    }
    let status = -EIO;
    this.#runImmediateKernelEntry("kernel rootfs prepare directory", (entry) => {
      if (typeof entry.instance.exports.kernel_rootfs_prepare_directory !== "function") {
        status = -ENOSYS;
        return undefined;
      }
      const result = this.#requireMainScratchRegion().withLease((lease) => {
        lease.copyFrom(encodedPath, 0, 0, encodedPath.byteLength);
        return this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_prepare_directory",
          [lease.exportPointer(0, encodedPath.byteLength), encodedPath.byteLength, mode & 0o7777, uid, gid]);
      });
      if (Number.isSafeInteger(result)) status = result;
      return undefined;
    });
    if (status !== 0) {
      throw new KernelScratchError(`rootfs directory failed: ${path} (errno ${-status})`, -status);
    }
  }

  /**
   * Atomically move a staged file into place in the kernel-owned namespace.
   * Both paths are canonical absolute paths. The old destination's open
   * readers retain their inode; no live file is truncated for publication.
   */
  rootfsRenameFile(oldPath: string, newPath: string): void {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encoder = new TextEncoder();
    const oldBytes = encoder.encode(oldPath);
    const newBytes = encoder.encode(newPath);
    const oldLen = oldBytes.byteLength;
    const newLen = newBytes.byteLength;
    if (oldLen > POSIX_PATH_MAX_BYTES || newLen > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs rename path too long", ENAMETOOLONG);
    }
    let failErrno = 0;
    this.#runImmediateKernelEntry("kernel rootfs rename file", (entry) => {
      if (typeof entry.instance.exports.kernel_rootfs_rename_file !== "function") {
        failErrno = ENOSYS;
        return undefined;
      }
      const region = this.#requireMainScratchRegion();
      if (oldLen + newLen > region.capacity) {
        failErrno = ENAMETOOLONG;
        return undefined;
      }
      const result = region.withLease((lease) => {
        lease.copyFrom(oldBytes, 0, 0, oldLen);
        lease.copyFrom(newBytes, oldLen, 0, newLen);
        const oldPtr = lease.exportPointer(0, oldLen);
        const newPtr = lease.exportPointer(oldLen, newLen);
        return this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_rootfs_rename_file",
          [oldPtr, oldLen, newPtr, newLen],
        );
      });
      if (!Number.isSafeInteger(result) || result > 0) {
        failErrno = EIO;
      } else if (result < 0) {
        failErrno = -result;
      }
      return undefined;
    });
    if (failErrno !== 0) {
      throw new KernelScratchError("rootfs rename failed", failErrno);
    }
  }

  /**
   * Return the mode bits (type + permissions) of the rootfs entry at `path`
   * through the kernel's rootfs, for `read_vfs_file`'s includeMode variant.
   * Throws `KernelScratchError` (POSIX errno) on failure.
   */
  rootfsStatMode(path: string): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encodedPath = new TextEncoder().encode(path);
    const pathLen = encodedPath.byteLength;
    if (pathLen > POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("rootfs stat path too long", ENAMETOOLONG);
    }
    let mode = 0;
    let failErrno = 0;
    this.#runImmediateKernelEntry("kernel rootfs stat mode", (entry) => {
      if (
        typeof entry.instance.exports.kernel_rootfs_stat_mode !== "function"
      ) {
        failErrno = ENOSYS;
        return undefined;
      }
      const region = this.#requireMainScratchRegion();
      if (pathLen > region.capacity) {
        failErrno = ENAMETOOLONG;
        return undefined;
      }
      const result = region.withLease((lease) => {
        lease.copyFrom(encodedPath, 0, 0, pathLen);
        const pathPtr = lease.exportPointer(0, pathLen);
        return this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_rootfs_stat_mode",
          [pathPtr, pathLen],
        );
      });
      if (!Number.isSafeInteger(result) || result < 0) {
        failErrno =
          Number.isSafeInteger(result) && result < 0 ? -result : EIO;
      } else {
        mode = result;
      }
      return undefined;
    });
    if (failErrno !== 0) {
      throw new KernelScratchError("rootfs stat failed", failErrno);
    }
    return mode;
  }

  /** The kernel's version of a file everyone may read, or 0 when it has none. */
  rootfsFileVersion(path: string): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encoded = new TextEncoder().encode(path);
    let version = 0;
    this.#runImmediateKernelEntry("inspect file version", (entry) => {
      const region = this.#requireMainScratchRegion();
      if (encoded.length > region.capacity) return undefined;
      version = region.withLease((lease) => {
        lease.copyFrom(encoded, 0, 0, encoded.length);
        return this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_inspect_file_version", [
          lease.exportPointer(0, encoded.length), encoded.length,
        ]);
      });
      return undefined;
    });
    return Math.max(0, version);
  }

  /** The SHA-256 of the installed translation of the library that has
   * `digest`, once the kernel admitted it, or undefined. */
  admitLibraryTranslation(digest: Uint8Array): Uint8Array | undefined {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let admitted: Uint8Array | undefined;
    this.#runImmediateKernelEntry("admit library translation", (entry) => {
      this.#requireMainScratchRegion().withLease((lease) => {
        lease.copyFrom(digest, 0, 0, digest.length);
        const result = this.#invokeEntryScratchExport(entry, lease, "kernel_library_variant_admit", [
          lease.exportPointer(0, digest.length), digest.length,
        ]);
        if (result === 0) admitted = lease.copyOut(0, digest.length);
      });
      return undefined;
    });
    return admitted;
  }

  /** Inspect the authoritative namespace, including kernel scratch mounts. */
  rootfsStat(path: string): VfsPathStat {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encoded = new TextEncoder().encode(path);
    if (encoded.length >= POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("Inspection path too long", ENAMETOOLONG);
    }
    let statBytes: Uint8Array | undefined;
    let failErrno = 0;
    this.#runImmediateKernelEntry("inspect filesystem stat", (entry) => {
      const region = this.#requireMainScratchRegion();
      const outputOffset = Math.ceil(encoded.length / 8) * 8;
      region.withLease((lease) => {
        lease.copyFrom(encoded, 0, 0, encoded.length);
        const result = this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_inspect_stat", [
          lease.exportPointer(0, encoded.length), encoded.length,
          lease.exportPointer(outputOffset, STRUCT_SIZE_WASM_STAT), STRUCT_SIZE_WASM_STAT,
        ]);
        if (result !== 0) {
          failErrno = Number.isSafeInteger(result) && result < 0 ? -result : EIO;
          return;
        }
        statBytes = lease.copyOut(outputOffset, STRUCT_SIZE_WASM_STAT);
      });
      return undefined;
    });
    // Routine errno must leave the ingress before becoming a host exception.
    if (failErrno !== 0) throw new KernelScratchError("Filesystem stat failed", failErrno);
    return decodeInspectionStat(new DataView(statBytes!.buffer, statBytes!.byteOffset, statBytes!.byteLength));
  }

  #vfsChangeListeners = new Map<string, Set<(event: VfsChangeEvent) => void>>();
  #nativeFsDrainPending = false;

  subscribeVfsChanges(prefix: string, listener: (event: VfsChangeEvent) => void): () => void {
    assertVfsWatchPrefix(prefix);
    let listeners = this.#vfsChangeListeners.get(prefix);
    if (!listeners) {
      if (this.#vfsChangeListeners.size >= MAX_VFS_WATCH_PREFIXES) throw new Error("Filesystem watch capacity reached (16 prefixes)");
      this.#watchNativeFsChanges(prefix, true);
      listeners = new Set();
      this.#vfsChangeListeners.set(prefix, listeners);
    }
    listeners.add(listener);
    return () => {
      const current = this.#vfsChangeListeners.get(prefix);
      if (!current?.delete(listener) || current.size) return;
      this.#watchNativeFsChanges(prefix, false);
      this.#vfsChangeListeners.delete(prefix);
    };
  }

  #watchNativeFsChanges(prefix: string, enabled: boolean): void {
    const bytes = new TextEncoder().encode(prefix);
    if (!bytes.length || bytes.length > POSIX_PATH_MAX_BYTES) throw new TypeError("Invalid filesystem watch prefix");
    const watchEnabled = enabled ? 1 : 0;
    let errno = 0;
    this.#runImmediateKernelEntry("watch native filesystem", entry => {
      this.#requireMainScratchRegion().withLease(lease => {
        lease.copyFrom(bytes, 0, 0, bytes.length);
        const pointer = lease.exportPointer(0, bytes.length);
        const result = this.#invokeEntryScratchExport(entry, lease, "kernel_watch_fs_changes", [pointer, bytes.length, watchEnabled]);
        if (result < 0) errno = -result;
      });
      return undefined;
    });
    if (errno) throw new KernelScratchError("Filesystem watch failed", errno);
  }

  #drainNativeFsChanges(entry: KernelWorkerEntryContext): void {
    const region = this.#requireMainScratchRegion();
    const events: VfsChangeEvent[] = [];
    region.withLease(lease => {
      for (;;) {
        const capacity = region.capacity;
        const pointer = lease.exportPointer(0, capacity);
        const count = this.#invokeEntryScratchExport(entry, lease, "kernel_drain_fs_changes", [pointer, capacity]);
        if (!Number.isSafeInteger(count) || count < 0 || count > capacity) {
          throw new Error(`Invalid native filesystem notification result: ${count}`);
        }
        if (!count) break;
        // Copy while the lease is live. Observers only receive detached data
        // after the entry revokes all authority over kernel memory.
        const bytes = lease.copyOut(0, count);
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        for (let offset = 0; offset < count;) {
          if (count - offset < 5) throw new Error("Truncated filesystem notification");
          const kind = bytes[offset];
          const length = view.getUint32(offset + 1, true);
          offset += 5;
          if ((kind !== 1 && kind !== 2) || length > count - offset) throw new Error("Invalid filesystem notification");
          const path = new TextDecoder().decode(bytes.subarray(offset, offset + length));
          events.push({ kind: kind === 1 ? "modify" : "delete", path, t: Date.now() });
          offset += length;
        }
      }
    });
    if (!events.length) return;
    entry.deferObserverEffect(() => {
      for (const event of events) {
        for (const [prefix, listeners] of this.#vfsChangeListeners) {
          if (event.path !== prefix && !event.path.startsWith(prefix === "/" ? "/" : `${prefix}/`)) continue;
          for (const listener of listeners) {
            try { listener({ ...event }); } catch (error) { console.error("Filesystem change listener failed", error); }
          }
        }
      }
      return undefined;
    });
  }

  rootfsReadDirectory(path: string): VfsDirEntrySnapshot[] {
    return this.#readRootfsInspectionSnapshot(path, decodeInspectionDirectory);
  }

  rootfsLazyResourceLimits(budget = this.#rootfsTransportMetadata): StorageMetadataMap<string, number> {
    return this.#readRootfsInspectionSnapshot(undefined, bytes => decodeInspectionResourceLimits(bytes, budget), budget);
  }

  #readRootfsInspectionSnapshot<Result>(
    path: string | undefined,
    decode: (bytes: Uint8Array) => Result,
    budget = this.#rootfsTransportMetadata,
  ): Result {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const encoded = new TextEncoder().encode(path ?? "");
    if (encoded.length >= POSIX_PATH_MAX_BYTES) {
      throw new KernelScratchError("Inspection path too long", ENAMETOOLONG);
    }
    const chunks: Uint8Array[] = [];
    const admission = budget.reserve(0);
    let offset = 0;
    let failErrno = 0;
    let admissionFailure: Error | undefined;
    // All chunks are read in one serialized entry: another inspection cannot
    // replace the native snapshot between chunks, and no guest can mutate it.
    try {
      this.#runImmediateKernelEntry("inspect filesystem metadata", (entry) => {
        const region = this.#requireMainScratchRegion();
        const outputOffset = Math.ceil(encoded.length / 8) * 8;
        const capacity = region.capacity - outputOffset;
        if (capacity <= 0) throw new KernelScratchError("Inspection scratch capacity", EIO);
        region.withLease((lease) => {
          lease.copyFrom(encoded, 0, 0, encoded.length);
          for (;;) {
            const output = lease.exportPointer(outputOffset, capacity);
            const result = path === undefined
              ? this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_lazy_resource_limits", [offset, output, capacity])
              : this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_inspect_directory", [
                  lease.exportPointer(0, encoded.length), encoded.length, offset, output, capacity,
                ]);
            if (!Number.isSafeInteger(result) || result < 0 || result > capacity) {
              failErrno = Number.isSafeInteger(result) && result < 0 ? -result : EIO;
              break;
            }
            if (result === 0) break;
            try { admission.resize((offset + result) * (path === undefined ? 2 : 4)); }
            catch (error) {
              if (!(error instanceof Error) || !("code" in error) || error.code !== "ENOMEM"
                || !("errno" in error) || error.errno !== ENOMEM) throw error;
              const cancelOutput = lease.exportPointer(outputOffset, capacity);
              const cancelled = path === undefined
                ? this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_lazy_resource_limits", [0xffff_ffff, cancelOutput, capacity])
                : this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_inspect_directory", [
                    lease.exportPointer(0, encoded.length), encoded.length, 0xffff_ffff, cancelOutput, capacity,
                  ]);
              if (cancelled !== 0) throw new Error(`Filesystem inspection cancellation failed: ${cancelled}`);
              admissionFailure = error;
              break;
            }
            chunks.push(lease.copyOut(outputOffset, result));
            offset += result;
            if (offset > 0xffff_ffff) { failErrno = ERRNO.EOVERFLOW; break; }
          }
        });
        return undefined;
      });
      if (admissionFailure !== undefined) throw admissionFailure;
      if (failErrno !== 0) throw new KernelScratchError("Filesystem inspection failed", failErrno);
      const bytes = new Uint8Array(offset);
      let at = 0;
      for (const chunk of chunks) { bytes.set(chunk, at); at += chunk.length; }
      return decode(bytes);
    } finally { admission.release(); }
  }

  /**
   * Initialize the kernel.
   * Loads kernel Wasm and validates the host adapter ABI.
   */
  async init(kernelWasmBytes: BufferSource, deferRootfsMount = false): Promise<void> {
    if (this.#kernelFatalError !== null) {
      throw new Error("cannot reinitialize a failed kernel worker");
    }
    // Read the kernel's own ABI-contract stamp before init compiles the bytes.
    // The same local-build engine that stamps every guest stamps the kernel,
    // so this is the authoritative digest each guest's stamp is compared
    // against at exec (threaded via CentralizedWorkerInitMessage). Null when
    // the kernel build predates the stamp — the exec check then only warns.
    const kernelWasmBuffer = ArrayBuffer.isView(kernelWasmBytes)
      ? kernelWasmBytes.buffer.slice(
          kernelWasmBytes.byteOffset,
          kernelWasmBytes.byteOffset + kernelWasmBytes.byteLength,
        )
      : kernelWasmBytes;
    // WHY a copy: every launch posts the digest to its Worker, and posting a
    // view copies the whole buffer behind it, here the kernel's file.
    this.kernelAbiContractDigest = readWasmCustomSectionPayload(
      kernelWasmBuffer,
      ABI_CONTRACT_SECTION,
    )?.slice() ?? null;
    await this.#kernel.init(kernelWasmBytes);
    // WHY: these capabilities belong only to the worker that owns the gate.
    // Public kernel accessors expose neither mutable Memory nor raw callables.
    const runtimeAccess = getWasmPosixKernelRuntimeAccess(this.#kernel);
    this.#kernelInstance = runtimeAccess.instance();
    this.#kernelMemory = runtimeAccess.memory();
    // In-thread kernels: direct syscalls ring this Worker only while it
    // holds requests their wake records could settle.
    // Interest covers parked channel requests and host stdin pipes the
    // pump still has bytes (or a pending close) for: the pump resumes only
    // on a pipe-writable record, so a direct read that drains such a pipe
    // must not have that record discarded.
    runtimeAccess.setDirectHostInterest(() => {
      if (this.activeChannelRequests.size > 0) return true;
      for (const state of this.#hostStdinPipes.values()) {
        if (state.pending.length > 0 || state.closeWhenDrained) return true;
      }
      return false;
    });
    if (this.#kernelInstance === null || this.#kernelMemory === null) {
      throw new Error("kernel initialization did not publish its runtime");
    }
    this.#kernelPointerWidth = this.#kernel.getKernelPtrWidth();

    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("kernel initialization completion");
    }
    let rootfsLoadFailure: Error | undefined;
    let initializedRuntime: {
      readonly abiVersion: number;
      readonly mainScratch: KernelScratchRegion;
      readonly tcpScratch: KernelScratchRegion;
    } | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "kernel initialization completion",
      (entry) => {
        const instance = this.#kernelInstanceForEntry(entry);

        // Read the kernel's advertised ABI version once at startup. Every
        // user program spawned against this kernel will have its own
        // `__abi_version` export compared against this value; mismatches
        // are refused before any syscall runs.
        const abiVersionFn = instance.exports[ABI_KERNEL_EXPORT] as
          (() => number) | undefined;
        if (typeof abiVersionFn !== "function") {
          throw new Error(
            `kernel wasm is missing the ${ABI_KERNEL_EXPORT} export — refusing to run. ` +
              "Rebuild the kernel (bash build.sh) against the current ABI.",
          );
        }
        const abiVersion = abiVersionFn();
        validateKernelHostAdapterManifest(instance, this.#kernelMemory!);
        // The kernel carries the submit modules programs call to reach it
        // (docs/program-extensions.md); compile each once for every Worker.
        this.#syscallSubmitModules = compileSyscallSubmitModules(
          readKernelEmbeddedModuleBytes(instance, this.#kernelMemory!, "syscallSubmit32"),
          readKernelEmbeddedModuleBytes(instance, this.#kernelMemory!, "syscallSubmit64"),
        );
        // It also carries the generator that resumes on-demand fork programs
        // (crates/fork-resume), which the generator Worker instantiates.
        this.#forkResumeModule = new WebAssembly.Module(
          readKernelEmbeddedModuleBytes(instance, this.#kernelMemory!, "forkResume"),
        );
        // And the rewriter that adds retirement checks to the programs a
        // JavaScriptCore host loads (crates/retirement-checks). Its Worker
        // starts now, so the first launch does not wait for that too.
        if (this.config.retirementChecksWorker !== undefined) {
          const module = new WebAssembly.Module(
            readKernelEmbeddedModuleBytes(instance, this.#kernelMemory!, "retirementChecks"),
          );
          this.#retirementChecks = {
            module,
            service: new RetirementChecksService(this.config.retirementChecksWorker, module),
          };
        }

        // Before anything else touches the kernel: an image builder's kernel
        // answers the wall clock and entropy from the build's seed and epoch
        // (`KernelConfig.imageBuildDeterminism`, set only by the Node host's
        // image builders; `crates/runtime-core/src/image_build_determinism.rs`
        // has the design and why it is safe only there). A kernel without the
        // export is refused rather than run on real entropy: a build that
        // asked for determinism and did not get it would ship
        // non-reproducible bytes under a reproducible cache key.
        const determinism = this.config.imageBuildDeterminism;
        if (determinism !== undefined) {
          const enableDeterminism = instance.exports.kernel_set_image_build_determinism as
            | ((seedLo: number, seedHi: number, epochLo: number, epochHi: number) => number)
            | undefined;
          const [seedLo, seedHi, epochLo, epochHi] = [determinism.seed, determinism.epochSeconds]
            .flatMap((value) => [value >>> 0, Math.floor(value / 0x1_0000_0000)]);
          const enabled = typeof enableDeterminism === "function"
            ? enableDeterminism(seedLo, seedHi, epochLo, epochHi)
            : -38; // ENOSYS: a kernel that predates the mode must be rebuilt
          if (enabled < 0) {
            throw new Error(`kernel_set_image_build_determinism failed with errno ${-enabled}`);
          }
        }

        // Report the host's processors before any guest can ask how many
        // there are. An older kernel without the export keeps one.
        const cpuCount = this.config.cpuCount;
        const setCpuCount = instance.exports.kernel_set_cpu_count as
          | ((count: number) => number)
          | undefined;
        if (cpuCount !== undefined && typeof setCpuCount === "function") {
          setCpuCount(Math.max(1, Math.min(Math.floor(cpuCount), 0xffff_ffff)) >>> 0);
        }

        // Report the host's memory and load before any guest can ask.
        this.#reportMachineUsage(instance);

        this.#setKernelIoBudget(instance);

        // Hand scratch-mount ownership to the in-kernel tmpfs, and the `/`
        // tree to the in-kernel rootfs, before any guest filesystem op runs.
        enableKernelTmpfs(instance);
        if (!deferRootfsMount) rootfsLoadFailure = this.#maybeLoadKernelRootfs(instance);
        if (rootfsLoadFailure !== undefined) return undefined;
        this.#initExchange(instance);

        // Blocking-wait deadlines are kernel state on CLOCK_MONOTONIC, not
        // host wall-clock arithmetic. Hand that authority over before any
        // guest can issue a timed poll/select/epoll/sigtimedwait.
        enableKernelWaitQueue(instance);

        // Allocate scratch from the kernel heap. Host-side memory.grow() would
        // create pages unknown to dlmalloc and let later Rust allocations
        // overlap the supposedly host-owned bytes.
        const allocScratch = instance.exports.kernel_alloc_scratch as
          (size: number) => KernelPointer;
        const mainScratch = allocateKernelScratchRegion(
          this.#kernelMemory!,
          allocScratch,
          SCRATCH_SIZE,
          this.#kernelPointerWidth,
          "kernel syscall scratch",
          // WHY: the allocator call is scoped to this initialization entry,
          // but the resulting region survives it. Bind ownership to the
          // persistent gated generation, never the revocable scoped façade.
          this.#kernelInstance!,
          instance,
        );
        const tcpScratch = allocateKernelScratchRegion(
          this.#kernelMemory!,
          allocScratch,
          65536,
          this.#kernelPointerWidth,
          "kernel TCP scratch",
          this.#kernelInstance!,
          instance,
        );
        // WHY: publish neither region until both allocator calls and the
        // manifest checks have completed under this one exact entry scope.
        // A reentrant host import therefore cannot observe half-initialized
        // pointer/capacity state.
        initializedRuntime = {
          abiVersion,
          mainScratch,
          tcpScratch,
        };
        return undefined;
      },
    );
    if (rootfsLoadFailure !== undefined) throw rootfsLoadFailure;
    if (deferred || initializedRuntime === undefined) {
      throw new KernelReentrantEntryError("kernel initialization completion");
    }
    this.kernelAbiVersion = initializedRuntime.abiVersion;
    this.#scratchRegion = initializedRuntime.mainScratch;
    this.#tcpScratchRegion = initializedRuntime.tcpScratch;

    if (this.config.publishTcpListeners !== false) {
      try {
        const net = await import("net");
        // Vite externalizes this module as an empty stub in browsers.
        if (typeof net.createServer === "function") {
          this.netModule = net;
        }
      } catch {
        // No native listener capability on this host.
      }
    }

    this.#initialized = true;
    // Every machine with a kgpu host is a kgpu display machine (the Rust
    // GPU switch), set once, before any process can make a GPU buffer or a
    // GL context.
    if (this.#kgpuHost) this.attachKgpu(this.#kgpuHost.attachFlags);
    // In-thread kernels: have descriptors ready for the first process.
    if (this.#directSyscallsEnabled) this.#armDirectDoorbellAtInit();
  }

  #requireMainScratchRegion(): KernelScratchRegion {
    if (!this.#scratchRegion) {
      throw new KernelScratchError("kernel syscall scratch is not allocated");
    }
    return this.#scratchRegion;
  }

  #requireTcpScratchRegion(): KernelScratchRegion {
    if (!this.#tcpScratchRegion) {
      throw new KernelScratchError("kernel TCP scratch is not allocated");
    }
    return this.#tcpScratchRegion;
  }

  /** Validate one synchronous Rust producer result before copying its output. */
  #checkedScratchProducerByteLength(
    result: number,
    capacity: number,
    label: string,
  ): number {
    if (!Number.isSafeInteger(result)) {
      throw new KernelScratchError(
        `${label} returned a non-integer byte count`,
        EIO,
      );
    }
    if (result <= 0) return 0;
    if (result > capacity) {
      throw new KernelScratchError(
        `${label} returned ${result} bytes for capacity ${capacity}`,
        EIO,
      );
    }
    return result;
  }

  private checkedProcessRange(
    channel: ChannelInfo,
    pointer: number | bigint,
    length: number | bigint,
    field: string,
    allowAddressZero = false,
  ): { pointer: number; length: number; end: number } {
    const pointerWidth = this.getPtrWidth(channel.pid);
    const canonicalPointer = canonicalGuestUnsignedScalar(
      BigInt(pointer),
      pointerWidth,
      `${field} pointer`,
    );
    const canonicalLength = canonicalGuestUnsignedScalar(
      BigInt(length),
      pointerWidth,
      `${field} length`,
    );
    if (channel.source instanceof GroupProcessAddressSpace) {
      return checkedProcessMemoryViewRange(channel.source, canonicalPointer,
        canonicalLength, pointerWidth, field, allowAddressZero);
    }
    return checkedMemoryRange(
      channel.source,
      canonicalPointer,
      canonicalLength,
      pointerWidth,
      field,
      allowAddressZero,
    );
  }

  /**
   * Preserve i64 channel slots until a handwritten host path has decided
   * which arguments are process addresses.
   *
   * Generated descriptors perform this proof while planning their transfer.
   * The syscalls below bypass that planner or use process addresses again
   * during host-side memory bookkeeping. Normalizing only their pointer-sized
   * slots keeps signed scalar arguments signed while preventing a wasm64
   * address from being rounded or narrowed to a low wasm32 address.
   */
  /**
   * Canonicalize the scatter/gather table pointer a zero count makes
   * meaningless.
   *
   * POSIX does not inspect `iov` when `iovcnt` is zero, so a caller may leave
   * anything at all in that slot -- including bits no pointer of its data
   * model could hold. Normalize it to the null the kernel will ignore, before
   * the generated process-address contract can reject a value that names
   * nothing. `examples/kernel_scratch_browser_test.c` pins this with
   * `UINTPTR_MAX - 15` across all six vector syscalls and both caller widths.
   *
   * The count itself is deliberately NOT checked here: the kernel owns the
   * table walk, so `IOV_MAX` is its bound to enforce and its EINVAL to report.
   */
  private normalizeIgnoredVectorTablePointer(
    syscallNr: number,
    rawArgs: bigint[],
  ): void {
    switch (syscallNr) {
      case SYS_WRITEV:
      case SYS_READV:
      case SYS_PREADV:
      case SYS_PWRITEV:
      case SYS_PREADV2:
      case SYS_PWRITEV2:
        if ((rawArgs[2] ?? 0n) === 0n) rawArgs[1] = 0n;
        return;
      default:
        return;
    }
  }

  // WHY: methods rather than per-call closures: this check runs for every
  // syscall, and closures over the argument arrays were allocated even for
  // syscalls (the common case) that carry no process address.
  #checkProcessPointerArgument(
    args: number[],
    stagedArgs: ChannelScalarValue[],
    rawArgs: readonly bigint[],
    pointerWidth: 4 | 8,
    index: number,
    field: string,
  ): void {
    const raw = rawArgs[index] ?? 0n;
    const physical = canonicalGuestUnsignedScalar(
      raw,
      pointerWidth,
      field,
    );
    args[index] = checkedWasmPointer(
      physical,
      pointerWidth,
      field,
    );
    // WHY: args is only the JavaScript host-control projection. The kernel
    // reads stagedArgs, so publish the same already-validated physical bits
    // there or a wasm64 address above 4 GiB would still alias its low i32.
    stagedArgs[index] = physical;
  }

  #checkProcessSizeArgument(
    args: number[],
    stagedArgs: ChannelScalarValue[],
    rawArgs: readonly bigint[],
    pointerWidth: 4 | 8,
    index: number,
    field: string,
  ): void {
    let physical: bigint;
    try {
      physical = canonicalGuestUnsignedScalar(
        rawArgs[index] ?? 0n,
        pointerWidth,
        field,
      );
      args[index] = checkedWasmPointer(
        physical,
        pointerWidth,
        field,
      );
    } catch (error) {
      throw new KernelScratchError(
        error instanceof Error ? error.message : `${field} is invalid`,
        EINVAL,
      );
    }
    stagedArgs[index] = physical;
  }

  #checkProcessRangeEnd(
    args: number[],
    pointerIndex: number,
    lengthIndex: number,
    field: string,
  ): void {
    const end = args[pointerIndex] + args[lengthIndex];
    if (
      !Number.isSafeInteger(end)
      || end < args[pointerIndex]
    ) {
      throw new KernelScratchError(`${field} overflows`, EINVAL);
    }
    const alignedLength =
      Math.ceil(args[lengthIndex] / WASM_PAGE_SIZE) * WASM_PAGE_SIZE;
    if (!Number.isSafeInteger(alignedLength)) {
      throw new KernelScratchError(
        `${field} page alignment overflows`,
        EINVAL,
      );
    }
    const alignedEnd = args[pointerIndex] + alignedLength;
    if (
      !Number.isSafeInteger(alignedEnd)
      || alignedEnd < args[pointerIndex]
    ) {
      throw new KernelScratchError(
        `${field} page-aligned end overflows`,
        EINVAL,
      );
    }
  }

  private checkHandwrittenProcessAddressArguments(
    channel: ChannelInfo,
    syscallNr: number,
    args: number[],
    stagedArgs: ChannelScalarValue[],
    rawArgs: readonly bigint[],
  ): void {
    const pointerWidth = this.getPtrWidth(channel.pid);
    switch (syscallNr) {
      case SYS_MMAP:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, "mmap address");
        this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "mmap length");
        this.#checkProcessRangeEnd(args, 0, 1, "mmap range");
        return;
      case SYS_MUNMAP:
      case SYS_MPROTECT:
      case SYS_MADVISE:
      case SYS_MSYNC:
      case SYS_MLOCK:
      case SYS_MLOCK2:
      case SYS_MUNLOCK:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, `syscall ${syscallNr} address`);
        this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 1, `syscall ${syscallNr} length`);
        this.#checkProcessRangeEnd(args, 0, 1, `syscall ${syscallNr} range`);
        return;
      case SYS_MREMAP: {
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, "mremap old address");
        this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "mremap old length");
        this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "mremap new length");
        const flags = Number(BigInt.asUintN(32, rawArgs[3] ?? 0n));
        args[3] = flags;
        if ((flags & MREMAP_FIXED) !== 0) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "mremap fixed address");
          this.#checkProcessRangeEnd(args, 4, 2, "mremap fixed range");
        }
        this.#checkProcessRangeEnd(args, 0, 1, "mremap old range");
        return;
      }
      case SYS_BRK:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, "brk address");
        return;
      case SYS_SPAWN:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, "spawn path pointer");
        this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "spawn path length");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "spawn blob pointer");
        this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "spawn blob length");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "spawn pid output pointer");
        return;
      case SYS_EXECVE:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, "execve path pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "execve argv pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "execve environment pointer");
        return;
      case SYS_EXECVEAT:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "execveat path pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "execveat argv pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "execveat environment pointer");
        return;
      case SYS_CLONE: {
        const flags = Number(BigInt.asUintN(32, rawArgs[0] ?? 0n));
        args[0] = flags;
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "clone stack pointer");
        // The attachment handed to the new Worker carries this slot even
        // when a future clone variant omits CLONE_SETTLS.
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "clone TLS pointer");
        if ((flags & CLONE_PARENT_SETTID) !== 0) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "clone parent tid pointer");
        }
        if ((flags & (CLONE_CHILD_CLEARTID | CLONE_CHILD_SETTID)) !== 0) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "clone child tid pointer");
        }
        return;
      }
      case SYS_WAIT4:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "wait4 status pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "wait4 rusage pointer");
        return;
      case SYS_WAITID:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "waitid siginfo pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "waitid rusage pointer");
        return;
      case SYS_FUTEX: {
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 0, "futex uaddr");
        const op = Number(BigInt.asUintN(32, rawArgs[1] ?? 0n));
        args[1] = op;
        const command =
          op & ~(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
        if (command === FUTEX_WAIT || command === FUTEX_WAIT_BITSET) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "futex timeout pointer");
        }
        if (
          command === FUTEX_REQUEUE
          || command === FUTEX_CMP_REQUEUE
          || command === FUTEX_WAKE_OP
        ) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "futex uaddr2");
        }
        return;
      }
      // writev/readv/preadv/pwritev/preadv2/pwritev2 are deliberately absent:
      // their iovec table is a generated process-address slot now, validated
      // by `checkGeneratedExactScalarArguments`, and the count is the kernel's
      // to bound because it owns the table walk.
      case SYS_SENDMSG:
      case SYS_RECVMSG:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "message header pointer");
        return;
      case SYS_PSELECT6:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "pselect6 read fd_set pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "pselect6 write fd_set pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "pselect6 except fd_set pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "pselect6 timeout pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 5, "pselect6 mask descriptor pointer");
        return;
      case SYS_SELECT:
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "select read fd_set pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "select write fd_set pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 3, "select except fd_set pointer");
        this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 4, "select timeout pointer");
        return;
      case SYS_FCNTL: {
        const command = args[1];
        if (
          command === F_GETLK
          || command === F_SETLK
          || command === F_SETLKW
          || command === F_GETLK64
          || command === F_SETLK64
          || command === F_SETLKW64
          || command === F_OFD_GETLK
          || command === F_OFD_SETLK
          || command === F_OFD_SETLKW
        ) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "fcntl flock pointer");
        }
        return;
      }
      case SYS_WRITE:
      case SYS_PWRITE:
      case SYS_READ:
      case SYS_PREAD:
        if ((rawArgs[2] ?? 0n) > BigInt(CH_DATA_SIZE)) {
          this.#checkProcessPointerArgument(args, stagedArgs, rawArgs, pointerWidth, 1, "large I/O buffer pointer");
          this.#checkProcessSizeArgument(args, stagedArgs, rawArgs, pointerWidth, 2, "large I/O byte count");
        }
        return;
    }
  }

  /**
   * Validate every unconditional raw process-address slot declared by the
   * generated shared contract before it can enter kernel scratch.
   *
   * Conditional pointers whose meaning depends on flags/counts remain in the
   * handwritten validator above so ignored arguments keep POSIX semantics.
   */
  private checkGeneratedExactScalarArguments(
    channel: ChannelInfo,
    syscallNr: number,
    args: number[],
    stagedArgs: ChannelScalarValue[],
    rawArgs: readonly bigint[],
  ): void {
    const contract = CHANNEL_SCALAR_SLOT_CONTRACTS[syscallNr];
    if (!contract) return;
    const pointerWidth = this.getPtrWidth(channel.pid);
    for (const [indexText, kind] of Object.entries(contract)) {
      const index = Number(indexText);
      const raw = rawArgs[index] ?? 0n;
      const physical = BigInt.asUintN(64, raw);
      if (kind === "process-address") {
        let processAddress: bigint;
        try {
          processAddress = canonicalGuestUnsignedScalar(
            raw,
            pointerWidth,
            `syscall ${syscallNr} arg ${index} process address`,
          );
        } catch (error) {
          throw new KernelScratchError(
            error instanceof Error ? error.message : "invalid process address",
            EFAULT,
          );
        }
        args[index] = checkedWasmPointer(
          processAddress,
          pointerWidth,
          `syscall ${syscallNr} arg ${index} process address`,
        );
        stagedArgs[index] = processAddress;
      } else if (kind === "process-size") {
        // wasm32 musl passes `size_t` through a signed long channel argument,
        // so bit 31 arrives sign-extended in the physical i64 slot. The guest
        // data model, not those transport-extension bits, defines the value.
        let processSize: bigint;
        try {
          processSize = canonicalGuestUnsignedScalar(
            raw,
            pointerWidth,
            `syscall ${syscallNr} arg ${index} process size`,
          );
        } catch (error) {
          throw new KernelScratchError(
            error instanceof Error ? error.message : "invalid process size",
            EINVAL,
          );
        }
        const semanticCeiling = semanticChannelProcessSizeCeiling(
          syscallNr,
          index,
        );
        // WHY: a complete-result capacity is not a demand to materialize the
        // caller's entire size_t. Clamp in bigint space before Number
        // conversion so a valid wasm64 capacity above 2^53 cannot be rejected
        // or rounded before the independently bounded range proof.
        const stagedProcessSize = semanticCeiling === undefined
          ? processSize
          : processSize > BigInt(semanticCeiling)
            ? BigInt(semanticCeiling)
            : processSize;
        if (
          stagedProcessSize > BigInt(Number.MAX_SAFE_INTEGER)
        ) {
          throw new KernelScratchError(
            `syscall ${syscallNr} arg ${index} exceeds the guest/host size domain`,
            EINVAL,
          );
        }
        // Host control flow and planner arithmetic consume args; publish the
        // same exact value there instead of retaining the default signed-i32
        // low-word projection while Rust sees a different staged size.
        args[index] = Number(stagedProcessSize);
        stagedArgs[index] = stagedProcessSize;
      } else if (kind === "exact-u32") {
        if (physical > 0xffff_ffffn) {
          throw new KernelScratchError(
            `syscall ${syscallNr} arg ${index} exceeds u32`,
            EINVAL,
          );
        }
        args[index] = Number(physical);
        stagedArgs[index] = physical;
      }
    }
  }

  private normalizeKernelSyscallResult(
    channel: ChannelInfo,
    syscallNr: number,
    rawRetVal: bigint,
    errVal: number,
  ): {
    retVal: number;
    publicationRetVal: ChannelScalarValue;
    errVal: number;
  } {
    if (errVal !== 0) {
      // A kernel-owned park carries its generation in the return slot; the
      // post-dispatch path reads it from the raw value.
      if (errVal === KERNEL_WAIT_PARKED_ERRNO
        || (syscallNr === SYS_READV && errVal === (ENTROPY_READ_PENDING >>> 0))) {
        return { retVal: -1, publicationRetVal: -1, errVal };
      }
      if (rawRetVal !== -1n) {
        return { retVal: -1, publicationRetVal: -1, errVal: EIO };
      }
      // The kernel's final EAGAIN (a non-blocking call that would have
      // parked) is published as EAGAIN; the planned dispatch records that
      // it must not be retried.
      if (errVal === KERNEL_FINAL_EAGAIN_ERRNO) {
        return { retVal: -1, publicationRetVal: -1, errVal: EAGAIN };
      }
      return { retVal: -1, publicationRetVal: -1, errVal };
    }

    switch (channelResultKind(syscallNr)) {
      case "i64":
        // The broad post-dispatch path needs only success/failure status for
        // exact scalar results. Keep the value bigint from the first read;
        // publication and logging never reconstruct it from a Number.
        return { retVal: 0, publicationRetVal: rawRetVal, errVal: 0 };
      case "process-address":
        try {
          // WHY: getBigInt64 exposes bit 63 as a negative bigint even though a
          // wasm64 pointer is unsigned. Reinterpret all physical bits before
          // validating the caller's pointer width and JavaScript index domain.
          const pointer = checkedWasmPointer(
            BigInt.asUintN(64, rawRetVal),
            this.getPtrWidth(channel.pid),
            `syscall ${syscallNr} returned address`,
          );
          return {
            retVal: pointer,
            publicationRetVal: pointer,
            errVal: 0,
          };
        } catch {
          return { retVal: -1, publicationRetVal: -1, errVal: EOVERFLOW };
        }
      case "i32": {
        if (rawRetVal < -0x8000_0000n || rawRetVal > 0x7fff_ffffn) {
          return { retVal: -1, publicationRetVal: -1, errVal: EIO };
        }
        const retVal = Number(rawRetVal);
        return { retVal, publicationRetVal: retVal, errVal: 0 };
      }
    }
  }

  /**
   * Stage and execute one already-captured generic channel request.
   *
   * This is deliberately the only consumer of PlannedBlockingChannelDispatch:
   * both the first pass and every retry therefore use identical pointer,
   * capacity, and output-detachment rules without consulting guest request
   * memory.
   */
  #executePlannedBlockingChannelDispatch(
    channel: ChannelInfo,
    plan: PlannedBlockingChannelDispatch,
    entry: KernelWorkerEntryContext,
    retryToken = 0n,
    finishOwnedMappings = true,
  ): PlannedChannelDispatchResult {
    if (retryToken !== 0n && channel.source instanceof GroupProcessAddressSpace) {
      try {
        for (const argument of plan.plannedChannelScratchArgs) {
          if (argument.desc.direction === "out" || argument.desc.direction === "inout") {
            checkProcessWriteRange(channel.source, argument.processPointer, argument.size);
          }
        }
      } catch {
        if (!this.#cancelHostOwnedKernelWait(channel, plan.syscallNr, entry)) {
          this.#failBlockingRetryProtocol("Cannot retire a grouped retry with inaccessible output");
        }
        return { retVal: -1, publicationRetVal: -1, rawRetVal: -1n, errVal: EFAULT, outputWrites: [] };
      }
    }
    const dispatched = this.#executeCapacityOwnedChannel(
      channel,
      plan.plannedChannelCapacity,
      entry,
      (lease) => {
        const kernelView = lease.dataView(0, CH_DATA);
        kernelView.setUint32(CH_SYSCALL, plan.syscallNr, true);
        for (let index = 0; index < CH_ARGS_COUNT; index++) {
          kernelView.setBigInt64(
            CH_ARGS + index * CH_ARG_SIZE,
            BigInt(plan.adjustedArgs[index] ?? 0),
            true,
          );
        }
        if (plan.plannedZeroLengthScratchArgMask !== 0) {
          for (let argIndex = 0; argIndex < CH_ARGS_COUNT; argIndex++) {
            if (
              (
                plan.plannedZeroLengthScratchArgMask
                & (1 << argIndex)
              ) !== 0
            ) {
              // The empty pointer is allocator-relative and valid only for
              // this exact lease. Never retain it in the replay plan.
              lease.writeAddress(
                CH_ARGS + argIndex * CH_ARG_SIZE,
                CH_DATA,
                0,
                "u64-le",
              );
            }
          }
        }
        for (const write of plan.plannedScratchWrites) {
          if (write.inputBytes) {
            lease.copyFrom(
              write.inputBytes,
              write.scratchOffset,
              0,
              write.size,
            );
          } else {
            lease.fill(0, write.scratchOffset, write.size);
          }
          lease.writeAddress(
            CH_ARGS + write.argIndex * CH_ARG_SIZE,
            write.scratchOffset,
            write.size,
            "u64-le",
          );
        }
      },
      (lease) => {
        const kernelView = lease.dataView(0, CH_DATA);
        const rawRetVal = kernelView.getBigInt64(CH_RETURN, true);
        const rawErrno = kernelView.getUint32(CH_ERRNO, true);
        let { retVal, publicationRetVal, errVal } =
          this.normalizeKernelSyscallResult(
            channel,
            plan.syscallNr,
            rawRetVal,
            rawErrno,
          );
        if (
          plan.syscallNr === SYS_SCHED_GETAFFINITY
          && plan.schedGetaffinityOutputInvalid
          && retVal >= 0
        ) {
          retVal = -1;
          publicationRetVal = -1;
          errVal = EFAULT;
        }
        const outputWrites: ChannelOutputWrite[] = [];
        let outputContractViolation = false;
        for (const planned of plan.plannedChannelScratchArgs) {
          const { desc } = planned;
          if (
            desc.direction === "in"
            && retVal >= 0
            && isInputChannelByteCountResult(
              plan.syscallNr,
              desc.argIndex,
            )
            && retVal > planned.size
          ) {
            // WHY: a successful byte-count producer cannot have consumed more
            // caller bytes than this exact detached input subregion contained.
            // Treat an over-report as a protocol failure just like an output
            // producer exceeding its owned destination.
            outputContractViolation = true;
            break;
          }
          if (desc.direction !== "out" && desc.direction !== "inout") {
            continue;
          }
          if (desc.direction === "out" && retVal < 0) continue;

          let copySize = planned.size;
          const copyOutLength = desc.copyOutLength;
          if (
            desc.direction === "out"
            && copyOutLength?.type === "u32-field"
          ) {
            const lengthSource = plan.plannedChannelScratchArgs.find(
              (candidate) =>
                candidate.desc.argIndex === copyOutLength.argIndex,
            );
            const lengthEnd =
              copyOutLength.offset + Uint32Array.BYTES_PER_ELEMENT;
            if (
              lengthSource === undefined
              || !Number.isSafeInteger(lengthEnd)
              || lengthEnd > lengthSource.size
            ) {
              throw new KernelScratchError(
                "generated output-length field is outside its staged argument",
                EIO,
              );
            }
            const actualLength = lease
              .dataView(
                lengthSource.scratchOffset + copyOutLength.offset,
                Uint32Array.BYTES_PER_ELEMENT,
              )
              .getUint32(0, true);
            // WHY: a non-byte-count syscall may identify its complete output
            // through another generated record, but that producer field never
            // grants authority beyond this argument's owned capacity.
            if (actualLength > planned.size) {
              outputContractViolation = true;
              break;
            }
            copySize = actualLength;
          } else if (
            desc.direction === "out"
            && copyOutLength?.type === "return-value"
          ) {
            // A zero-capacity query may return a bounded logical count without
            // producing bytes. Validate that producer count and its complete
            // byte extent before the no-copy exit so the query cannot publish
            // an impossible result.
            if (
              !Number.isSafeInteger(retVal)
              || retVal < 0
              || retVal > copyOutLength.maxValue
            ) {
              outputContractViolation = true;
              break;
            }
            const actualLength = retVal * copyOutLength.multiplier;
            if (
              !Number.isSafeInteger(actualLength)
              || actualLength < 0
            ) {
              outputContractViolation = true;
              break;
            }
            if (planned.size === 0) continue;
            if (actualLength > planned.size) {
              outputContractViolation = true;
              break;
            }
            copySize = actualLength;
          } else if (
            desc.direction === "out"
            && desc.size.type === "arg"
          ) {
            const permitsTruncatedDatagramLength =
              (
                plan.syscallNr === SYS_RECV
                || plan.syscallNr === SYS_RECVFROM
              )
              && desc.argIndex === 1
              && (
                Number(plan.adjustedArgs[3] ?? 0)
                & SOCKET_MSG_TRUNC
              ) !== 0;
            // WHY: except for POSIX MSG_TRUNC datagram semantics, a successful
            // byte count is also the producer's claimed write extent. Silently
            // clamping an over-report would publish success for bytes that
            // never fit the owned allocation.
            if (retVal > planned.size && !permitsTruncatedDatagramLength) {
              outputContractViolation = true;
              break;
            }
            copySize = Math.min(retVal, copySize);
          } else if (
            desc.direction === "out"
            && desc.size.type === "deref"
          ) {
            const derefArgIndex = desc.size.argIndex;
            const lengthRecord = plan.plannedChannelScratchArgs.find(
              (candidate) =>
                candidate.desc.argIndex === derefArgIndex,
            );
            if (lengthRecord === undefined || lengthRecord.size !== 4) {
              throw new KernelScratchError(
                "dereferenced output lacks its staged socklen_t record",
                EIO,
              );
            }
            const actualLength = lease
              .dataView(lengthRecord.scratchOffset, 4)
              .getUint32(0, true);
            const supportedMaximum = dereferencedChannelOutputMaximum(
              plan.syscallNr,
              desc.argIndex,
            );
            // WHY: the caller's socklen_t is only its copy capacity. A kernel
            // may legitimately report a longer value after truncation, but it
            // may never claim bytes beyond the complete generated producer
            // bound used to size this owned scratch allocation.
            if (
              supportedMaximum === undefined
              || actualLength > supportedMaximum
            ) {
              outputContractViolation = true;
              break;
            }
            copySize = Math.min(actualLength, copySize);
          }
          if (copySize <= 0) continue;
          outputWrites.push({
            ptr: planned.processPointer,
            bytes: lease.copyOut(planned.scratchOffset, copySize),
          });
        }
        if (outputContractViolation) {
          // A producer-contract violation is an ordinary EIO result, not a
          // Wasm trap. Discard even earlier detached records so no partial
          // output becomes observable.
          retVal = -1;
          publicationRetVal = -1;
          errVal = EIO;
          outputWrites.length = 0;
        }
        return {
          retVal,
          publicationRetVal,
          rawRetVal,
          errVal,
          outputWrites,
          eagainFinal: rawErrno === KERNEL_FINAL_EAGAIN_ERRNO && errVal === EAGAIN,
        };
      },
      retryToken,
    );
    const result = dispatched.value ?? {
      retVal: -1,
      publicationRetVal: -1,
      rawRetVal: -1n,
      errVal: dispatched.errno,
      outputWrites: [],
    };
    if (isOwnedResourceDispatch(plan) && result.retVal === 0) {
      return this.#finishOwnedResourceMapping(
        channel,
        plan,
        result,
        entry,
        finishOwnedMappings,
      );
    }
    return result;
  }

  /** Complete a Rust-reserved mapping before publishing any guest success. */
  #finishOwnedResourceMapping(
    channel: ChannelInfo,
    plan: PlannedBlockingChannelDispatch,
    result: PlannedChannelDispatchResult,
    entry: KernelWorkerEntryContext,
    allowed: boolean,
  ): PlannedChannelDispatchResult {
    const argument = plan.plannedChannelScratchArgs.find(
      (arg) => arg.desc.argIndex === 2,
    );
    const output = result.outputWrites.find(
      (write) => write.ptr === argument?.processPointer,
    );
    if (output?.bytes.byteLength !== OWNED_RESOURCE_BYTES) {
      this.#failBlockingRetryProtocol("owned-resource result has no full receipt");
    }
    const packet = new DataView(
      output.bytes.buffer, output.bytes.byteOffset, output.bytes.byteLength,
    );
    const action = packet.getUint32(4, true);
    if ((action !== OWNED_RESOURCE_MMAP && action !== OWNED_RESOURCE_MMAP_EXACT)
      || packet.getUint32(52, true) !== 3) return result;
    if (!allowed) {
      this.#failBlockingRetryProtocol("owned mapping finish left a pending receipt");
    }
    try {
      const input = ownedResourceInput(plan);
      const exact = action === OWNED_RESOURCE_MMAP_EXACT;
      const bodyBytes = exact ? 40 : 32;
      const mappingIdentity = exact ? packet.getBigUint64(96, true) : 0n;
      const token = packet.getUint32(24, true);
      const transaction = packet.getBigUint64(8, true);
      if (
        packet.getUint32(0, true) !== 1
        || input.getUint32(4, true) !== action
        || packet.getUint32(40, true) !== bodyBytes
        || (exact && mappingIdentity === 0n)
        || packet.getInt32(48, true) !== 0
        || packet.getUint32(56, true) !== 0x4f574e31
        || token !== input.getUint32(24, true)
        || transaction !== input.getBigUint64(8, true)
      ) throw new Error("mismatched pending mapping receipt");
      const ptrWidth = this.getPtrWidth(channel.pid);
      const address = checkedWasmPointer(
        packet.getBigUint64(64, true), ptrWidth, "owned mapping address",
      );
      const length = checkedWasmPointer(
        packet.getBigUint64(72, true), ptrWidth, "owned mapping length",
      );
      const args = [address, length, packet.getUint32(88, true), packet.getUint32(92, true)];
      const finish = this.#kernelInstanceForEntry(entry).exports
        .kernel_owned_mapping_finish as
        ((pid: number, tid: number, token: number, transaction: bigint, errno: number) => number)
        | undefined;
      if (!finish || finish(
        channel.pid, this.guestTidForChannel(channel), token, transaction, 0,
      ) !== 0) throw new Error("kernel rejected exact mapping construction finish");

      // Recover the canonical sealed receipt instead of manufacturing success
      // from the requested finish decision: native backing admission can fail.
      const bytes = output.bytes.slice();
      const recovery = new DataView(bytes.buffer);
      recovery.setUint32(4, 6, true); // READ_LAST: never repeat the constructor.
      recovery.setBigUint64(16, 0n, true);
      recovery.setUint32(28, 0, true);
      recovery.setInt32(32, -1, true);
      bytes.fill(0, 36, 56);
      bytes.fill(0, 64);
      const recovered = this.#executePlannedBlockingChannelDispatch(
        channel,
        {
          ...plan,
          plannedScratchWrites: plan.plannedScratchWrites.map((write) =>
            write.argIndex === 2 ? {...write, inputBytes: bytes} : write),
          plannedChannelScratchArgs: plan.plannedChannelScratchArgs.map((arg) =>
            arg.desc.argIndex === 2 ? {...arg, inputBytes: bytes} : arg),
        },
        entry,
        0n,
        false,
      );
      const sealedBytes = recovered.outputWrites.find(
        (write) => write.ptr === argument!.processPointer,
      )?.bytes;
      if (recovered.retVal !== 0 || sealedBytes?.byteLength !== OWNED_RESOURCE_BYTES) {
        throw new Error("mapping finish has no complete canonical receipt");
      }
      const sealed = new DataView(sealedBytes.buffer, sealedBytes.byteOffset, sealedBytes.byteLength);
      if (
        sealed.getUint32(0, true) !== 1
        || sealed.getUint32(4, true) !== action
        || sealed.getUint32(40, true) !== bodyBytes
        || (exact && sealed.getBigUint64(96, true) !== mappingIdentity)
        || sealed.getUint32(52, true) !== 1
        || sealed.getUint32(24, true) !== token
        || sealed.getBigUint64(8, true) !== transaction
        || sealed.getUint32(56, true) !== 0x4f574e31
        || sealed.getBigUint64(64, true) !== BigInt(address)
        || sealed.getBigUint64(72, true) !== BigInt(length)
        || sealed.getUint32(88, true) !== args[2]
        || sealed.getUint32(92, true) !== args[3]
      ) throw new Error("mapping finish returned a different transaction");
      if (sealed.getInt32(48, true) < 0) return recovered;
      if (sealed.getInt32(48, true) !== 0) {
        throw new Error("mapping finish contradicted its admission result");
      }
      if (channel.source instanceof GroupProcessAddressSpace) {
        fillProcessBytes(channel.source, address, alignWasmPageLength(length), 0);
      }
      // WHY: finishing and zeroing stay in this one serialized entry.
      // A lost guest reply can only recover a sealed receipt; it never repeats
      // these memory effects over later writes or a replacement at this address.
      return recovered;
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      this.#failBlockingRetryProtocol("owned mapping construction failed", error);
    }
  }

  #rejectScratchTransfer(
    channel: ChannelInfo,
    error: unknown,
    entry?: KernelWorkerEntryContext,
  ): void {
    const errno = error instanceof KernelScratchError ? error.errno : EFAULT;
    this.completeChannelRawAndRelisten(channel, -1, errno, entry);
  }

  /**
   * Ask the Rust kernel to allocate and create a process descriptor.
   *
   * The returned PID already names authoritative kernel state. Hosts may
   * attach memory, channels, and a Worker to it, but never choose the PID.
   */
  createProcess(stdio: RegisterProcessStdio): number {
    if (!this.#initialized) throw new Error("Kernel not initialized");
    const stdinKind = encodeStdioKind(stdio.stdin);
    const stdoutKind = encodeStdioKind(stdio.stdout);
    const stderrKind = encodeStdioKind(stdio.stderr);
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      // A PID is a synchronous authority result. Returning before a queued
      // allocation runs would let the caller attach host state to a fiction.
      throw new KernelReentrantEntryError("kernel process creation");
    }
    let createdPid: number | undefined;
    let creationError: Error | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "kernel process creation",
      (entry) => {
        const createProcess = this.#kernelInstanceForEntry(entry).exports
          .kernel_create_process_with_stdio as
          | ((
              stdinKind: number,
              stdoutKind: number,
              stderrKind: number,
            ) => number)
          | undefined;
        if (!createProcess) {
          creationError = new Error(
            "Kernel missing kernel_create_process_with_stdio export",
          );
          return undefined;
        }
        const pid = createProcess(stdinKind, stdoutKind, stderrKind);
        if (pid <= 0) {
          creationError = new Error(
            `Failed to create process: errno ${-pid}`,
          );
          return undefined;
        }
        createdPid = pid;
        return undefined;
      },
    );
    if (creationError !== undefined) throw creationError;
    if (deferred || createdPid === undefined) {
      throw new KernelReentrantEntryError("kernel process creation");
    }
    return createdPid;
  }

  /** Provision the machine's memory-group budget once, in bytes, with this
   * adapter's platform facts. The kernel creates every group and charges it
   * against this total. */
  configureMemoryGroupMachine(totalBytes: number, maximumGroups: number, platformFlags = 0): number {
    if (!Number.isSafeInteger(totalBytes) || totalBytes <= 0 || !memoryGroupU32(maximumGroups, platformFlags)) return -EINVAL;
    let result = -ERRNO.EOPNOTSUPP;
    this.#runImmediateKernelEntry("configure memory-group machine", entry => {
      if (!this.#memoryGroupAdmissionAvailable(entry)) return undefined;
      const configure = this.#kernelInstanceForEntry(entry).exports.kernel_memory_group_configure_machine;
      if (typeof configure !== "function") this.#memoryGroupProtocolError("Missing machine configuration export");
      result = this.#checkedMemoryGroupStatus((configure as CallableFunction)(BigInt(totalBytes), maximumGroups, platformFlags) as number);
      return undefined;
    });
    return result;
  }

  /** Where the kernel says the next image of `pid` belongs: undefined for no
   * group. `requested` is set when the process asked for the group, and clear
   * when it only inherits it. Tells the host whether a grouped build is worth
   * looking for; the decision is `execTargetBackend`'s. */
  memoryGroupLaunchTarget(pid: number): { readonly group: number; readonly requested: boolean } | undefined {
    if (!memoryGroupU32(pid)) throw new PreparedExecTargetError("Invalid process for a memory-group launch", EINVAL);
    let value = 0n;
    this.#runImmediateKernelEntry("read memory-group launch target", entry => {
      const read = this.#kernelInstanceForEntry(entry).exports.kernel_memory_group_launch_target;
      if (typeof read !== "function") this.#memoryGroupProtocolError("Missing memory-group launch target export");
      value = BigInt((read as CallableFunction)(pid) as bigint | number);
      return undefined;
    });
    if (value === 0n) return undefined;
    if (value < 0n) {
      throw new PreparedExecTargetError("The kernel refused a memory-group launch target", value >= -4095n ? Number(-value) : EIO);
    }
    const group = Number(value & 0xffff_ffffn);
    if (group === 0 || group > 0x7fff_ffff || (value >> 33n) !== 0n) this.#memoryGroupProtocolError("Invalid memory-group launch target");
    return { group, requested: ((value >> 32n) & 1n) === 1n };
  }

  /** Relay a host-launched root's request to create its own group. The
   * kernel creates it with the root's credentials and makes it the root's
   * exec memory group. Returns the group id or a negated errno. */
  async launchCreateMemoryGroup(pid: number, attributes: MemoryGroupAttributes, joinExisting = false): Promise<number> {
    const record = encodeMemoryGroupCreate(attributes, joinExisting);
    if (!memoryGroupU32(pid) || record === null) return -EINVAL;
    return this.#askMemoryGroups(() => this.#memoryGroupLaunchRelay("kernel_memory_group_launch_create", pid, record));
  }

  /** Relay a host-launched root's request to join a named group. The
   * kernel checks the root's credentials against the group's mode. Returns
   * the group id or a negated errno. */
  launchJoinMemoryGroup(pid: number, name: string): number {
    const encoded = encodeMemoryGroupName(name);
    if (!memoryGroupU32(pid) || encoded === null) return -EINVAL;
    return this.#memoryGroupLaunchRelay("kernel_memory_group_launch_join", pid, encoded);
  }

  #memoryGroupLaunchRelay(name: "kernel_memory_group_launch_create" | "kernel_memory_group_launch_join",
    pid: number, payload: Uint8Array): number {
    let result = -ERRNO.EOPNOTSUPP;
    const region = this.#requireMainScratchRegion();
    this.#runImmediateKernelEntry(`relay memory-group launch request ${name}`, entry => {
      if (!this.#memoryGroupAdmissionAvailable(entry)) return undefined;
      result = region.withLease(lease => {
        lease.copyFrom(payload);
        return this.#invokeEntryScratchExport(entry, lease, name, [pid, lease.exportPointer(0, payload.byteLength), payload.byteLength]);
      });
      return undefined;
    });
    if (!Number.isSafeInteger(result) || result === 0 || result > 0x7fff_ffff || result < -4095) this.#memoryGroupProtocolError("Invalid memory-group launch relay result");
    return result;
  }

  /** Every live group's id, in id order, as the kernel's ledger has them. */
  listMemoryGroups(): number[] {
    const groups: number[] = [];
    this.#runImmediateKernelEntry("list memory groups", entry => {
      if (!this.#memoryGroupAdmissionAvailable(entry)) return undefined;
      const next = this.#kernelInstanceForEntry(entry).exports.kernel_memory_group_next;
      if (typeof next !== "function") this.#memoryGroupProtocolError("Missing memory-group enumeration export");
      for (let after = 0;;) {
        const group = (next as CallableFunction)(after) as number;
        if (group === 0) break;
        if (!Number.isSafeInteger(group) || group <= after || group > 0x7fff_ffff) this.#memoryGroupProtocolError("Invalid memory-group enumeration");
        groups.push(group); after = group;
      }
      return undefined;
    });
    return groups;
  }

  /** Rust selects and signals each member. JS only transports its requested
   * wake/stop notification through the existing process adapters. */
  stopMemoryGroup(group: number): number {
    if (!memoryGroupU32(group)) return -EINVAL;
    let result = -ERRNO.EOPNOTSUPP;
    this.#runImmediateKernelEntry('stop kernel-owned memory group', entry => {
      if (!this.#memoryGroupAdmissionAvailable(entry)) return undefined;
      const stop = this.#kernelInstanceForEntry(entry).exports.kernel_memory_group_stop_next;
      if (typeof stop !== 'function') this.#memoryGroupProtocolError('Missing memory-group stop export');
      for (;;) {
        const pid = stop(group);
        if (pid <= 0) { result = this.#checkedMemoryGroupStatus(pid); return undefined; }
        if (!Number.isSafeInteger(pid) || pid <= 1 || pid > MAX_KERNEL_TASK_ID) this.#memoryGroupProtocolError('Invalid kernel-selected group member');
        this.sendSignalToProcess(pid, SIGKILL, false, entry);
      }
    });
    return result;
  }

  inspectMemoryGroup(group: number): MemoryGroupSnapshot | number {
    if (!memoryGroupU32(group)) return -EINVAL;
    let result: MemoryGroupSnapshot | number = -ERRNO.EOPNOTSUPP;
    this.#runImmediateKernelEntry("inspect memory group", entry => {
      if (!this.#memoryGroupAdmissionAvailable(entry)) return undefined;
      result = this.#inspectMemoryGroupWithinKernelEntry(group, entry);
      return undefined;
    });
    return result;
  }

  #inspectMemoryGroupWithinKernelEntry(group: number, entry: KernelWorkerEntryContext): MemoryGroupSnapshot | number {
    return this.#requireMainScratchRegion().withLease(lease => {
      const size = MEMORY_GROUP_PROTOCOL.snapshot_bytes;
      const status = this.#invokeEntryScratchExport(entry, lease, "kernel_memory_group_snapshot",
        [group, lease.exportPointer(0, size), size]);
      if (status < 0) return this.#checkedMemoryGroupStatus(status);
      if (status !== size) this.#memoryGroupProtocolError("Invalid group snapshot byte count");
      try { return decodeMemoryGroupSnapshot(lease.copyOut(0, size), group); }
      catch (error) { return this.#memoryGroupProtocolError("Invalid kernel group snapshot", error); }
    });
  }

  /** `ask` the kernel something about memory groups, and again while a program
   * is just changing what the call needs, or is about to leave a group that is
   * full (`-EINTR`). `patience` limits how long. Returns what the kernel
   * answered last. */
  async #askMemoryGroups(ask: () => number, patience = Infinity): Promise<number> {
    for (let delay = 1, waited = 0;; waited += delay, delay = Math.min(delay * 2, 16)) {
      const status = await retryKernelEntryResult(ask);
      if (status !== -EINTR_ERRNO || waited >= patience) return status;
      const pause = delay;
      await new Promise<void>((resolve) => { this.#registerTimeout(resolve, pause); });
    }
  }

  /** Reserve a place in memory group `group` for exec target `target` of `pid`,
   * or for the program attached to it if `target` is 0. */
  async reserveGroupPlace(
    pid: number, target: number, group: number, limits: ProcessMemoryLimits = this.processLimits,
  ): Promise<GroupPlace> {
    let place: GroupPlace | undefined, status = 0;
    await this.#askMemoryGroups(() => {
      this.#runImmediateKernelEntry(`memory group place pid=${pid}`, (entry) => {
        const { reserved_bytes: bytes } = MEMORY_GROUP_PROTOCOL.place;
        const previousPid = this.currentHandlePid;
        this.currentHandlePid = pid;
        try {
          this.#requireMainScratchRegion().withLease((lease) => {
            status = this.#invokeEntryScratchExport(entry, lease, "kernel_group_place_reserve", [
              pid, target, group, limits.maximumPages, limits.threads, lease.exportPointer(0, bytes), bytes,
            ]);
            if (status < 0) return;
            const { generation, resource, layout } = decodeReservedPlace(lease.copyOut(0, bytes));
            if (!this.#memoryGroupStores.has(group)) this.#adoptMemoryGroupStore(group, entry);
            const memory = getWasmPosixKernelRuntimeAccess(this.#kernel).groupMemory(resource);
            place = new GroupPlace(this, pid, generation, this.#memoryGroupStores.get(group)!, memory, layout);
          });
        } finally {
          this.currentHandlePid = previousPid;
        }
        return undefined;
      });
      return status;
    });
    if (place === undefined) throw new PreparedExecTargetError("the memory group has no place for the program", -status);
    return place;
  }

  openGroupPlace({ pid, generation, store }: GroupPlace): OpenGroupPlace {
    let opened: OpenGroupPlace | undefined, status = 0;
    this.#runImmediateKernelEntry(`memory group place opening pid=${pid}`, (entry) => {
      const { reply_bytes: bytes } = MEMORY_GROUP_PROTOCOL.storage;
      this.#requireMainScratchRegion().withLease((lease) => {
        status = this.#invokeEntryScratchExport(
          entry, lease, "kernel_group_place_open", [pid, lease.exportPointer(0, bytes), bytes]);
        if (status < 0) return;
        const descriptor = lease.copyOut(0, bytes);
        const task = { group: store.group, pid, tid: pid, generation };
        const handle = store.adoptProgram(descriptor, task);
        this.#memoryGroupReplicas.set(handle, store);
        opened = { handle, launch: store.workerLaunch(descriptor, task), space: store.imageSource(handle) };
      });
      return undefined;
    });
    if (opened === undefined) throw new PreparedExecTargetError("the memory group has given up the program's place", -status);
    return opened;
  }

  async releaseGroupPlace(
    { pid, generation, store, opened }: Pick<GroupPlace, "pid" | "generation" | "store"> & { readonly opened?: PlacedProgram },
    surely: boolean,
  ): Promise<void> {
    if (this.#kernelFatalError !== null) return;
    if (opened) {
      // What its threads had asked for still ends, and then lets go of pages.
      const { space } = opened;
      const left = [...this.pendingGroupImageOperations.values(), ...this.retiringGroupMappings]
        .filter((operation) => operation.registration.source === space && !operation.done)
        .map(({ finished }) => finished);
      await Promise.all(left);
      await retryKernelEntryResult(() => this.#runImmediateKernelEntry("memory group place detachment", () => {
        store.detachRetiringImage(opened.handle);
        return undefined;
      }));
    }
    const release = (surely: boolean): number => {
      let status = 0;
      this.#runImmediateKernelEntry(`memory group place release pid=${pid}`, (entry) => {
        const release = this.#kernelInstanceForEntry(entry).exports.kernel_group_place_release as
          (pid: number, generation: bigint, surely: number) => number;
        status = release(pid, generation, surely ? 1 : 0);
        return undefined;
      });
      return status;
    };
    let status = await this.#askMemoryGroups(() => release(surely), GROUP_PLACE_PATIENCE_MS);
    if (status === -EINTR_ERRNO) {
      console.warn(`[kernel-worker] pid=${pid}: something still uses its pages, so its memory group loses them`);
      status = await this.#askMemoryGroups(() => release(false));
    }
    if (status < 0) throw new Error(`The kernel did not take back the place of pid ${pid}: errno ${-status}`);
    if (!opened) return;
    store.forgetProgram(opened.handle);
    this.#memoryGroupReplicas.delete(opened.handle);
  }

  /** Tell every Worker of a memory group's program to leave. */
  async #stopGroupProgram({ pid, execGeneration, grouped }: ProcessRegistration): Promise<void> {
    if (!grouped) return;
    const status = await this.#askMemoryGroups(() => {
      let status = 0;
      this.#runImmediateKernelEntry(`memory group program stop pid=${pid}`, (entry) => {
        const stop = this.#kernelInstanceForEntry(entry).exports.kernel_group_place_stop as
          (pid: number, generation: bigint) => number;
        status = stop(pid, execGeneration);
        return undefined;
      });
      return status;
    }, GROUP_PLACE_PATIENCE_MS);
    if (status < 0) console.warn(`[kernel-worker] pid=${pid}: its Workers were not all told to leave: errno ${-status}`);
  }

  /** Resources of the backings this adapter keeps a transport for. The
   * kernel drops a backing by resource when its group ends. */
  readonly #memoryGroupStoreResources = new Map<bigint, number>();

  #adoptMemoryGroupStore(group: number, entry: KernelWorkerEntryContext): void {
    const read = this.#kernelInstanceForEntry(entry).exports.kernel_memory_group_storage_resource;
    if (typeof read !== 'function') this.#memoryGroupProtocolError('Missing kernel storage resource export');
    const resource = BigInt((read as CallableFunction)(group) as bigint | number);
    if (resource <= 0n) this.#memoryGroupProtocolError('Kernel named no resource for an existing backing');
    this.#memoryGroupStoreResources.set(resource, group);
    this.#memoryGroupStores.set(group, this.#createMemoryGroupTransport(group));
  }

  /** The kernel dropped a backing it owned (`host_group_memory_drop`): its
   * group ended. Detach this adapter's transport; nothing here decides it. */
  #forgetDroppedMemoryGroupStore(resource: bigint): void {
    const group = this.#memoryGroupStoreResources.get(resource);
    if (group === undefined) return;
    this.#memoryGroupStoreResources.delete(resource);
    this.#memoryGroupStores.get(group)?.close();
    this.#memoryGroupStores.delete(group);
  }

  #createMemoryGroupTransport(group: number): GroupMemoryTransport {
    return new GroupMemoryTransport(group, {
      memory: resource => getWasmPosixKernelRuntimeAccess(this.#kernel).groupMemory(resource),
      settleNative: (receipt, token) => {
        if (this.#kernelFatalError !== null) return; // retain Rust charges under fatal containment
        this.#runOrDeferKernelEntry('settle exact grouped native observation', next => {
          const store = this.#memoryGroupStores.get(receipt.group);
          const settled = store?.action(receipt, MEMORY_GROUP_PROTOCOL.storage.actions.settleNative, next, token);
          if (!settled || settled.status !== 0) this.#memoryGroupProtocolError('Cannot settle exact Rust native observation');
          return undefined;
        });
      },
    }, this.#requireMainScratchRegion(), this.#kernelInstance!);
  }

  #observeSyscallBlocked(channel: ChannelInfo, syscallNr: number, first: ChannelScalarValue,
    owner: 'kernel' | 'pipe-read' | 'pipe-write', entry: KernelWorkerEntryContext): void {
    if (!this.callbacks.onSyscallBlocked) return;
    const pid = channel.pid, tid = this.guestTidForChannel(channel);
    entry.deferObserverEffect(() => { this.callbacks.onSyscallBlocked?.(pid, tid, syscallNr, first, owner); return undefined; });
  }

  /** Copy both ledgers under one kernel entry. Inspection grants no authority
   * to admit a participant or reuse pages and never constructs backing. */
  inspectMemoryGroupUsage(group: number): MemoryGroupLedgerUsage | number {
    if (!memoryGroupU32(group)) return -EINVAL;
    let result: MemoryGroupLedgerUsage | number = -ERRNO.EOPNOTSUPP;
    this.#runImmediateKernelEntry('inspect memory-group usage', entry => {
      if (!this.#memoryGroupAdmissionAvailable(entry)) return undefined;
      const admission = this.#inspectMemoryGroupWithinKernelEntry(group, entry);
      if (typeof admission === 'number') { result = admission; return undefined; }
      const snapshot = this.#memoryGroupStores.get(group)?.trySnapshot(entry) ?? null;
      // Frames a device may still touch, from the same entry. The kernel
      // counts over every group; only the group that has the GPU pins any.
      const pinned = this.#kernelInstanceForEntry(entry).exports.kernel_device_pinned_frames as (() => number) | undefined;
      if (typeof pinned !== 'function') this.#memoryGroupProtocolError('Missing device pinned-frames export');
      const backing = snapshot === null || snapshot === 'busy' ? snapshot
        : { ...snapshot, devicePinnedFrames: pinned() >>> 0 };
      // WHY: select public scalar fields before any RPC can reach a persistent
      // browser realm. A future internal snapshot field must not export a view.
      result = backing === 'busy' ? -EAGAIN : validateMemoryGroupLedgerUsage({ admission, backing });
      return undefined;
    });
    return result;
  }

  // --- kgpu host adapter boundary -------------------------------------------
  //
  // The kernel owns the GPU device (`crates/runtime-core/src/dri/kgpu`); a
  // host GPU adapter only moves records across this boundary. After
  // `onKgpuKick`, it calls `drainKgpu()` until that returns no bytes, and it
  // returns the executor's answers through `completeKgpu()`. Both can free
  // outbox room for a request the host is retrying after EAGAIN, or decide a
  // parked wait, so each drains the kernel's wake events in its own entry.

  /** Say what this host can run (`kernel_kgpu_attach`). */
  attachKgpu(flags: number): void {
    this.#runImmediateKernelEntry("attach kgpu", entry => {
      const attach = this.#kernelInstanceForEntry(entry).exports.kernel_kgpu_attach as (flags: number) => void;
      attach(flags);
      return undefined;
    });
  }

  /** The GPU worker `generation` serves, or is proven gone. */
  #kgpuWorkerEvent(generation: number, event: "ready" | "gone"): void {
    this.#runImmediateKernelEntry("kgpu worker event", entry => {
      const tell = this.#kernelInstanceForEntry(entry).exports.kernel_kgpu_worker_event as
        (generation: number, event: number) => number;
      tell(generation, KGPU_HOST_CONTRACT.workerEvent[event]);
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return undefined;
    });
  }

  /** Where the bytes of a readback of the worker `generation` go
   * (`kernel_kgpu_readback`), or null if it fits no submission. */
  #kgpuReadback(generation: number, readback: KgpuReadback): { offset: number; length: number }[] | null {
    let extents: { offset: number; length: number }[] | null = null;
    this.#runImmediateKernelEntry("place kgpu readback", entry => {
      extents = this.#requireKgpuScratchRegion(entry).withLease(lease => {
        const count = this.#invokeEntryScratchExport(entry, lease, "kernel_kgpu_readback",
          [generation, readback.ordinal, readback.context, readback.seqno, readback.buffer, readback.offset,
            readback.bytes.byteLength, lease.exportPointer(0, KGPU_OUTBOX_CAPACITY), KGPU_OUTBOX_CAPACITY]);
        if (count < 0) return null;
        const bytes = lease.copyOut(0, count * KGPU_EXTENT_SIZE);
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        const { offset, len } = KGPU_RECORD_FIELDS.extent;
        return Array.from({ length: count }, (_, i) => ({
          offset: Number(view.getBigUint64(i * KGPU_EXTENT_SIZE + offset, true)),
          length: view.getUint32(i * KGPU_EXTENT_SIZE + len, true),
        }));
      });
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return undefined;
    });
    return extents;
  }

  /** Whether a worker is on its way after the embedder asked for one. */
  #restartKgpuDevice(): boolean {
    let coming = false;
    this.#runImmediateKernelEntry("restart kgpu device", entry => {
      const restart = this.#kernelInstanceForEntry(entry).exports.kernel_kgpu_restart as () => number;
      coming = restart() === 1;
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return undefined;
    });
    return coming;
  }

  /** A display machine's presenter draws at the display's size (Task 8b):
   * the same size the connector's mode follows, clamped as it is. */
  #setKgpuDisplaySize(crtcId: number, width: number, height: number): void {
    if (this.config.kgpu === undefined || crtcId !== 1 || !(width >= 1) || !(height >= 1)) return;
    this.#kgpuHost?.setDisplaySize(Math.min(Math.round(width), 4096), Math.min(Math.round(height), 4096));
  }

  /** The presenter's stats slots (0-4 and 7) for a frame the GPU worker
   * drew and `KgpuHost` relayed (Task 8b): frames presented, the time of
   * the last, its size, its draw time in µs, and presenter 4 (kgpu). The
   * kernel's slots (5, 6, 8, 9) are written at each vblank.
   *
   * Slots 10-15 (Rust GPU slice 6 Task 4) are the CRTC's mode (w, h) and
   * the rectangle of the frame it fills (x, y, w, h), as the executor's
   * presenter letterboxed it: the frame is display-sized, so a page maps
   * pointer input through these to mode pixels, and never re-derives the
   * letterbox itself. The mode slots are written last, so a reader never
   * sees a mode before its first rectangle. */
  #kgpuFrameStats(frame: KgpuFrameStats): void {
    const stats = this.kmsStatsViews.get(1);
    if (!stats || stats.length < 5) return;
    Atomics.add(stats, 0, 1);
    Atomics.store(stats, 1, performance.now() | 0);
    Atomics.store(stats, 2, frame.width);
    Atomics.store(stats, 3, frame.height);
    Atomics.store(stats, 4, frame.drawUs);
    if (stats.length > 7) Atomics.store(stats, 7, 4);
    if (stats.length >= 16) {
      frame.viewport.forEach((v, i) => Atomics.store(stats, 12 + i, v));
      Atomics.store(stats, 10, frame.mode[0]);
      Atomics.store(stats, 11, frame.mode[1]);
    }
  }

  /** After the GPU worker's vblank, in the same kernel entry: write stats slots
   * 5, 6, 8 and 9 (commit count, last frame interval, master pid, scanning)
   * from the kernel. Slots 0-4 and 7 belong to the GPU worker's presenter
   * (Task 8b). */
  #afterDisplayVblank(entry: KernelWorkerEntryContext): void {
    const exports = entry.instance.exports;
    if (this.kmsStatsViews.size === 0) return;
    const commitCount = exports.kernel_kms_commit_count as ((id: number) => bigint) | undefined;
    const lastFrameUs = exports.kernel_kms_last_frame_us as ((id: number) => bigint) | undefined;
    const scanning = exports.kernel_kms_crtc_scanning as ((id: number) => number) | undefined;
    const ownerPid = this.#kernel.kms.getMasterPid() ?? 0;
    for (const [crtcId, stats] of this.kmsStatsViews) {
      if (stats.length >= 7) {
        Atomics.store(stats, 5, Number((commitCount?.(crtcId) ?? 0n) & 0x7fffffffn));
        Atomics.store(stats, 6, Number((lastFrameUs?.(crtcId) ?? 0n) & 0x7fffffffn));
      }
      if (stats.length > 8) Atomics.store(stats, 8, ownerPid);
      if (stats.length > 9) Atomics.store(stats, 9, scanning?.(crtcId) ? 1 : 0);
    }
  }

  /**
   * Take whole queued submission records (`shared::kgpu` submission wire)
   * for the GPU worker `generation` from the kernel outbox; an empty result
   * means the outbox is empty, or that worker is not the device's. The
   * staging region is a whole outbox, so every call that finds a record
   * returns at least one.
   */
  drainKgpu(generation: number): Uint8Array {
    let drained: Uint8Array = new Uint8Array(0);
    this.#runImmediateKernelEntry("drain kgpu outbox", entry => {
      drained = this.#requireKgpuScratchRegion(entry).withLease(lease => {
        const written = this.#invokeEntryScratchExport(entry, lease, "kernel_kgpu_drain",
          [generation, lease.exportPointer(0, KGPU_OUTBOX_CAPACITY), KGPU_OUTBOX_CAPACITY]);
        const length = this.#checkedScratchProducerByteLength(written, KGPU_OUTBOX_CAPACITY, "kernel_kgpu_drain");
        return length === 0 ? new Uint8Array(0) : lease.copyOut(0, length);
      });
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return undefined;
    });
    return drained;
  }

  /**
   * Deliver completion records (`shared::kgpu` completion wire) of the GPU
   * worker `generation`, or none to apply those that waited for a readback.
   * Returns 0, or a negative errno for a malformed batch, which applies no
   * record, and after which the kernel stops the worker.
   */
  completeKgpu(generation: number, records: Uint8Array): number {
    if (records.byteLength > KGPU_OUTBOX_CAPACITY) {
      throw new RangeError(`kgpu completion batch of ${records.byteLength} bytes exceeds ${KGPU_OUTBOX_CAPACITY}`);
    }
    let status = -EIO;
    this.#runImmediateKernelEntry("complete kgpu records", entry => {
      status = this.#requireKgpuScratchRegion(entry).withLease(lease => {
        lease.copyFrom(records, 0, 0, records.byteLength);
        return this.#invokeEntryScratchExport(entry, lease, "kernel_kgpu_complete",
          [generation, lease.exportPointer(0, records.byteLength), records.byteLength]);
      });
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      // A display machine's vblanks arrive as completions (Task 8a).
      if (this.config.kgpu !== undefined) this.#afterDisplayVblank(entry);
      return undefined;
    });
    return status;
  }

  /** Restart a device that is down. The kernel restarts
   * the device by itself after a reset unless its restart limit was
   * reached; this is the embedder's manual restart. */
  restartKgpu(): Promise<void> {
    return this.#kgpuHost?.restart() ?? Promise.resolve();
  }

  /** Copied counters of the GPU worker host, or null without one. */
  kgpuStatus(): KgpuHostStatus | null {
    if (!this.#kgpuHost) return null;
    let state = 0;
    this.#runImmediateKernelEntry("read kgpu state", entry => {
      const read = this.#kernelInstanceForEntry(entry).exports.kernel_kgpu_state as () => number;
      state = read();
      return undefined;
    });
    const names = Object.keys(KGPU_HOST_CONTRACT.workerStates) as (keyof typeof KGPU_HOST_CONTRACT.workerStates)[];
    return this.#kgpuHost.status(names.find(name => KGPU_HOST_CONTRACT.workerStates[name] === state)!);
  }

  /** Kernel teardown: stop the GPU worker, the fork resume generator and
   * the retirement checks rewriter. */
  shutdownKgpu(): Promise<void> {
    this.#forkResumeService.terminate();
    this.#retirementChecks?.service.terminate();
    return this.#kgpuHost?.terminate() ?? Promise.resolve();
  }

  /** Distinct group-memory frames device pins hold, over every memory group:
   * frames a device may still touch. Inspection only. */
  devicePinnedFrames(): number {
    let frames = 0;
    this.#runImmediateKernelEntry("inspect device-pinned frames", entry => {
      const count = this.#kernelInstanceForEntry(entry).exports.kernel_device_pinned_frames as
        (() => number) | undefined;
      if (typeof count !== "function") throw new Error("kernel has no kernel_device_pinned_frames export");
      frames = count() >>> 0;
      return undefined;
    });
    return frames;
  }

  #requireKgpuScratchRegion(entry: KernelWorkerEntryContext): KernelScratchRegion {
    if (this.#kgpuScratchRegion) return this.#kgpuScratchRegion;
    // As at initialization: allocate through this entry's scoped facade, but
    // bind the region to the persistent gated generation it outlives.
    const instance = this.#kernelInstanceForEntry(entry);
    this.#kgpuScratchRegion = allocateKernelScratchRegion(
      this.#kernelMemory!,
      instance.exports.kernel_alloc_scratch as (size: number) => KernelPointer,
      KGPU_OUTBOX_CAPACITY,
      this.#kernelPointerWidth,
      "kernel kgpu scratch",
      this.#kernelInstance!,
      instance,
    );
    return this.#kgpuScratchRegion;
  }

  #readMemoryGroupReceiptWithinKernelEntry(
    pid: number, tid: number, generation: bigint, entry: KernelWorkerEntryContext,
  ): MemoryGroupTaskReceipt | number {
    return this.#requireMainScratchRegion().withLease(lease => {
      const size = MEMORY_GROUP_PROTOCOL.receipt_bytes;
      const status = this.#invokeEntryScratchExport(entry, lease, "kernel_memory_group_task_receipt",
        [pid, tid, lease.exportPointer(0, size), size]);
      if (status < 0) return this.#checkedMemoryGroupStatus(status);
      if (status !== size) this.#memoryGroupProtocolError("Invalid task receipt byte count");
      try { return decodeMemoryGroupReceipt(lease.copyOut(0, size), { pid, tid, generation }); }
      catch (error) { return this.#memoryGroupProtocolError("Invalid kernel task receipt", error); }
    });
  }

  #memoryGroupAdmissionAvailable(entry: KernelWorkerEntryContext, required: number = MEMORY_GROUP_PROTOCOL.capability_admission): boolean {
    const exports = this.#kernelInstanceForEntry(entry).exports;
    const protocol = exports.kernel_memory_group_protocol_version, capabilities = exports.kernel_memory_group_capabilities;
    if (typeof protocol !== "function" || typeof capabilities !== "function") return false;
    const version = protocol(), caps = capabilities();
    return version === MEMORY_GROUP_PROTOCOL.version && memoryGroupU32(caps)
      && (caps & required) === required;
  }

  #checkedMemoryGroupStatus(status: number): number {
    if (!Number.isSafeInteger(status) || status > 0 || status < -0x80000000) {
      this.#memoryGroupProtocolError("Invalid memory-group operation status");
    }
    return status;
  }

  #memoryGroupProtocolError(message: string, cause?: unknown): never {
    const error = new MemoryGroupProtocolFault(message, { cause });
    this.#failKernelInstance(error);
    throw error;
  }

  /**
   * Attach process memory and thread channels to an existing kernel Process.
   * Each channel is a region in the process's shared Memory.
   */
  registerProcess(
    pid: number,
    memory: WebAssembly.Memory,
    channelOffsets: number[],
    options?: RegisterProcessOptions,
  ): void {
    this.#registerProcess(pid, memory, channelOffsets, options);
  }

  /** The same for a program in a memory group. */
  registerGroupProgram(
    handle: PreparedGroupReplica,
    channelOffset: number,
    options?: RegisterProcessOptions,
  ): void {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("grouped process registration");
    }
    const store = this.#memoryGroupReplicas.get(handle);
    if (!store) throw new Error("Unknown grouped process replica handle");
    if (this.#registeredMemoryGroupReplicas.has(handle)) {
      throw new Error("Grouped main replica has already installed its process image");
    }
    const image = store.processRegistration(handle);
    this.#registerProcess(image.receipt.pid, image.memory, [channelOffset], options, { store, handle, ...image });
  }

  #registerProcess(
    pid: number,
    memory: WebAssembly.Memory,
    channelOffsets: number[],
    options?: RegisterProcessOptions,
    grouped?: ReturnType<GroupMemoryTransport["processRegistration"]> & {
      readonly store: GroupMemoryTransport;
      readonly handle: PreparedGroupReplica;
    },
  ): void {
    if (!this.#initialized) throw new Error("Kernel not initialized");
    if (!Number.isSafeInteger(pid) || pid <= 0 || pid > MAX_KERNEL_TASK_ID) {
      throw new Error(`Cannot register invalid kernel process ID ${pid}`);
    }
    const stableChannelOffsets = [...channelOffsets];
    if (stableChannelOffsets.length !== 1) {
      throw new Error(
        `Process ${pid} must register exactly one main syscall channel`,
      );
    }
    if (pid === 1) {
      throw new Error("Cannot register the kernel-reserved init process");
    }
    if (memory === this.#kernelMemory) {
      // WHY: process memory and kernel scratch have different owners and
      // lifetimes. Reject the identity at admission so no channel path can
      // accidentally turn a process-memory write into a kernel-memory write.
      throw new Error("Process Memory must not alias kernel Memory");
    }
    // WHY: exports can synchronously call host imports. Snapshot every
    // caller-owned value before the first export so a reentrant callback
    // cannot replace argv/env or layout fields halfway through registration.
    const argv = options?.argv === undefined
      ? undefined
      : options.argv.map(copyProcessMetadataEntry);
    const env = options?.env === undefined
      ? undefined
      : options.env.map(copyProcessMetadataEntry);
    if ((argv === undefined) !== (env === undefined)) {
      // WHY: Rust publishes argv and environment as one pair. Preserving an
      // omitted old vector would make the host's ARG_MAX proof incomplete.
      throw new Error(
        "Process registration must replace argv and environment together",
      );
    }
    const ptrWidth = options?.ptrWidth ?? 4;
    const preserveProcessState = options?.preserveProcessState === true;
    const existingRegistration = this.processes.get(pid);
    const replacingExecImage = preserveProcessState && this.isExecHandoffActive(pid);
    if (existingRegistration && !replacingExecImage) {
      throw new Error(`Process ${pid} is already registered with the host`);
    }
    if (argv !== undefined || env !== undefined) {
      const metadataResult = this.validateExecMetadata(
        argv ?? [],
        env ?? [],
        ptrWidth,
      );
      if (metadataResult < 0) {
        throw new Error(`Process argv/environment exceeds exec metadata limits: errno ${-metadataResult}`);
      }
    }

    const source = grouped?.source ?? memory;
    if (grouped) {
      if (ptrWidth !== 4 || options?.borrowedAddressSpace === true) {
        throw new Error("Grouped registration requires wasm32 and an owned image");
      }
      for (const offset of stableChannelOffsets) {
        if (!Number.isSafeInteger(offset) || offset < 0 || offset % 4 !== 0) {
          throw new Error("Grouped process channel is not an aligned virtual address");
        }
        checkProcessWriteRange(source, offset, CH_TOTAL_SIZE);
        // A writable header alone does not prove the listener can read it.
        readProcessBytes(source, offset, CH_TOTAL_SIZE);
      }
    }
    const channels: ChannelInfo[] = stableChannelOffsets.map((offset) => ({
      pid,
      memory,
      source,
      channelOffset: offset,
      i32View: grouped ? undefined : new Int32Array(memory.buffer, offset),
      consecutiveSyscalls: 0,
    }));

    const borrowedAddressSpace = options?.borrowedAddressSpace === true;
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      // Registration is an acknowledged protocol transition: callers launch
      // the Worker immediately after this method returns.
      throw new KernelReentrantEntryError(
        `kernel process registration pid=${pid}`,
      );
    }
    let registrationPreconditionError: Error | null = null;
    const deferred = this.#runKernelEntryNowOrReject(
      `kernel process registration pid=${pid}`,
      (entry) => {
        const getProcessState = this.#kernelInstanceForEntry(entry).exports
          .kernel_get_process_state as
          ((pid: number) => number) | undefined;
        const processState = getProcessState?.(pid);
        if (processState === undefined || processState < 0) {
          registrationPreconditionError = new Error(
            `Cannot register unknown kernel process ${pid}`,
          );
          return undefined;
        }
        if (
          processState !== PROCESS_STATE_RUNNING
          && processState !== PROCESS_STATE_STOPPED
        ) {
          registrationPreconditionError = new Error(
            `Cannot register inactive kernel process ${pid}`,
          );
          return undefined;
        }

        const execGeneration = this.#processExecGenerationWithinKernelEntry(
          pid, entry,
        );
        if (execGeneration instanceof Error) {
          registrationPreconditionError = execGeneration;
          return undefined;
        }
        if (this.#memoryGroupAdmissionAvailable(entry, grouped
          ? MEMORY_GROUP_PROTOCOL.capability_admission | MEMORY_GROUP_PROTOCOL.place.capability : MEMORY_GROUP_PROTOCOL.capability_admission)) {
          const receipt = this.#readMemoryGroupReceiptWithinKernelEntry(pid, pid, execGeneration, entry);
          if (grouped) {
            const expected = grouped.receipt;
            if (typeof receipt === "number" || receipt.group !== expected.group
                || receipt.pid !== expected.pid || receipt.tid !== expected.tid
                || receipt.serial !== expected.serial || receipt.generation !== expected.generation
                || execGeneration !== expected.generation) {
              registrationPreconditionError = new Error("Grouped registration no longer names its exact kernel task image");
              return undefined;
            }
            // Recheck custody after Rust exports; a stale launch may not
            // regain host access through a retained replica handle.
            try {
              if (grouped.store.processRegistration(grouped.handle).source !== source) {
                registrationPreconditionError = new Error("Grouped registration image source changed");
              }
            } catch (error) {
              registrationPreconditionError = error instanceof Error ? error : new Error(String(error));
            }
            if (registrationPreconditionError) return undefined;
          } else if (typeof receipt !== "number") {
            registrationPreconditionError = new Error("Grouped process requires explicit virtual-memory registration");
            return undefined;
          } else if (receipt !== -ERRNO.ENOENT) {
            registrationPreconditionError = new KernelTaskBindingError(pid, pid, -receipt,
              "Cannot prove native process memory registration");
            return undefined;
          }
        } else if (grouped) {
          registrationPreconditionError = new Error("Kernel memory-group admission is unavailable");
          return undefined;
        }
        const registration: ProcessRegistration = {
          pid, memory, source, channels, execGeneration, borrowedAddressSpace,
          ptrWidth,
          grouped: grouped && Object.freeze({ store: grouped.store, handle: grouped.handle, receipt: grouped.receipt }),
        };
        this.#noteGuestMayRun(source);
        Object.defineProperty(registration, "execGeneration", {
          value: execGeneration,
          writable: false, configurable: false, enumerable: true,
        });

        if (argv !== undefined && env !== undefined) {
          registrationPreconditionError =
            this.#replaceProcessMetadataWithinKernelEntry(
              pid,
              argv,
              env,
              entry,
            );
          if (registrationPreconditionError !== null) return undefined;
        }

        // WHY: metadata allocation errors are recoverable and return without
        // publishing a host registration. Complete that transaction before
        // mutating any layout field so a failed attempt leaves the whole
        // kernel Process unchanged and can be retried safely.
        // A parked blocking transfer re-executes on the caller's own buffer,
        // which the kernel finds from the request in the caller's channel.
        const setMainChannel = this.#kernelInstanceForEntry(entry).exports
          .kernel_set_main_channel_addr as (pid: number, addr: bigint) => number;
        if (!grouped && setMainChannel(pid, BigInt(stableChannelOffsets[0]!)) !== 0) {
          throw new Error("kernel_set_main_channel_addr refused the registration");
        }
        if (grouped) for (const channel of channels) {
          grouped.store.completion(grouped.receipt, MEMORY_GROUP_PROTOCOL.completion.commands.bind, entry,
            { channel: channel.channelOffset });
          this.#groupChannelBindings.set(channel, { store: grouped.store, receipt: grouped.receipt });
        }
        entry.deferProtocolEffect(() => {
          // WHY: publish the replacement channel generation only after every
          // Rust mutation has completed and the entry scope is revoked. Host
          // callbacks and listeners can therefore observe either the old
          // registration or the complete new one, never a partial mixture.
          this.processes.set(pid, registration);
          if (grouped) this.#registeredMemoryGroupReplicas.add(grouped.handle);
          this.activeChannels.push(...channels);

          if (this.usePolling) {
            this.startPolling();
          } else {
            for (const channel of channels) {
              this.listenOnChannel(channel);
            }
          }
          return undefined;
        });
        entry.deferObserverEffect(() => {
          // WHY: target discovery is weak retirement telemetry, not part of
          // process registration. Invoke the host only after the exact
          // registration is committed and all kernel authority is revoked.
          this.observeProcessMemoryTarget(memory, memory);
          this.observeProcessMemoryTarget(memory, memory.buffer);
          this.observeProcessMemoryTarget(memory, registration);
          for (const channel of channels) {
            this.observeProcessMemoryTarget(memory, channel);
            if (channel.i32View) this.observeProcessMemoryTarget(memory, channel.i32View);
          }
          return undefined;
        });
        return undefined;
      },
    );
    if (registrationPreconditionError !== null) {
      throw registrationPreconditionError;
    }
    if (deferred) {
      throw new KernelReentrantEntryError(
        `kernel process registration pid=${pid}`,
      );
    }
  }

  /**
   * Read only under a canonical entry, never from a host import. The getter
   * has no callbacks and returns full unsigned generation bytes in exact leased
   * kernel scratch; neither a signed sentinel nor a process-memory view is used.
   */
  #processExecGenerationWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): bigint | Error {
    const getter = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_process_exec_generation;
    if (typeof getter !== "function") {
      return new Error("Kernel missing required kernel_get_process_exec_generation export");
    }
    return this.#requireMainScratchRegion().withLease((lease) => {
      const result = this.#invokeEntryScratchExport(
        entry, lease, "kernel_get_process_exec_generation",
        [pid, lease.exportPointer(0, 8), 8],
      );
      if (result !== 8) {
        return new KernelTaskBindingError(pid, undefined, result < 0 ? -result : EIO,
          result < 0
            ? `Cannot read kernel process ${pid} exec generation: errno ${-result}`
            : `Invalid kernel process ${pid} exec generation byte count ${result}`);
      }
      const bytes = lease.copyOut(0, 8);
      return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getBigUint64(0, true);
    });
  }

  /**
   * Side-effect-free exec argv/environment validation. Call this before the
   * irreversible exec commit so oversized metadata returns E2BIG to the old
   * image instead of failing while the replacement worker is being installed.
   */
  validateExecMetadata(
    argv: readonly ProcessMetadataEntry[],
    env: readonly ProcessMetadataEntry[],
    ptrWidth: 4 | 8 = 4,
  ): number {
    if (
      argv.length > PROCESS_STARTUP_MAX_ARGV_COUNT
      || env.length > PROCESS_STARTUP_MAX_ENVP_COUNT
    ) {
      return -E2BIG;
    }
    // Account for the null pointer terminating each vector even when it is
    // explicitly empty. The independently checked generated count ceilings
    // are the startup representation contract; pointer/string bytes remain a
    // separate ARG_MAX contract.
    let totalBytes = 2 * ptrWidth;
    for (const value of [...argv, ...env]) {
      const encodedLength = processMetadataBytes(value).byteLength;
      if (encodedLength > PROCESS_METADATA_ENTRY_MAX_BYTES) return -E2BIG;
      totalBytes += ptrWidth + encodedLength + 1;
      if (!Number.isSafeInteger(totalBytes) || totalBytes > POSIX_ARG_MAX_BYTES) {
        return -E2BIG;
      }
    }
    return 0;
  }

  #replaceProcessMetadataWithinKernelEntry(
    pid: number,
    argv: readonly ProcessMetadataEntry[],
    environment: readonly ProcessMetadataEntry[],
    entry: KernelWorkerEntryContext,
  ): Error | null {
    const exports = this.#kernelInstanceForEntry(entry).exports;
    const begin = exports.kernel_process_metadata_begin as
      ((pid: number) => number) | undefined;
    const stage = exports.kernel_process_metadata_stage as
      | ((
          pid: number,
          token: number,
          kind: number,
          dataPtr: KernelPointer,
          dataLen: number,
        ) => number)
      | undefined;
    const commit = exports.kernel_process_metadata_commit as
      ((pid: number, token: number) => number) | undefined;
    const cancel = exports.kernel_process_metadata_cancel as
      ((pid: number, token: number) => number) | undefined;
    if (
      typeof begin !== "function"
      || typeof stage !== "function"
      || typeof commit !== "function"
      || typeof cancel !== "function"
    ) {
      // WHY: an aggregate setter or clear-then-push fallback either revives a
      // bare variable pointer or exposes a prefix after a later allocation
      // failure. ABI 43 admits only the token-bound build-then-swap protocol.
      return new Error(
        "Kernel missing required atomic process metadata exports",
      );
    }

    const token = begin(pid);
    if (Number.isInteger(token) && token < 0) {
      return new Error(
        `Failed to begin process metadata replacement for pid ${pid}: errno ${-token}`,
      );
    }
    if (!Number.isInteger(token) || token === 0) {
      throw new Error(
        `Process metadata begin returned invalid token ${String(token)} for pid ${pid}`,
      );
    }

    let committed = false;
    let cancelAllowed = true;
    let operationError: Error | null = null;
    try {
      const vectors = [
        [PROCESS_METADATA_KIND_ARGV, argv],
        [PROCESS_METADATA_KIND_ENVIRONMENT, environment],
      ] as const;
      for (const [kind, values] of vectors) {
        for (const value of values) {
          const encoded = processMetadataBytes(value);
          if (encoded.byteLength > PROCESS_METADATA_ENTRY_MAX_BYTES) {
            operationError = new Error(
              `Process metadata entry exceeds bounded scratch transport: errno ${E2BIG}`,
            );
            break;
          }
          // A Rust stage can grow memory. A fresh lease rechecks the
          // replacement buffer and owns the bytes through the complete
          // synchronous copy into the transaction.
          const stageResult = this.#requireMainScratchRegion().withLease((scratch) => {
            scratch.copyFrom(encoded);
            return this.#invokeEntryScratchExport(
              entry,
              scratch,
              "kernel_process_metadata_stage",
              [
                pid,
                token,
                kind,
                scratch.exportPointer(0, encoded.byteLength),
                encoded.byteLength,
              ],
            );
          });
          if (stageResult < 0) {
            operationError = new Error(
              `Failed to stage process metadata for pid ${pid}: errno ${-stageResult}`,
            );
            break;
          }
          if (stageResult !== 0) {
            throw new Error(
              `Process metadata stage returned invalid result ${stageResult} for pid ${pid}`,
            );
          }
        }
        if (operationError !== null) break;
      }

      if (operationError === null) {
        const commitResult = commit(pid, token);
        if (commitResult < 0) {
          operationError = new Error(
            `Failed to commit process metadata for pid ${pid}: errno ${-commitResult}`,
          );
        } else if (commitResult !== 0) {
          throw new Error(
            `Process metadata commit returned invalid result ${commitResult} for pid ${pid}`,
          );
        } else {
          committed = true;
        }
      }
    } catch (error) {
      if (isKernelExportFailure(error)) {
        // A trap leaves the Rust transition uncertain. The entry gate poisons
        // this entire generation; entering another export to cancel would
        // pretend the trapped instance were still reusable.
        cancelAllowed = false;
      }
      throw error;
    } finally {
      if (!committed && cancelAllowed) {
        // WHY: Rust keeps the old pair live until commit. Always release the
        // staged allocation on every ordinary error so a later replacement
        // cannot overlap or inherit bytes from this failed operation.
        const cancelResult = cancel(pid, token);
        if (cancelResult < 0) {
          throw new Error(
            `Failed to cancel process metadata for pid ${pid}: errno ${-cancelResult}`,
          );
        }
        if (cancelResult !== 0) {
          throw new Error(
            `Process metadata cancel returned invalid result ${cancelResult} for pid ${pid}`,
          );
        }
      }
    }
    return operationError;
  }

  /**
   * Give `pid` host-supplied stdin: replace its fd 0 with the read end of a
   * kernel pipe whose write end the host owns. Call once, at spawn, before
   * the program runs, for processes whose stdin is not a PTY.
   */
  installHostStdinPipe(pid: number): void {
    this.#runOrDeferKernelEntry(
      `host stdin pipe install pid=${pid}`,
      (entry) => {
        const install = this.#kernelInstanceForEntry(entry).exports
          .kernel_install_host_stdin_pipe as (pid: number) => number;
        const pipeIdx = install(pid);
        if (!Number.isSafeInteger(pipeIdx) || pipeIdx < 0) {
          // WHY not throw: a throw inside a kernel entry is fatal to the whole
          // kernel. A failed install (no such pid, pipe table exhausted) is a
          // per-process outcome: the process keeps host handle 0 as stdin,
          // which reads as end-of-file.
          console.warn(
            `[kernel-worker] could not give pid ${pid} host stdin ` +
              `(kernel_install_host_stdin_pipe returned ${pipeIdx}); ` +
              "its stdin reads as end-of-file",
          );
          return undefined;
        }
        this.#hostStdinPipes.set(pipeIdx, { pending: [], closeWhenDrained: false });
        this.#hostStdinPipeByPid.set(pid, pipeIdx);
        this.#hostStdinDelivered.delete(pid);
        return undefined;
      },
    );
  }

  /**
   * Provide the whole of a process's stdin: the bytes are written into its
   * stdin pipe and the write end is closed, so readers see end-of-file once
   * they have read them.
   */
  setStdinData(pid: number, data: Uint8Array): void {
    this.#queueHostStdin(pid, data, true, "finite stdin data");
  }

  /**
   * Set stdout/stderr capture callbacks on the underlying kernel instance.
   * Must be called after construction but works at any time.
   */
  setOutputCallbacks(callbacks: {
    onStdout?: (data: Uint8Array) => void;
    onStderr?: (data: Uint8Array) => void;
  }): void {
    this.#kernel.mergeCallbacks(callbacks);
  }

  /** Set output callbacks that also receive the authoritative active pid. */
  setProcessOutputCallbacks(callbacks: {
    onStdout?: (pid: number, data: Uint8Array) => void;
    onStderr?: (pid: number, data: Uint8Array) => void;
  }): void {
    this.#kernel.mergeCallbacks({
      onStdout: callbacks.onStdout === undefined
        ? undefined
        : (data) => callbacks.onStdout!(this.currentHandlePid, data),
      onStderr: callbacks.onStderr === undefined
        ? undefined
        : (data) => callbacks.onStderr!(this.currentHandlePid, data),
    });
  }

  /** Observe a successfully registered kernel TCP listener. */
  setNetworkListenObserver(
    observer: (pid: number, fd: number, port: number) => void,
  ): void {
    this.networkListenObserver = observer;
  }

  /**
   * Append bytes to a process's stdin without closing it. Used for
   * interactive input that arrives incrementally; blocked readers wake as
   * soon as the bytes reach the pipe.
   */
  appendStdinData(pid: number, data: Uint8Array): void {
    this.#queueHostStdin(pid, data, false, "incremental stdin data");
  }

  /**
   * Whether the host has delivered every byte of `pid`'s stdin into its pipe
   * and closed the write end. Bytes may still sit in the pipe for a reader;
   * the host no longer owns them, and once the write end is closed the pipe
   * index can be reclaimed, so the host does not query it afterwards.
   */
  isStdinConsumed(pid: number): boolean {
    return this.#hostStdinDelivered.has(pid);
  }

  #queueHostStdin(
    pid: number,
    data: Uint8Array,
    close: boolean,
    label: string,
  ): void {
    const owned = new Uint8Array(plainUint8Array(data, label));
    this.#runOrDeferKernelEntry(
      `${label} pid=${pid}`,
      (entry) => {
        const pipeIdx = this.#hostStdinPipeForPid(pid, entry);
        const state = pipeIdx === undefined
          ? undefined
          : this.#hostStdinPipes.get(pipeIdx);
        if (pipeIdx === undefined || state === undefined) {
          // Nothing can read these bytes: the process uses a PTY, closed or
          // replaced fd 0 until no reader remained, its stdin was already
          // closed with setStdinData, or it (and every ancestor) exited. Like
          // a write to a pipe with no reader, the bytes are discarded. This is
          // an ordinary outcome of host input racing a process's lifetime
          // (a keypress arriving just after exit), never a kernel fault: a
          // throw here would latch the kernel entry gate as fatal.
          this.#warnHostStdinDropped(pid, owned.byteLength);
          return undefined;
        }
        if (owned.byteLength > 0) state.pending.push(owned);
        if (close) state.closeWhenDrained = true;
        this.#pumpHostStdin(pipeIdx, entry);
        return undefined;
      },
    );
  }

  /**
   * The host stdin pipe that input addressed to `pid` should go to: the pid's
   * own, or else the nearest ancestor's. A forked child that inherited fd 0
   * reads its parent's pipe (framebuffer demos address keyboard input to
   * whichever descendant owns the display), so the first resolution through
   * an ancestor is cached for later input. A pid whose own pipe was closed
   * resolves to nothing rather than to an ancestor's stream. Kernel task IDs
   * are never reused, so a cached route cannot reach an unrelated process.
   */
  #hostStdinPipeForPid(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): number | undefined {
    const own = this.#hostStdinPipeByPid.get(pid);
    if (own !== undefined) return own;
    if (this.#hostStdinDelivered.has(pid)) return undefined;
    let ancestor = this.getParentPid(pid, entry);
    for (let depth = 0; ancestor !== undefined && depth < 64; depth++) {
      if (this.#hostStdinDelivered.has(ancestor)) return undefined;
      const inherited = this.#hostStdinPipeByPid.get(ancestor);
      if (inherited !== undefined) {
        this.#hostStdinPipeByPid.set(pid, inherited);
        return inherited;
      }
      ancestor = this.getParentPid(ancestor, entry);
    }
    return undefined;
  }

  /** Report discarded host stdin once per pid, not once per keypress. */
  #hostStdinDropWarned = new Set<number>();
  #warnHostStdinDropped(pid: number, byteLength: number): void {
    if (this.#hostStdinDropWarned.has(pid)) return;
    this.#hostStdinDropWarned.add(pid);
    console.warn(
      `[kernel-worker] discarding ${byteLength} byte(s) of host stdin for pid ` +
        `${pid}: no open host stdin reaches it (later discards for this pid ` +
        "are not reported)",
    );
  }

  /**
   * Move queued stdin bytes into the pipe until it is full, close the write
   * end once everything is delivered (setStdinData), and wake readers. Runs
   * again whenever the kernel reports the pipe writable.
   */
  #pumpHostStdin(pipeIdx: number, entry: KernelWorkerEntryContext): void {
    const state = this.#hostStdinPipes.get(pipeIdx);
    if (!state) return;
    if (!this.#tcpPipeReadOpenWithinKernelEntry(pipeIdx, entry)) {
      // Every reader closed fd 0 or exited: nothing can read these bytes.
      this.#closeHostStdinPipe(pipeIdx, entry);
      return;
    }
    let wrote = false;
    while (state.pending.length > 0) {
      const chunk = state.pending[0]!;
      const n = this.writePipeChunked(0, pipeIdx, chunk, entry);
      if (n > 0) wrote = true;
      if (n >= chunk.byteLength) {
        state.pending.shift();
      } else {
        state.pending[0] = chunk.subarray(n);
        break;
      }
    }
    let closed = false;
    if (state.pending.length === 0 && state.closeWhenDrained) {
      this.#closeHostStdinPipe(pipeIdx, entry);
      closed = true;
    }
    if (wrote || closed) {
      entry.deferProtocolEffect(() => {
        this.notifyPipeReadable(pipeIdx);
        return undefined;
      });
    }
  }

  #closeHostStdinPipe(pipeIdx: number, entry: KernelWorkerEntryContext): void {
    this.#hostStdinPipes.delete(pipeIdx);
    for (const [pid, idx] of this.#hostStdinPipeByPid) {
      if (idx !== pipeIdx) continue;
      this.#hostStdinPipeByPid.delete(pid);
      this.#hostStdinDelivered.add(pid);
    }
    this.#closeTcpPipeWriteWithinKernelEntry(pipeIdx, entry);
  }

  /**
   * The process that owned a host stdin pipe exited. Children that inherited
   * fd 0 may still read it, so keep feeding the pipe while it has readers;
   * release it now only if none remain.
   */
  #releaseHostStdinForExitedProcess(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const pipeIdx = this.#hostStdinPipeByPid.get(pid);
    if (pipeIdx === undefined) return;
    // Keep the pid's route while the pipe lives: a child that inherited fd 0
    // may still read it, and input addressed to the exited pid (or resolved
    // through it by a descendant) still belongs to that stream.
    if (
      this.#hostStdinPipes.has(pipeIdx)
      && !this.#tcpPipeReadOpenWithinKernelEntry(pipeIdx, entry)
    ) {
      this.#closeHostStdinPipe(pipeIdx, entry);
    }
  }

  // ── PTY management ──

  /**
   * Create a PTY pair and wire fds 0/1/2 of `pid` to the slave side.
   * Returns the PTY index, or throws on failure.
   */
  setupPty(pid: number): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("PTY setup");
    }
    let result: number | null | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `PTY setup pid=${pid}`,
      (entry) => {
        result = this.#setupPtyWithinKernelEntry(pid, entry);
        return undefined;
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("PTY setup");
    }
    if (result === null) {
      throw new Error("Kernel missing kernel_pty_create export");
    }
    if (result < 0) {
      throw new Error(`kernel_pty_create failed: errno ${-result}`);
    }
    return result;
  }

  #setupPtyWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): number | null {
    const kernelPtyCreate = this.#kernelInstanceForEntry(entry).exports.kernel_pty_create as
      ((pid: number) => number) | undefined;
    if (!kernelPtyCreate) return null;
    const ptyIdx = kernelPtyCreate(pid);
    if (ptyIdx >= 0) {
      this.ptyIndexByPid.set(pid, ptyIdx);
      this.activePtyIndices.add(ptyIdx);
    }
    return ptyIdx;
  }

  /**
   * Write data to a PTY master (host → line discipline → slave).
   * Wakes any process blocked on reading the slave side.
   */
  ptyMasterWrite(ptyIdx: number, data: Uint8Array): void {
    const exactData = plainUint8Array(data, "PTY input");
    const input = this.#kernelEntryGate.mayDeferVoidIngress
      ? new Uint8Array(exactData)
      : exactData;
    this.#runOrDeferKernelEntry(
      "PTY input chunks",
      (entry) => {
        this.#writePtyMasterChunks(ptyIdx, input, entry);
        // WHY: ISIG queues signals in Rust just like kill/timer ingress.
        // A kernel-parked sleep has no host retry to wake below; consume the
        // kernel's completion event now, rather than waiting for its deadline.
        // The scratch lease used for input has already been released.
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        return undefined;
      },
    );
    // WHY: the output observer and readiness wake run only after the scoped
    // read is complete. A fresh FIFO entry keeps them ordered after all input
    // chunks without leaving any scoped authority live during the callback.
    this.#queuePtyOutputDrain(ptyIdx, true);
  }

  #writePtyMasterChunks(
    ptyIdx: number,
    exactData: Uint8Array,
    entry: KernelWorkerEntryContext,
  ): void {
    const kernelPtyMasterWrite = entry.instance.exports.kernel_pty_master_write as
      ((ptyIdx: number, bufPtr: KernelPointer, bufLen: number) => number) | undefined;
    if (!kernelPtyMasterWrite) return;
    const scratch = this.#requireMainScratchRegion();
    scratch.withLease((lease) => {
      let offset = 0;
      while (offset < exactData.byteLength) {
        const chunkLength = Math.min(
          exactData.byteLength - offset,
          scratch.capacity,
        );
        lease.copyFrom(exactData, 0, offset, chunkLength);
        const written = this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_pty_master_write",
          [
            ptyIdx,
            lease.exportPointer(0, chunkLength),
            chunkLength,
          ],
        );
        if (!Number.isSafeInteger(written) || written > chunkLength) {
          throw new KernelScratchError(
            "kernel PTY write exceeded its staged input",
            EIO,
          );
        }
        if (written <= 0) break;
        offset += written;
        if (written < chunkLength) break;
      }
    });
  }

  /**
   * Read all available data from a PTY master (slave output → host).
   * Returns data or null if empty.
   */
  ptyMasterRead(ptyIdx: number): Uint8Array | null {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("PTY master read");
    }
    let completed = false;
    let result: Uint8Array | null = null;
    const deferred = this.#runKernelEntryNowOrReject(
      `PTY master read index=${ptyIdx}`,
      (entry) => {
        result = this.#readPtyMasterWithinKernelEntry(ptyIdx, entry);
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError("PTY master read");
    }
    return result;
  }

  #readPtyMasterWithinKernelEntry(
    ptyIdx: number,
    entry: KernelWorkerEntryContext,
  ): Uint8Array | null {
    const kernelPtyMasterRead = this.#kernelInstanceForEntry(entry).exports.kernel_pty_master_read as
      ((ptyIdx: number, bufPtr: KernelPointer, bufLen: number) => number) | undefined;
    if (!kernelPtyMasterRead) return null;
    const scratch = this.#requireMainScratchRegion();
    const request = Math.min(4096, scratch.capacity);
    return scratch.withLease((lease) => {
      const args = [
        ptyIdx,
        lease.exportPointer(0, request),
        request,
      ] as const;
      const n = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_pty_master_read",
        args,
      );
      if (n <= 0) return null;
      if (!Number.isSafeInteger(n) || n > request) {
        throw new KernelScratchError(
          "kernel PTY read exceeded its requested scratch capacity",
          EIO,
        );
      }
      return lease.copyOut(0, n);
    });
  }

  /**
   * Resize a PTY and send SIGWINCH to the foreground process group.
   */
  ptySetWinsize(ptyIdx: number, rows: number, cols: number): void {
    this.#runOrDeferKernelEntry(
      "PTY resize",
      (entry) => {
        this.#ptySetWinsizeWithinKernelEntry(
          ptyIdx,
          rows,
          cols,
          entry,
        );
        return undefined;
      },
    );
  }

  #ptySetWinsizeWithinKernelEntry(
    ptyIdx: number,
    rows: number,
    cols: number,
    kernelEntry: KernelWorkerEntryContext,
  ): void {
    const kernelPtySetWinsize = kernelEntry.instance.exports
      .kernel_pty_set_winsize as
      ((ptyIdx: number, rows: number, cols: number) => number) | undefined;
    if (!kernelPtySetWinsize) return;
    kernelPtySetWinsize(ptyIdx, rows, cols);
    this.scheduleWakeBlockedRetries(kernelEntry);
    // The SIGWINCH the kernel may just have raised ends any kernel-owned park
    // (a sleep, a futex) of the thread it targets. Collect those decisions.
    this.#settleKernelWaitsWithinKernelEntry(kernelEntry);
  }

  /**
   * Register a callback for PTY output data.
   */
  onPtyOutput(ptyIdx: number, callback: (data: Uint8Array) => void): void {
    this.ptyOutputCallbacks.set(ptyIdx, callback);
    this.#queuePtyOutputDrain(ptyIdx);
  }

  #queuePtyOutputDrain(ptyIdx: number, wakeSlaveReader = false): void {
    this.#runOrDeferKernelEntry(
      "PTY output drain",
      (entry) => {
        if (wakeSlaveReader) {
          entry.deferProtocolEffect(() => {
            this.wakeAllBlockedRetries();
            this.scheduleWakeBlockedRetries();
          });
        }
        if (!this.ptyOutputCallbacks.has(ptyIdx)) return;
        const data = this.#readPtyMasterWithinKernelEntry(ptyIdx, entry);
        if (data === null) return;
        entry.deferObserverEffect(() => {
          const callback = this.ptyOutputCallbacks.get(ptyIdx);
          if (callback) callback(data);
        });
        entry.deferProtocolEffect(() => {
          this.#queuePtyOutputDrain(ptyIdx);
        });
      },
    );
  }

  /**
   * Drain all active PTY outputs. Called after each syscall completion
   * to flush any program output produced during the syscall.
   */
  private drainAllPtyOutputs(entry?: KernelWorkerEntryContext): void {
    if (this.activePtyIndices.size === 0) return;
    for (const ptyIdx of this.activePtyIndices) {
      if (!entry) {
        this.#queuePtyOutputDrain(ptyIdx);
        continue;
      }
      if (!this.ptyOutputCallbacks.has(ptyIdx)) continue;
      for (;;) {
        const data = this.#readPtyMasterWithinKernelEntry(ptyIdx, entry);
        if (data === null) break;
        // WHY: own every byte while this exact kernel entry remains live, but
        // invoke the untrusted terminal observer only after scope revocation.
        // Register these effects before channel publication so a guest cannot
        // resume before all output caused by its syscall reaches the host.
        const ownedData = data;
        entry.deferObserverEffect(() => {
          const callback = this.ptyOutputCallbacks.get(ptyIdx);
          if (callback) callback(ownedData);
        });
      }
    }
  }

  /**
   * Set the working directory for a process.
   * Must be called after registerProcess and before the process starts.
   */
  setCwd(pid: number, cwd: string): void {
    if (!this.#initialized) throw new Error("Kernel not initialized");
    const encoded = new TextEncoder().encode(cwd);
    // kernel_set_cwd applies PATH_MAX too, but that would be after the host
    // copy. Reject first so an oversized pathname never reaches scratch.
    if (encoded.byteLength >= POSIX_PATH_MAX_BYTES) {
      throw new Error(`setCwd failed for pid ${pid}: cwd exceeds PATH_MAX`);
    }
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("initial cwd setup");
    }
    let result: number | null | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `initial cwd setup pid=${pid}`,
      (entry) => {
        result = this.#setCwdWithinKernelEntry(pid, encoded, entry);
        return undefined;
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("initial cwd setup");
    }
    if (result === null) {
      // WHY: initial cwd is part of the current host/kernel contract. A
      // silent older-kernel no-op would report a different cwd than the
      // process actually owns after the checked scratch transfer.
      throw new Error("Kernel missing required kernel_set_cwd export");
    }
    if (result < 0) {
      throw new Error(`setCwd failed for pid ${pid}: errno ${-result}`);
    }
  }

  #setCwdWithinKernelEntry(
    pid: number,
    encoded: Uint8Array,
    entry: KernelWorkerEntryContext,
  ): number | null {
    const kernelSetCwd = this.#kernelInstanceForEntry(entry).exports.kernel_set_cwd as
      ((pid: number, ptr: KernelPointer, len: number) => number) | undefined;
    if (typeof kernelSetCwd !== "function") return null;
    const result = this.#requireMainScratchRegion().withLease((scratch) => {
      scratch.copyFrom(encoded);
      return this.#invokeEntryScratchExport(
        entry,
        scratch,
        "kernel_set_cwd",
        [
          pid,
          scratch.exportPointer(0, encoded.byteLength),
          encoded.byteLength,
        ],
      );
    });
    return result;
  }

  /**
   * Set a freshly-created process's initial real/effective uid and gid.
   * Must be called after registerProcess and before the process starts.
   */
  setCredentials(pid: number, ids: { uid?: number; gid?: number }): void {
    if (!this.#initialized) throw new Error("Kernel not initialized");
    const uid = ids.uid;
    const gid = ids.gid;
    if (uid == null && gid == null) return;
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("initial credential setup");
    }

    const unchanged = 0xffffffff;
    let result: number | null | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `initial credential setup pid=${pid}`,
      (entry) => {
        result = this.#setCredentialsWithinKernelEntry(
          pid,
          uid ?? unchanged,
          gid ?? unchanged,
          entry,
        );
        return undefined;
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("initial credential setup");
    }
    if (result === null) {
      throw new Error("Kernel missing kernel_set_process_credentials export");
    }
    if (result < 0) {
      throw new Error(
        `setCredentials failed for pid ${pid}: errno ${-result}`,
      );
    }
  }

  #setCredentialsWithinKernelEntry(
    pid: number,
    uid: number,
    gid: number,
    entry: KernelWorkerEntryContext,
  ): number | null {
    const direct = this.#kernelInstanceForEntry(entry).exports
      .kernel_set_process_credentials as
      ((pid: number, uid: number, gid: number) => number) | undefined;
    if (!direct) return null;
    return direct(pid, uid, gid);
  }

  /**
   * Snapshot the kernel's process table. Returns one ProcessSnapshot per
   * live process. Used by Inspector → Procs (Kandelo UI) and any host that
   * wants a `ps`-equivalent without spawning a user-mode reader.
   *
   * Reads from the kernel's scratch buffer. If the buffer overflows on a
   * very large process table, returns an empty array — host can wrap with
   * a retry on a larger scratch alloc.
   *
   * Returns an empty array if the kernel hasn't initialized yet or doesn't
   * expose the export (older kernels).
   */
  // ── Syscall trace (opt-in live ring in the kernel) ─────────────────────
  //
  // The kernel records and decodes every syscall, channel and direct
  // (crates/runtime-core/src/syscall_trace.rs). enableSyscallTrace() turns
  // its live ring on; the main thread polls drainSyscallTrace() every
  // ~250 ms. The ring drops its oldest records past 4096, so a forgotten
  // subscriber cannot grow kernel memory.

  /** The trace state a subscriber asked for, applied at the next entry. */
  #syscallTraceWanted = false;
  #syscallTraceApplied = false;

  enableSyscallTrace(): void {
    this.#syscallTraceWanted = true;
    this.#applySyscallTraceSwitch();
  }

  disableSyscallTrace(): void {
    this.#syscallTraceWanted = false;
    this.#applySyscallTraceSwitch();
  }

  #applySyscallTraceSwitch(): void {
    if (!this.#initialized || this.#syscallTraceApplied === this.#syscallTraceWanted) return;
    const wanted = this.#syscallTraceWanted;
    this.#runOrDeferKernelEntry("syscall trace switch", (entry) => {
      const set = this.#kernelInstanceForEntry(entry).exports.kernel_syscall_trace_set as (on: number) => void;
      set(wanted ? 1 : 0);
      this.#syscallTraceApplied = wanted;
      return undefined;
    });
  }

  /**
   * The live trace records the kernel holds, oldest first; empty while the
   * kernel is busy (they stay queued for the next poll).
   */
  drainSyscallTrace(): SyscallTraceEvent[] {
    if (!this.#initialized) return [];
    this.#applySyscallTraceSwitch();
    if (!this.#syscallTraceApplied) return [];
    const events: SyscallTraceEvent[] = [];
    this.#runKernelEntryNowOrReject("syscall trace drain", (entry) => {
      for (;;) {
        const bytes = this.#requireMainScratchRegion().withLease((lease) => {
          const count = this.#invokeEntryScratchExport(
            entry,
            lease,
            "kernel_syscall_trace_drain",
            [lease.exportPointer(0, SYSCALL_TRACE_DRAIN_BYTES), SYSCALL_TRACE_DRAIN_BYTES],
          );
          if (!Number.isSafeInteger(count) || count < 0) {
            throw new KernelScratchError(`kernel syscall trace drain returned ${count}`, EIO);
          }
          return count === 0 ? null : { count, bytes: lease.copyOut(0, SYSCALL_TRACE_DRAIN_BYTES) };
        });
        if (bytes === null) break;
        events.push(...parseSyscallTraceRecords(bytes.bytes, bytes.count));
      }
      return undefined;
    });
    return events;
  }

  /** Pass one channel syscall to the kernel's syscall trace. */
  #traceChannelSyscallWithinKernelEntry(
    channel: ChannelInfo,
    syscallNr: number,
    args: readonly ChannelScalarValue[],
    entry: KernelWorkerEntryContext,
  ): void {
    const lo = (v: ChannelScalarValue | undefined): number =>
      v === undefined ? 0 : typeof v === "bigint" ? Number(BigInt.asUintN(32, v)) : v >>> 0;
    const hi = (v: ChannelScalarValue | undefined): number =>
      v === undefined ? 0 : typeof v === "bigint"
        ? Number(BigInt.asUintN(32, v >> 32n))
        : Math.floor(v / 4294967296) >>> 0;
    const trace = this.#kernelInstanceForEntry(entry).exports.kernel_trace_syscall as (...words: number[]) => void;
    trace(
      channel.pid, this.guestTidForChannel(channel), syscallNr,
      lo(args[0]), hi(args[0]), lo(args[1]), hi(args[1]), lo(args[2]), hi(args[2]),
      lo(args[3]), hi(args[3]), lo(args[4]), hi(args[4]), lo(args[5]), hi(args[5]),
    );
  }

  /** `pid`'s recent syscalls as the kernel recorded them, or "". */
  #syscallHistoryWithinKernelEntry(pid: number, entry: KernelWorkerEntryContext): string {
    try {
      return this.#requireMainScratchRegion().withLease((lease) => {
        const length = this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_syscall_history",
          [pid, lease.exportPointer(0, SYSCALL_HISTORY_BYTES), SYSCALL_HISTORY_BYTES],
        );
        const copied = Math.min(Math.max(0, length), SYSCALL_HISTORY_BYTES);
        return new TextDecoder().decode(lease.copyOut(0, copied));
      });
    } catch (error) {
      // A trapped kernel stays fatal. Otherwise a failure report must not
      // fail for want of its history (the scratch may already be leased by
      // the call being reported).
      this.#rethrowKernelEntryFatal(error);
      return "";
    }
  }

  /** The decoded form of `pid`'s latest syscall, for the syscall log. */
  #lastSyscallLineWithinKernelEntry(pid: number, entry: KernelWorkerEntryContext): string {
    return this.#syscallHistoryWithinKernelEntry(pid, entry).split("\n").at(-1)?.trim() ?? "";
  }

  enumProcs(): ProcessSnapshot[] {
    if (!this.#initialized) return [];
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("process enumeration");
    }
    let completed = false;
    let owned: Uint8Array | null = null;
    const deferred = this.#runKernelEntryNowOrReject(
      "process enumeration",
      (entry) => {
        owned = this.#enumProcsWithinKernelEntry(entry);
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError("process enumeration");
    }
    if (!owned) return [];
    const snapshots = parseProcSnapshots(owned);
    for (const snapshot of snapshots) {
      const registration = this.processes.get(snapshot.pid);
      if (registration) {
        snapshot.memoryBytes = registration.memory.buffer.byteLength;
      }
    }
    return snapshots;
  }

  #enumProcsWithinKernelEntry(
    entry: KernelWorkerEntryContext,
  ): Uint8Array | null {
    const enumProcs = this.#kernelInstanceForEntry(entry).exports.kernel_enum_procs as
      ((ptr: KernelPointer, len: number) => number) | undefined;
    if (!enumProcs) return null;
    const scratch = this.#requireMainScratchRegion();
    return scratch.withLease((lease) => {
      const request = Math.min(SCRATCH_SIZE, scratch.capacity);
      const n = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_enum_procs",
        [
          lease.exportPointer(0, request),
          request,
        ],
      );
      if (n <= 0) return null;
      if (!Number.isSafeInteger(n) || n > request) {
        throw new KernelScratchError(
          "kernel process enumeration exceeded scratch capacity",
          EIO,
        );
      }
      return lease.copyOut(0, n);
    });
  }

  /**
   * Read `/proc/[pid]/maps` for a foreign process. Returns the raw Linux-
   * style text (one line per mapped region) or `null` if the pid doesn't
   * exist. Empty string if the process has no mappings.
   */
  readProcMaps(pid: number): string | null {
    if (!this.#initialized) return null;
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("process maps read");
    }
    let completed = false;
    let owned: Uint8Array | null = null;
    const deferred = this.#runKernelEntryNowOrReject(
      `process maps read pid=${pid}`,
      (entry) => {
        owned = this.#readProcMapsWithinKernelEntry(pid, entry);
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError("process maps read");
    }
    if (owned === null) return null;
    return new TextDecoder("utf-8", { fatal: false }).decode(owned);
  }

  #readProcMapsWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): Uint8Array | null {
    const readMaps = this.#kernelInstanceForEntry(entry).exports.kernel_read_proc_maps as
      ((pid: number, ptr: KernelPointer, len: number) => number) | undefined;
    if (!readMaps) return null;
    const scratch = this.#requireMainScratchRegion();
    return scratch.withLease((lease) => {
      const request = Math.min(SCRATCH_SIZE, scratch.capacity);
      const n = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_read_proc_maps",
        [
          pid,
          lease.exportPointer(0, request),
          request,
        ],
      );
      if (n < 0) return null; // -ESRCH or similar
      if (n === 0) return new Uint8Array(0);
      if (!Number.isSafeInteger(n) || n > request) {
        throw new KernelScratchError(
          "kernel process maps output exceeded scratch capacity",
          EIO,
        );
      }
      return lease.copyOut(0, n);
    });
  }

  /**
   * Unregister a process. Stops listening on its channels and removes
   * it from the kernel's process table.
   */
  unregisterProcess(
    pid: number,
    space?: ProcessMemorySource,
  ): boolean {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(`process unregister pid=${pid}`);
    }
    let result = true;
    const deferred = this.#runKernelEntryNowOrReject(
      `process unregister pid=${pid}`,
      (entry) => {
        result = this.#unregisterProcessWithinKernelEntry(
          pid,
          entry,
          space,
        );
        return undefined;
      },
    );
    if (deferred) {
      throw new KernelReentrantEntryError(`process unregister pid=${pid}`);
    }
    return result;
  }

  #unregisterProcessWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
    space?: ProcessMemorySource,
  ): boolean {
    const registration = this.processes.get(pid);
    if (!registration) return true;
    if (space && registration.source !== space) return false;
    this.#revokeStatLeaseBinding(pid, registration.memory);
    this.#releaseDirectDescriptorsWithinKernelEntry(this.#directOwnersOf(pid, registration.source), entry);

    this.#retireProcessHostTimersWithinKernelEntry(pid, entry, true);
    this.retireAsyncChannelsForProcess(pid, entry);

    this.releaseProcessViews(pid, registration.source);

    // Remove channels from active list
    this.activeChannels = this.activeChannels.filter((ch) => ch.pid !== pid);
    this.clearProcessThreadTransportState(pid);

    // Clean up network listeners/endpoints for this process.
    this.#cleanupProcessNetworkWithinKernelEntry(pid, entry);

    // Clean up pending poll retries
    this.cleanupPendingPollRetries(pid);
    // Clean up pending select retries
    this.cleanupPendingSelectRetries(pid);
    this.#retireKernelWaitsForProcess(pid, entry);
    // Clean up pending pipe readers/writers
    this.cleanupPendingPipeReaders(pid);
    this.cleanupPendingPipeWriters(pid);
    // Clean up socket timeout timers for this process
    for (const [ch, timer] of this.socketTimeoutTimers) {
      if (ch.pid === pid) {
        this.#cancelRegisteredTimeout(timer);
        this.socketTimeoutTimers.delete(ch);
      }
    }

    // Remove from kernel process table
    this.#removeFromKernelProcessTableWithinKernelEntry(pid, entry);

    this.processes.delete(pid);
    this.#releaseHostStdinForExitedProcess(pid, entry);

    // Stop poller if no more processes
    if (this.usePolling && this.processes.size === 0) {
      this.stopPolling();
    }

    // Clean up PTY state
    const ptyIdx = this.ptyIndexByPid.get(pid);
    if (ptyIdx !== undefined) {
      this.ptyIndexByPid.delete(pid);
      this.activePtyIndices.delete(ptyIdx);
      this.ptyOutputCallbacks.delete(ptyIdx);
    }
    return true;
  }

  /**
   * Deactivate a process's channels without removing it from the kernel
   * process table. Used for zombie processes that need to remain queryable
   * (getpgid, setpgid) until reaped by wait/waitpid.
   */
  /**
   * Remove a pid from the wasm kernel's ProcessTable entirely. Used by
   * the worker-entry's crash path: when a worker dies via a wasm trap
   * (signature mismatch, OOM, etc.) the kernel never saw a SYS_EXIT, so
   * its ProcessTable still has the pid in state=Running. After this
   * runs, kernel_enum_procs no longer reports it and a parent's
   * waitpid() returns ECHILD — accurate for "the process really is gone."
   *
   * Don't call this for normal exits — the kernel marks those Exited
   * (zombie) so the parent can still reap.
   */
  removeProcessFromKernelTable(pid: number): void {
    if (!this.#initialized) {
      throw new Error("Kernel is not initialized for process removal");
    }
    this.removeFromKernelProcessTable(pid);
  }

  private cancelAlarmTimerForProcess(pid: number): void {
    const alarmTimer = this.alarmTimers.get(pid);
    if (alarmTimer === undefined) return;
    // WHY: browser timer handles may be zero, and deleting the exact identity
    // before cancellation makes an already-queued old callback inert even if
    // the numeric PID is registered again.
    this.alarmTimers.delete(pid);
    this.#cancelRegisteredTimeout(alarmTimer);
  }

  private hostPosixTimerIdsForProcess(pid: number): number[] {
    const prefix = `${pid}:`;
    const timerIds: number[] = [];
    for (const key of this.posixTimers.keys()) {
      if (!key.startsWith(prefix)) continue;
      const timerId = Number(key.slice(prefix.length));
      if (!Number.isSafeInteger(timerId) || timerId < 0 || timerId > 0xffff_ffff) {
        throw new Error(`invalid host POSIX timer identity ${key}`);
      }
      timerIds.push(timerId);
    }
    return timerIds;
  }

  /** Materialize Rust-owned timer identities before a process can be reaped. */
  #prepareProcessHostTimerCleanupWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
    allowMissingRustProcess: boolean,
  ): ProcessHostTimerCleanupPlan {
    const scratch = this.#requireMainScratchRegion();
    const headerBytes = 8;
    const timerIdBytes = 4;
    if (scratch.capacity < headerBytes + timerIdBytes) {
      throw new KernelScratchError(
        "kernel timer cleanup scratch cannot hold one timer identity",
        EIO,
      );
    }
    const outCapacity = scratch.capacity
      - ((scratch.capacity - headerBytes) % timerIdBytes);
    const maxTimerIds = (outCapacity - headerBytes) / timerIdBytes;
    const output = scratch.withLease((lease) => {
      const result = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_take_process_timer_cleanup",
        [pid, lease.exportPointer(0, outCapacity), outCapacity],
      );
      if (result < 0) return { result, bytes: null };
      if (!Number.isSafeInteger(result) || result > maxTimerIds) {
        throw new KernelScratchError(
          `kernel returned invalid timer cleanup count ${result}`,
          EIO,
        );
      }
      return {
        result,
        bytes: lease.copyOut(0, headerBytes + result * timerIdBytes),
      };
    });

    if (
      output.result === -ERANGE
      || (output.result === -ESRCH && allowMissingRustProcess)
    ) {
      // WHY: an oversized list remains wholly Rust-owned, while wait/reap may
      // remove a zombie before asynchronous Worker detachment. In either
      // explicit boundary, these maps are still exact platform-handle evidence
      // and Rust has consumed no partial cleanup list.
      return {
        cancelAlarm: this.alarmTimers.has(pid),
        posixTimerIds: this.hostPosixTimerIdsForProcess(pid),
        mismatch: null,
      };
    }
    if (output.result < 0) {
      throw new KernelScratchError(
        `kernel process timer cleanup failed: ${output.result}`,
        -output.result,
      );
    }
    const bytes = output.bytes;
    if (bytes === null) {
      throw new KernelScratchError(
        "kernel timer cleanup omitted a successful output",
        EIO,
      );
    }
    const view = new DataView(
      bytes.buffer,
      bytes.byteOffset,
      bytes.byteLength,
    );
    const headerCount = view.getUint32(4, true);
    if (headerCount !== output.result) {
      throw new KernelScratchError(
        `kernel timer cleanup header count ${headerCount} did not match `
          + `result ${output.result}`,
        EIO,
      );
    }
    const cancelAlarm = view.getUint32(0, true) !== 0;
    const rustTimerIds: number[] = [];
    const seenTimerIds = new Set<number>();
    for (let index = 0; index < headerCount; index++) {
      const timerId = view.getUint32(
        headerBytes + index * timerIdBytes,
        true,
      );
      if (seenTimerIds.has(timerId)) {
        throw new KernelScratchError(
          `kernel repeated timer cleanup identity ${timerId}`,
          EIO,
        );
      }
      seenTimerIds.add(timerId);
      rustTimerIds.push(timerId);
    }

    const hostAlarmExists = this.alarmTimers.has(pid);
    const extraHostTimerIds = this.hostPosixTimerIdsForProcess(pid)
      .filter((timerId) => !seenTimerIds.has(timerId));
    const mismatchParts: string[] = [];
    if (hostAlarmExists && !cancelAlarm) {
      mismatchParts.push("host alarm had no Rust owner");
    }
    if (extraHostTimerIds.length !== 0) {
      mismatchParts.push(
        `${extraHostTimerIds.length} host POSIX timer(s) had no Rust owner`,
      );
    }
    return {
      cancelAlarm: cancelAlarm || hostAlarmExists,
      posixTimerIds: [...rustTimerIds, ...extraHostTimerIds],
      mismatch: mismatchParts.length === 0 ? null : mismatchParts.join("; "),
    };
  }

  private applyProcessHostTimerCleanup(
    pid: number,
    plan: ProcessHostTimerCleanupPlan,
  ): void {
    if (plan.cancelAlarm) this.cancelAlarmTimerForProcess(pid);
    for (const timerId of plan.posixTimerIds) {
      const key = `${pid}:${timerId}`;
      const timer = this.posixTimers.get(key);
      if (timer === undefined) continue;
      // Delete first so an already-queued callback cannot act on a generation
      // whose Rust timer identity has just been consumed.
      this.posixTimers.delete(key);
      this.#cancelRegisteredTimeout(timer.timeout);
      if (timer.interval !== undefined) {
        clearInterval(timer.interval);
      }
      if (timer.longInterval !== undefined) {
        this.#cancelRegisteredTimeout(timer.longInterval);
      }
    }
    if (plan.mismatch !== null) {
      throw new Error(`process ${pid} timer ownership mismatch: ${plan.mismatch}`);
    }
  }

  #retireProcessHostTimersWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
    allowMissingRustProcess = false,
  ): void {
    const plan = this.#prepareProcessHostTimerCleanupWithinKernelEntry(
      pid,
      entry,
      allowMissingRustProcess,
    );
    if (
      !plan.cancelAlarm
      && plan.posixTimerIds.length === 0
      && plan.mismatch === null
    ) {
      return;
    }
    entry.deferProtocolEffect(() => {
      this.applyProcessHostTimerCleanup(pid, plan);
      return undefined;
    });
  }

  deactivateProcess(
    pid: number,
    space?: ProcessMemorySource,
  ): boolean {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(`process deactivation pid=${pid}`);
    }
    let result = true;
    const deferred = this.#runKernelEntryNowOrReject(
      `process deactivation pid=${pid}`,
      (entry) => {
        result = this.#deactivateProcessWithinKernelEntry(
          pid,
          entry,
          space,
        );
        return undefined;
      },
    );
    if (deferred) {
      throw new KernelReentrantEntryError(`process deactivation pid=${pid}`);
    }
    return result;
  }

  #deactivateProcessWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
    space?: ProcessMemorySource,
  ): boolean {
    const registration = this.processes.get(pid);
    if (!registration) return true;
    if (space && registration.source !== space) return false;
    this.#revokeStatLeaseBinding(pid, registration.memory);
    this.#releaseDirectDescriptorsWithinKernelEntry(this.#directOwnersOf(pid, registration.source), entry);
    this.#retireProcessHostTimersWithinKernelEntry(pid, entry, true);
    this.retireAsyncChannelsForProcess(pid, entry);
    this.releaseProcessViews(pid, registration.source);
    this.activeChannels = this.activeChannels.filter((ch) => ch.pid !== pid);
    this.clearProcessThreadTransportState(pid);
    // Failure reports read its history until now, and what it shares is
    // written back from its memory.
    const detached = this.#kernelInstanceForEntry(entry).exports.kernel_process_detached as (pid: number) => void;
    detached(pid);
    this.processes.delete(pid);
    this.#releaseHostStdinForExitedProcess(pid, entry);
    // Clean up pending poll retries
    this.cleanupPendingPollRetries(pid);
    // Clean up pending select retries
    this.cleanupPendingSelectRetries(pid);
    this.#retireKernelWaitsForProcess(pid, entry);
    // Clean up network listeners/endpoints for this process.
    this.#cleanupProcessNetworkWithinKernelEntry(pid, entry);
    return true;
  }

  /**
   * Drop persistent device/view aliases only for the exact current process
   * generation. A stale exec continuation must never clear the replacement
   * image merely because it inherited the same numeric pid.
   */
  private releaseProcessViews(
    pid: number,
    space: ProcessMemorySource,
    transition: "exit" | "exec" = "exit",
  ): boolean {
    const registration = this.processes.get(pid);
    if (!registration || registration.source !== space) return false;
    this.#kernel.releaseProcessViews(pid, transition);
    return true;
  }

  /** Run one exec-request operation for `pid` in a kernel entry of its own.
   * A busy gate refuses it without running it; the launch retries that. */
  #execRequestEntry(
    label: string,
    pid: number,
    operation: (entry: KernelWorkerEntryContext) => number,
  ): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let result: number | undefined;
    this.#runImmediateKernelEntry(`kernel exec request ${label} pid=${pid}`, (entry) => {
      const previousPid = this.currentHandlePid;
      this.currentHandlePid = pid;
      try {
        result = operation(entry);
      } finally {
        this.currentHandlePid = previousPid;
      }
      // Closing a file can wake a waiter.
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return undefined;
    });
    if (result === undefined) throw new KernelReentrantEntryError(`kernel exec request ${label}`);
    return result;
  }

  /** Launch the first program of process `pid`, from its file `path`, with
   * these arguments. Returns its exec request, or a negated errno. The host
   * then asks the kernel for what there is to do. */
  launchFirst(
    pid: number,
    path: string,
    argv: readonly ProcessMetadataEntry[],
    envp: readonly ProcessMetadataEntry[],
  ): number {
    const encodedPath = new TextEncoder().encode(path);
    const region = this.#requireMainScratchRegion();
    if (encodedPath.byteLength > POSIX_PATH_MAX_BYTES) return -ENAMETOOLONG;
    const invalid = this.validateExecMetadata(argv, envp);
    if (invalid < 0) return invalid;
    return this.#execRequestEntry("launch first", pid, (entry) => {
      const error = this.#replaceProcessMetadataWithinKernelEntry(pid, argv, envp, entry);
      if (error !== null) throw error;
      return region.withLease((lease) => {
        lease.copyFrom(encodedPath);
        return this.#invokeEntryScratchExport(entry, lease, "kernel_launch_first", [
          pid, lease.exportPointer(0, encodedPath.byteLength), encodedPath.byteLength,
        ]);
      });
    });
  }

  /** Find and read the installed file at `path`, a possible memory-group
   * build of the program the request found. */
  #execRequestResolveImage(pid: number, request: number, path: string): number {
    const encodedPath = new TextEncoder().encode(path);
    const region = this.#requireMainScratchRegion();
    return this.#execRequestEntry("resolve image", pid, (entry) =>
      region.withLease((lease) => {
        lease.copyFrom(encodedPath);
        return this.#invokeEntryScratchExport(entry, lease, "kernel_exec_request_resolve_image", [
          pid, request, lease.exportPointer(0, encodedPath.byteLength), encodedPath.byteLength,
        ]);
      }));
  }

  execRequestArguments(pid: number, request: number): ExecRequestArguments {
    let read: ExecRequestArguments | undefined;
    this.#execRequestEntry("arguments", pid, (entry) => {
      const name = this.#readMetadataEntriesWithinKernelEntry(
        "kernel_exec_request_read", [pid, request, PROCESS_METADATA_KIND_EXEC_NAME], entry);
      const argv = this.#readMetadataEntriesWithinKernelEntry(
        "kernel_exec_request_read", [pid, request, PROCESS_METADATA_KIND_ARGV], entry);
      const envp = this.#readMetadataEntriesWithinKernelEntry(
        "kernel_exec_request_read", [pid, request, PROCESS_METADATA_KIND_ENVIRONMENT], entry);
      read = { name: decodePieces(name), argv, envp };
      return 0;
    });
    return read!;
  }

  execRequestRefusal(pid: number, request: number): string {
    let refusal = "";
    this.#execRequestEntry("refusal", pid, (entry) => {
      refusal = decodePieces(this.#readMetadataEntriesWithinKernelEntry(
        "kernel_exec_request_read", [pid, request, PROCESS_METADATA_KIND_EXEC_REFUSAL], entry));
      return 0;
    });
    return refusal;
  }

  /**
   * Tell the kernel what a host-launched process runs, before it runs
   * (`Process::exe` in the kernel): the open file `/proc/<pid>/exe` names and
   * opens, and the one the fork module reads the program's fork sections
   * through. An exec or `posix_spawn` needs no call -- its commit keeps the
   * target it resolved.
   *
   * `{ path }` is a program in the process's VFS, resolved and judged as the
   * process would `execve` it. `{ bytes, name }` is a program only the host
   * holds: the kernel gets a host handle onto these bytes, not a copy of them
   * (`WasmPosixKernel.registerProgramImage`), and closes it when the last
   * process running the image is gone. Returns 0 or a negative errno.
   */
  attachProgram(
    pid: number,
    program:
      | { readonly path: string }
      | { readonly bytes: Uint8Array; readonly name: string },
  ): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const text = "path" in program ? program.path : program.name;
    const encoded = new TextEncoder().encode(text);
    if (encoded.byteLength > POSIX_PATH_MAX_BYTES) return -ENAMETOOLONG;
    const region = this.#requireMainScratchRegion();
    if (encoded.byteLength > region.capacity) return -ENAMETOOLONG;
    const handle = "path" in program
      ? undefined
      : this.#kernel.registerProgramImage(program.bytes);
    let result = -EIO;
    let completed = false;
    const deferred = this.#runKernelEntryNowOrReject(
      `kernel attach program pid=${pid}`,
      (entry) => {
        result = region.withLease((lease) => {
          lease.copyFrom(encoded);
          const name = lease.exportPointer(0, encoded.byteLength);
          return handle === undefined
            ? this.#invokeEntryScratchExport(
              entry,
              lease,
              "kernel_process_attach_exe_path",
              [pid, name, encoded.byteLength],
            )
            : this.#invokeEntryScratchExport(
              entry,
              lease,
              "kernel_process_attach_exe_handle",
              [pid, handle, name, encoded.byteLength],
            );
        });
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError("kernel attach program");
    }
    return result;
  }

  /** Change how large a process may become. Those that run keep their limit. */
  setMaximumProcessPages(maximumPages: number): void {
    this.processLimits = { ...this.processLimits, maximumPages };
  }

  /** Have the kernel lay out the memory of a program it has found. Its commit
   * installs the layout. */
  execTargetLayout(ownerPid: number, target: number, limits: ProcessMemoryLimits): ProcessLayout | number {
    return this.#askForLayout("kernel_exec_target_layout", ownerPid, limits, target);
  }

  /** The same for the program that `attachProgram` gave a new process, which
   * has no commit: the layout is installed at once. */
  hostProgramLayout(pid: number, limits: ProcessMemoryLimits): ProcessLayout | number {
    return this.#askForLayout("kernel_host_program_layout", pid, limits);
  }

  #askForLayout(
    name: "kernel_exec_target_layout" | "kernel_host_program_layout",
    pid: number,
    limits: ProcessMemoryLimits,
    ...target: number[]
  ): ProcessLayout | number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let answer: ProcessLayout | number | undefined;
    this.#runImmediateKernelEntry(`memory layout pid=${pid}`, (entry) => {
      const previousPid = this.currentHandlePid;
      this.currentHandlePid = pid;
      try {
        answer = this.#requireMainScratchRegion().withLease((lease) => {
          const status = this.#invokeEntryScratchExport(entry, lease, name, [
            pid, ...target, limits.maximumPages, limits.threads,
            lease.exportPointer(0, PROCESS_LAYOUT_RECORD_BYTES), PROCESS_LAYOUT_RECORD_BYTES,
          ]);
          return status < 0 ? status : decodeProcessLayout(lease.copyOut(0, PROCESS_LAYOUT_RECORD_BYTES));
        });
      } finally {
        this.currentHandlePid = previousPid;
      }
      return undefined;
    });
    if (answer === undefined) throw new KernelReentrantEntryError("memory layout");
    return answer;
  }

  execTargetSize(ownerPid: number, target: number): bigint {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let result = -EIO as number | bigint;
    let completed = false;
    let missingExportError: Error | undefined;
    this.#runImmediateKernelEntry(
      `kernel exec target size pid=${ownerPid} target=${target}`,
      (entry) => {
        const size = this.#kernelInstanceForEntry(entry).exports
          .kernel_exec_target_size as
          ((ownerPid: number, target: number) => bigint) | undefined;
        if (!size) {
          missingExportError = new Error(
            "Kernel missing required kernel_exec_target_size export",
          );
          return undefined;
        }
        const previousPid = this.currentHandlePid;
        this.currentHandlePid = ownerPid;
        try {
          result = size(ownerPid, target);
          completed = true;
        } finally {
          this.currentHandlePid = previousPid;
        }
        return undefined;
      },
    );
    if (missingExportError) throw missingExportError;
    if (!completed || typeof result !== "bigint") {
      throw new KernelReentrantEntryError("kernel exec target size");
    }
    return result;
  }

  execTargetContentIdentity(ownerPid: number, target: number): KernelExecContentIdentity | undefined {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const region = this.#requireMainScratchRegion();
    let identity: KernelExecContentIdentity | undefined;
    let result = 0;
    this.#runImmediateKernelEntry(
      `kernel exec target content identity pid=${ownerPid} target=${target}`,
      (entry) => {
        const name = "kernel_exec_target_content_identity";
        if (typeof entry.instance.exports[name] !== "function") return undefined;
        const previousPid = this.currentHandlePid;
        this.currentHandlePid = ownerPid;
        try {
          region.withLease((lease) => {
            result = this.#invokeEntryScratchExport(entry, lease, name, [
              ownerPid, target, lease.exportPointer(0, 32), 32,
            ]);
            if (result <= 0) return;
            if (result === 32) {
              identity = { archiveKey: lease.copyOut(0, 32) };
              return;
            }
            // The installed instance scopes versions across gate turns.
            const kernel = this.#kernelInstance;
            if (result === 8 && kernel !== null) {
              const bytes = lease.copyOut(0, 8);
              const version = new DataView(bytes.buffer, bytes.byteOffset, 8).getBigUint64(0, true);
              if (version !== 0n) {
                identity = { kernel, version };
                return;
              }
            }
            result = -EIO;
          });
        } finally {
          this.currentHandlePid = previousPid;
        }
        return undefined;
      },
    );
    if (result < 0) {
      throw new PreparedExecTargetError("prepared exec target content identity failed", result >= -4095 ? -result : EIO);
    }
    return identity;
  }

  execTargetRead(
    ownerPid: number,
    target: number,
    offset: bigint,
    destination: Uint8Array,
  ): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const exactDestination = plainUint8Array(
      destination,
      "prepared exec target destination",
    );
    const region = this.#requireMainScratchRegion();
    if (exactDestination.byteLength > region.capacity) return -EOVERFLOW;
    if (offset < 0n || offset > 0x7fff_ffff_ffff_ffffn) return -EOVERFLOW;
    let result = -EIO;
    let completed = false;
    this.#runImmediateKernelEntry(
      `kernel exec target read pid=${ownerPid} target=${target}`,
      (entry) => {
        const previousPid = this.currentHandlePid;
        this.currentHandlePid = ownerPid;
        try {
          result = region.withLease((lease) => {
            const read = this.#invokeEntryScratchExport(
              entry,
              lease,
              "kernel_exec_target_read",
              [
                ownerPid,
                target,
                offset,
                lease.exportPointer(0, exactDestination.byteLength),
                exactDestination.byteLength,
              ],
            );
            if (read > 0) {
              const byteLength = this.#checkedScratchProducerByteLength(
                read,
                exactDestination.byteLength,
                "kernel_exec_target_read",
              );
              lease.copyTo(exactDestination, 0, 0, byteLength);
            }
            return read;
          });
          completed = true;
        } finally {
          this.currentHandlePid = previousPid;
        }
        return undefined;
      },
    );
    if (!completed) {
      throw new KernelReentrantEntryError("kernel exec target read");
    }
    return result;
  }

  execTargetCancel(ownerPid: number, target: number): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let result = -EIO;
    let completed = false;
    let missingExportError: Error | undefined;
    this.#runImmediateKernelEntry(
      `kernel exec target cancel pid=${ownerPid} target=${target}`,
      (entry) => {
        const cancel = this.#kernelInstanceForEntry(entry).exports
          .kernel_exec_target_cancel as
          ((ownerPid: number, target: number) => number) | undefined;
        if (!cancel) {
          missingExportError = new Error(
            "Kernel missing required kernel_exec_target_cancel export",
          );
          return undefined;
        }
        const previousPid = this.currentHandlePid;
        this.currentHandlePid = ownerPid;
        try {
          result = cancel(ownerPid, target);
          completed = true;
        } finally {
          this.currentHandlePid = previousPid;
        }
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        return undefined;
      },
    );
    if (missingExportError) throw missingExportError;
    if (!completed) {
      throw new KernelReentrantEntryError("kernel exec target cancel");
    }
    return result;
  }

  /** Consume the post-commit state without opening another kernel entry. */
  takeCommittedExecTransition(
    pid: number,
    space: ProcessMemorySource,
  ): {
    readonly secureExec: boolean;
    readonly retiredChannelOffsets: ReadonlySet<number>;
  } {
    const transition = this.committedExecTransitions.get(pid);
    if (transition === undefined) {
      throw new Error(`no committed exec transition for pid=${pid}`);
    }
    if (transition.space !== space) {
      throw new Error(`committed exec transition changed generation for pid=${pid}`);
    }
    this.committedExecTransitions.delete(pid);
    return {
      secureExec: transition.secureExec,
      retiredChannelOffsets: new Set(transition.retiredChannelOffsets),
    };
  }

  /** Snapshot stable accept-queue identities before CLOEXEC closes aliases. */
  #snapshotExecTcpListenerWakeIdsWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): Map<string, number> {
    const getAcceptWake = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_fd_accept_wake_idx as
      ((pid: number, fd: number) => number) | undefined;
    const snapshot = new Map<string, number>();
    if (!getAcceptWake) return snapshot;

    for (const [port, targets] of this.tcpListenerTargets) {
      for (const target of targets) {
        if (target.pid !== pid) continue;
        // A target's stored queue token is its stable identity even after the
        // numeric fd closes or is reused by a different listener.
        const wakeIdx =
          target.acceptWakeIdx ?? getAcceptWake(pid, target.fd);
        if (wakeIdx >= 0) snapshot.set(`${port}:${target.fd}`, wakeIdx);
      }
    }
    const prefix = `${pid}:`;
    for (const [key, listener] of this.tcpListeners) {
      if (!key.startsWith(prefix)) continue;
      const fd = Number(key.slice(prefix.length));
      const target = this.tcpListenerTargets.get(listener.port)
        ?.find(entry => entry.pid === pid && entry.fd === fd);
      const wakeIdx = target?.acceptWakeIdx ?? getAcceptWake(pid, fd);
      if (wakeIdx >= 0) snapshot.set(`${listener.port}:${fd}`, wakeIdx);
    }
    return snapshot;
  }

  /** Resolve one listener identity in another process after fork/spawn actions. */
  private resolveInheritedListenerFd(
    pid: number,
    preferredFd: number,
    wakeIdx?: number,
    entry?: KernelWorkerEntryContext,
  ): { fd: number; acceptWakeIdx?: number } | null {
    const getAcceptWake = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_fd_accept_wake_idx as
      ((pid: number, fd: number) => number) | undefined;
    if (!getAcceptWake) {
      return {
        fd: preferredFd,
        ...(wakeIdx !== undefined ? { acceptWakeIdx: wakeIdx } : {}),
      };
    }

    const liveWakeIdx = getAcceptWake(pid, preferredFd);
    if (wakeIdx === undefined) {
      return liveWakeIdx >= 0
        ? { fd: preferredFd, acceptWakeIdx: liveWakeIdx }
        : null;
    }
    if (liveWakeIdx === wakeIdx) {
      return { fd: preferredFd, acceptWakeIdx: wakeIdx };
    }

    const findListenerFd = this.#kernelInstanceForEntry(entry).exports
      .kernel_find_listener_fd_by_accept_wake as
      ((pid: number, wakeIdx: number) => number) | undefined;
    let resolvedFd = findListenerFd?.(pid, wakeIdx) ?? -1;
    if (!findListenerFd) {
      // Compatibility with ABI 16 kernels predating the additive resolver.
      for (let fd = 0; fd < 1024; fd++) {
        if (getAcceptWake(pid, fd) === wakeIdx) {
          resolvedFd = fd;
          break;
        }
      }
    }
    return resolvedFd >= 0
      ? { fd: resolvedFd, acceptWakeIdx: wakeIdx }
      : null;
  }

  /**
   * Install host-only descriptor mirrors for a kernel child that already
   * exists. This runs synchronously before async Worker launch so parent exec
   * cannot close the final listener backend in the handoff window.
   */
  private inheritHostFdMirrors(
    parentPid: number,
    childPid: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const getAcceptWake = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_fd_accept_wake_idx as
      ((pid: number, fd: number) => number) | undefined;
    for (const [, targets] of this.tcpListenerTargets) {
      for (const parentTarget of targets.filter(
        (target) => target.pid === parentPid,
      )) {
        const parentWakeIdx =
          parentTarget.acceptWakeIdx ??
          (() => {
            const wakeIdx = getAcceptWake?.(parentPid, parentTarget.fd) ?? -1;
            return wakeIdx >= 0 ? wakeIdx : undefined;
          })();
        const childTarget = this.resolveInheritedListenerFd(
          childPid,
          parentTarget.fd,
          parentWakeIdx,
          entry,
        );
        if (!childTarget
            || targets.some(target =>
              target.pid === childPid && target.fd === childTarget.fd)) continue;
        targets.push({ pid: childPid, ...childTarget });
      }
    }
    // Epoll registrations need no host copy: the kernel carries epoll
    // instances into the child with the rest of its fork state.
  }

  /**
   * Materialize the complete host-only fd mirror state after CLOEXEC.
   *
   * WHY: this helper may issue many identity queries, but it must not publish
   * a partial replacement while Rust owns the entry. The returned plan holds
   * no entry authority and is committed in one detached protocol effect.
   */
  #prepareExecFdMirrorPruneWithinKernelEntry(
    pid: number,
    listenerWakeSnapshot: Map<string, number>,
    entry: KernelWorkerEntryContext,
  ): ExecFdMirrorPrunePlan | null {
    const fdIsOpen = this.#kernelInstanceForEntry(entry).exports
      .kernel_fd_is_open as
      ((pid: number, fd: number) => number) | undefined;
    if (!fdIsOpen) return null;
    const prefix = `${pid}:`;
    const aliasByWake = new Map<number, number | null>();

    const nextTcpListenerTargets = new Map(this.tcpListenerTargets);
    const nextTcpVirtualListenerKeys = new Map(this.tcpVirtualListenerKeys);
    const virtualListenerKeysToClose = new Set<string>();
    for (const [port, targets] of Array.from(this.tcpListenerTargets.entries())) {
      const retained: TcpListenerTarget[] = [];
      for (const target of targets) {
        if (target.pid !== pid) {
          retained.push(target);
          continue;
        }
        const fd = this.#resolveExecListenerFdWithinKernelEntry(
          pid,
          port,
          target.fd,
          listenerWakeSnapshot,
          aliasByWake,
          entry,
        );
        if (fd !== null && !retained.some(entry => entry.pid === pid && entry.fd === fd)) {
          retained.push({ ...target, pid, fd });
        }
      }
      if (retained.length === 0) {
        nextTcpListenerTargets.delete(port);
        const virtualKey = nextTcpVirtualListenerKeys.get(port);
        if (virtualKey) {
          virtualListenerKeysToClose.add(virtualKey);
          nextTcpVirtualListenerKeys.delete(port);
        }
      } else {
        nextTcpListenerTargets.set(port, retained);
      }
    }

    const nextTcpListeners = new Map(this.tcpListeners);
    const removedByPort = new Map<number, TcpListenerBridge>();
    for (const [key, listener] of Array.from(this.tcpListeners.entries())) {
      if (!key.startsWith(prefix)) continue;
      const fd = Number(key.slice(prefix.length));
      const replacementFd = this.#resolveExecListenerFdWithinKernelEntry(
        pid,
        listener.port,
        fd,
        listenerWakeSnapshot,
        aliasByWake,
        entry,
      );
      if (replacementFd === fd) continue;
      nextTcpListeners.delete(key);
      if (replacementFd === null) {
        removedByPort.set(listener.port, listener);
      } else {
        const replacementKey = `${pid}:${replacementFd}`;
        if (!nextTcpListeners.has(replacementKey)) {
          nextTcpListeners.set(replacementKey, { ...listener, pid });
        }
      }
    }
    const listenerServersToClose = new Set<import("net").Server>();
    for (const [port, listener] of removedByPort) {
      const targets = nextTcpListenerTargets.get(port);
      if (!targets || targets.length === 0) {
        listenerServersToClose.add(listener.server);
        const virtualKey = nextTcpVirtualListenerKeys.get(port);
        if (virtualKey) {
          virtualListenerKeysToClose.add(virtualKey);
          nextTcpVirtualListenerKeys.delete(port);
        }
      } else {
        const replacement = targets[0]!;
        const replacementKey = `${replacement.pid}:${replacement.fd}`;
        if (!nextTcpListeners.has(replacementKey)) {
          nextTcpListeners.set(
            replacementKey,
            { ...listener, pid: replacement.pid },
          );
        }
      }
    }

    return {
      tcpListenerTargets: nextTcpListenerTargets,
      tcpListeners: nextTcpListeners,
      tcpVirtualListenerKeys: nextTcpVirtualListenerKeys,
      virtualListenerKeysToClose: [...virtualListenerKeysToClose],
      listenerServersToClose: [...listenerServersToClose],
    };
  }

  /** Resolve one pre-exec listener identity without retaining entry authority. */
  #resolveExecListenerFdWithinKernelEntry(
    pid: number,
    port: number,
    oldFd: number,
    listenerWakeSnapshot: Map<string, number>,
    aliasByWake: Map<number, number | null>,
    entry: KernelWorkerEntryContext,
  ): number | null {
    const fdIsOpen = this.#kernelInstanceForEntry(entry).exports
      .kernel_fd_is_open as
      ((pid: number, fd: number) => number) | undefined;
    if (!fdIsOpen) return null;
    const wakeIdx = listenerWakeSnapshot.get(`${port}:${oldFd}`);
    const getAcceptWake = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_fd_accept_wake_idx as
      ((pid: number, fd: number) => number) | undefined;
    if (wakeIdx === undefined || !getAcceptWake) {
      return fdIsOpen(pid, oldFd) === 1 ? oldFd : null;
    }
    if (getAcceptWake(pid, oldFd) === wakeIdx) return oldFd;
    if (aliasByWake.has(wakeIdx)) return aliasByWake.get(wakeIdx)!;
    const findListenerFd = this.#kernelInstanceForEntry(entry).exports
      .kernel_find_listener_fd_by_accept_wake as
      ((pid: number, wakeIdx: number) => number) | undefined;
    let candidate = findListenerFd?.(pid, wakeIdx) ?? -1;
    // ABI 16 kernels built before the additive resolver export can still
    // recover aliases within their historical default descriptor range.
    if (!findListenerFd) {
      for (let fd = 0; fd < 1024; fd++) {
        if (getAcceptWake(pid, fd) === wakeIdx) {
          candidate = fd;
          break;
        }
      }
    }
    const alias = candidate >= 0 ? candidate : null;
    aliasByWake.set(wakeIdx, alias);
    return alias;
  }

  /** Publish one materialized exec mirror replacement outside Wasm authority. */
  #publishExecFdMirrorPrune(plan: ExecFdMirrorPrunePlan): void {
    this.tcpListenerTargets = plan.tcpListenerTargets;
    this.tcpListeners = plan.tcpListeners;
    this.tcpVirtualListenerKeys = plan.tcpVirtualListenerKeys;

    // All maps are authoritative before a host callback can re-enter or
    // observe this worker. The gate queues any such public ingress behind the
    // complete protocol effect.
    for (const virtualKey of plan.virtualListenerKeysToClose) {
      this.io.network?.closeTcpListener?.(virtualKey);
    }
    for (const server of plan.listenerServersToClose) {
      server.close();
    }
  }

  /**
   * Remove old channel/registration state for a process about to exec.
   * Does NOT remove from kernel process table (exec keeps the same pid).
   * Preserves alarm()/ITIMER_REAL, but cancels timer_create() timers: POSIX
   * keeps interval timers across exec and deletes per-process POSIX timers.
  */
  prepareProcessForExec(
    pid: number,
    space?: ProcessMemorySource,
  ): boolean {
    const registration = this.processes.get(pid);
    if (
      space
      && (!registration || registration.source !== space)
    ) {
      return false;
    }
    if (registration) {
      this.#revokeStatLeaseBinding(pid, registration.memory);
      this.releaseProcessViews(pid, registration.source, "exec");
    }
    for (const channel of registration?.channels ?? []) {
      this.retireChannelListener(channel);
    }
    for (const channel of this.activeChannels ?? []) {
      if (channel.pid === pid) this.retireChannelListener(channel);
    }
    if (registration) registration.channels = [];
    // Remove channels from active list (stops listening on old memory)
    this.activeChannels = this.activeChannels.filter((ch) => ch.pid !== pid);

    // Rust's successful exec commit consumed every old-image target binding
    // before closing CLOEXEC descriptors. The host must now forget only the
    // corresponding detached request plans; calling release again would
    // confuse an exact lifecycle handoff with an idempotent numeric lookup.
    this.#forgetBlockingRetrySnapshotsAfterKernelLifecycle(pid);
    this.cleanupPendingPollRetries(pid);
    this.cleanupPendingSelectRetries(pid);
    // Exec preparation runs from the worker entry point, outside any kernel
    // entry, so the kernel half of the signal-wait cleanup needs one of its
    // own. It used to call the exports unbound, which the entry gate refuses
    // whenever other ingress is queued -- routinely, when several processes of
    // a pipeline exec at once -- and the refusal failed the exec with SIGSEGV
    // ("[exec] post-commit transition failed: kernel export
    // kernel_wait_retire_process cannot run while queued kernel ingress is
    // active"). Queued ingress drains in order, so the retirement still runs
    // before anything the new image does.
    this.#runOrDeferKernelEntry(`exec signal-wait retirement pid=${pid}`, (entry) => {
      this.#retireKernelWaitsForProcess(pid, entry);
      return undefined;
    });
    this.cleanupPendingPipeReaders(pid);
    this.cleanupPendingPipeWriters(pid);

    for (const channel of this.pendingCancels) {
      if (channel.pid === pid) this.pendingCancels.delete(channel);
    }
    for (const channel of this.activeChannelRequests.keys()) {
      if (channel.pid === pid) this.activeChannelRequests.delete(channel);
    }

    // Thread mailbox identity belongs to the old image even though exec
    // preserves the process id. Rust retires its own clear-TID metadata.
    this.clearProcessThreadTransportState(pid);

    for (const [key, entry] of this.posixTimers) {
      if (key.startsWith(`${pid}:`)) {
        this.#cancelRegisteredTimeout(entry.timeout);
        if (entry.interval) clearInterval(entry.interval);
        if (entry.longInterval) {
          this.#cancelRegisteredTimeout(entry.longInterval);
        }
        this.posixTimers.delete(key);
      }
    }
    for (const [ch, timer] of this.socketTimeoutTimers) {
      if (ch.pid === pid) {
        this.#cancelRegisteredTimeout(timer);
        this.socketTimeoutTimers.delete(ch);
      }
    }

    // Keep a zero-channel registration until the replacement is installed.
    // Network endpoints use process presence as their liveness signal; deleting
    // the pid across awaited worker termination would make UDP drop datagrams
    // and could permanently evict this owner from a shared TCP listener.
    return true;
  }

  /** True while exec has committed but the replacement channel is not installed. */
  isExecHandoffActive(pid: number): boolean {
    return this.processes.get(pid)?.channels.length === 0;
  }

  /** Remove host transport metadata for every pthread in one process image. */
  private clearProcessThreadTransportState(pid: number): void {
    const prefix = `${pid}:`;
    for (const key of Array.from(this.channelTids.keys())) {
      if (!key.startsWith(prefix)) continue;
      const channelOffset = Number(key.slice(prefix.length));
      this.releaseThreadChannelOwnership(pid, channelOffset);
    }
  }

  /**
   * Remove a process from the kernel's PROCESS_TABLE.
   * Called when a zombie is reaped by wait/waitpid.
   */
  removeFromKernelProcessTable(pid: number): void {
    this.#runOrDeferKernelEntry(
      `kernel process removal pid=${pid}`,
      (entry) => {
        this.#removeFromKernelProcessTableWithinKernelEntry(
          pid,
          entry,
        );
        return undefined;
      },
    );
  }

  #removeFromKernelProcessTableWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const removeProcess = this.#kernelInstanceForEntry(entry).exports.kernel_remove_process as
      ((pid: number) => number) | undefined;
    if (!removeProcess) {
      throw new Error("Kernel missing required kernel_remove_process export");
    }
    const result = removeProcess(pid);
    // ESRCH is idempotent success for removal: the requested postcondition is
    // already true. Every other nonzero result leaves ownership uncertain.
    if (result !== 0 && result !== -ESRCH) {
      const errno = result < 0 ? -result : EIO;
      throw new KernelTaskBindingError(
        pid,
        undefined,
        errno,
        `Kernel could not remove process ${pid}: errno ${errno}`,
      );
    }
    // Forced removal releases process and final-OFD locks in Rust. Retry peer
    // waiters from the emitted event before registration teardown can make
    // this safety-net timer the primary wake path.
    this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
  }

  /**
   * Consume a host-side clone attachment proof and attach its one channel.
   *
   * PID, TID and process-memory generation all come
   * from the capability's private WeakMap record. The caller chooses only the
   * transport mailbox it allocated; it cannot name a task or copy/reuse an
   * attachment object to create another authority.
   */
  attachThreadChannel(
    attachment: ThreadChannelAttachment,
    channelOffset: number,
  ): void {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    const pending = pendingThreadChannelAttachments.get(attachment);
    if (!pending || pending.owner !== this) throw new Error('Unknown, expired, or already consumed thread attachment');
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("thread channel attachment");
    }
    let attachmentError: Error | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "thread channel attachment",
      (entry) => {
        attachmentError = this.#attachThreadChannelWithinKernelEntry(
          attachment,
          channelOffset,
          entry,
        );
        return undefined;
      },
    );
    if (deferred) {
      throw new KernelReentrantEntryError("thread channel attachment");
    }
    if (attachmentError !== undefined) throw attachmentError;
  }

  #attachThreadChannelWithinKernelEntry(
    attachment: ThreadChannelAttachment,
    channelOffset: number,
    entry: KernelWorkerEntryContext,
  ): Error | undefined {
    const pending = pendingThreadChannelAttachments.get(attachment);
    if (!pending || pending.owner !== this) {
      throw new Error("Unknown, expired, or already consumed thread attachment");
    }
    // Consume before validation. One clone event authorizes one attachment
    // attempt; a failed attempt cannot be redirected to a different mailbox.
    pendingThreadChannelAttachments.delete(attachment);

    const { pid, tid, memory, source } = pending;
    if (this.isExecHandoffActive(pid)) {
      throw new Error(`Process ${pid} is replacing its image`);
    }
    if (!this.#isProcessExecutionActiveWithinKernelEntry(pid, entry)) {
      throw new Error(`Process ${pid} is not running`);
    }
    const registration = this.processes.get(pid);
    if (!registration) throw new Error(`Process ${pid} not registered`);
    if (registration.memory !== memory || registration.source !== source) {
      // An expected stale attachment is a local refusal, not uncertain Rust
      // mutation. Leave the gate usable for its exact task rollback.
      return new Error(`Process ${pid} changed memory generation`);
    }
    const execGeneration = this.#processExecGenerationWithinKernelEntry(pid, entry);
    if (execGeneration instanceof Error) return execGeneration;
    if (execGeneration !== registration.execGeneration) {
      return new Error(`Process ${pid} changed exec generation`);
    }
    if (
      !Number.isSafeInteger(tid)
      || tid <= 0
      || tid > MAX_KERNEL_TASK_ID
      || tid === pid
    ) {
      throw new Error(
        `Thread channel for process ${pid} requires a positive, non-leader kernel TID`,
      );
    }

    let completionReceipt: MemoryGroupTaskReceipt | undefined;
    if (source instanceof GroupProcessAddressSpace) {
      if (!memoryGroupU32(channelOffset)) return new ProcessAddressFault('bounds');
      const group = registration.grouped;
      if (!group) return new Error('Grouped thread attachment requires an actual kernel binding owner');
      const receipt = this.#readMemoryGroupReceiptWithinKernelEntry(pid, tid, execGeneration, entry);
      if (typeof receipt === 'number') return new Error(`Grouped attachment lost its kernel task: errno ${-receipt}`);
      completionReceipt = receipt;
    }

    const channelKey = `${pid}:${channelOffset}`;
    const channelOffsetAlreadyOwned = registration.channels.some(
      (channel) => channel.channelOffset === channelOffset,
    ) || this.activeChannels.some(
      (channel) => channel.pid === pid && channel.channelOffset === channelOffset,
    ) || this.channelTids.has(channelKey);
    if (channelOffsetAlreadyOwned) {
      throw new Error(
        `Channel offset ${channelOffset} for process ${pid} is already registered`,
      );
    }

    // Validate the channel's task identity before mutating host registration.
    // Rust allocated this TID during clone; the host only attaches transport.
    this.validateKernelTid(pid, tid, entry);

    for (const [existingChannelKey, existingTid] of this.channelTids) {
      if (existingTid !== tid) continue;
      throw new Error(
        `Kernel TID ${tid} is already attached to channel ${existingChannelKey}`,
      );
    }

    if (!Number.isSafeInteger(channelOffset) || channelOffset < 0 || channelOffset % 4) {
      throw new ProcessAddressFault('bounds');
    }
    checkProcessWriteRange(source, channelOffset, CH_TOTAL_SIZE);
    const channel: ChannelInfo = {
      pid,
      memory: registration.memory,
      source: registration.source,
      channelOffset,
      i32View: source instanceof GroupProcessAddressSpace ? undefined
        : new Int32Array(source.buffer, channelOffset),
      consecutiveSyscalls: 0,
    };
    if (completionReceipt) {
      const store = registration.grouped!.store;
      store.completion(completionReceipt, MEMORY_GROUP_PROTOCOL.completion.commands.bind, entry, { channel: channelOffset });
      this.#groupChannelBindings.set(channel, { store, receipt: completionReceipt });
    }
    entry.deferObserverEffect(() => {
      // WHY: weak target observation may enter arbitrary host code. The
      // channel becomes observable only after attachment completes and the
      // kernel entry scope is revoked.
      this.observeProcessMemoryTarget(registration.memory, channel);
      if (channel.i32View) this.observeProcessMemoryTarget(registration.memory, channel.i32View);
      return undefined;
    });

    pending.attachedChannelOffset = channelOffset;
    pending.attachedChannel = channel;
    try {
      registration.channels.push(channel);
      this.#noteGuestMayRun(registration.source);
      this.activeChannels.push(channel);
      this.channelTids.set(channelKey, tid);
      // In polling mode, the poller picks up new channels automatically.
      if (!this.usePolling) {
        this.listenOnChannel(channel);
      }
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      this.#removeChannelWithinKernelEntry(pid, channelOffset, entry);
      throw error;
    }
  }

  /**
   * Remove a channel from a process registration (e.g. when a thread exits).
   */
  removeChannel(pid: number, channelOffset: number): void {
    this.#runOrDeferKernelEntry(
      `channel removal pid=${pid}`,
      (entry) => {
        this.#removeChannelWithinKernelEntry(
          pid,
          channelOffset,
          entry,
        );
        return undefined;
      },
    );
  }

  #removeChannelWithinKernelEntry(
    pid: number,
    channelOffset: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const registration = this.processes.get(pid);
    for (const channel of registration?.channels ?? []) {
      if (channel.channelOffset !== channelOffset) continue;
      this.retireExactChannelAsyncState(channel, entry);
    }

    if (registration) {
      registration.channels = registration.channels.filter(
        (ch) => ch.channelOffset !== channelOffset,
      );
    }
    this.activeChannels = this.activeChannels.filter(
      (ch) => !(ch.pid === pid && ch.channelOffset === channelOffset),
    );
    this.releaseThreadChannelOwnership(pid, channelOffset);
  }

  /** Release one exact mailbox/TID ownership record. Idempotent for teardown. */
  private releaseThreadChannelOwnership(pid: number, channelOffset: number): void {
    this.channelTids.delete(`${pid}:${channelOffset}`);
  }

  /**
   * Retire every host-owned asynchronous continuation for one exact mailbox.
   * No guest result is published: the channel generation is being removed.
   */
  private retireExactChannelAsyncState(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): void {
    const grouped = this.#groupChannelBindings.get(channel);
    if (grouped) {
      grouped.store.completion(grouped.receipt, MEMORY_GROUP_PROTOCOL.completion.commands.detach, entry);
      if (grouped.token === undefined) this.#groupChannelBindings.delete(channel);
      else this.#driveGroupChannelEffect(channel, grouped,
        grouped.store.completion(grouped.receipt, MEMORY_GROUP_PROTOCOL.completion.commands.poll, entry,
          { token: grouped.token }), entry);
    }
    this.retireChannelListener(channel);
    const retrySnapshot = this.blockingRetrySnapshots.get(channel);
    if (retrySnapshot) {
      this.#cancelHostOwnedKernelWait(
        channel,
        retrySnapshot.syscallNr,
        entry,
      );
    }
    this.#releaseBlockingRetrySnapshot(channel, entry);
    this.cancelParkedFifoOpen(channel, entry, retrySnapshot?.syscallNr);
    this.closeWaitDeadline(channel, entry);
    this.retireChannelHostWaits(channel, entry);
  }

  private retireChannelHostWaits(channel: ChannelInfo, entry?: KernelWorkerEntryContext): void {
    const mapping = this.pendingGroupMappings?.get(channel);
    if (mapping) {
      mapping.cancel = (EIO | MEMORY_GROUP_PROTOCOL.driver.transport_gone) >>> 0;
      this.retiringGroupMappings.add(mapping);
      if (entry) this.#cancelGroupMapping(mapping, entry);
      else this.#runOrDeferKernelEntry("retire exact grouped mapping", next => {
        this.#cancelGroupMapping(mapping, next); return undefined;
      }, mapping);
    }
    const entropy = this.pendingEntropyReads?.get(channel);
    if (entropy) {
      if (entropy.timer !== null) this.#cancelRegisteredTimeout(entropy.timer);
      const cancel = this.#kernelInstanceForEntry(entry).exports.kernel_entropy_read_cancel as
        (pid: number, tid: number, token: bigint) => number;
      cancel(channel.pid, entropy.tid, entropy.token);
      this.pendingEntropyReads.delete(channel);
    }
    this.activeChannelRequests?.delete(channel);
    this.pendingCancels?.delete(channel);

    this.closeWaitDeadline(channel, entry);

    const poll = this.pendingPollRetries?.get(channel);
    if (poll?.timer !== null && poll?.timer !== undefined) {
      this.#cancelRegisteredTimeout(poll.timer);
      clearImmediate(poll.timer);
    }
    this.pendingPollRetries?.delete(channel);
    const select = this.pendingSelectRetries?.get(channel);
    if (select?.timer !== null && select?.timer !== undefined) {
      this.#cancelRegisteredTimeout(select.timer);
      clearImmediate(select.timer);
    }
    this.pendingSelectRetries?.delete(channel);
    channel.readinessFinalCheck = undefined;

    this.removePendingPipeReader(channel);
    this.removePendingPipeWriter(channel);
    const socketTimer = this.socketTimeoutTimers?.get(channel);
    if (socketTimer !== undefined) this.#cancelRegisteredTimeout(socketTimer);
    this.socketTimeoutTimers?.delete(channel);
  }

  /** Gather even partially detached channel objects before process teardown. */
  private retireAsyncChannelsForProcess(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const channels = new Set<ChannelInfo>();
    for (const channel of this.processes.get(pid)?.channels ?? []) {
      channels.add(channel);
    }
    for (const channel of this.activeChannels ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const channel of this.pendingPollRetries?.keys() ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const channel of this.blockingRetrySnapshots?.keys() ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const channel of this.pendingEntropyReads?.keys() ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const channel of this.pendingGroupMappings?.keys() ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const channel of this.pendingSelectRetries?.keys() ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const channel of this.pendingCancels ?? []) {
      if (channel.pid === pid) channels.add(channel);
    }
    for (const readers of this.pendingPipeReaders?.values() ?? []) {
      for (const reader of readers) {
        if (reader.channel.pid === pid) channels.add(reader.channel);
      }
    }
    for (const writers of this.pendingPipeWriters?.values() ?? []) {
      for (const writer of writers) {
        if (writer.channel.pid === pid) channels.add(writer.channel);
      }
    }
    for (const channel of channels) {
      this.retireExactChannelAsyncState(channel, entry);
    }
  }

  /** Detach one exact listener generation without waking its guest Worker. */
  private retireChannelListener(channel: ChannelInfo): void {
    (this.retiredChannelListeners ??= new Set()).add(channel);
    channel.heldResult = undefined;
  }

  /**
   * Release waitAsync listeners after the corresponding guest Worker stopped.
   *
   * `Atomics.waitAsync` has no cancellation API. Engines retain its unresolved
   * Promise in a global waiter registry, and the Promise reaction closes over
   * `channel`, pinning the process's entire Shared WebAssembly.Memory even
   * after every ordinary host map has released it. Notify only after Worker
   * termination: while a guest is live, it can also be waiting on CH_STATUS.
   *
   * The exact retired token remains until every pending listener callback has
   * run and acknowledged the stale generation. Pool owners can await the
   * returned Promise before reusing the backing or pthread slot.
   */
  settleRetiredChannelListeners(
    pid: number,
    space?: ProcessMemorySource,
    expectedChannelOffset?: number,
  ): Promise<void> {
    const retired = this.retiredChannelListeners;
    if (!retired || retired.size === 0) return Promise.resolve();
    const settlements: Promise<void>[] = [];
    const selected = Array.from(retired).filter(channel => channel.pid === pid
      && (!space || channel.source === space)
      && (expectedChannelOffset === undefined || channel.channelOffset === expectedChannelOffset));
    for (const channel of selected) {
      // The Worker is gone, so no further request can come from it.
      channel.replacedImageGeneration = undefined;
      const state = this.retiredListenerSettlement(channel);
      settlements.push(state.promise);
      if ((this.pendingChannelListenerCounts?.get(channel) ?? 0) === 0) {
        this.acknowledgeRetiredChannelListener(channel);
        continue;
      }
      if (state.notified) continue;
      state.notified = true;
      try {
        const observations = this.pendingChannelNativeObservations.get(channel);
        if (!observations?.size) throw new MemoryGroupProtocolFault('Pending channel listener lost its native observation');
        for (const observation of observations) observation.wake();
      } catch (cause) {
        state.notified = false;
        // A failed wake cannot prove engine settlement or release its backing.
        throw cause;
      }
    }
    return Promise.all(settlements).then(() => {});
  }

  private retiredListenerSettlement(channel: ChannelInfo): {
    promise: Promise<void>;
    resolve: () => void;
    notified: boolean;
  } {
    const settlements = this.retiredChannelSettlements ??= new Map();
    const existing = settlements.get(channel);
    if (existing) return existing;
    let resolve!: () => void;
    const promise = new Promise<void>((done) => {
      resolve = done;
    });
    const state = { promise, resolve, notified: false };
    settlements.set(channel, state);
    return state;
  }

  private acknowledgeRetiredChannelListener(channel: ChannelInfo): void {
    if ((this.pendingChannelListenerCounts?.get(channel) ?? 0) !== 0
        || (this.pendingChannelNativeObservations.get(channel)?.size ?? 0) !== 0) return;
    (this.retiredChannelListeners ??= new Set()).delete(channel);
    const state = this.retiredChannelSettlements?.get(channel);
    if (!state) return;
    this.retiredChannelSettlements.delete(channel);
    state.resolve();
  }

  private beginChannelListenerWait(channel: ChannelInfo): void {
    const counts = this.pendingChannelListenerCounts ??= new Map();
    counts.set(channel, (counts.get(channel) ?? 0) + 1);
    // [RUNTIME-WORKAROUND: WEBKIT-WORKER-WAITASYNC-LOST-WAKE] Every channel
    // wait starts here.
    this.#waitAsyncDeliveryBound.waiterArmed();
  }

  private finishChannelListenerWait(channel: ChannelInfo): boolean {
    const counts = this.pendingChannelListenerCounts ??= new Map();
    const remaining = (counts.get(channel) ?? 1) - 1;
    if (remaining > 0) counts.set(channel, remaining);
    else counts.delete(channel);
    return remaining <= 0;
  }

  private observeProcessMemoryTarget(
    memory: WebAssembly.Memory,
    target: object,
  ): void {
    try {
      this.callbacks.onProcessMemoryTarget?.(memory, target);
    } catch {
      // Weak retirement telemetry must never change process correctness.
    }
  }

  /**
   * Return whether this exact channel object belongs to the pid's current
   * registration. Exec deliberately reuses the numeric pid (and commonly the
   * same channel offset), so pid existence alone cannot distinguish a stale
   * waitAsync/timer continuation from the replacement image's channel.
   */
  private isRegisteredChannel(channel: ChannelInfo): boolean {
    const testHook = this.#scratchBoundaryTestHooks?.isRegisteredChannel;
    if (testHook) return testHook(channel);
    const registration = this.processes.get(channel.pid);
    return !(this.retiredChannelListeners?.has(channel) ?? false)
      && registration !== undefined
      && registration.memory === channel.memory
      && registration.source === channel.source
      && registration.channels.includes(channel);
  }

  /** Public liveness guard for async Node/browser worker-entry continuations. */
  isProcessExecutionActive(pid: number): boolean {
    if (this.#hasEnded(pid)) return false;
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(
        `process liveness query pid=${pid}`,
      );
    }
    let active: boolean | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `process liveness query pid=${pid}`,
      (entry) => {
        active = this.#isProcessExecutionActiveWithinKernelEntry(pid, entry);
        return undefined;
      },
    );
    if (deferred || active === undefined) {
      throw new KernelReentrantEntryError(
        `process liveness query pid=${pid}`,
      );
    }
    return active;
  }

  #isProcessExecutionActiveWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    if (this.#hasEnded(pid)) return false;
    try {
      // kernel_get_process_exit_signal returns -1 while the Process is live
      // (Running or Stopped), 0 for a normal zombie, a positive signal for
      // signal death, and a negative errno when the pid no longer exists.
      return this.#getProcessExitSignal(pid, entry) === -1;
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      return true;
    }
  }

  /**
   * Whether process `pid` may get a Worker that runs in `space`: not if it
   * ended, which returns its exit status, or if exec gave it another memory or
   * it is gone (`stale`).
   * A stopped process may. Its Worker waits at its first system call, as one
   * does that was computing when the process was stopped.
   */
  workerMayStart(pid: number, space: ProcessMemorySource): "running" | "stale" | number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("process Worker start");
    }
    if (this.processes.get(pid)?.source !== space) return "stale";
    let state: "running" | "stale" | number = "stale";
    this.#runImmediateKernelEntry("process Worker start", (entry) => {
      state = this.#processExitStatusWithinKernelEntry(pid, entry)
        ?? (this.#getProcessExitSignal(pid, entry) === -1 ? "running" : "stale");
      return undefined;
    });
    return state;
  }

  /**
   * End `pid` after its Worker could not be constructed or started, when the
   * launch has no handler of its own: Rust records the refused start (which
   * it reports as SIGKILL) in a new kernel root, then the host learns of the
   * exit as for any death.
   *
   * WHY TypeScript: only the JavaScript host observes a Worker start
   * failure. It reports the cause; Rust decides the signal.
   */
  processCouldNotStart(pid: number): void {
    // WHY: the transaction-start callback that observed the failure owns no
    // kernel authority. Queue a new root that records signal death before its
    // own detached onExit.
    this.#runOrDeferKernelEntry(
      `Worker launch failure pid=${pid}`,
      (entry) => {
        this.#notifyHostProcessCrashedWithinKernelEntry(
          pid,
          "workerStartRefused",
          entry,
        );
      },
    );
  }

  #runScheduledListenerRoot(
    label: string,
    operation: () => void,
    runAfterFatal = false,
  ): void {
    if (this.#kernelFatalError !== null && !runAfterFatal) return;
    try {
      const result: unknown = operation();
      if (result !== undefined) {
        throw kernelEntryEffectFailure(
          `${label} returned a value`,
          result,
        );
      }
    } catch (cause) {
      this.#failKernelInstance(kernelEntryEffectFailure(
        `${label} failed`,
        cause,
      ));
    }
  }

  /** Delays past an engine timer's limit; see long-timeout.ts. */
  readonly #longTimeouts = new LongTimeouts<ReturnType<typeof setTimeout>>({
    schedule: (operation, delayMs) =>
      setTimeout(operation, delayMs) as ReturnType<typeof setTimeout>,
    cancel: (handle) => {
      clearTimeout(handle);
    },
    now: () => Date.now(),
  });

  #registerTimeout(
    operation: () => void,
    delayMs: number,
  ): ReturnType<typeof setTimeout> {
    return this.#longTimeouts.register(
      operation,
      delayMs,
    ) as ReturnType<typeof setTimeout>;
  }

  #cancelRegisteredTimeout(
    timer: Parameters<typeof clearTimeout>[0],
  ): void {
    if (timer === undefined) return;
    this.#longTimeouts.cancel(timer as ReturnType<typeof setTimeout>);
  }

  #scheduleImmediateListenerRoot(
    label: string,
    operation: () => void,
  ): void {
    try {
      setImmediate(() => this.#runScheduledListenerRoot(label, operation));
    } catch (cause) {
      this.#failKernelInstance(kernelEntryEffectFailure(
        `${label} scheduling failed`,
        cause,
      ));
    }
  }

  #scheduleMicrotaskListenerRoot(
    label: string,
    operation: () => void,
    runAfterFatal = false,
  ): void {
    try {
      queueMicrotask(() => this.#runScheduledListenerRoot(
            label,
            operation,
            runAfterFatal,
          ));
    } catch (cause) {
      if (runAfterFatal) {
        // Scheduling the best-effort fatal observer cannot replace the
        // generation error that has already been latched.
        try {
          console.error("[kernel-worker] kernel fatal observer scheduling failed", cause);
        } catch {
          /* reporting remains best-effort after the fatal latch */
        }
        return;
      }
      this.#failKernelInstance(kernelEntryEffectFailure(
        `${label} scheduling failed`,
        cause,
      ));
    }
  }

  #continueWaitAsyncListenerRoot(
    promise: Promise<unknown>,
    label: string,
    operation: () => void,
    onSettled?: () => void,
  ): void {
    let settled = false;
    const settle = (): boolean => {
      if (settled) return true;
      settled = true;
      try {
        onSettled?.();
        return true;
      } catch (cause) {
        this.#failKernelInstance(kernelEntryEffectFailure(
          `${label} settlement failed`,
          cause,
        ));
        return false;
      }
    };
    try {
      promise.then(
          () => {
            if (settle()) this.#runScheduledListenerRoot(label, operation);
          },
          (cause: unknown) => {
            settle();
            this.#failKernelInstance(kernelEntryEffectFailure(
              `${label} wait failed`,
              cause,
            ));
          },
      );
    } catch (cause) {
      settle();
      this.#failKernelInstance(kernelEntryEffectFailure(
        `${label} continuation registration failed`,
        cause,
      ));
    }
  }

  /** Terminal reporting only: completion/rollback callbacks above still own
   * fresh ingress. This observer neither enters Rust nor publishes a mailbox,
   * and must also consume a rejection after that ingress has failed the gate. */
  #observeProtocolCompletionFailure(completion: Promise<unknown>): void {
    completion.catch((cause: unknown) => {
      this.#failKernelInstance(kernelEntryEffectFailure('protocol completion failed', cause));
    });
  }

  /** Refresh the exact mailbox word on both address-space backends. */
  private loadChannelStatus(channel: ChannelInfo): number {
    if (channel.source instanceof GroupProcessAddressSpace) {
      return channel.source.atomicLoadI32(channel.channelOffset + CH_STATUS);
    }
    // Preserve the ordinary view for remaining native channel consumers.
    channel.i32View = new Int32Array(channel.source.buffer, channel.channelOffset);
    return Atomics.load(channel.i32View, CH_STATUS / Int32Array.BYTES_PER_ELEMENT);
  }

  /**
   * Listen for a syscall on a channel using Atomics.waitAsync.
   * When the process sets status to PENDING, we handle the syscall.
   */
  private listenOnChannel(channel: ChannelInfo, inRelistenTask = false): void {
    if (this.#kernelFatalError !== null) return;
    // A waitAsync continuation from the discarded exec image may run after a
    // replacement registration with the same pid has been installed.
    if (!this.isRegisteredChannel(channel)) return;
    // WHY: completion's relisten can race the prior wait's resolved reaction.
    // Only that exact channel's one pending listener owns the next recheck;
    // its settlement decrements BEFORE re-entry. A second native waiter can
    // steal notify(count=1) from the guest and strand a COMPLETE exit request.
    if ((this.pendingChannelListenerCounts?.get(channel) ?? 0) !== 0) return;

    const currentStatus = this.loadChannelStatus(channel);

    if (currentStatus === CH_PENDING) {
      // Browser waitAsync reactions can chain with other microtasks. Give
      // worker messages and timers a turn before dispatch. A scheduled
      // relisten already took that turn and checked the registration above.
      if (this.relistenBatchSize <= 1 && !inRelistenTask) {
        this.#scheduleImmediateListenerRoot(
          `scheduled syscall dispatch pid=${channel.pid}`,
          () => {
            if (this.isRegisteredChannel(channel)) {
              this.handleSyscall(channel);
            }
          },
        );
      } else {
        this.handleSyscall(channel);
      }
      return;
    }

    // Control arm (a) of the in-thread kernel measurements: spin briefly for
    // the next request before arming waitAsync, as FlexSC/SQPOLL-style
    // pollers do. Diagnostic only (KANDELO_CHANNEL_SPIN_NS); off by default.
    if (CHANNEL_SPIN_NS > 0 && !(channel.source instanceof GroupProcessAddressSpace)) {
      const deadline = performance.now() + CHANNEL_SPIN_NS / 1e6;
      while (performance.now() < deadline) {
        if (this.loadChannelStatus(channel) === CH_PENDING) {
          this.handleSyscall(channel);
          return;
        }
      }
    }

    // Wait for status to change from its current value.
    // After a syscall completes, the process resets status COMPLETE→IDLE,
    // then on its next syscall sets IDLE→PENDING. We need to handle all
    // transitions, not just IDLE→PENDING.
    this.#prepareChannelObservation(channel, observation => {
      this.#armChannelObservation(channel, observation, currentStatus); return undefined;
    });
  }

  #prepareChannelObservation(channel: ChannelInfo,
    ready: (observation: NativeI32Observation) => undefined): void {
    this.beginChannelListenerWait(channel);
    const source = channel.source;
    if (!(source instanceof GroupProcessAddressSpace)) {
      ready(prepareProcessNativeObservationI32(source, channel.channelOffset + CH_STATUS)); return;
    }
    this.#runOrDeferKernelEntry('retain exact native channel target in Rust', entry => {
      const registration = this.processes.get(channel.pid), grouped = registration?.grouped;
      if (!grouped || registration.source !== source || !this.isRegisteredChannel(channel)) {
        entry.deferProtocolEffect(() => {
          this.finishChannelListenerWait(channel);
          this.acknowledgeIdleRetiredCompletionChannel(channel); return undefined;
        });
        return undefined;
      }
      const binding = this.#groupChannelBinding(channel);
      let observation: NativeI32Observation;
      try {
        observation = binding.store.prepareChannelObservation(grouped.handle, binding.receipt, channel.channelOffset + CH_STATUS, entry);
      } catch (error) {
        if (!(error instanceof GroupMemoryStorageRefusal) || error.errno !== ESRCH) throw error;
        entry.deferProtocolEffect(() => {
          this.finishChannelListenerWait(channel);
          this.acknowledgeIdleRetiredCompletionChannel(channel); return undefined;
        });
        return undefined;
      }
      entry.deferProtocolEffect(() => ready(observation));
      return undefined;
    });
  }

  #armChannelObservation(channel: ChannelInfo, observation: NativeI32Observation, currentStatus: number): void {
    const observations = this.pendingChannelNativeObservations.get(channel) ?? new Set<NativeI32Observation>();
    this.pendingChannelNativeObservations.set(channel, observations); observations.add(observation);
    let waitResult;
    try { waitResult = observation.arm(currentStatus); }
    catch (cause) {
      this.#failKernelInstance(kernelEntryEffectFailure(`channel observer arming pid=${channel.pid} failed`, cause));
      return;
    }

    if (waitResult.async) {
      let retiredWhenSettled = false;
      let replacedImage = false;
      this.#continueWaitAsyncListenerRoot(
        waitResult.value,
        `channel wait continuation pid=${channel.pid}`,
        () => {
          if (retiredWhenSettled) {
            if (replacedImage) this.#watchReplacedImageChannel(channel);
            return;
          }
          // Check that this exact registration generation is still current.
          if (!this.isRegisteredChannel(channel)) return;
          // Status changed — re-enter to check new value
          this.listenOnChannel(channel);
        },
        () => {
          if (!observation.settled) throw new MemoryGroupProtocolFault('Native channel wait has not actually settled');
          observations.delete(observation);
          if (!observations.size) this.pendingChannelNativeObservations.delete(channel);
          const finalListener = this.finishChannelListenerWait(channel);
          retiredWhenSettled =
            this.retiredChannelListeners?.has(channel) === true;
          if (retiredWhenSettled) {
            replacedImage = finalListener && channel.replacedImageGeneration !== undefined;
            if (finalListener && !replacedImage) this.acknowledgeRetiredChannelListener(channel);
          }
        },
      );
    } else {
      observations.delete(observation);
      if (!observations.size) this.pendingChannelNativeObservations.delete(channel);
      const finalListener = this.finishChannelListenerWait(channel);
      if (finalListener && channel.replacedImageGeneration !== undefined
        && this.retiredChannelListeners?.has(channel)) {
        this.#scheduleImmediateListenerRoot(
          `replaced image channel pid=${channel.pid}`,
          () => this.#watchReplacedImageChannel(channel),
        );
        return;
      }
      // Synchronous result — status already changed from what we expected
      // Re-check on next tick to avoid stack overflow from tight loops
      this.relistenChannel(channel);
    }
  }

  /**
   * Handle a pending syscall from a process channel.
   *
   * 1. Read syscall number + args from process Memory
   * 2. For each pointer arg: copy data from process Memory to kernel scratch
   * 3. Write adjusted args to kernel scratch channel header
   * 4. Call kernel_handle_channel(scratchOffset, scratchCapacity, pid)
   * 5. For each output pointer arg: copy data from kernel scratch to process Memory
   * 6. Write return value + errno to process channel
   * 7. Set status to COMPLETE and notify process
   * 8. Re-listen for next syscall
   */
  /** Get pointer width for a process (4=wasm32, 8=wasm64). */
  private getPtrWidth(pid: number): 4 | 8 {
    const testHook = this.#scratchBoundaryTestHooks?.getPtrWidth;
    if (testHook) return testHook(pid);
    return this.processes.get(pid)?.ptrWidth ?? 4;
  }

  toKernelPtr(value: number | bigint): KernelPointer {
    const exact = checkedWasmPointer(
      value,
      this.#kernelPointerWidth,
      "kernel pointer",
    );
    return this.#kernelPointerWidth === 8 ? BigInt(exact) : exact;
  }

  /** `pid`'s recent syscalls; "" when the kernel is busy or has none. */
  dumpLastSyscalls(pid: number): string {
    if (!this.#initialized) return "";
    let history = "";
    this.#runKernelEntryNowOrReject("syscall history", (entry) => {
      history = this.#syscallHistoryWithinKernelEntry(pid, entry);
      return undefined;
    });
    return history;
  }

  /** Format a syscall for logging, decoding path/string args from process memory */
  /** Format a syscall return value for logging */
  private formatSyscallReturn(
    syscallNr: number,
    retVal: ChannelScalarValue,
    errVal: number,
  ): string {
    const negative = typeof retVal === "bigint"
      ? retVal < 0n
      : retVal < 0;
    if (negative || errVal !== 0) {
      const errName = ERRNO_NAMES[errVal] ?? `errno=${errVal}`;
      return ` = ${retVal} (${errName})`;
    }
    // Format return value based on syscall type
    switch (syscallNr) {
      case ABI_SYSCALLS.Mmap: // mmap
        return ` = 0x${retVal.toString(16)}`;
      case ABI_SYSCALLS.Brk: // brk
        return ` = 0x${retVal.toString(16)}`;
      default:
        return ` = ${retVal}`;
    }
  }

  private handleSyscall(channel: ChannelInfo): void {
    if (this.#kernelFatalError !== null) return;
    if (!this.isRegisteredChannel(channel)) return;
    this.#runOrDeferChannelKernelEntry(
      channel,
      "syscall channel",
      (entry) => {
        this.#handleSyscallWithinKernelEntry(channel, entry);
        return undefined;
      },
    );
  }

  /**
   * Consume the guest-written request flags exactly once for this mailbox use.
   *
   * The normal field writes happen-before libc's atomic PENDING publication.
   * Clear the field while the request is selected, then retain only detached
   * host state. A stale flag can therefore never grant cancellation authority
   * to a later request that reuses this channel.
   */
  #groupChannelBinding(channel: ChannelInfo): GroupChannelPlatformBinding {
    const binding = this.#groupChannelBindings.get(channel);
    if (!binding) throw new MemoryGroupProtocolFault('Grouped channel lost its exact platform binding');
    return binding;
  }

  #driveGroupChannelEffect(channel: ChannelInfo, binding: GroupChannelPlatformBinding,
    initial: GroupCompletionEffect, entry: KernelWorkerEntryContext): void {
    const protocol = MEMORY_GROUP_PROTOCOL.completion;
    let reply = initial;
    for (;;) {
      if (reply.effect === protocol.effects.interrupt) {
        const selected = Array.from(this.#groupChannelBindings).find(([target, owner]) =>
          target.channelOffset === reply.channel && owner.receipt.group === reply.receipt.group
          && owner.receipt.serial === reply.receipt.serial && owner.receipt.generation === reply.receipt.generation
          && owner.token === reply.token);
        if (!selected) throw new MemoryGroupProtocolFault('Kernel-selected completion blocker has no native binding');
        const [target, owner] = selected;
        const blocked = this.#disposeGroupChannelBlocker(target, entry);
        const next = owner.store.completion(owner.receipt, protocol.commands.interrupted, entry,
          { token: reply.token, argument: blocked ? 1 : 0 });
        this.#driveGroupChannelEffect(target, owner, next, entry);
        if (binding.token === undefined) return;
        reply = binding.store.completion(binding.receipt, protocol.commands.poll, entry, { token: binding.token });
        continue;
      }
      if (reply.effect === protocol.effects.captured || reply.effect === protocol.effects.stopped
          || reply.effect === protocol.effects.resumed || reply.effect === protocol.effects.acknowledged) return;
      if (reply.effect === protocol.effects.dispatch) {
        entry.deferProtocolEffect(() => { this.handleSyscall(channel); return undefined; });
        return;
      }
      if (reply.effect === protocol.effects.fatal) throw new MemoryGroupProtocolFault('Kernel quarantined grouped completion');
      if (reply.effect === protocol.effects.published || reply.effect === protocol.effects.discarded) {
        binding.store.completion(binding.receipt, protocol.commands.ack, entry, { token: reply.token });
        binding.token = undefined;
        if (binding.timer?.native !== undefined) this.#cancelRegisteredTimeout(binding.timer.native);
        binding.timer = undefined;
        this.#finishChannelRequest(channel);
        const relisten = (reply.flags & protocol.flags.relisten) !== 0;
        entry.deferProtocolEffect(() => {
          channel.handling = false;
          if (relisten) this.relistenChannel(channel);
          this.acknowledgeIdleRetiredCompletionChannel(channel);
          if (!this.isRegisteredChannel(channel)) this.#groupChannelBindings.delete(channel);
          return undefined;
        });
        return;
      }
      if (reply.effect === protocol.effects.retry) {
        if (binding.timer === undefined) {
          const token = reply.token, delay = reply.delay;
          const timer: NonNullable<GroupChannelPlatformBinding['timer']> = {};
          // Reserve the exact native timer before deferred effects run. Another
          // kernel-selected retry can arrive on this entry's deferred ingress.
          binding.timer = timer;
          entry.deferProtocolEffect(() => {
            if (binding.timer !== timer) return undefined;
            timer.native = this.#registerTimeout(() => {
              if (binding.timer !== timer) return;
              binding.timer = undefined;
              this.#runOrDeferKernelEntry('grouped completion retry', next => {
                if (binding.token !== token) return undefined;
                this.#driveGroupChannelEffect(channel, binding,
                  binding.store.completion(binding.receipt, protocol.commands.poll, next, { token }), next);
                return undefined;
              }, binding);
            }, delay);
            return undefined;
          });
        }
        return;
      }
      if (reply.effect === protocol.effects.observe || reply.effect === protocol.effects.cancelObservation) {
        if (binding.observation) {
          if (binding.observation.id !== reply.observation || binding.observation.call !== reply.token) {
            throw new MemoryGroupProtocolFault('Kernel completion observation identity changed before settlement');
          }
          if (reply.effect === protocol.effects.cancelObservation) {
            entry.deferProtocolEffect(() => { binding.observation?.native?.wake(); return undefined; });
          }
          return;
        }
        if (reply.effect !== protocol.effects.observe) throw new MemoryGroupProtocolFault('Missing native completion observation');
        const observation = { id: reply.observation, call: reply.token, native: undefined as NativeI32Observation | undefined };
        binding.observation = observation;
        const selected = reply;
        this.beginChannelListenerWait(channel);
        entry.deferProtocolEffect(() => {
          const native = binding.store.completionObservation(selected, () => {
            const observations = this.pendingChannelNativeObservations.get(channel);
            observations?.delete(observation.native!);
            if (!observations?.size) this.pendingChannelNativeObservations.delete(channel);
            this.finishChannelListenerWait(channel);
            this.#runOrDeferKernelEntry('grouped completion native settlement', next => {
              if (binding.observation !== observation) throw new MemoryGroupProtocolFault('Lost completion native observation');
              binding.observation = undefined;
              const effect = binding.store.completion(binding.receipt, protocol.commands.observed, next,
                { token: observation.call, observation: observation.id });
              this.#driveGroupChannelEffect(channel, binding, effect, next);
              next.deferProtocolEffect(() => { this.acknowledgeIdleRetiredCompletionChannel(channel); return undefined; });
              return undefined;
            }, observation);
          });
          observation.native = native;
          const observations = this.pendingChannelNativeObservations.get(channel) ?? new Set<NativeI32Observation>();
          this.pendingChannelNativeObservations.set(channel, observations); observations.add(native);
          const waiting = native.arm(selected.expected, selected.delay);
          if (waiting.async) this.#continueWaitAsyncListenerRoot(waiting.value,
            'grouped completion engine observation', () => {});
          return undefined;
        });
        return;
      }
      throw new MemoryGroupProtocolFault(`Unexpected grouped completion effect ${reply.effect}`);
    }
  }

  #disposeGroupChannelBlocker(channel: ChannelInfo, entry: KernelWorkerEntryContext): boolean {
    let blocked = this.pendingPollRetries.has(channel) || this.pendingSelectRetries.has(channel);
    for (const readers of this.pendingPipeReaders.values()) if (readers.some(row => row.channel === channel)) blocked = true;
    for (const writers of this.pendingPipeWriters.values()) if (writers.some(row => row.channel === channel)) blocked = true;
    if (!blocked) return false;
    const poll = this.pendingPollRetries.get(channel), select = this.pendingSelectRetries.get(channel);
    for (const timer of [poll?.timer, select?.timer]) if (timer !== null && timer !== undefined) {
      this.#cancelRegisteredTimeout(timer); clearImmediate(timer);
    }
    this.pendingPollRetries.delete(channel); this.pendingSelectRetries.delete(channel);
    this.removePendingPipeReader(channel); this.removePendingPipeWriter(channel);
    this.clearSocketTimeout(channel); this.clearReadinessWait(channel, entry);
    this.#releaseBlockingRetrySnapshot(channel, entry);
    return true;
  }

  #completeGroupChannel(channel: ChannelInfo, value: ChannelScalarValue, errno: number,
    entry: KernelWorkerEntryContext, terminal = false): GroupCompletionEffect | undefined {
    const binding = this.#groupChannelBinding(channel), protocol = MEMORY_GROUP_PROTOCOL.completion;
    if (terminal) {
      const reply = binding.store.completion(binding.receipt, protocol.commands.terminal, entry,
        { token: binding.token ?? 0n });
      if (reply.token !== 0n) binding.token = reply.token;
      this.#driveGroupChannelEffect(channel, binding, reply, entry);
      return reply;
    }
    if (binding.token === undefined) {
      const captured = binding.store.completion(binding.receipt, protocol.commands.capture, entry);
      // The request outlived its image; see #captureChannelRequest.
      if (captured.effect === protocol.effects.acknowledged) return captured;
      binding.token = captured.token;
      if ((captured.flags & protocol.flags.automatic) !== 0) {
        this.#driveGroupChannelEffect(channel, binding,
          binding.store.completion(binding.receipt, protocol.commands.poll, entry, { token: captured.token }), entry);
        return;
      }
      throw new MemoryGroupProtocolFault('Grouped completion has no captured dispatch');
    }
    this.#driveGroupChannelEffect(channel, binding,
      binding.store.completion(binding.receipt, protocol.commands.complete, entry,
        { token: binding.token, value: BigInt(value), errno }), entry);
  }

  #captureChannelRequest(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): FrozenChannelRequest | null {
    let groupRequest: GroupCompletionEffect | undefined;
    if (channel.source instanceof GroupProcessAddressSpace) {
      const binding = this.#groupChannelBinding(channel), protocol = MEMORY_GROUP_PROTOCOL.completion;
      if (binding.token === undefined) {
        const previousHandlePid = this.currentHandlePid;
        this.currentHandlePid = channel.pid;
        try {
          groupRequest = binding.store.completion(binding.receipt, protocol.commands.captureExecute, entry);
        } finally {
          this.currentHandlePid = previousHandlePid;
        }
        // WHY: Rust acknowledges a capture without a call only when the
        // request outlived its image (group_request_outlived_image): the
        // process ended and its stopped image's retirement owns this Worker
        // and channel. There is no call to dispatch, complete or relisten,
        // and no handler is active on the channel.
        if (groupRequest.effect === protocol.effects.acknowledged) {
          channel.handling = false;
          return null;
        }
        binding.token = groupRequest.token;
        if ((groupRequest.flags & protocol.flags.automatic) !== 0 || groupRequest.effect === protocol.effects.fatal) {
          this.#driveGroupChannelEffect(channel, binding,
            groupRequest.effect === protocol.effects.fatal ? groupRequest
              : binding.store.completion(binding.receipt, protocol.commands.poll, entry, { token: binding.token }), entry);
          return null;
        }
      }
      const selected = groupRequest && groupRequest.effect !== protocol.effects.captured
        ? groupRequest
        : binding.store.completion(binding.receipt, protocol.commands.dispatch, entry, { token: binding.token });
      if (selected.effect !== protocol.effects.dispatch) {
        this.#driveGroupChannelEffect(channel, binding, selected, entry);
        this.#finishSignalTermination(channel, entry);
        return null;
      }
      groupRequest ??= selected;
    }
    const active = this.activeChannelRequests.get(channel);
    if (active) {
      const grouped = this.pendingGroupImageOperations.get(channel);
      if (grouped) {
        this.#advanceGroupMapping(grouped, entry);
        return null;
      }
      const entropy = this.pendingEntropyReads.get(channel);
      if (entropy) {
        if (this.#completeTerminalTeardownChannel(channel, entry)
          || this.handleExitedProcessChannel(channel, entry)
          || this.#holdIfStopped(channel, entry)) return null;
        this.#advanceEntropyRead(channel, entropy, entry);
        return null;
      }
      return active;
    }

    const processView = processDataView(channel.source, channel.channelOffset);
    const syscallNr = groupRequest?.syscall ?? processView.getUint32(CH_SYSCALL, true);
    const requestFlags = groupRequest?.requestFlags ?? processView.getUint32(CH_REQUEST_FLAGS, true);
    if (!groupRequest) processView.setUint32(CH_REQUEST_FLAGS, 0, true);

    const cancellationPoint =
      (
        requestFlags
        & CHANNEL_REQUEST_FLAG_CANCELLATION_POINT
      ) !== 0;
    const cancellationWakeAllowed =
      (
        requestFlags
        & CHANNEL_REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED
      ) !== 0;
    // WHY EINVAL here, for one request: the header is written by the guest,
    // so a bad combination is a malformed request from that one process, not
    // a host/kernel invariant failure. A host-raw syscall carrying the
    // opaque-record flag would skip the host work its raw path performs
    // (interception, memory growth, blocking retry); answer it like any other
    // contradictory flag set instead of stopping the shared kernel.
    if (!groupRequest && (
      (requestFlags & ~CHANNEL_REQUEST_FLAGS_KNOWN_MASK) !== 0
      || (cancellationWakeAllowed && !cancellationPoint)
      || (
        (requestFlags & CHANNEL_REQUEST_FLAG_OPAQUE_RECORD) !== 0
        && HOST_RAW_SYSCALLS.has(syscallNr)
      )
    )) {
      this.completeChannelRawAndRelisten(channel, -1, EINVAL, entry);
      return null;
    }
    const request = Object.freeze({
      syscallNr,
      requestFlags,
      cancellationPoint,
      cancellationWakeAllowed,
      executed: groupRequest && (groupRequest.flags & MEMORY_GROUP_PROTOCOL.completion.flags.executed) !== 0
        ? { value: groupRequest.value, errno: groupRequest.errno }
        : undefined,
    });
    this.activeChannelRequests.set(channel, request);
    const cpu = this.#taskCpu.get(channel);
    const now = performance.now();
    if (!cpu) {
      this.#taskCpu.set(channel, { userMs: 0, systemMs: 0, runningSince: undefined });
    } else if (cpu.runningSince !== undefined) {
      cpu.userMs += now - cpu.runningSince;
      cpu.runningSince = undefined;
    }
    return request;
  }

  /** Fail closed when a test-only path has no production request identity. */
  #cancellationPointIdentity(
    channel: ChannelInfo,
  ): FrozenCancellationPointIdentity {
    return {
      cancellationPoint:
        this.activeChannelRequests.get(channel)?.cancellationPoint === true,
      cancellationWakeAllowed:
        this.activeChannelRequests.get(channel)?.cancellationWakeAllowed
        === true,
    };
  }

  #finishChannelRequest(channel: ChannelInfo): void {
    this.activeChannelRequests.delete(channel);
    const cpu = this.#taskCpu.get(channel);
    if (cpu) cpu.runningSince = performance.now();
  }

  /**
   * `host_task_cpu_time`: live task (pid, tid)'s CPU time so far, including
   * the span it is running now and the kernel entry in progress for it.
   */
  #taskCpuTime(pid: number, tid: number): { userNs: bigint; systemNs: bigint } | undefined {
    const channel = this.processes.get(pid)?.channels.find((candidate) => {
      const bound = this.channelTids.get(`${candidate.pid}:${candidate.channelOffset}`);
      return (bound ?? (this.isMainProcessChannel(candidate) ? candidate.pid : undefined)) === tid;
    });
    if (!channel) return undefined;
    const cpu = this.#taskCpu.get(channel);
    const now = performance.now();
    let userMs = cpu?.userMs ?? 0;
    let systemMs = cpu?.systemMs ?? 0;
    if (cpu?.runningSince !== undefined) userMs += now - cpu.runningSince;
    if (this.#cpuSlice?.channel === channel) systemMs += now - this.#cpuSlice.start;
    const ns = (ms: number): bigint => BigInt(Math.max(0, Math.round(ms * 1e6)));
    return { userNs: ns(userMs), systemNs: ns(systemMs) };
  }

  /**
   * Execute an already-selected channel while its synchronous handler owns
   * the reviewed kernel entry scope.
   */
  #handleSyscallWithinKernelEntry(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): void {
    const outer = this.#cpuSlice;
    const slice = { channel, start: performance.now() };
    this.#cpuSlice = slice;
    try {
      this.#handleSyscallWithinKernelEntryTimed(channel, entry);
    } finally {
      const cpu = this.#taskCpu.get(channel);
      if (cpu) cpu.systemMs += performance.now() - slice.start;
      this.#cpuSlice = outer;
    }
  }

  #handleSyscallWithinKernelEntryTimed(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): void {
    if (!this.#captureChannelRequest(channel, entry)) return;
    if (this.#completeTerminalTeardownChannel(channel, entry)) return;
    if (this.handleExitedProcessChannel(channel, entry)) return;
    try {
      if (this.#holdIfStopped(channel, entry)) return;
      if (PROFILING) {
        const pv = processDataView(channel.source, channel.channelOffset);
        const nr = pv.getUint32(CH_SYSCALL, true);
        const start = performance.now();
        this.#handleSyscallInner(channel, entry);
        const elapsed = performance.now() - start;
        let profileEntry = this.profileData!.get(nr);
        if (!profileEntry) {
          profileEntry = { count: 0, totalTimeMs: 0, retries: 0 };
          this.profileData!.set(nr, profileEntry);
        }
        profileEntry.count++;
        profileEntry.totalTimeMs += elapsed;
        return;
      }
      this.#handleSyscallInner(channel, entry);
    } catch (err) {
      this.#rethrowKernelEntryFatal(err);
      if (this.#kernelFatalError !== null) {
        // The entry gate latches before propagating an export exception.
        // Waking this process with a recoverable EIO would let it race the
        // worker-wide fatal shutdown against an incoherent kernel generation.
        return;
      }
      if (err instanceof KernelReentrantEntryError) {
        // The outer Rust export trapped before it could prove a coherent
        // return state. A process-local EIO would invite another call into a
        // generation whose mutation boundary is now unknown.
        console.error(`[handleSyscall] KERNEL-FATAL ${err.message}`);
        this.#failKernelInstance(err);
        return;
      }
      if (err instanceof KernelTransferExecuteTrapError) {
        // WHY: completing one process with EIO would leave every other process
        // attached to a kernel whose global transfer Vec is stranded in
        // Executing state. Permanently stop every listener before the entry
        // layer terminates the dedicated Worker.
        console.error("[handleSyscall] KERNEL-FATAL", err);
        this.#failKernelInstance(err);
        return;
      }
      if (err instanceof KernelExitCommitProtocolError) {
        // Rust may already have committed irreversible exit cleanup. Keep the
        // mismatched host lifecycle view inert instead of publishing EIO or
        // relistening the exited process's mailbox.
        console.error(`[handleSyscall] KERNEL-FATAL ${err.message}`);
        this.#failKernelInstance(err);
        return;
      }
      if (err instanceof KernelTaskBindingError) {
        // A live channel that cannot bind to a kernel-owned task is a broken
        // host/kernel identity invariant. Continuing with an arbitrary EIO
        // would hide the protocol failure and let the guest keep executing.
        this.#terminateForKernelProtocolFailureWithinKernelEntry(
          channel,
          `task binding error: ${err.message}`,
          entry,
        );
        return;
      }
      console.error(`[handleSyscall] UNCAUGHT ERROR pid=${channel.pid}:`, err);
      // Raw completion makes one contained coherence retry while materializing
      // the EIO result. Its materializer catches an ordinary retry failure;
      // neither that retry nor publication replays the rejected syscall.
      this.completeChannelRawAndRelisten(channel, -EIO, EIO, entry);
    } finally {
      const binding = this.#groupChannelBindings.get(channel);
      if (this.#kernelFatalError === null && binding?.token !== undefined) {
        this.#driveGroupChannelEffect(channel, binding,
          binding.store.completion(binding.receipt, MEMORY_GROUP_PROTOCOL.completion.commands.returned,
            entry, { token: binding.token }), entry);
      }
    }
  }

  /**
   * Run one reviewed kernel ingress with its exact scoped façade passed
   * explicitly through every private helper reached on that synchronous stack.
   *
   * WHY: syscall dispatch fans out through many implementation-only helpers.
   * Explicit threading keeps authority lexical: an observer/backend callback
   * cannot recover the context from the worker object, and the detached phase
   * runs only after the scope has been revoked.
   */
  #runOrDeferKernelEntry(
    label: string,
    operation: (entry: KernelWorkerEntryContext) => undefined,
    dedupeKey?: object,
  ): boolean {
    return this.#kernelEntryGate.runOrDeferVoidIngress(
      label,
      (scope, effects) => {
        if (this.#vfsChangeListeners.size && !this.#nativeFsDrainPending) {
          return this.#runKernelEntryOperation(scope, effects, (entry) =>
            this.#runNativeFsObservedOperation(entry, operation),
          );
        }
        return this.#runKernelEntryOperation(scope, effects, operation);
      },
      dedupeKey,
    );
  }

  /**
   * Run one kernel entry now, or return true without retaining it when the
   * gate is owned or a direct syscall holds the kernel lock. For callers that
   * treat true as "did not run" and retry on a later host turn: a queued
   * entry would also run later, so the operation would run twice.
   */
  #runKernelEntryNowOrReject(
    label: string,
    operation: (entry: KernelWorkerEntryContext) => undefined,
  ): boolean {
    return this.#kernelEntryGate.runOrDeferVoidIngress(
      label,
      (scope, effects) => {
        if (this.#vfsChangeListeners.size && !this.#nativeFsDrainPending) {
          return this.#runKernelEntryOperation(scope, effects, (entry) =>
            this.#runNativeFsObservedOperation(entry, operation),
          );
        }
        return this.#runKernelEntryOperation(scope, effects, operation);
      },
      undefined,
      "reject",
    );
  }

  /**
   * Run one exact kernel entry now, or reject it without retaining its
   * callback or caller-owned arguments.
   *
   * WHY: immediate-result and fault-injection test seams cannot report a
   * truthful synchronous result if the gate is busy. Queueing and then
   * throwing would be worse: the caller would observe rejection while its
   * supposedly rejected buffers or channels were still used later.
   */
  #runImmediateKernelEntry(
    label: string,
    operation: (entry: KernelWorkerEntryContext) => undefined,
  ): void {
    this.#kernelEntryGate.runImmediateVoidIngress(
      label,
      (scope, effects) => {
        if (this.#vfsChangeListeners.size && !this.#nativeFsDrainPending) {
          return this.#runKernelEntryOperation(scope, effects, (entry) =>
            this.#runNativeFsObservedOperation(entry, operation),
          );
        }
        return this.#runKernelEntryOperation(scope, effects, operation);
      },
    );
  }

  /** Read readiness through an explicit live entry, never context construction. */
  #runNativeFsObservedOperation(
    entry: KernelWorkerEntryContext,
    operation: (entry: KernelWorkerEntryContext) => undefined,
  ): undefined {
    let scheduleFsDrain = false;
    // Register before the operation: a lifecycle transaction must remain the
    // final detached effect. Inactive watches use the original operation
    // directly, without this callback or its captured scheduling state.
    entry.deferProtocolEffect(() => {
      if (!scheduleFsDrain) return undefined;
      // A lifecycle transaction starts in a microtask and may immediately read
      // the filesystem. Open the drain's own entry on the next worker turn.
      setImmediate(() => {
        this.#runOrDeferKernelEntry("drain native filesystem changes", (entry) => {
          entry.deferProtocolEffect(() => {
            this.#nativeFsDrainPending = false;
            return undefined;
          });
          this.#drainNativeFsChanges(entry);
          return undefined;
        });
      });
      return undefined;
    });
    operation(entry);
    // Check after the operation so its final write is delivered even if no
    // later syscall runs. This scalar read neither copies hints nor consumes
    // them; observers still run after the separate drain's lease is revoked.
    const pending = this.#kernelInstanceForEntry(entry).exports
      .kernel_fs_changes_pending as () => number;
    const ready = pending();
    if (ready !== 0 && ready !== 1) {
      throw new Error(`Invalid filesystem notification readiness: ${ready}`);
    }
    if (ready === 1) {
      scheduleFsDrain = true;
      this.#nativeFsDrainPending = true;
    }
    return undefined;
  }

  /**
   * Run one worker ingress and append its nested lifecycle transaction last.
   *
   * A single process-group continuation may release more than one stopped
   * process. Those releases form one detached transaction so no reentrant
   * listener can observe only a prefix of the completed synchronous ingress.
   */
  #runKernelEntryOperation(
    scope: KernelVoidIngressScope,
    effects: KernelEntryEffectRegistrar,
    operation: (entry: KernelWorkerEntryContext) => undefined,
  ): undefined {
    const finalTransactionStarts: Array<() => undefined> = [];
    let acceptingFinalTransactionStarts = true;
    const deferFinalProtocolTransactionStart = (
      transactionStart: () => undefined,
    ): undefined => {
      if (!acceptingFinalTransactionStarts) {
        throw new Error(
          "final protocol transaction registration is no longer active",
        );
      }
      if (typeof transactionStart !== "function") {
        throw new Error(
          "final protocol transaction start must be callable",
        );
      }
      finalTransactionStarts.push(transactionStart);
      return undefined;
    };
    const entry = this.#kernelEntryContext(
      scope,
      effects,
      deferFinalProtocolTransactionStart,
    );
    try {
      operation(entry);
    } finally {
      acceptingFinalTransactionStarts = false;
    }
    if (finalTransactionStarts.length === 0) return undefined;

    Object.freeze(finalTransactionStarts);
    effects.deferProtocolTransactionStart(() => {
      for (let index = 0; index < finalTransactionStarts.length; index++) {
        const result: unknown = finalTransactionStarts[index]!();
        if (result !== undefined) {
          throw new Error(
            `final protocol transaction start ${index} returned a value`,
          );
        }
      }
      return undefined;
    });
    return undefined;
  }

  /**
   * Resolve the one pending process mailbox accepted by copy-back test seams.
   *
   * Call only after immediate ingress has been selected. That ordering keeps a
   * rejected busy call from reading or retaining any caller-arranged process
   * generation, and a fresh status view avoids trusting a forged i32View.
   */
  #registeredPendingMainChannelForCopybackTest(
    pid: number,
    registrationWitness: ChannelInfo,
    purpose: string,
  ): ChannelInfo {
    if (
      !Number.isSafeInteger(pid)
      || pid <= 0
      || pid > MAX_KERNEL_TASK_ID
    ) {
      throw new TypeError(`${purpose} process ID is invalid`);
    }
    const registration = this.processes.get(pid);
    const channel = registration?.channels[0];
    if (
      registration === undefined
      || registration.channels.length !== 1
      || channel === undefined
      || channel !== registrationWitness
      || channel.pid !== pid
      || channel.memory !== registration.memory
      || registration.memory === this.#kernelMemory
      || !Number.isSafeInteger(channel.channelOffset)
      || channel.channelOffset < 0
      || channel.channelOffset % KERNEL_ENTRY_I32_BYTES !== 0
    ) {
      throw new TypeError(
        `${purpose} requires one exact process-owned main channel`,
      );
    }
    if (channel.source instanceof GroupProcessAddressSpace) {
      if (channel.channelOffset > channel.source.byteLength - CH_TOTAL_SIZE
          || channel.source.atomicLoadI32(channel.channelOffset + CH_STATUS) !== CH_PENDING) {
        throw new TypeError(`${purpose} main channel is outside its image or not pending`);
      }
      return channel;
    }
    const buffer = channel.source.buffer;
    if (channel.channelOffset > buffer.byteLength - CH_TOTAL_SIZE) {
      throw new TypeError(
        `${purpose} main channel is outside process Memory`,
      );
    }
    const status = Atomics.load(new Int32Array(
          buffer,
          channel.channelOffset,
          CH_TOTAL_SIZE / KERNEL_ENTRY_I32_BYTES,
        ), CH_STATUS / KERNEL_ENTRY_I32_BYTES);
    if (status !== CH_PENDING) {
      throw new TypeError(`${purpose} main channel is not pending`);
    }
    return channel;
  }

  /**
   * Resolve the exact current main-channel generation accepted by the two
   * fixed capacity probes.
   *
   * Call only after immediate ingress has been selected. The returned channel
   * remains host-owned, while the caller receives only detached result bytes.
   */
  #snapshotCapacityProbeMainChannel(
    registrationWitness: ChannelInfo,
    purpose: string,
  ):
    | {
        readonly channel: ChannelInfo;
        readonly pointerWidth: 4 | 8;
        readonly inputError?: undefined;
      }
    | {
        readonly channel?: undefined;
        readonly pointerWidth?: undefined;
        readonly inputError: TypeError;
      } {
    const invalidWitness = (): {
      readonly channel?: undefined;
      readonly pointerWidth?: undefined;
      readonly inputError: TypeError;
    } => ({
      inputError: new TypeError(
        `${purpose} requires the exact current registered main channel`,
      ),
    });
    try {
      const pid = registrationWitness.pid;
      const memory = registrationWitness.memory;
      const channelOffset = registrationWitness.channelOffset;
      const registration = this.processes.get(pid);
      const channel = registration?.channels[0];
      if (
        !Number.isSafeInteger(pid)
        || pid <= 0
        || pid > MAX_KERNEL_TASK_ID
        || registration === undefined
        || registration.pid !== pid
        || channel === undefined
        || channel !== registrationWitness
        || channel.pid !== pid
        || channel.memory !== memory
        || registration.memory !== memory
        || memory === this.#kernelMemory
        || channel.channelOffset !== channelOffset
        || !Number.isSafeInteger(channelOffset)
        || channelOffset < 0
        || channelOffset % KERNEL_ENTRY_I32_BYTES !== 0
        || (registration.ptrWidth !== 4 && registration.ptrWidth !== 8)
      ) {
        return invalidWitness();
      }
      const buffer = memory.buffer;
      if (channelOffset > buffer.byteLength - CH_TOTAL_SIZE) {
        return invalidWitness();
      }
      return {
        channel,
        pointerWidth: registration.ptrWidth,
      };
    } catch {
      return invalidWitness();
    }
  }

  /**
   * Validate the deliberately unregistered pthread channel used by task-ID
   * authority tests.
   *
   * Call only from an already-selected immediate entry. The exact registered
   * channel is a generation witness; never trust its caller-visible fields.
   * This keeps the test operation from accepting a raw Memory or silently
   * rebinding a stale request to a replacement process generation.
   */
  #snapshotUntrackedTaskAuthorityChannel(
    pid: number,
    registrationWitness: ChannelInfo,
    channelOffset: number,
  ):
    | {
        readonly channel: ChannelInfo;
        readonly inputError?: undefined;
      }
    | {
        readonly channel?: undefined;
        readonly inputError: TypeError;
      } {
    const invalidChannel = (): {
      readonly channel?: undefined;
      readonly inputError: TypeError;
    } => ({
      inputError: new TypeError(
        "task-authority test requires an untracked channel in the current process Memory generation",
      ),
    });
    try {
      const registration = this.processes.get(pid);
      if (
        !Number.isSafeInteger(pid)
        || pid <= 0
        || pid > MAX_KERNEL_TASK_ID
        || registration === undefined
        || registration.pid !== pid
        || registration.channels[0] !== registrationWitness
        || registration.memory === this.#kernelMemory
        || !Number.isSafeInteger(channelOffset)
        || channelOffset < 0
        || channelOffset % KERNEL_ENTRY_I32_BYTES !== 0
        || this.channelTids.has(`${pid}:${channelOffset}`)
      ) {
        return invalidChannel();
      }
      const memory = registration.memory;
      const memoryBuffer = memory.buffer;
      if (
        channelOffset > memoryBuffer.byteLength - CH_TOTAL_SIZE
      ) {
        return invalidChannel();
      }
      // WHY: the witness proves the generation but remains caller-visible.
      // Pass private handlers a host-owned snapshot built only from the
      // current registration so later Proxy mutation cannot replace bytes.
      return {
        channel: {
          pid,
          memory,
          source: registration.source,
          channelOffset,
          i32View: new Int32Array(
            memoryBuffer,
            channelOffset,
          ),
          consecutiveSyscalls: 0,
        },
      };
    } catch {
      return invalidChannel();
    }
  }

  /**
   * Snapshot caller-owned syscall arguments for an exact task-authority test
   * operation.
   *
   * Call only after the immediate gate selects the entry. Busy rejection must
   * not invoke a Proxy getter or retain a caller-owned array for later use.
   */
  #snapshotTaskAuthorityTestArgs(
    origArgs: number[],
    minimumLength: number,
  ):
    | {
        readonly args: number[];
        readonly inputError?: undefined;
      }
    | {
        readonly args?: undefined;
        readonly inputError: TypeError;
      } {
    const invalidArgs = (): {
      readonly args?: undefined;
      readonly inputError: TypeError;
    } => ({
      inputError: new TypeError(
        "task-authority test arguments are invalid",
      ),
    });
    try {
      const length = origArgs.length;
      if (
        !Number.isSafeInteger(length)
        || length < minimumLength
        || length > CH_ARGS_COUNT
      ) {
        return invalidArgs();
      }
      const args: number[] = [];
      for (let index = 0; index < length; index++) {
        const value = origArgs[index];
        if (!Number.isSafeInteger(value)) return invalidArgs();
        args.push(value);
      }
      return { args };
    } catch {
      return invalidArgs();
    }
  }

  /**
   * Run an already-pending mailbox or defer it until the active Rust transfer
   * unwinds.
   *
   * WHY: `kernel_transfer_io_execute` calls host I/O while Rust still owns
   * mutable process-table state. The mailbox remains PENDING—fabricating
   * EBUSY would change syscall semantics and could make a non-retryable call
   * fail. Ordinary retries dedupe by channel because one mailbox can encode
   * only one pending syscall. A fallback proof uses its exact timer row instead
   * so an intervening real notification can still queue the full channel retry.
   * The queued closure calls the already-gated body
   * directly; recursively calling `handleSyscall` would enqueue itself forever
   * behind its own selected entry.
   */
  #runOrDeferChannelKernelEntry(
    channel: ChannelInfo,
    label: string,
    operation: (entry: KernelWorkerEntryContext) => undefined,
    dedupeKey: object = channel,
  ): void {
    const deferred = this.#runOrDeferKernelEntry(
      `${label} pid=${channel.pid}`,
      (entry) => {
        if (
          this.#kernelFatalError !== null
          || !this.isRegisteredChannel(channel)
        ) {
          return;
        }
        if (this.loadChannelStatus(channel) !== CH_PENDING) {
          // A duplicate notification can remain queued after another path
          // publishes this mailbox. It no longer owns work and must not leave
          // polling mode permanently convinced that a handler is active.
          channel.handling = false;
          return;
        }
        if (!this.#kernelInstance) {
          throw new Error("Kernel is not initialized for channel dispatch");
        }
        operation(entry);
      },
      dedupeKey,
    );
    if (deferred) channel.handling = true;
  }

  #kernelInstanceForEntry(
    entry?: KernelWorkerEntryContext,
  ): WebAssembly.Instance {
    const instance = entry?.instance ?? this.#kernelInstance;
    if (!instance) {
      throw new Error("Kernel is not initialized for kernel entry");
    }
    return instance;
  }

  #kernelInstanceIfAvailableForEntry(
    entry?: KernelWorkerEntryContext,
  ): WebAssembly.Instance | null {
    return entry?.instance ?? this.#kernelInstance;
  }

  #kernelEntryContext(
    scope: KernelVoidIngressScope,
    effects: KernelEntryEffectRegistrar,
    deferFinalProtocolTransactionStart:
      (operation: () => undefined) => undefined,
  ): KernelWorkerEntryContext {
    if (!this.#kernelInstance) {
      throw new Error("Kernel is not initialized for kernel entry");
    }
    return Object.freeze({
      instance: createKernelEntryScopedInstance(
        this.#kernelInstance,
        scope,
      ),
      scope,
      deferProtocolEffect: effects.deferProtocolEffect,
      deferProtocolTransactionStart:
        effects.deferProtocolTransactionStart,
      deferFinalProtocolTransactionStart,
      deferObserverEffect: effects.deferObserverEffect,
    });
  }

  #invokeEntryScratchExport(
    entry: KernelWorkerEntryContext | undefined,
    lease: KernelScratchLease,
    name: KernelScratchExportName,
    args: readonly (
      | number
      | bigint
      | KernelScratchExportPointer
    )[],
  ): number {
    return entry === undefined
      ? lease.invokeKernelExport(name, args)
      : lease.invokeKernelExportScoped(entry.scope, name, args);
  }

  /**
   * Preserve the entry gate's non-forgeable export-failure signal across
   * specialized syscall catches.
   *
   * WHY: the gate cannot notify its fatal observer until this lexical scope is
   * revoked. A same-scope catch must therefore rethrow the branded value
   * before publishing an errno, fallback result, or relisten effect.
   */
  #rethrowKernelEntryFatal(error: unknown): void {
    if (isKernelExportFailure(error)) throw error;
  }

  /**
   * Stop one process after a host/kernel protocol invariant fails.
   *
   * Rust must accept the signal-death transition before host lifecycle state
   * is published. If that transition or its shared-state teardown throws, the
   * entry gate poisons the whole generation and `onKernelFatal` terminates every
   * nested guest Worker directly. Publishing this pid's `onExit` in that case
   * would fabricate a zombie transition that Rust never accepted.
   */
  #terminateForKernelProtocolFailureWithinKernelEntry(
    channel: ChannelInfo,
    reason: string,
    entry: KernelWorkerEntryContext,
  ): void {
    console.error(`[handleSyscall] FATAL ${reason}`);
    channel.handling = true;
    this.#notifyHostProcessCrashedWithinKernelEntry(channel.pid, "protocolFailure", entry);
  }

  /**
   * Settle the narrow mailbox handshake that can race process-wide teardown.
   *
   * `ended` is set only after Rust has transitioned the authoritative
   * Process to Exited. Node and browser
   * deliberately keep that process's exact channel objects registered until
   * their Workers are gone. During that interval, musl must finish its
   * EXIT_GROUP -> EXIT unwind, while sibling threads may already have posted a
   * syscall that must never enter the dead Process or be allowed to continue.
   *
   * This is a lifecycle gate, not an identity fallback: live processes still
   * bind every selected channel through kernel_set_current_tid, so an unknown,
   * stale, or cross-process TID remains a kernel-rejected protocol error.
   */
  private handleExitedProcessChannel(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
  ): boolean {
    if (!this.#hasEnded(channel.pid)) return false;
    this.retireChannelHostWaits(channel, entry);
    this.#forgetBlockingRetrySnapshotAfterKernelLifecycle(channel);
    channel.waitHandle = undefined;

    const processView = processDataView(channel.source, channel.channelOffset);
    const syscallNr = processView.getUint32(CH_SYSCALL, true);

    if (syscallNr === SYS_EXIT || syscallNr === SYS_EXIT_GROUP) {
      // Rust has already recorded the real exit status and released process
      // state. Complete only the transport handshake; never dispatch this
      // duplicate into the dead Process or repeat parent/onExit notification.
      this.completeProcessExitHandshake(channel, syscallNr, entry);
    } else {
      channel.heldResult = undefined;
      // Rust has already committed exit. A parked Worker still needs to
      // unwind: JSC cannot reclaim it through terminate() while Atomics.wait
      // is blocked. A private terminal marker unwinds it without another
      // Rust syscall or a second parent/host exit notification.
      this.wakeExitedChannelForRetirement(channel, entry);
    }
    return true;
  }

  private wakeExitedChannelForRetirement(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
  ): void {
    if (channel.source instanceof GroupProcessAddressSpace) {
      this.completeChannelRaw(channel, -1, EINTR_ERRNO, entry, false, true);
      return;
    }
    // WHY: Rust already owns the authoritative exit, so never cancel a TID
    // here. Retire only this old host match before its terminal marker: a
    // previously queued park result must not erase it or publish again.
    channel.kernelWaitGeneration = undefined;
    const view = processDataView(channel.source, channel.channelOffset);
    view.setUint32(CH_SIG_SIGNUM, SIGKILL, true);
    view.setUint32(CH_SIG_HANDLER, 0, true);
    view.setUint32(CH_SIG_SI_CODE, EXIT_RETIRE_SIGNAL_CODE, true);
    // No Rust entry or syscall marshalling belongs to an exited Process.
    this.completeChannelRaw(channel, -1, EINTR_ERRNO, entry, false, true);
    // JS-side deferred-signal imports can make one more request before the
    // glue observes SIGKILL. Keep serving only this exact retired transport.
    if (entry) {
      entry.deferProtocolEffect(() => { this.relistenChannel(channel); });
    } else {
      this.relistenChannel(channel);
    }
  }

  /** Answer what the threads of an ended process ask, so that they leave. */
  #retireExitedProcessChannels(registration: ProcessRegistration, entry: KernelWorkerEntryContext): void {
    for (const channel of registration.channels) {
      channel.heldResult = undefined;
      const status = this.loadChannelStatus(channel);
      if (status === CH_PENDING) this.handleExitedProcessChannel(channel, entry);
    }
  }

  private completeProcessExitHandshake(
    channel: ChannelInfo,
    syscallNr: number,
    entry?: KernelWorkerEntryContext,
  ): void {
    // WHY: Rust exit is authoritative here, but detached old wait records can
    // outlive it. Retire this exact host match before the terminal handshake;
    // its result must never be overwritten or re-armed by that old park.
    channel.kernelWaitGeneration = undefined;
    this.completeChannelRaw(channel, 0, 0, entry, false, true);
    if (channel.source instanceof GroupProcessAddressSpace) return;
    if (syscallNr === SYS_EXIT_GROUP) {
      // musl follows a returning EXIT_GROUP with the non-returning SYS_EXIT
      // import. Re-arm once so worker-main can complete that request and trap
      // out of Wasm. SYS_EXIT itself must not be re-armed.
      if (entry) {
        entry.deferProtocolEffect(() => {
          this.relistenChannel(channel);
        });
      } else {
        this.relistenChannel(channel);
      }
    }
  }

  #handleSyscallInner(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): void {
    if (this.#completeTerminalTeardownChannel(channel, entry)) return;
    // Bind every argument and generic payload read to the one Memory generation
    // that carried this notification. A concurrent memory.grow may replace the
    // Memory.buffer getter result, but must not splice a newer range proof onto
    // bytes read from this older view.
    const processMem = captureProcessRead(channel.source);
    const processView = processMem.dataView(channel.channelOffset, CH_DATA);

    // Production capture freezes the syscall number beside its request flags.
    // WHY: a stopped or retried mailbox must not pair a later live syscall
    // number with the earlier request's cancellation authority. Narrow
    // test-only inner-dispatch seams that deliberately bypass channel capture
    // retain their historical live-number behavior.
    const syscallNr =
      this.activeChannelRequests.get(channel)?.syscallNr
      ?? processView.getUint32(CH_SYSCALL, true);
    const rawArgs: bigint[] = [];
    for (let i = 0; i < CH_ARGS_COUNT; i++) {
      rawArgs.push(
        processView.getBigInt64(CH_ARGS + i * CH_ARG_SIZE, true),
      );
    }
    // The scalar contract initializes the values destined for kernel scratch.
    // `origArgs` is the deliberate host-control view. Exact i64 and process
    // addresses stay bigint in adjustedArgs; ProcessSize is first normalized
    // to the guest width, then projected to Number only after an exact safe-
    // integer proof because planner arithmetic consumes it.
    this.normalizeIgnoredVectorTablePointer(syscallNr, rawArgs);
    const adjustedArgs = normalizeChannelScalarArguments(syscallNr, rawArgs);
    const origArgs: number[] = adjustedArgs.map((value, index) =>
      typeof value === "number"
        ? value
        : Number(BigInt.asIntN(32, rawArgs[index] ?? 0n))
    );
    try {
      this.checkGeneratedExactScalarArguments(
        channel,
        syscallNr,
        origArgs,
        adjustedArgs,
        rawArgs,
      );
      this.checkHandwrittenProcessAddressArguments(
        channel,
        syscallNr,
        origArgs,
        adjustedArgs,
        rawArgs,
      );
    } catch (error) {
      // Reject before syscall logging, shared-mapping synchronization, or
      // kernel dispatch can observe an aliased low address.
      this.#rejectScratchTransfer(channel, error, entry);
      return;
    }
    const diagnosticArgs = channelDiagnosticArguments(origArgs, adjustedArgs);

    const registration = this.processes.get(channel.pid);
    // The kernel records the call, as the program passed it, for the
    // syscall trace and the process's failure history; the in-thread
    // kernel records its direct calls the same way.
    this.#traceChannelSyscallWithinKernelEntry(channel, syscallNr, diagnosticArgs, entry);

    // Syscall logging (enable globally via enableSyscallLog, or filter by
    // process pointer width via syscallLogPtrWidth — useful when a single
    // wasm64 process in a mixed-arch demo needs a focused trace).
    const widthFilter = this.config.syscallLogPtrWidth;
    const matchesWidthFilter = widthFilter !== undefined
      && registration?.ptrWidth === widthFilter;
    const logging = !!this.config.enableSyscallLog || matchesWidthFilter;
    let logEntry = "";
    if (logging) {
      logEntry = this.#lastSyscallLineWithinKernelEntry(channel.pid, entry);
    }

    if (channel.source instanceof GroupProcessAddressSpace
        && (syscallNr === SYS_MMAP || syscallNr === SYS_MUNMAP || syscallNr === SYS_MPROTECT
          || syscallNr === SYS_MREMAP || syscallNr === SYS_BRK)) {
      this.#beginGroupMapping(channel, syscallNr, adjustedArgs, entry);
      return;
    }

    // --- Phase 2 opaque record fast-path (Option A) ---
    // A non-RAW syscall self-marshalled its pointer arguments into a record at
    // CH_DATA and set REQUEST_FLAG_OPAQUE_RECORD in the channel header. Transport
    // that byte region blindly to the kernel and return, bypassing the entire
    // Tier-A intercept ladder and Tier-B descriptor machinery below. The record
    // decision is read from the header flag (written fresh every request beside
    // the syscall number), NOT the data-buffer magic: that magic can be stale in
    // a fork child or a reused per-thread channel slot, while the header cannot.
    // #captureChannelRequest already answered a RAW syscall carrying the flag
    // with EINVAL, so only non-RAW syscalls reach this branch.
    const channelRequestFlags =
      this.activeChannelRequests.get(channel)?.requestFlags
      ?? processView.getUint32(CH_REQUEST_FLAGS, true);
    if ((channelRequestFlags & CHANNEL_REQUEST_FLAG_OPAQUE_RECORD) !== 0) {
      if (logging) console.error(logEntry);
      this.#handleRecordSyscall(
        channel,
        syscallNr,
        origArgs,
        this.#captureChannelRecord(channel, processMem),
        logging ? logEntry : "",
        entry,
      );
      return;
    }

    // --- Intercept fork/exec/clone/exit before calling kernel ---
    // These syscalls need special async handling that can't go through
    // direct kernel dispatch.

    if (syscallNr === SYS_FORK || syscallNr === SYS_VFORK) {
      if (logging) console.error(logEntry);
      this.handleFork(
        channel,
        syscallNr,
        origArgs,
        syscallNr === SYS_VFORK
          ? PROCESS_FORK_MODE_VFORK
          : PROCESS_FORK_MODE_FORK,
        entry,
      );
      return;
    }

    if (syscallNr === SYS_SPAWN) {
      if (logging) console.error(logEntry);
      this.#handleSpawn(channel, origArgs, entry);
      return;
    }

    if (syscallNr === SYS_EXECVE || syscallNr === SYS_EXECVEAT) {
      if (logging) console.error(logEntry);
      this.#handleExec(channel, syscallNr, origArgs, entry);
      return;
    }

    if (syscallNr === SYS_CLONE) {
      if (logging) console.error(logEntry);
      this.handleClone(channel, origArgs, entry);
      return;
    }

    if (syscallNr === SYS_EXIT || syscallNr === SYS_EXIT_GROUP) {
      if (logging) console.error(logEntry);
      this.handleExit(channel, syscallNr, origArgs, entry);
      return;
    }

    // --- pthread_cancel wake-up: handled entirely on host side because
    // the state we must perturb (pipe reader registration, sleep and
    // poll/select retry timers) still lives in TS. Kernel-owned parks are
    // ended by the kernel cleanup this handler invokes. ---
    if (syscallNr === SYS_THREAD_CANCEL) {
      if (logging) console.error(logEntry);
      this.handleThreadCancel(channel, origArgs, entry);
      return;
    }

    if (
      ((syscallNr === SYS_READ || syscallNr === SYS_WRITE
        || syscallNr === SYS_PREAD || syscallNr === SYS_PWRITE)
        && ((origArgs[2] ?? 0) > CH_DATA_SIZE || channel.source instanceof GroupProcessAddressSpace))
      || (syscallNr === ABI_SYSCALLS.Getrandom
        && (BigInt.asUintN(64, rawArgs[1] ?? 0n) > BigInt(CH_DATA_SIZE) || channel.source instanceof GroupProcessAddressSpace))
    ) {
      try {
        const random = syscallNr === ABI_SYSCALLS.Getrandom;
        const addressIndex = random ? 0 : 1;
        const lengthIndex = random ? 1 : 2;
        const pointerWidth = this.getPtrWidth(channel.pid);
        adjustedArgs[addressIndex] = canonicalGuestUnsignedScalar(
          rawArgs[addressIndex] ?? 0n, pointerWidth, "guest I/O address",
        );
        adjustedArgs[lengthIndex] = canonicalGuestUnsignedScalar(
          rawArgs[lengthIndex] ?? 0n, pointerWidth, "guest I/O length",
        );
        origArgs[lengthIndex] = Number(adjustedArgs[lengthIndex]);
      } catch (error) {
        this.#rejectScratchTransfer(channel, error, entry);
        return;
      }
      this.#handleGuestIo(channel, {
        syscallNr, origArgs: origArgs.slice(), adjustedArgs: adjustedArgs.slice(),
      }, entry);
      return;
    }

    // (writev/readv/preadv/pwritev/preadv2/pwritev2 now go through the normal
    // kernel path. Their `struct iovec` table is declared KernelDereferenced,
    // so the kernel walks the caller's table and its buffers itself, in the
    // caller's data model, and gathers or scatters in one operation.)

    // (sendmsg/recvmsg now go through the normal kernel path. `struct
    // msghdr` is declared KernelDereferenced, so the kernel walks the caller's
    // header, its iovec table and its CMSG chain itself, in the caller's data
    // model.)

    // (fcntl lock commands and flock go through the normal kernel path: the
    // kernel reads the caller's `struct flock` itself and parks a blocking
    // request (runtime_core::wait_retry).)

    // (SysV msgsnd/msgrcv/msgctl/shmctl/semctl and the POSIX mqueue syscalls
    // now go through the normal kernel path. Their caller structures —
    // `msgbuf`'s native `long` prefix, the cmd-dependent `msqid_ds`/`shmid_ds`
    // buffer, semctl's `union semun` — are declared KernelDereferenced, so the
    // kernel reads and writes them itself in the caller's data model.)

    // --- pselect6: fd_sets (inout) + timeout/sigmask decoding ---
    if (syscallNr === SYS_PSELECT6) {
      this.handlePselect6(channel, origArgs, entry);
      return;
    }

    // --- select(2): same shape as pselect6 but with `struct timeval`
    // (sec, usec) and no sigmask. musl's select.c routes here on wasm64
    // because `__NR_pselect6_time64` isn't defined for that arch (unlike
    // wasm32, which aliases it to __NR_pselect6). Without this intercept,
    // sys_select returns EAGAIN when it needs host-managed waiting, and the
    // generic blocking-retry has no select-timeout awareness — every
    // `select(0,0,0,0,&tv)` (= my_sleep) becomes an infinite loop. That
    // surfaced as the wasm64 mariadbd boot hang at
    // wait_for_signal_thread_to_end's kill+my_sleep loop.
    if (syscallNr === SYS_SELECT) {
      this.handleSelect(channel, origArgs, entry);
      return;
    }

    // --- Normal syscall path ---
    // Linux requires room for one kernel-word mask and a kernel-word-aligned
    // length. The descriptor marshals only the fixed four bytes Kandelo can
    // write, so a larger valid request is not constrained by channel capacity.
    if (
      syscallNr === SYS_SCHED_GETAFFINITY
      && (
        origArgs[1] < SCHED_AFFINITY_MASK_SIZE
        || origArgs[1] % SCHED_AFFINITY_MASK_SIZE !== 0
      )
    ) {
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        undefined,
        -1,
        EINVAL,
        [],
        entry,
      );
      return;
    }

    // Process pointer args: copy data between process and kernel memory
    const pointerWidth = this.getPtrWidth(channel.pid);
    let argDescs = SYSCALL_ARGS[syscallNr];
    if (argDescs) {
      argDescs = applyNullableDereferencePairPresence(
        argDescs,
        rawArgs,
        adjustedArgs,
      );
    }
    if (syscallNr === SYS_PRCTL) {
      const option = Number(BigInt.asUintN(32, rawArgs[0]!));
      adjustedArgs[0] = option;
      if (option === PR_SET_NAME || option === PR_GET_NAME) {
        // WHY: only the two thread-name operations interpret arg2 as a
        // process pointer. Every other prctl option owns scalar semantics, so
        // a generic pointer descriptor would either read an arbitrary caller
        // address or replace the scalar with a scratch pointer.
        argDescs = [{
          argIndex: 1,
          direction: option === PR_SET_NAME ? "in" : "out",
          size: { type: "fixed", size: PRCTL_NAME_BYTES },
          required: true,
        }];
      } else {
        adjustedArgs[1] = Number(
          BigInt.asUintN(32, BigInt.asUintN(pointerWidth * 8, rawArgs[1]!)),
        );
        argDescs = [];
      }
    }
    if (syscallNr === SYS_IOCTL) {
      const request = Number(BigInt.asUintN(32, rawArgs[1]!));
      const contract = resolveIoctlContract(request);
      adjustedArgs[1] = request;
      adjustedArgs[3] = 0;

      if (!contract) {
        // WHY: an unknown ioctl must reach the device with no staged process
        // pointer. The kernel can then report EBADF/ENOTTY/ENOSYS without an
        // unrelated caller-memory read or write.
        adjustedArgs[2] = 0;
        argDescs = [];
      } else {
        const size = pointerWidth === 8
          ? contract.wasm64Size
          : contract.wasm32Size;
        if (size === null) {
          // The request is known, but its nested pointer layout cannot be
          // represented losslessly for this caller data model.
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EOVERFLOW,
            [],
            entry,
          );
          return;
        }

        switch (contract.argKind) {
          case "none":
            adjustedArgs[2] = 0;
            argDescs = [];
            break;
          case "scalar-i32": {
            const rawScalar = BigInt.asUintN(pointerWidth * 8, rawArgs[2]!);
            // WHY: ScalarI32 defines only the low 32 bits. In particular,
            // wasm64 C varargs may leave the wider transport slot's upper
            // half unspecified when musl's ioctl wrapper reads an `int`
            // argument. Those non-semantic bits must neither trigger a
            // pointer-style EOVERFLOW nor reach Rust. No caller range exists
            // for this request and no scratch bytes are staged.
            adjustedArgs[2] = Number(BigInt.asUintN(32, rawScalar));
            argDescs = [];
            break;
          }
          case "pointer":
            if (contract.direction === "none") {
              throw new Error(
                `ioctl 0x${request.toString(16)} pointer has no direction`,
              );
            }
            adjustedArgs[3] = size;
            argDescs = [{
              argIndex: 2,
              direction: contract.direction,
              size: { type: "fixed", size },
              required: true,
            }];
            break;
        }
      }
    }
    let dataOffset = 0; // Offset within scratch data area for allocations
    let schedGetaffinityOutputInvalid = false;
    const plannedChannelScratchArgs: PlannedChannelScratchArg[] = [];
    const plannedScratchWrites: PlannedScratchWrite[] = [];
    const capturedDerefU32Inputs: Array<{
      processPointer: number;
      value: number;
    } | undefined> = [];
    let plannedZeroLengthScratchArgMask = 0;

    if (argDescs) {
      this.#scratchBoundaryTestHooks?.afterProcessMemorySnapshot?.(channel);
      // A kernel-dereferenced argument is read and written by the kernel
      // itself, through the cross-memory primitives. The host stages no bytes
      // for it and plans no subregion; it publishes the caller's own address,
      // canonicalized to its full physical bits so a wasm64 pointer above
      // 4 GiB cannot alias its low word. A null pointer is passed through
      // unchanged: the correct errno is per-syscall — and, for the IPC
      // control calls, per-command — so it is the kernel's decision.
      for (const desc of argDescs) {
        if (desc.size.type !== "kernel-dereferenced") continue;
        try {
          adjustedArgs[desc.argIndex] = canonicalGuestUnsignedScalar(
            rawArgs[desc.argIndex] ?? 0n,
            pointerWidth,
            `syscall ${syscallNr} arg ${desc.argIndex} pointer`,
          );
        } catch {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EFAULT,
            [],
            entry,
          );
          return;
        }
      }
      argDescs = argDescs.filter(
        (desc) => desc.size.type !== "kernel-dereferenced",
      );

      // Capture every pointer-derived size before planning any subregion.
      // WHY: descriptor order is generated ABI data and may change. If the
      // four-byte length slot were staged first, rereading the guest later to
      // size its companion output would allow another thread to make Rust see
      // a larger capacity than the host-owned subregion was planned for.
      for (const desc of argDescs) {
        if (desc.size.type !== "deref") continue;
        const rawOuterPointer = rawArgs[desc.argIndex]!;
        if (rawOuterPointer === 0n) continue;
        try {
          checkedWasmPointer(
            canonicalGuestUnsignedScalar(
              rawOuterPointer,
              pointerWidth,
              `syscall ${syscallNr} arg ${desc.argIndex} pointer`,
            ),
            pointerWidth,
            `syscall ${syscallNr} arg ${desc.argIndex} pointer`,
          );
        } catch {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EFAULT,
            [],
            entry,
          );
          return;
        }
        const rawDerefPtr = rawArgs[desc.size.argIndex]!;
        if (rawDerefPtr === 0n) {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EFAULT,
            [],
            entry,
          );
          return;
        }
        let derefPtr: number;
        try {
          derefPtr = checkedProcessMemoryViewRange(
            processMem,
            rawDerefPtr,
            4,
            pointerWidth,
            `syscall ${syscallNr} length pointer`,
          ).pointer;
        } catch {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EFAULT,
            [],
            entry,
          );
          return;
        }
        const existing = capturedDerefU32Inputs[desc.size.argIndex];
        if (existing !== undefined) {
          if (existing.processPointer !== derefPtr) {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EINVAL,
              [],
              entry,
            );
            return;
          }
          continue;
        }
        let value: number;
        try {
          value = processMem.dataView(derefPtr, 4).getUint32(0, true);
        } catch {
          this.completeChannel(channel, syscallNr, origArgs, undefined, -1, EFAULT, [], entry);
          return;
        }
        capturedDerefU32Inputs[desc.size.argIndex] = { processPointer: derefPtr, value };
      }

      // Resolve every Deref capacity before descriptor-order-dependent
      // planning. The paired socklen_t record may appear before or after its
      // output descriptor in generated metadata, but both must observe the
      // same captured, supported capacity.
      for (const desc of argDescs) {
        if (
          desc.size.type !== "deref"
          || rawArgs[desc.argIndex] === 0n
        ) continue;
        const captured = capturedDerefU32Inputs[desc.size.argIndex];
        const supportedMaximum = dereferencedChannelOutputMaximum(
          syscallNr,
          desc.argIndex,
        );
        if (captured === undefined || supportedMaximum === undefined) {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EINVAL,
            [],
            entry,
          );
          return;
        }
        // WHY: socklen_t is a capacity, not a demand to reserve every caller
        // byte. The complete supported result cannot exceed this maximum.
        captured.value = Math.min(captured.value, supportedMaximum);
      }

      for (const desc of argDescs) {
        let argumentSizedBytes: number | undefined;
        if (desc.size.type === "arg") {
          const normalizedCount = adjustedArgs[desc.size.argIndex]!;
          const rawCount = typeof normalizedCount === "bigint"
            ? normalizedCount
            : BigInt(normalizedCount);
          if (
            rawCount < 0n
            || rawCount > BigInt(Number.MAX_SAFE_INTEGER)
          ) {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EINVAL,
              [],
              entry,
            );
            return;
          }
          const multiplier = desc.size.multiplier ?? 1;
          const add = desc.size.add ?? 0;
          argumentSizedBytes = Number(rawCount) * multiplier + add;
          if (
            !Number.isSafeInteger(argumentSizedBytes)
            || argumentSizedBytes < 0
          ) {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EINVAL,
              [],
              entry,
            );
            return;
          }
          if (argumentSizedBytes === 0) {
            // WHY: a zero-length buffer lends no caller bytes, so its raw
            // wasm64 pointer bits are intentionally ignored. Resolve it to a
            // checked non-null kernel-scratch address under the final lease:
            // Rust slices require non-null pointers even at length zero.
            adjustedArgs[desc.argIndex] = 0;
            plannedZeroLengthScratchArgMask |= 1 << desc.argIndex;
            if (
              (
                desc.direction === "in"
                && isInputChannelByteCountResult(
                  syscallNr,
                  desc.argIndex,
                )
              )
              || (
                desc.direction === "out"
              )
            ) {
              // WHY: zero caller capacity does not erase a byte-count
              // producer contract, including one whose byte count comes from
              // another staged output record (for example readdir d_namlen).
              // Retain the empty owned region in the plan so a kernel that
              // claims a positive transfer is rejected unless the syscall
              // explicitly permits a complete truncated datagram length.
              plannedChannelScratchArgs.push({
                desc,
                processPointer: 0,
                scratchOffset: CH_DATA + dataOffset,
                size: 0,
                inputBytes: null,
              });
            }
            continue;
          }
        }
        const rawPtr = rawArgs[desc.argIndex]!;
        const deferSchedGetaffinityOutputError =
          syscallNr === SYS_SCHED_GETAFFINITY
          && desc.argIndex === 2
          && desc.direction === "out";
        let ptr: number;
        try {
          ptr = checkedWasmPointer(
            canonicalGuestUnsignedScalar(
              rawPtr,
              pointerWidth,
              `syscall ${syscallNr} arg ${desc.argIndex} pointer`,
            ),
            pointerWidth,
            `syscall ${syscallNr} arg ${desc.argIndex} pointer`,
          );
        } catch {
          if (deferSchedGetaffinityOutputError) {
            // WHY: Linux resolves the selected task before copying the mask.
            // Keep a lossy/invalid guest pointer out of kernel memory, but
            // still dispatch through safe scratch so ESRCH can take precedence
            // over the eventual EFAULT.
            schedGetaffinityOutputInvalid = true;
            ptr = 0;
          } else {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EFAULT,
              [],
              entry,
            );
            return;
          }
        }
        if (rawPtr === 0n && !deferSchedGetaffinityOutputError) {
          if (desc.required === true || desc.nullable !== true) {
            // WHY: every descriptor with a positive extent needs an owned
            // channel subregion. Null is valid only when the shared contract
            // says so explicitly; absence of `required` must not silently
            // turn fixed outputs such as pipefd[2] into nullable pointers.
            // Arg-sized zero-length buffers were canonicalized above.
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EFAULT,
              [],
              entry,
            );
            return;
          }
          continue;
        }

        // Compute size of data to copy
        let size: number;
        if (desc.size.type === "cstring") {
          const result = cstringCopySize(
            processMem,
            ptr,
            desc.size.maxBytes,
            desc.size.tooLongErrno,
          );
          if ("errno" in result) {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              result.errno,
              [],
              entry,
            );
            return;
          }
          size = result.size;
        } else if (desc.size.type === "arg") {
          size = argumentSizedBytes!;
        } else if (desc.size.type === "deref") {
          // Dereference: arg is a pointer to a u32 value (e.g. socklen_t*)
          const rawDerefPtr = rawArgs[desc.size.argIndex]!;
          if (rawDerefPtr === 0n) {
            // WHY: the outer pointer is non-null here, so its separate length
            // pointer is the only source of the destination capacity. Without
            // it no owned channel subregion can be planned; forwarding the
            // caller pointer would cross address spaces before Rust rejects
            // the malformed pair.
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EFAULT,
              [],
              entry,
            );
            return;
          }
          let derefPtr: number;
          try {
            derefPtr = checkedProcessMemoryViewRange(
              processMem,
              rawDerefPtr,
              4,
              pointerWidth,
              `syscall ${syscallNr} length pointer`,
            ).pointer;
          } catch {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EFAULT,
              [],
              entry,
            );
            return;
          }
          const captured = capturedDerefU32Inputs[desc.size.argIndex];
          if (
            captured === undefined
            || captured.processPointer !== derefPtr
          ) {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EINVAL,
              [],
              entry,
            );
            return;
          }
          size = captured.value;
        } else if (desc.size.type === "fixed") {
          size = desc.size.size;
        } else if (desc.size.type === "process-layout") {
          size = pointerWidth === 8
            ? desc.size.wasm64Size
            : desc.size.wasm32Size;
        } else {
          // Every kernel-dereferenced descriptor was filtered out above: the
          // host stages no bytes for one, so it has no size to compute here.
          throw new KernelScratchError(
            `syscall ${syscallNr} arg ${desc.argIndex} has no host-computed size`,
            EIO,
          );
        }

        if (!Number.isSafeInteger(size) || size < 0) {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            EINVAL,
            [],
            entry,
          );
          return;
        }
        if (size === 0) {
          // Never leak a process-space pointer into the kernel address space,
          // even when the associated count is zero. The final lease supplies
          // a non-null allocator-owned empty address for Rust slice validity.
          adjustedArgs[desc.argIndex] = 0;
          plannedZeroLengthScratchArgMask |= 1 << desc.argIndex;
          if (
            desc.size.type === "deref"
            && (desc.direction === "out" || desc.direction === "inout")
          ) {
            // WHY: zero caller capacity still leaves a value-result producer
            // contract: the paired socklen_t may report the complete result,
            // but never more than the generated platform maximum. Retain the
            // zero-capacity region in the plan so post-dispatch validation
            // cannot be skipped merely because there are no bytes to copy.
            plannedChannelScratchArgs.push({
              desc,
              processPointer: ptr,
              scratchOffset: CH_DATA + dataOffset,
              size: 0,
              inputBytes: null,
            });
          }
          continue;
        }

        try {
          validateCompleteChannelInputSize(
            syscallNr,
            desc.argIndex,
            size,
          );
        } catch (error) {
          this.#rejectScratchTransfer(channel, error, entry);
          return;
        }

        if (desc.size.type === "arg") {
          const multiplier = desc.size.multiplier ?? 1;
          const simpleCount = multiplier === 1 && (desc.size.add ?? 0) === 0;
          const semanticCeiling = simpleCount
            ? shortChannelArgumentSize(syscallNr, desc.argIndex)
              ?? boundedChannelArgumentSize(syscallNr, desc.argIndex)
            : undefined;
          if (semanticCeiling !== undefined && size > semanticCeiling) {
            // Only the two short-safe calls or a separately generated
            // complete-result maximum may rewrite a caller count. Every other
            // variable extent retains its exact operation semantics and uses a
            // Rust-owned large channel below.
            size = semanticCeiling;
            adjustedArgs[desc.size.argIndex] = Math.floor(size / multiplier);
          }
          // A result counted in entries (getgroups) never holds more than the
          // descriptor's maximum, so lend no more than that. The caller's
          // count is forwarded unchanged: Rust derives the same extent from
          // the shared descriptor and judges the count itself (a negative
          // gidsetsize is EINVAL).
          const copyOut = desc.copyOutLength;
          if (
            desc.direction === "out"
            && multiplier > 1
            && copyOut?.type === "return-value"
          ) {
            size = Math.min(size, copyOut.maxValue * copyOut.multiplier);
          }
        }

        let processRangeValid = true;
        try {
          checkedProcessMemoryViewRange(
            processMem,
            rawPtr,
            size,
            pointerWidth,
            `syscall ${syscallNr} arg ${desc.argIndex} data`,
          );
          if (channel.source instanceof GroupProcessAddressSpace) {
            if (desc.direction === "in" || desc.direction === "inout") {
              channel.source.checkAccessRange(ptr, size, "read");
            }
            if (desc.direction === "out" || desc.direction === "inout") {
              checkProcessWriteRange(channel.source, ptr, size);
            }
          }
        } catch {
          if (deferSchedGetaffinityOutputError) {
            // Linux resolves the requested task before copying its affinity
            // mask. Use safe kernel scratch now, then convert a successful
            // lookup to EFAULT below; an ESRCH result must take precedence.
            schedGetaffinityOutputInvalid = true;
            processRangeValid = false;
          } else {
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              undefined,
              -1,
              EFAULT,
              [],
              entry,
            );
            return;
          }
        }

        const scratchOffset = CH_DATA + dataOffset;
        let inputBytes: Uint8Array | null = null;
        if (
          processRangeValid
          && (desc.direction === "in" || desc.direction === "inout")
        ) {
          const captured = capturedDerefU32Inputs[desc.argIndex];
          if (captured !== undefined) {
            if (size !== 4 || captured.processPointer !== ptr) {
              this.completeChannel(
                channel,
                syscallNr,
                origArgs,
                undefined,
                -1,
                EINVAL,
                [],
                entry,
              );
              return;
            }
            inputBytes = new Uint8Array(4);
            new DataView(inputBytes.buffer).setUint32(
              0,
              captured.value,
              true,
            );
          } else {
            inputBytes = processMem.readBytes(ptr, size);
          }
        }
        const plannedArg: PlannedChannelScratchArg = {
          desc,
          processPointer: ptr,
          scratchOffset,
          size,
          inputBytes,
        };
        plannedChannelScratchArgs.push(plannedArg);
        plannedScratchWrites.push({
          argIndex: desc.argIndex,
          scratchOffset,
          size,
          inputBytes,
        });

        // Install the allocator-selected pointer only while the final
        // exclusive lease is active.
        adjustedArgs[desc.argIndex] = 0;

        dataOffset += size;
        if (!Number.isSafeInteger(dataOffset)) {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            E2BIG,
            [],
            entry,
          );
          return;
        }
        // Kernel exports may dereference i64-bearing structs and scalar output
        // slots directly. Keep every following allocation eight-byte aligned;
        // CH_DATA itself is eight-byte aligned.
        try {
          dataOffset = checkedAlignUp(
            dataOffset,
            8,
            `syscall ${syscallNr} scratch footprint`,
          );
        } catch (error) {
          this.#rejectScratchTransfer(channel, error, entry);
          return;
        }
      }
      if (syscallNr === ABI_SYSCALLS.SetEnv) {
        const name = plannedChannelScratchArgs.find(
          (planned) => planned.desc.argIndex === 0,
        );
        const value = plannedChannelScratchArgs.find(
          (planned) => planned.desc.argIndex === 1,
        );
        const encodedEntryBytes = name && value
          ? name.size + value.size - 1
          : Number.NaN;
        if (
          !Number.isSafeInteger(encodedEntryBytes)
          || encodedEntryBytes > PROCESS_METADATA_ENTRY_MAX_BYTES
        ) {
          this.completeChannel(
            channel,
            syscallNr,
            origArgs,
            undefined,
            -1,
            E2BIG,
            [],
            entry,
          );
          return;
        }
      }
      // WHY: guest inputs are detached into host-owned bytes during planning.
      // File-backed mmap preparation and other callbacks below may re-enter
      // host code, so no bytes enter shared kernel scratch until the one lease
      // that also writes the header and invokes kernel_handle_channel.
    }

    let readinessTimeoutMs: number | undefined =
      syscallNr === SYS_POLL ? origArgs[2] : undefined;

    // ppoll: convert timespec pointer and sigset pointer to scalar values.
    // musl sends: (fds, nfds, timespec_ptr, sigset_ptr, sigset_size)
    // kernel expects: (fds, nfds, timeout_ms, has_mask, mask_lo, mask_hi)
    if (syscallNr === SYS_PPOLL) {
      try {
        const rawTimespecPointer = rawArgs[2];
        if (rawTimespecPointer !== 0n) {
          // time64: timespec is {int64 sec, int64 nsec} = 16 bytes.
          // WHY: ppoll's scalar conversion is outside SYSCALL_ARGS, so prove
          // this caller-owned source independently before staging its values.
          const range = checkedProcessMemoryViewRange(
            processMem,
            rawTimespecPointer,
            16,
            pointerWidth,
            "ppoll timeout",
          );
          const pv = processMem.dataView(range.pointer, range.length);
          const sec = Number(pv.getBigInt64(0, true));
          const nsec = Number(pv.getBigInt64(8, true));
          // POSIX/Linux: a negative tv_sec or a tv_nsec outside
          // [0, 1e9) is EINVAL, not a (possibly enormous) timeout.
          if (sec < 0 || nsec < 0 || nsec >= 1_000_000_000) {
            throw new KernelScratchError("ppoll timeout is not a valid timespec", EINVAL);
          }
          const timeoutMs = sec * 1000 + Math.floor(nsec / 1_000_000);
          readinessTimeoutMs = timeoutMs;
          adjustedArgs[2] = timeoutMs;
        } else {
          readinessTimeoutMs = -1;
          adjustedArgs[2] = -1; // infinite timeout
        }
        const rawMaskPointer = rawArgs[3];
        if (rawMaskPointer !== 0n) {
          const rawSigsetSize = BigInt.asUintN(64, rawArgs[4] ?? 0n);
          if (rawSigsetSize !== BigInt(SIGNAL_MASK_BYTES)) {
            throw new KernelScratchError(
              `ppoll sigset size must be ${SIGNAL_MASK_BYTES}`,
              EINVAL,
            );
          }
          const range = checkedProcessMemoryViewRange(
            processMem,
            rawMaskPointer,
            SIGNAL_MASK_BYTES,
            pointerWidth,
            "ppoll signal mask",
          );
          const pv = processMem.dataView(range.pointer, range.length);
          adjustedArgs[3] = 1; // has_mask = true
          adjustedArgs[4] = pv.getUint32(0, true); // mask_lo
          adjustedArgs[5] = pv.getUint32(4, true); // mask_hi
        } else {
          adjustedArgs[3] = 0; // has_mask = false
          adjustedArgs[4] = 0;
          adjustedArgs[5] = 0;
        }
      } catch (error) {
        this.#rejectScratchTransfer(channel, error, entry);
        return;
      }
    }

    if (
      channel.readinessFinalCheck === true
      && (syscallNr === SYS_POLL || syscallNr === SYS_PPOLL)
    ) {
      // The Rust poll/ppoll path sees timeout=0 and returns a real readiness
      // result. For ppoll, that non-EAGAIN result also restores the saved mask.
      adjustedArgs[2] = 0;
      channel.readinessFinalCheck = false;
    }

    try {
      // The fixed channel remains the cheap path. Only a complete aligned
      // footprint beyond it reserves the Rust-owned token channel.
      let plannedChannelCapacity: number;
      try {
        plannedChannelCapacity = checkedAlignUp(
          CH_DATA + dataOffset,
          8,
          `syscall ${syscallNr} total channel capacity`,
        );
      } catch (error) {
        this.#rejectScratchTransfer(channel, error, entry);
        return;
      }
      plannedChannelCapacity = Math.max(
        CH_TOTAL_SIZE,
        plannedChannelCapacity,
      );
      if (plannedChannelCapacity > MAX_TRANSFER_ALLOCATION_BYTES) {
        this.completeChannel(
          channel,
          syscallNr,
          origArgs,
          undefined,
          -1,
          E2BIG,
          [],
          entry,
        );
        return;
      }
      let retryForbiddenByCallFlags = false;
      try {
        retryForbiddenByCallFlags = plannedRequestForbidsEagainRetry(
          syscallNr,
          adjustedArgs,
          plannedScratchWrites,
        )
          || syscallHasMsgDontwait(syscallNr, origArgs)
          // WHY origArgs and not adjustedArgs: `origArgs` is the guest's own
          // argument view, captured before the descriptor path rewrites
          // pointer slots to stage scratch. preadv2/pwritev2's `flags` lives
          // in the sixth slot, which the host no longer overwrites at all --
          // the caller's pointer width is registered per process -- so both
          // views agree on it today. This reads the guest's view regardless,
          // because that is the one that is defined to carry `flags`.
          || vectorRequestForbidsEagainRetry(syscallNr, origArgs);
      } catch (error) {
        this.#rejectScratchTransfer(channel, error, entry);
        return;
      }
      // sysinfo returns the host's memory and load as of now, not as of boot.
      if (syscallNr === ABI_SYSCALLS.Sysinfo) {
        this.#reportMachineUsage(this.#kernelInstanceForEntry(entry));
      }
      this.currentHandlePid = channel.pid;
      // DIAGNOSTIC: globalThis.__sysprof aggregates per-(pid,syscall_nr)
      // timing across kernel_handle_channel calls so we can dump a profile
      // afterward (via globalThis.__sysprofDump()). Off by default — flip on
      // from the demo page right before the slow operation, off after.
      // Also tracks wall-clock gap since *this* pid's previous syscall — that
      // gap is the time the pid spent in user wasm code, the actual perf
      // bottleneck when kernel-side handling itself is fast.
      const sysprof = (globalThis as { __sysprof?: boolean }).__sysprof;
      const sysprofStart = sysprof ? performance.now() : 0;
      if (sysprof) {
        type GapRow = { count: number; gapTotalMs: number; gapMaxMs: number };
        const g = globalThis as {
          __sysprofGap?: Map<number, GapRow>;
          __sysprofLastSeen?: Map<number, number>;
        };
        if (!g.__sysprofGap) g.__sysprofGap = new Map();
        if (!g.__sysprofLastSeen) g.__sysprofLastSeen = new Map();
        const last = g.__sysprofLastSeen.get(channel.pid);
        if (last !== undefined) {
          const gap = sysprofStart - last;
          let row = g.__sysprofGap.get(channel.pid);
          if (!row) {
            row = { count: 0, gapTotalMs: 0, gapMaxMs: 0 };
            g.__sysprofGap.set(channel.pid, row);
          }
          row.count++;
          row.gapTotalMs += gap;
          if (gap > row.gapMaxMs) row.gapMaxMs = gap;
        }
        g.__sysprofLastSeen.set(channel.pid, sysprofStart);
      }
      const plannedDispatch: PlannedBlockingChannelDispatch = {
        syscallNr,
        adjustedArgs: adjustedArgs.slice(),
        plannedZeroLengthScratchArgMask,
        plannedScratchWrites: plannedScratchWrites.slice(),
        plannedChannelScratchArgs: plannedChannelScratchArgs.slice(),
        plannedChannelCapacity,
        schedGetaffinityOutputInvalid,
        retryForbiddenByCallFlags,
        readinessTimeoutMs,
      };
      if (channel.source instanceof GroupProcessAddressSpace && isOwnedResourceDispatch(plannedDispatch)) {
        const action = ownedResourceInput(plannedDispatch).getUint32(4, true);
        if (action === OWNED_RESOURCE_MMAP || action === OWNED_RESOURCE_MMAP_EXACT || action === OWNED_RESOURCE_UNMAP_EXACT) {
          this.#beginGroupMapping(channel, syscallNr, adjustedArgs, entry, plannedDispatch);
          return;
        }
      }
      let kernelResult: PlannedChannelDispatchResult;
      try {
        const executed = this.activeChannelRequests.get(channel)?.executed;
        kernelResult = executed === undefined
          ? this.#executePlannedBlockingChannelDispatch(channel, plannedDispatch, entry)
          : {
            retVal: Number(executed.value),
            publicationRetVal: Number(executed.value),
            rawRetVal: executed.value,
            errVal: executed.errno,
            outputWrites: [],
          };
      } catch (err) {
        this.#rethrowKernelEntryFatal(err);
        if (
          this.#kernelFatalError !== null
          ||
          err instanceof KernelTransferExecuteTrapError
          || err instanceof KernelTaskBindingError
          || err instanceof KernelReentrantEntryError
        ) {
          throw err;
        }
        // If the kernel throws (e.g., invalid memory access), complete the
        // channel with -EIO to unblock the process rather than deadlocking.
        const recentSyscalls = this.#syscallHistoryWithinKernelEntry(channel.pid, entry);
        const throwEntry = logEntry || recentSyscalls.split("\n").at(-1)?.trim() || `syscall ${syscallNr}`;
        console.error(throwEntry + " = KERNEL THROW");
        if (recentSyscalls) {
          console.error(
            `[handleSyscall] recent syscalls for pid=${channel.pid}:\n${recentSyscalls}`,
          );
        }
        console.error(
          `[handleSyscall] kernel threw for pid=${channel.pid} syscall=${syscallNr} args=[${diagnosticArgs}]:`,
          err,
        );
        if (
          !this.#cancelHostOwnedKernelWait(channel, syscallNr, entry)
        ) {
          this.#failBlockingRetryProtocol(
            `kernel wait cleanup failed after syscall ${syscallNr} dispatch error`,
            err,
          );
        }
        this.completeChannelRawAndRelisten(channel, -5, 5, entry); // -EIO
        return;
      } finally {
        this.currentHandlePid = 0;
        if (sysprof) {
          const elapsed = performance.now() - sysprofStart;
          type ProfRow = { count: number; totalMs: number; maxMs: number };
          const g = globalThis as { __sysprofTable?: Map<string, ProfRow> };
          if (!g.__sysprofTable) g.__sysprofTable = new Map();
          const key = `${channel.pid}:${syscallNr}`;
          let row = g.__sysprofTable.get(key);
          if (!row) {
            row = { count: 0, totalMs: 0, maxMs: 0 };
            g.__sysprofTable.set(key, row);
          }
          row.count++;
          row.totalMs += elapsed;
          if (elapsed > row.maxMs) row.maxMs = elapsed;
          if (elapsed > 50) {
            console.warn(
              `[sysprof] slow pid=${channel.pid} nr=${syscallNr} ${elapsed.toFixed(1)}ms args=[${diagnosticArgs.join(",")}]`,
            );
          }
        }
      }

      // Stop signal death before any host postprocessing can re-enter the kernel
      // or mutate state for an execution that must never resume.
      if (this.#getProcessExitSignal(channel.pid, entry) > 0) {
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        return;
      }

      // The kernel result and every descriptor output are host-owned now.
      // Postprocessing below may run nested synthetic syscalls or wake another
      // channel, so it must never retain or reread the shared allocation.
      let { retVal, publicationRetVal, errVal } = kernelResult;
      if (syscallNr === SYS_READV && errVal === (ENTROPY_READ_PENDING >>> 0)) {
        this.#queueEntropyRead(channel, kernelResult.rawRetVal, entry);
        return;
      }
      if (errVal === KERNEL_WAIT_PARKED_ERRNO) {
        // The kernel parked this request and will decide its result. Record
        // only the park generation a completion must match. A pthread_cancel
        // that arrived before the park is consumed by the kernel's exact-task
        // cleanup, which ends the park with EINTR; the settle below publishes
        // that, or a signal that was already pending for this thread.
        if (logging) console.error(logEntry + " = (parked in kernel)");
        channel.kernelWaitGeneration = Number(kernelResult.rawRetVal);
        this.#observeSyscallBlocked(channel, syscallNr, origArgs[0], 'kernel', entry);
        const identity = this.#cancellationPointIdentity(channel);
        if (
          identity.cancellationPoint
          && identity.cancellationWakeAllowed
          && this.pendingCancels.has(channel)
          && !this.#cancelLiveTaskKernelWait(channel, entry)
        ) {
          this.#failBlockingRetryProtocol(
            "cancellation of a kernel-parked wait failed",
          );
        }
        // Collect only when the kernel says a park is already decided (-2;
        // also without the export). Otherwise just keep the deadline timer.
        const followup = (this.#kernelInstanceForEntry(entry).exports
          .kernel_wait_park_followup as (() => bigint) | undefined)?.() ?? -2n;
        if (followup === -2n) this.#settleKernelWaitsWithinKernelEntry(entry);
        else this.#armKernelWaitTimer(followup);
        return;
      }
      // --- POSIX mqueue notification ---
      // After mq_timedsend, the kernel may have a pending notification (signal
      // to deliver when a message arrives on a previously empty queue).
      const routedMqNotification =
        syscallNr === SYS_MQ_TIMEDSEND && retVal === 0;
      if (routedMqNotification) {
        this.drainMqueueNotification(entry);
        if (this.#finishSignalTermination(channel, entry)) return;
      }

      // --- Signal delivery ---
      // After each syscall, check if the kernel has a pending Handler signal.
      // If so, dequeue it and write delivery info to the process channel.
      // The glue code (channel_syscall.c) will invoke the handler after waking.
      // Dequeue carries the exact kernel-owned TID explicitly, so notification
      // routing cannot leak one channel's ambient task context into another.
      const isPendingInetConnect = this.#isPendingInetConnect(
        syscallNr,
        retVal,
        errVal,
        plannedDispatch,
      );
      // futex's EAGAIN is a final answer ("the word changed"), not a request
      // to block: the kernel owns the futex wait and parks it itself. The
      // same holds for rt_sigtimedwait, whose EAGAIN is POSIX's "timed out"
      // (or a zero-timeout poll that found nothing), and for advisory locks,
      // whose EAGAIN is a non-blocking caller's answer (LOCK_NB, F_SETLK):
      // the kernel parks a blocking lock request itself.
      const isRetryResult =
        retVal === -1
        && !kernelRetryResultIsFinal(syscallNr)
        && kernelResult.eagainFinal !== true
        && (
          errVal === EAGAIN
          || errVal === EINPROGRESS
          || errVal === EALREADY
        );
      const retryDisposition =
        isRetryResult
        && (
          syscallNr !== SYS_CONNECT
          || errVal === EAGAIN
          || isPendingInetConnect
        )
          ? this.#captureBlockingRetryDisposition(
              channel,
              syscallNr,
              origArgs,
              entry,
              plannedDispatch.retryForbiddenByCallFlags,
              errVal === EAGAIN && this.#takeRootfsCompactionRequest(entry),
            )
          : undefined;
      const deliveredSignal = this.#dequeueSignalForDelivery(
        channel,
        entry,
        (retryDisposition?.applicableSocketTimeoutMs ?? 0) > 0
          || (retVal > 0 && syscallNr === SYS_READV)
          || (errVal === EINTR_ERRNO && DIRECT_READINESS_ADDRESS_SLOTS[syscallNr] !== undefined),
      );
      if (
        routedMqNotification
        && this.#finishSignalTermination(channel, entry)
      ) return;

      // --- Blocking syscall handling ---
      // Host-delegated AF_INET connect has its own public pending errnos. Keep
      // EINPROGRESS/EALREADY visible to non-blocking callers, while blocking
      // callers remain parked in the same host-owned retry loop as EAGAIN.
      // The sockaddr-family guard deliberately excludes AF_UNIX from this
      // transport-specific retry rule.
      if (
        this.handlePendingInetConnect(
          channel,
          syscallNr,
          origArgs,
          retVal,
          errVal,
          argDescs,
          plannedDispatch,
          entry,
          undefined,
          deliveredSignal,
          retryDisposition,
        )
      ) {
        return;
      }

      // 1. EAGAIN: kernel returned EAGAIN for a blocking syscall.
      //    Schedule async retry — the process stays blocked on Atomics.wait.
      if (isRetryResult && errVal === EAGAIN) {
        if (logging) {
          console.error(logEntry + " = -1 (EAGAIN, will retry)");
        }
        if (
          GENERIC_BLOCKING_SNAPSHOT_SYSCALLS.has(syscallNr)
          || isOwnedResourceDispatch(plannedDispatch)
        ) {
          if (!retryDisposition) {
            this.#failBlockingRetryProtocol(
              `syscall ${syscallNr} EAGAIN has no frozen blocking disposition`,
            );
          }
          if (
            !this.#rememberBlockingRetrySnapshot(
              channel,
              {
                ...retryDisposition,
                kind: "generic-channel",
                syscallNr,
                origArgs: origArgs.slice(),
                argDescs,
                dispatch: plannedDispatch,
                retryToken: 0n,
              },
              entry,
            )
          ) return;
          if (retryDisposition.retryForbiddenByCallFlags && !retryDisposition.persistenceBackpressure) {
            // The first pass created a stable Rust pin before returning
            // EAGAIN. Complete through the normal boundary so that exact pin
            // is released even though the request's immutable flags forbid
            // parking a retry.
            this.completeChannel(
              channel,
              syscallNr,
              origArgs,
              argDescs,
              -1,
              EAGAIN,
              kernelResult.outputWrites,
              entry,
            );
            return;
          }
        }
        this.handleBlockingRetry(
          channel,
          syscallNr,
          origArgs,
          kernelResult.outputWrites,
          entry,
          false,
          deliveredSignal,
          undefined,
          retryDisposition?.persistenceBackpressure === true,
        );
        return;
      }

      // --- Signal generation: wake blocked peers + reap terminating actions ---
      // kill(), tkill()/pthread_kill(), and rt_sigqueueinfo() can all target a
      // thread parked in a host-owned blocking operation. They can also apply
      // process-wide stop/continue/terminate actions synchronously.
      //
      // Blocked syscalls of the target that this host retries (pipe, poll,
      // select) have to look again (scheduleWakeBlockedRetries).
      if (
        errVal === 0 &&
        (syscallNr === SYS_KILL ||
          syscallNr === SYS_TKILL ||
          syscallNr === SYS_RT_SIGQUEUEINFO)
      ) {
        // Apply STOPPED/CONTINUED transitions before waking a target's deferred
        // syscall. `kill` has no descriptor output, so this scratch reuse is safe.
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        this.scheduleWakeBlockedRetries(entry);
        // Kernel-parked waits (wait4/waitid, sigtimedwait, sigsuspend,
        // futex, sleeps) are decided by the kernel's own signal settle, which
        // the drain above already ran.
      }

      // --- Normal completion ---
      if (logging) {
        console.error(
          logEntry
            + this.formatSyscallReturn(
              syscallNr,
              publicationRetVal,
              errVal,
            ),
        );
      }
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        argDescs,
        publicationRetVal,
        errVal,
        kernelResult.outputWrites,
        entry,
      );
    } catch (err) {
      this.#rethrowKernelEntryFatal(err);
      throw err;
    }
  }

  #captureChannelRecord(channel: ChannelInfo, processMem: CapturedProcessRead): Uint8Array {
    const recordStart = channel.channelOffset + CH_DATA;
    // Read the header once and use its detached length to bound the copy.
    // Preserve that header even if the guest changes the region during the
    // copy; the kernel validates the captured record.
    const recordHeader = processMem.readBytes(recordStart, RECORD_HEADER_BYTES);
    const declaredLength = new DataView(
      recordHeader.buffer,
      recordHeader.byteOffset,
      RECORD_HEADER_BYTES,
    ).getUint32(RECORD_LEN_OFFSET, true);
    const recordLength = Math.min(
      Math.max(declaredLength, RECORD_HEADER_BYTES),
      RECORD_INLINE_BUDGET,
    );
    const record = processMem.readBytes(recordStart, recordLength);
    record.set(recordHeader, 0);
    return record;
  }

  /**
   * Phase 2 opaque-record blind transport (Option A).
   *
   * The guest self-marshalled this non-RAW syscall's pointer arguments into a
   * `channel_record` at CH_DATA and set REQUEST_FLAG_OPAQUE_RECORD. The host
   * does not inspect the record: it blind-copies the data region into the
   * kernel lease, calls kernel_handle_channel_record (which decodes,
   * validates, dispatches, and writes OUT/InOut results back into the record
   * at the span offsets, or answers EINVAL for a missing, malformed, or
   * contradictory record), copies the data region back to process memory,
   * then delivers any pending signal and completes the channel.
   *
   * There are NO plannedScratchWrites and NO plannedChannelScratchArgs: the
   * record carries every pointer span, so the host performs zero per-syscall
   * marshalling. Namespace mutations can wait for journal compaction and
   * then replay the exact record. The other record-eligible calls complete
   * after signal delivery.
   */
  #handleRecordSyscall(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    recordIn: Uint8Array,
    logEntry: string,
    entry: KernelWorkerEntryContext,
  ): void {
    const recordLength = recordIn.byteLength;
    let rawRetVal = -1n;
    let errVal = EIO;
    let recordOut: Uint8Array | null = null;
    // Grouped channels publish signals and results through their Rust-owned
    // completion protocol. The combined export prepares ordinary memory.
    const combined = !(channel.source instanceof GroupProcessAddressSpace)
      && typeof this.#kernelInstanceForEntry(entry).exports.kernel_handle_channel_record_complete === "function";
    const deliver = combined && ((this.activeChannelRequests.get(channel)?.requestFlags
      ?? new DataView(channel.memory.buffer, channel.channelOffset).getUint32(CH_REQUEST_FLAGS, true))
      & CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY) === 0;
    const tid = combined ? this.guestTidForChannel(channel) : 0;
    let completion = 0;
    let signalBytes: Uint8Array | undefined;
    if (!combined) this.#bindKernelTidForChannel(channel, entry);
    this.currentHandlePid = channel.pid;
    try {
      recordOut = this.#requireMainScratchRegion().withLease((lease) => {
        // Stamp the syscall number for the kernel header (the kernel checks
        // the record names the same syscall) and blind-copy the record data
        // region into the lease. No arg words or scratch pointers are staged:
        // the record is authoritative for both scalars and pointer spans.
        lease.dataView(0, CH_DATA).setUint32(CH_SYSCALL, syscallNr, true);
        lease.copyFrom(recordIn, CH_DATA, 0, recordLength);
        // WHY a separate export: the transport choice travels as the entry
        // point, so the kernel decodes a record only for a request whose
        // guest set REQUEST_FLAG_OPAQUE_RECORD, and kernel_handle_channel
        // never mistakes staged or stale data-region bytes for a record. A
        // missing, malformed, or contradictory record comes back as EINVAL in
        // the channel header like any other syscall result.
        if (combined) {
          completion = this.#invokeEntryScratchExport(
            entry,
            lease,
            "kernel_handle_channel_record_complete",
            [lease.exportPointer(0, CH_TOTAL_SIZE), CH_TOTAL_SIZE, channel.pid, tid, Number(deliver)],
          ) as number;
          if (completion < 0 || completion >= RECORD_COMPLETION_EXIT) return null;
          if (completion > 0) {
            signalBytes = lease.copyOut(CH_SIG_BASE, KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES);
          }
        } else {
          this.#invokeEntryScratchExport(
            entry,
            lease,
            "kernel_handle_channel_record",
            [lease.exportPointer(0, CH_TOTAL_SIZE), CH_TOTAL_SIZE, channel.pid],
          );
        }
        const view = lease.dataView(0, CH_DATA);
        rawRetVal = view.getBigInt64(CH_RETURN, true);
        errVal = view.getUint32(CH_ERRNO, true);
        // The kernel wrote OUT/InOut results back into the record at their
        // span offsets, all inside the record; copy the record back so the
        // guest's __unmarshal_channel_record can deliver them to caller
        // pointers. Stopping at the record also leaves the guest's signal
        // area at the end of the data region to #dequeueSignalForDelivery.
        return lease.copyOut(CH_DATA, recordLength);
      });
    } catch (err) {
      this.#rethrowKernelEntryFatal(err);
      if (
        this.#kernelFatalError !== null
        || err instanceof KernelTransferExecuteTrapError
        || err instanceof KernelTaskBindingError
        || err instanceof KernelReentrantEntryError
      ) {
        throw err;
      }
      const recent = this.#syscallHistoryWithinKernelEntry(channel.pid, entry);
      console.error(
        (logEntry || `syscall ${syscallNr}`)
          + " = KERNEL THROW (record path)",
      );
      if (recent) {
        console.error(
          `[handleRecordSyscall] recent syscalls for pid=${channel.pid}:\n${recent}`,
        );
      }
      console.error(
        `[handleRecordSyscall] kernel threw for pid=${channel.pid} `
          + `syscall=${syscallNr}:`,
        err,
      );
      this.completeChannelRawAndRelisten(channel, -5, 5, entry); // -EIO
      return;
    } finally {
      this.currentHandlePid = 0;
    }

    // A terminating signal action may have marked the process dead inside the
    // kernel call; do not post-process an execution that must not resume.
    if (combined && completion < 0) {
      throw new KernelTaskBindingError(channel.pid, tid, -completion);
    }
    // The combined export encodes termination with the signal number.
    if (combined ? completion > RECORD_COMPLETION_EXIT : this.#getProcessExitSignal(channel.pid, entry) > 0) {
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return;
    }

    const compactionRequested = errVal === EAGAIN
      && RECORD_COMPACTION_SYSCALLS.has(syscallNr)
      && this.#takeRootfsCompactionRequest(entry);
    // The combined export has already dequeued the caught signal.
    const deliveredSignal = combined ? completion : this.#dequeueSignalForDelivery(channel, entry);
    if (compactionRequested) {
      if (deliveredSignal > 0) {
        errVal = EINTR_ERRNO;
      } else {
        const cancellation = this.#cancellationPointIdentity(channel);
        if (!this.interruptPendingCancellationBeforeRegistration(channel, syscallNr, cancellation, entry)) {
          this.blockingRetrySnapshots.set(channel, {
            ...cancellation,
            kind: "record-compaction",
            syscallNr,
            origArgs,
            record: recordIn,
            retryToken: 0n,
          });
          this.#waitForRootfsCompaction(channel, syscallNr, origArgs, entry);
        }
        return;
      }
    }

    if (recordOut !== null) {
      writeProcessBytes(channel.source, channel.channelOffset + CH_DATA, recordOut);
    }

    const { publicationRetVal, errVal: normErr } =
      this.normalizeKernelSyscallResult(channel, syscallNr, rawRetVal, errVal);

    if (deliver) {
      const signalArea = new Uint8Array(
        channel.memory.buffer, channel.channelOffset + CH_SIG_BASE, CH_SIG_AREA_SIZE,
      );
      if (signalBytes) signalArea.set(signalBytes);
      else signalArea.fill(0);
    }

    if (logEntry) {
      console.error(
        logEntry
          + this.formatSyscallReturn(syscallNr, publicationRetVal, normErr),
      );
    }
    const token = deliver && completion === 0 && rawRetVal === 0n && normErr === 0
      && (syscallNr === ABI_SYSCALLS.Stat || syscallNr === ABI_SYSCALLS.Lstat || syscallNr === ABI_SYSCALLS.Fstatat)
      ? this.#statLeaseTokenFor(channel.pid, channel.memory)
      : undefined;
    this.completeChannel(
      channel,
      syscallNr,
      origArgs,
      undefined,
      publicationRetVal,
      normErr,
      [],
      entry,
      token === undefined ? undefined : { token, tid },
    );
  }

  /**
   * Dequeue one pending Handler signal from the kernel and write delivery
   * info to the process channel. The glue code (channel_syscall.c) reads
   * this after the syscall returns and invokes the handler. Returns the
   * handler signal number, or zero when no caught handler was dequeued.
   */
  #dequeueSignalForDelivery(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
    suppressRestart = false,
  ): number {
    if (channel.source instanceof GroupProcessAddressSpace) {
      if (!entry) throw new MemoryGroupProtocolFault('Grouped signal preparation requires a live kernel entry');
      const binding = this.#groupChannelBinding(channel);
      if (binding.token === undefined) throw new MemoryGroupProtocolFault('Grouped signal preparation has no captured call');
      const reply = binding.store.completion(binding.receipt, MEMORY_GROUP_PROTOCOL.completion.commands.signal, entry,
        { token: binding.token, argument: suppressRestart ? 1 : 0 });
      if (reply.effect === MEMORY_GROUP_PROTOCOL.completion.effects.fatal) {
        throw new MemoryGroupProtocolFault('Kernel quarantined grouped signal preparation');
      }
      return Number(reply.value);
    }
    const requestFlags = this.activeChannelRequests.get(channel)?.requestFlags
      ?? processDataView(channel.source, channel.channelOffset).getUint32(CH_REQUEST_FLAGS, true);
    if (
      (requestFlags & CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY) !== 0
    ) {
      // WHY: process-worker JavaScript consumes this completion outside
      // libc's post-syscall signal trampoline. Dequeuing here would consume
      // the kernel signal and block it for a handler that this completion can
      // never invoke. Leave it pending for the explicit guest checkpoint after
      // the owning fork, clone, or staged-loader transition.
      return 0;
    }
    const instance = this.#kernelInstanceForEntry(entry);
    const exports = instance.exports;
    if (!hasValidatedKernelEntryExport(instance, "kernel_dequeue_signal")) return 0;

    const tid = this.guestTidForChannel(channel);
    // Almost every syscall completes with no signal waiting. Rust answers
    // that from task state without a scratch buffer, so skip the lease and
    // the dequeue entry when it says the dequeue would find nothing. It
    // answers 1 for any case the dequeue reports as an error. The channel's
    // signal slot is still cleared, exactly as after a dequeue that
    // returned zero, so the guest can never act on a stale record.
    const hasWork = exports.kernel_signal_dequeue_has_work as
      ((pid: number, tid: number) => number) | undefined;
    if (hasWork && hasWork(channel.pid, tid) === 0) {
      fillProcessBytes(channel.source, channel.channelOffset + CH_SIG_BASE, CH_SIG_AREA_SIZE, 0);
      return 0;
    }
    // Copy the fixed signal record to host-owned bytes before releasing the
    // region. Completion can synchronously wake another channel and reuse it.
    let signalBytes: Uint8Array | undefined;
    const sigResult = this.#requireMainScratchRegion().withLease((lease) => {
      const sigResult = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_dequeue_signal",
        [
          channel.pid,
          tid,
          lease.exportPointer(
            CH_SIG_BASE,
            KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES,
          ),
          KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES,
        ],
      );
      // WHY: most syscall completions have no caught signal. Return the
      // scalar authority marker without allocating an empty buffer or result
      // object; a delivered signal still needs detached bytes before revocation.
      if (sigResult > 0) {
        signalBytes = lease.copyOut(
          CH_SIG_BASE,
          KERNEL_SCRATCH_SIGNAL_DELIVERY_BYTES,
        );
      }
      return sigResult;
    });
    if (sigResult < 0) {
      throw new KernelTaskBindingError(
        channel.pid,
        tid,
        -sigResult,
        `Kernel rejected signal dequeue for tid ${tid} in process ${channel.pid}`,
      );
    }
    if (sigResult > 0) {
      // A positive dequeue copied the record while the lease was active.
      const bytes = signalBytes!;
      if (suppressRestart) {
        this.#suppressSignalRestart(channel, entry);
        // WHY: CH_SIG carries the effective action flags for this one
        // interruption, and a kandelo.syscall-submit.v1 libc decides restart
        // from them. A timed wait or socket deadline makes restart
        // inapplicable, so clear only SA_RESTART in the host-owned dequeue
        // snapshot before exposing any bytes to the shared guest mailbox.
        const flagsOffset = CH_SIG_FLAGS - CH_SIG_BASE;
        const signalView = new DataView(
          bytes.buffer,
          bytes.byteOffset,
          bytes.byteLength,
        );
        signalView.setUint32(
          flagsOffset,
          signalView.getUint32(flagsOffset, true)
            & ~SIGNAL_ACTION_RESTART,
          true,
        );
      }
      // Copy the complete generated signal-delivery wire into its reserved
      // process-channel slot.
      writeProcessBytes(channel.source, channel.channelOffset + CH_SIG_BASE, bytes);
      return sigResult;
    } else {
      // Clear the complete reserved area, including its trailing pad.
      const sigStart = channel.channelOffset + CH_SIG_BASE;
      fillProcessBytes(channel.source, sigStart, CH_SIG_AREA_SIZE, 0);
      return 0;
    }
  }

  /**
   * Tell the kernel that the operation this channel's task was blocked in
   * suppresses SA_RESTART for the signal just dequeued for it. The kernel's
   * handler frame then refuses the restart when an image importing
   * kandelo.syscall-submit.v2 returns from the handler.
   */
  #suppressSignalRestart(channel: ChannelInfo, entry?: KernelWorkerEntryContext): void {
    const suppress = this.#kernelInstanceForEntry(entry).exports
      .kernel_signal_suppress_restart as (pid: number, tid: number) => number;
    const result = suppress(channel.pid, this.guestTidForChannel(channel));
    if (result < 0) {
      throw new KernelTaskBindingError(
        channel.pid,
        this.guestTidForChannel(channel),
        -result,
        `Kernel rejected restart suppression for process ${channel.pid}`,
      );
    }
  }

  /**
   * Complete a syscall by copying output data and notifying the process.
   */
  private completeChannel(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    argDescs: SyscallArgDesc[] | undefined,
    retVal: ChannelScalarValue,
    errVal: number,
    detachedOutput?: ChannelOutputWrite[],
    entry?: KernelWorkerEntryContext,
    statLeaseRequest?: StatLeaseRequest,
  ): void {
    if (channel.source instanceof GroupProcessAddressSpace && !entry) {
      this.#runOrDeferKernelEntry('grouped syscall completion', next => {
        this.completeChannel(channel, syscallNr, origArgs, argDescs, retVal, errVal, detachedOutput, next);
        return undefined;
      });
      return;
    }
    // Completion is the logical lifetime boundary even when publication is
    // parked behind SIGSTOP or observed only by a test hook.
    this.#releaseBlockingRetrySnapshot(channel, entry);
    this.#finishChannelRequest(channel);
    const testHook = this.#scratchBoundaryTestHooks?.completeChannel;
    if (testHook) {
      // The test observer receives detached value state only. Entry authority
      // remains lexical to this method and is never stored in the hook record.
      // WHY: this method owns an entry capability, so every positional value
      // must remain an explicit lexical parameter. Reading `arguments` would
      // let a later edit recover or store `entry` outside the audited edge.
      // Internal calls thread `entry` in the trailing slot, which also proves
      // that the optional detached-output slot was explicitly part of the call.
      const suppliedDetachedOutput = detachedOutput;
      if (
        !(
          entry !== undefined
          && Array.isArray(suppliedDetachedOutput)
          && suppliedDetachedOutput.length === 0
          && (retVal === -1 || argDescs === undefined)
        )
        && (
          entry !== undefined
          || suppliedDetachedOutput !== undefined
        )
      ) {
        testHook(
          channel,
          syscallNr,
          origArgs,
          argDescs,
          retVal,
          errVal,
          suppliedDetachedOutput,
        );
      } else {
        testHook(
          channel,
          syscallNr,
          origArgs,
          argDescs,
          retVal,
          errVal,
        );
      }
      return;
    }
    // WHY: only bytes detached while the allocation lease was active may
    // cross this completion boundary. Re-reading shared scratch here would let
    // a signal, retry, timeout, or teardown copy bytes from another operation.
    void syscallNr;
    void origArgs;
    void argDescs;
    const prepared: PreparedChannelCompletion = {
      kind: "marshalled",
      outputWrites: detachedOutput ?? [],
      retVal,
      errVal,
      materialized: false,
      relistenRequested: true,
    };

    // Output and shared backing belong to the completed syscall before any
    // lifecycle observer is released. A STOPPED wake can synchronously finish
    // the parent's wait and let that Worker import the same backing; delaying
    // materialization until after wake processing would expose stale bytes.
    // The stopped child's mailbox status/notification remains parked below.
    this.materializePreparedChannelCompletion(channel, prepared, entry);

    // The syscall is logically complete even if publication must wait for a
    // future SIGCONT. Retire one-shot timeout/deadline state now so no second
    // completion can race the parked one.
    this.clearSocketTimeout(channel);
    this.clearReadinessWait(channel, entry);

    // Drain PTY output buffers before notifying the process — slave writes
    // produce data in the PTY output_buf that needs to reach the host (xterm.js).
    this.drainAllPtyOutputs(entry);

    // Flush TCP send pipes before notifying the process — gets PHP's
    // response data to the browser without waiting for the next pump cycle
    this.flushTcpSendPipes(channel.pid, entry);

    // This consumes process STOPPED/CONTINUED transitions before deciding
    // whether CH_STATUS may be published.
    const ended = this.#hasEnded(channel.pid);
    if (entry) {
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry, channel, prepared);
    } else {
      this.drainAndProcessWakeupEvents(channel, prepared);
    }
    // Its process ended just now, which answered the channel.
    if (!ended && this.#hasEnded(channel.pid)) return;
    if (channel.source instanceof GroupProcessAddressSpace) {
      this.#completeGroupChannel(channel, prepared.retVal, prepared.errVal, entry!);
    } else if (entry) {
      // Certify after wake processing and shared-backing materialization, while
      // the kernel can still check signal state, scope, and inode generations.
      const publisher = this.#statLeasePublisher;
      if (this.#holdIfStopped(channel, entry, prepared)) return;
      if (statLeaseRequest && publisher && prepared.errVal === 0
          && !this.#terminalProcessTeardown
          && this.isRegisteredChannel(channel)
          && publisher.canOffer(statLeaseRequest.token)) {
        const { token, tid } = statLeaseRequest;
        this.#requireMainScratchRegion().withLease(lease => {
          const count = this.#invokeEntryScratchExport(entry, lease, "kernel_rootfs_stat_lease", [
            lease.exportPointer(0, CERT_BYTES), CERT_BYTES, channel.pid, tid, syscallNr,
          ]);
          if (count === CERT_BYTES) {
            prepared.statLease = { token, ticket: publisher.prepareTicket(), bytes: lease.copyOut(0, CERT_BYTES) };
          }
        });
      }
      // WHY: Atomics.notify releases guest execution and relistening can invoke
      // host scheduling hooks. The kernel wake snapshot is already owned, so
      // publish only after the scoped capability is revoked.
      entry.deferProtocolEffect(() => { this.publishPreparedChannelCompletion(channel, prepared); });
    } else {
      this.#publishUnlessStopped(channel, prepared);
    }
  }

  /** Whether a process was stopped when the kernel last settled its waits,
   * which it does before each answer. Spares a kernel call or two for every
   * system call of a machine without stopped processes. */
  #someoneStopped = false;

  /**
   * The thread of `channel` is at the boundary of a system call: it wants
   * something, or `result` is ready for it. Returns whether its process is
   * stopped. The kernel then says when it goes on (`FLAG_CONTINUED`).
   */
  #holdIfStopped(channel: ChannelInfo, entry: KernelWorkerEntryContext, result?: PreparedChannelCompletion): boolean {
    // Groups have their own owner in the kernel. A machine that ends waits for
    // nobody, and an ended thread only has to leave.
    if (!this.#someoneStopped || channel.source instanceof GroupProcessAddressSpace || this.#terminalProcessTeardown
      || this.#hasEnded(channel.pid) || !this.isRegisteredChannel(channel)) return false;
    const hold = this.#kernelInstanceForEntry(entry).exports.kernel_hold_if_stopped as (pid: number, tid: number) => bigint;
    const generation = Number(hold(channel.pid, this.guestTidForChannel(channel)));
    if (generation === 0) return false;
    // One that the host tells to leave does not wait either.
    if (result && processDataView(channel.source, channel.channelOffset).getUint32(CH_SIG_SIGNUM, true) === SIGKILL) {
      return false;
    }
    channel.kernelWaitGeneration = generation;
    channel.heldResult = result;
    channel.handling = true;
    return true;
  }

  #publishUnlessStopped(channel: ChannelInfo, prepared: PreparedChannelCompletion): void {
    this.#runOrDeferKernelEntry("syscall completion", (entry) => {
      if (!this.#holdIfStopped(channel, entry, prepared)) {
        entry.deferProtocolEffect(() => { this.publishPreparedChannelCompletion(channel, prepared); });
      }
      return undefined;
    });
  }

  /** The process of a held thread goes on. */
  #goOnWithinKernelEntry(channel: ChannelInfo, entry: KernelWorkerEntryContext): void {
    const { heldResult } = channel;
    channel.heldResult = undefined;
    if (heldResult === undefined) {
      // It had not begun, or has to try again.
      entry.deferProtocolEffect(() => {
        if (this.blockingRetrySnapshots.has(channel)) this.retrySyscall(channel);
        else this.handleSyscall(channel);
      });
      return;
    }
    // A handler that is due already keeps its place. Otherwise there may be
    // one for what arrived since.
    const signal = processDataView(channel.source, channel.channelOffset).getUint32(CH_SIG_SIGNUM, true);
    if (signal === 0) {
      this.#dequeueSignalForDelivery(channel, entry);
      if (this.#finishSignalTermination(channel, entry)) return;
    }
    entry.deferProtocolEffect(() => { this.publishPreparedChannelCompletion(channel, heldResult); });
  }

  private publishPreparedChannelCompletion(
    channel: ChannelInfo,
    prepared: PreparedChannelCompletion,
  ): void {
    if (channel.source instanceof GroupProcessAddressSpace) {
      throw new MemoryGroupProtocolFault('Grouped publication bypassed the actual kernel owner');
    }
    if (!prepared.materialized) {
      throw new Error(
        `Refusing to publish unmaterialized completion for pid ${channel.pid}`,
      );
    }

    channel.handling = false;
    const buffer = channel.source.buffer;
    const processView = new DataView(
      buffer,
      channel.channelOffset,
    );
    processView.setBigInt64(CH_RETURN, BigInt(prepared.retVal), true);
    processView.setUint32(CH_ERRNO, prepared.errVal, true);

    this.#noteGuestMayRun(channel.source);
    const statLease = prepared.statLease;
    if (statLease) {
      const publisher = this.#statLeasePublisher;
      if (publisher?.ticket() === statLease.ticket && this.isRegisteredChannel(channel)
          && prepared.errVal === 0 && (prepared.retVal === 0 || prepared.retVal === 0n)
          && this.#statLeaseTokenFor(channel.pid, channel.memory) === statLease.token) {
        publisher.publish(statLease.token, statLease.bytes);
      }
    }
    const i32View = new Int32Array(
      buffer,
      channel.channelOffset,
    );
    const statusIndex = CH_STATUS / KERNEL_ENTRY_I32_BYTES;
    Atomics.store(i32View, statusIndex, CH_COMPLETE);
    Atomics.notify(i32View, statusIndex, 1);
    if (prepared.relistenRequested && this.isRegisteredChannel(channel)) {
      this.relistenChannel(channel);
    }
  }

  /** Cancellation may discard the response before the real queue observation
   * settles. Keep the token only while an observation or publication owns it. */
  private acknowledgeIdleRetiredCompletionChannel(channel: ChannelInfo): void {
    if (this.retiredChannelListeners.has(channel)
        && channel.heldResult === undefined
        && (this.pendingChannelListenerCounts.get(channel) ?? 0) === 0) {
      this.acknowledgeRetiredChannelListener(channel);
    }
  }

  private materializePreparedChannelCompletion(
    channel: ChannelInfo,
    prepared: PreparedChannelCompletion,
    entry?: KernelWorkerEntryContext,
  ): void {
    if (prepared.materialized) return;

    for (const write of prepared.outputWrites) {
      checkProcessWriteRange(channel.source, write.ptr, write.bytes.byteLength);
    }
    for (const write of prepared.outputWrites) {
      writeProcessBytes(channel.source, write.ptr, write.bytes);
    }
    prepared.outputWrites = [];
    // The completion's effects on process memory are final here: its output
    // bytes, and anything a host-handled syscall stored directly into guest
    // buffers. A stopped process keeps them while its completion stays
    // parked, so the epoch changes now, not only when the completion is
    // published (`CleanStamp` in crates/runtime-core/src/memory.rs).
    this.#noteGuestMayRun(channel.source);
    prepared.materialized = true;
  }

  /** Let the threads of a grouped process go on that was continued. */
  #resumeGroupedChannels(pid: number, entry: KernelWorkerEntryContext): void {
    const registration = this.processes.get(pid);
    if (!registration?.grouped || !registration.channels.length) return;
    const channel = registration.channels[0]!, binding = this.#groupChannelBinding(channel);
    const protocol = MEMORY_GROUP_PROTOCOL.completion;
    let reply = binding.store.completion(binding.receipt, protocol.commands.resume, entry);
    while (reply.effect === protocol.effects.interrupt) {
      this.#driveGroupChannelEffect(channel, binding, reply, entry);
      reply = binding.store.completion(binding.receipt, protocol.commands.resume, entry);
    }
    if (reply.effect === protocol.effects.fatal) throw new MemoryGroupProtocolFault('Kernel quarantined grouped resume');
    if (reply.effect !== protocol.effects.resumed) return;
    for (const [target, owner] of this.#groupChannelBindings) {
      if (owner.receipt.pid === pid && owner.receipt.generation === binding.receipt.generation && owner.token !== undefined) {
        this.#driveGroupChannelEffect(target, owner,
          owner.store.completion(owner.receipt, protocol.commands.poll, entry, { token: owner.token }), entry);
      }
    }
  }

  /** Release a kernel-owned FIFO rendezvous before a host path retires or
   * completes the parked open without re-entering the original syscall. */
  private cancelParkedFifoOpen(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
    capturedSyscallNr?: number,
  ): boolean {
    if (!this.#kernelInstance || !this.#kernelMemory) return false;
    if (
      !this.#isProcessExecutionActiveWithinKernelEntry(
        channel.pid,
        entry,
      )
    ) {
      return false;
    }
    let syscallNr = capturedSyscallNr;
    if (syscallNr === undefined) {
      const snapshot = this.blockingRetrySnapshots.get(channel);
      syscallNr = snapshot?.syscallNr;
    }
    if (syscallNr === undefined) {
      try {
        syscallNr = processDataView(channel.source, channel.channelOffset).getUint32(CH_SYSCALL, true);
      } catch {
        return false;
      }
    }
    if (syscallNr !== SYS_OPEN && syscallNr !== SYS_OPENAT) return false;
    return this.#cancelHostOwnedKernelWait(channel, syscallNr, entry);
  }

  /**
   * Abort Rust state retained by a host-owned wait that cannot re-enter its
   * normal terminal syscall path.
   *
   * WHY: SYS_THREAD_CANCEL is an idempotent kernel cleanup primitive for the
   * exact TID. It releases FIFO rendezvous state and restores a ppoll/pselect
   * temporary mask before the host publishes an unrelated EIO/EINTR result.
   */
  #cancelHostOwnedKernelWait(
    channel: ChannelInfo,
    syscallNr: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const snapshot = this.blockingRetrySnapshots.get(channel);
    const ownedPoll = syscallNr === SYS_IOCTL
      && snapshot?.kind === "generic-channel"
      && isOwnedResourceDispatch(snapshot.dispatch)
      && ownedResourceInput(snapshot.dispatch).getUint32(4, true)
        === OWNED_RESOURCE_POLL;
    if (
      syscallNr !== SYS_OPEN
      && syscallNr !== SYS_OPENAT
      && syscallNr !== SYS_PPOLL
      && syscallNr !== SYS_PSELECT6
      && !ownedPoll
    ) return true;
    return this.#cancelLiveTaskKernelWait(channel, entry);
  }

  /**
   * Validate one exact live task and retire any Rust state that could outlive
   * a host-published cancellation result.
   *
   * WHY: even waits without syscall-specific Rust state must cross this gate.
   * Otherwise the host could publish EINTR for a stale task identity while
   * FIFO, temporary-mask, or condition-wait state retained by that task
   * remained authoritative in Rust.
   */
  #cancelLiveTaskKernelWait(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): boolean {
    if (!this.#kernelInstance || !this.#kernelMemory) return false;
    if (
      !this.#isProcessExecutionActiveWithinKernelEntry(
        channel.pid,
        entry,
      )
    ) return false;
    try {
      const result = this.runSyntheticMemorySyscall(
        channel,
        SYS_THREAD_CANCEL,
        [this.guestTidForChannel(channel)],
        entry,
      );
      // WHY: THREAD_CANCEL's cleanup proof is the exact pair (0, 0).
      // Treating errno alone as success would let a malformed (-1, 0) or
      // positive return retire host state and publish EINTR even though the
      // kernel never confirmed exact-task cleanup.
      return result.retVal === 0 && result.errVal === 0;
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      // Process/thread teardown also owns idempotent kernel-side cleanup.
      return false;
    }
  }

  /**
   * Consume a cancellation only at the last synchronous boundary before a
   * marked request becomes host-owned parked state.
   *
   * A pending marker belongs to the pthread, not to an arbitrary syscall
   * number. Plain `__syscallN` requests leave it armed for the thread's next
   * real cancellation point. CP requests that retained Rust wait state first
   * release that state through the same exact-task cleanup path.
   */
  private interruptPendingCancellationBeforeRegistration(
    channel: ChannelInfo,
    syscallNr: number,
    cancellationIdentity: FrozenCancellationPointIdentity,
    entry: KernelWorkerEntryContext,
  ): boolean {
    if (
      !cancellationIdentity.cancellationPoint
      || !cancellationIdentity.cancellationWakeAllowed
    ) return false;
    if (!this.pendingCancels.has(channel)) return false;

    if (!this.#cancelLiveTaskKernelWait(channel, entry)) {
      this.#failBlockingRetryProtocol(
        `cancellation cleanup failed for syscall ${syscallNr}`,
      );
    }
    this.pendingCancels.delete(channel);
    this.completeChannelRawAndRelisten(
      channel,
      -EINTR_ERRNO,
      EINTR_ERRNO,
      entry,
    );
    return true;
  }

  /**
   * Host-teardown reclamation.
   *
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
   * WORKAROUND, remove when the engine bug is fixed; see
   * docs/jsc-terminate-atomics-wait-workaround.md.
   *
   * Where the defect is present (Bun today; older WebKit and Safari builds, see
   * the registry entry), `Worker.terminate()` cannot kill (or free the memory
   * of) a worker parked in `Atomics.wait` on its syscall channel — which is
   * where every idle/blocked process worker sits (accept, read, poll, select,
   * sleep, futex, the channel round-trip). Terminating them directly leaks
   * their threads + committed working set, so each image switch accumulates a
   * whole machine and the tab OOMs. V8 (Chrome, Node) interrupts the wait on
   * terminate and reclaims, so this is a no-op cost there and is invoked
   * unconditionally by both host entries for parity.
   *
   * For every worker currently parked at CH_PENDING we complete its syscall
   * with EINTR AND queue a SIGKILL into the channel signal slot. The glue's
   * `__deliver_pending_signal` (run right after the syscall returns) sees
   * SIGKILL and calls the `kernel_exit` import directly (NOT musl `_exit()`,
   * which would re-park the worker in the SYS_exit spin loop) → the `unreachable`
   * trap that worker-main catches → the worker posts `{exit}` and returns to its
   * JS event loop, where the host's `terminate()` (or the `{exit}` handler) can
   * finally reclaim it.
   *
   * SIGKILL is never delivered to the guest in normal operation (it is
   * uncatchable — the kernel enforces the default terminate action itself), so
   * the glue treats a queued SIGKILL unambiguously as "exit now".
   */
  killAllBlockedForTeardown(): Promise<Set<number>> {
    return this.#beginProcessTeardown(false);
  }

  beginKernelTeardown(): Promise<Set<number>> {
    return this.#beginProcessTeardown(true);
  }

  #beginProcessTeardown(terminal: boolean): Promise<Set<number>> {
    // 2026-12-02: A boot rejected before Wasm instantiation has no guest
    // processes to wake. Let the owner close storage and release its lease.
    if (this.#kernelInstance === null || this.#kernelFatalError !== null) {
      return Promise.resolve(new Set<number>());
    }
    return new Promise<Set<number>>((resolve, reject) => {
      try {
        this.#runOrDeferKernelEntry(
          "blocked-process teardown wake",
          (entry) => {
            if (terminal) this.#terminalProcessTeardown = true;
            const woken =
              this.#killAllBlockedForTeardownWithinKernelEntry(entry, terminal);
            entry.deferProtocolEffect(() => {
              // WHY: register every wake before destroy starts its bounded
              // drain. A busy grouped queue can still retain a completion;
              // only the actual Worker/wait fences prove retirement.
              // Promise resolution itself retains no entry token.
              resolve(woken);
              return undefined;
            });
            return undefined;
          },
        );
      } catch (cause) {
        this.#rethrowKernelEntryFatal(cause);
        reject(cause);
      }
    });
  }

  #killAllBlockedForTeardownWithinKernelEntry(
    entry: KernelWorkerEntryContext,
    includeRunning: boolean,
  ): Set<number> {
    // Drop all pending-retry bookkeeping first so nothing tries to re-arm a
    // syscall behind the teardown. The actual wake is driven off the channels'
    // CH_STATUS below, not off these maps — a worker parked on accept(),
    // epoll_pwait(), a socket read, or a futex may not appear in any of these
    // maps, but it is always sitting at CH_PENDING on its channel.
    for (const e of this.pendingPollRetries.values()) if (e.timer) this.#cancelRegisteredTimeout(e.timer);
    for (const e of this.pendingSelectRetries.values()) if (e.timer) this.#cancelRegisteredTimeout(e.timer);
    this.pendingPipeReaders.clear();
    this.pendingPipeWriters.clear();
    this.pendingPollRetries.clear();
    this.pendingSelectRetries.clear();
    for (const [channel, pending] of this.pendingEntropyReads) {
      if (pending.timer !== null) this.#cancelRegisteredTimeout(pending.timer);
      const cancel = entry.instance.exports.kernel_entropy_read_cancel as
        (pid: number, tid: number, token: bigint) => number;
      cancel(channel.pid, pending.tid, pending.token);
    }
    this.pendingEntropyReads.clear();
    for (const pending of this.pendingGroupMappings.values()) {
      pending.cancel = (EIO | MEMORY_GROUP_PROTOCOL.driver.transport_gone) >>> 0;
      this.retiringGroupMappings.add(pending); this.#cancelGroupMapping(pending, entry);
    }
    // Teardown has not yet transitioned these live tasks in Rust. Consume
    // every exact target pin before discarding the immutable host plans.
    for (const channel of Array.from(this.blockingRetrySnapshots.keys())) {
      this.#releaseBlockingRetrySnapshot(channel, entry);
    }
    this.blockingRetryWakeTargets.clear();

    // Wake every channel (process main threads + pthreads) that is parked in
    // Atomics.wait — i.e. status CH_PENDING — completing its syscall with
    // -EINTR and queueing SIGKILL so the guest glue runs its cooperative exit.
    // Returns the set of pids we actually woke so the caller can drain only for
    // those (a not-woken straggler never posts {exit} and must be terminated
    // directly, not waited on).
    const woken = new Set<number>();
    const getExitStatus = this.#kernelInstanceIfAvailableForEntry(entry)?.exports
      .kernel_get_process_exit_status as ((pid: number) => number) | undefined;
    for (const registration of this.processes.values()) {
      const alreadyExited = this.#hasEnded(registration.pid)
        || (getExitStatus !== undefined && getExitStatus(registration.pid) !== -1);
      // Exited processes can still own parked Workers. Their duplicate exit
      // transport preserves Rust's recorded status while those Workers unwind.
      if (includeRunning) woken.add(registration.pid);
      for (const channel of registration.channels) {
        let status: number;
        try {
          status = this.loadChannelStatus(channel);
        } catch { continue; }
        if (status === CH_IDLE && this.#endInThreadSleep(registration, channel, entry)) {
          woken.add(registration.pid);
          if (alreadyExited) this.#retireIdleChannelForTeardown(channel);
          continue;
        }
        if (status === CH_IDLE && (includeRunning || alreadyExited)) {
          this.#retireIdleChannelForTeardown(channel);
          continue;
        }
        if (status !== CH_PENDING) {
          if (includeRunning || alreadyExited) this.#retireRunningChannel(channel, RETIREMENT_PROCESS_ENDED);
          continue;
        }
        if (includeRunning) {
          const syscall = processDataView(channel.source, channel.channelOffset).getUint32(CH_SYSCALL, true);
          if (syscall === SYS_EXIT || syscall === SYS_EXIT_GROUP) {
            entry.deferProtocolEffect(() => {
              this.relistenChannel(channel);
            });
            continue;
          }
        }
        try {
          if (this.wakeChannelForTeardownExit(channel, entry, alreadyExited)) {
            woken.add(channel.pid);
          }
        } catch (err) {
          this.#rethrowKernelEntryFatal(err);
          console.error(`[killAllBlockedForTeardown] wake failed for pid=${channel.pid} off=${channel.channelOffset}: ${err}`);
        }
      }
    }
    return woken;
  }

  #completeTerminalTeardownChannel(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): boolean {
    if (!this.#terminalProcessTeardown
      && this.processes.get(channel.pid)?.endingInThreadSleep !== true) return false;
    if (!this.isRegisteredChannel(channel)) return true;
    const status = this.loadChannelStatus(channel);
    if (status !== CH_PENDING) return true;
    if (this.handleExitedProcessChannel(channel, entry)) return true;
    const syscall = processDataView(channel.source, channel.channelOffset).getUint32(CH_SYSCALL, true);
    if (syscall === SYS_EXIT || syscall === SYS_EXIT_GROUP) return false;
    this.wakeChannelForTeardownExit(channel, entry);
    return true;
  }

  /**
   * Per-pid counterpart of {@link killAllBlockedForTeardown}: wake exactly one
   * process (all its threads) parked in `Atomics.wait` on its syscall channel
   * so it runs the guest glue's cooperative `kernel_exit` and returns to its JS
   * event loop, where a subsequent `Worker.terminate()` can actually reclaim it.
   *
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
   * `terminate_process` (host force-kill; how a terminal session's process is
   * torn down on every machine switch) used to hard-terminate the worker while
   * it was still parked in `Atomics.wait`. On Playwright webkit-2336
   * (2026-09) the app then leaked one `WebCore: Worker` thread per switch,
   * sampled in `operationMemoryAtomicWait32`, until this per-process wake was
   * added. The standalone reduction was flat on that same build, so whether
   * that leak was this engine defect or had another cause is unresolved (see
   * the entry). Bun 1.3.3 reproduces the reduction today.
   * `killAllBlockedForTeardown` fixes the same class at whole-machine destroy,
   * but is unusable for a single `kill(pid)` because it wakes (and thus exits)
   * *every* live process. This variant is scoped so sibling processes keep
   * running (e.g. tearing down one of several servers). Delivering SIGKILL
   * through the ordinary signal path is not sufficient: it only wakes
   * *registered* blockers (signal-waits, futex, wait4, pipe readers), never a
   * channel merely parked at `CH_PENDING` on a blocked `read`/`accept`. The
   * wake must be driven off `CH_STATUS`, exactly as the global method does. See
   * docs/jsc-terminate-atomics-wait-workaround.md.
   */
  killBlockedProcessForTeardown(
    pid: number,
    /** Leave the process alone if it runs another image by now. */
    space?: ProcessMemorySource,
  ): Promise<Set<number>> {
    if (this.#kernelFatalError !== null) {
      return Promise.resolve(new Set<number>());
    }
    const registration = this.processes.get(pid);
    const woken = this.#wakeBlockedProcessForTeardown(pid, space);
    if (!registration?.grouped || (space && registration.source !== space)) return woken;
    // Its threads also wait where only their group can wake them.
    return this.#stopGroupProgram(registration).then(() => woken, () => woken);
  }

  #wakeBlockedProcessForTeardown(pid: number, space?: ProcessMemorySource): Promise<Set<number>> {
    return new Promise<Set<number>>((resolve, reject) => {
      try {
        this.#runOrDeferKernelEntry(
          `blocked-process teardown wake pid=${pid}`,
          (entry) => {
            const woken = this.#killBlockedProcessForTeardownWithinKernelEntry(
              pid,
              entry,
              space,
            );
            entry.deferProtocolEffect(() => {
              resolve(woken);
              return undefined;
            });
            return undefined;
          },
        );
      } catch (cause) {
        this.#rethrowKernelEntryFatal(cause);
        reject(cause);
      }
    });
  }

  #killBlockedProcessForTeardownWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
    space?: ProcessMemorySource,
  ): Set<number> {
    const woken = new Set<number>();
    const registration = this.processes.get(pid);
    if (!registration) return woken;
    if (space && registration.source !== space) return woken;

    // Drop this pid's pending-retry bookkeeping so a timer cannot re-arm a
    // syscall behind the wake. Scoped to the target's channels — sibling
    // processes' entries are left untouched. The wake itself is driven off
    // CH_STATUS below, not these maps (a blocked read/accept may not appear in
    // any of them, but always sits at CH_PENDING). Mirrors the global method's
    // pre-wake sweep, filtered by pid.
    const ownsChannel = (channel: ChannelInfo): boolean => channel.pid === pid;
    const dropChannelKeyed = <V extends { timer?: ReturnType<typeof setTimeout> }>(
      map: Map<ChannelInfo, V>,
    ): void => {
      for (const [channel, value] of [...map]) {
        if (!ownsChannel(channel)) continue;
        if (value.timer) this.#cancelRegisteredTimeout(value.timer);
        map.delete(channel);
      }
    };
    dropChannelKeyed(this.pendingPollRetries);
    dropChannelKeyed(this.pendingSelectRetries);
    for (const [pipeIdx, waiters] of [...this.pendingPipeReaders]) {
      const kept = waiters.filter((w) => w.pid !== pid);
      if (kept.length) this.pendingPipeReaders.set(pipeIdx, kept);
      else this.pendingPipeReaders.delete(pipeIdx);
    }
    for (const [pipeIdx, waiters] of [...this.pendingPipeWriters]) {
      const kept = waiters.filter((w) => w.pid !== pid);
      if (kept.length) this.pendingPipeWriters.set(pipeIdx, kept);
      else this.pendingPipeWriters.delete(pipeIdx);
    }
    for (const channel of Array.from(this.blockingRetrySnapshots.keys())) {
      if (ownsChannel(channel)) {
        this.#releaseBlockingRetrySnapshot(channel, entry);
      }
    }

    const getExitStatus = this.#kernelInstanceIfAvailableForEntry(entry)?.exports
      .kernel_get_process_exit_status as ((pid: number) => number) | undefined;
    const alreadyExited = this.#hasEnded(pid)
      || (getExitStatus !== undefined && getExitStatus(pid) !== -1);

    for (const channel of registration.channels) {
      let status: number;
      try {
        status = this.loadChannelStatus(channel);
      } catch { continue; }
      if (status === CH_IDLE) {
        const asleep = this.#endInThreadSleep(registration, channel, entry);
        if (asleep) woken.add(pid);
        if (!asleep || alreadyExited) this.#retireIdleChannelForTeardown(channel);
        continue;
      }
      if (status !== CH_PENDING) {
        this.#retireRunningChannel(channel, RETIREMENT_PROCESS_ENDED);
        continue;
      }
      try {
        if (this.wakeChannelForTeardownExit(channel, entry, alreadyExited)) {
          woken.add(channel.pid);
        }
      } catch (err) {
        this.#rethrowKernelEntryFatal(err);
        console.error(`[killBlockedProcessForTeardown] wake failed for pid=${channel.pid} off=${channel.channelOffset}: ${err}`);
      }
    }
    return woken;
  }

  /**
   * Cooperatively unwind the exact browser Worker generation discarded by
   * exec without exiting the persistent kernel Process.
   *
   * Every parked channel receives an internal SIGKILL marker plus EINTR. The
   * guest glue enters its existing non-returning kernel_exit import; worker-main
   * recognizes the exec marker, skips SYS_EXIT, and returns so the browser
   * wrapper can publish an exact memory_quiescent ownership fence.
   */
  wakeProcessWorkersForExecRetirement(
    pid: number,
    space: ProcessMemorySource,
  ): Set<number> {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(
        `exec generation retirement pid=${pid}`,
      );
    }
    const registration = this.processes.get(pid);
    if (!registration) return new Set<number>();
    if (registration.source !== space) {
      // A stale entry adapter request is an ordinary generation mismatch, not
      // a kernel failure. Reject it before opening an entry scope so it cannot
      // poison the current kernel generation.
      throw new Error(`Exec retirement generation changed for pid ${pid}`);
    }
    let result: Set<number> | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `exec generation retirement pid=${pid}`,
      (entry) => {
        result = this.#wakeProcessWorkersForExecRetirementWithinKernelEntry(
          pid,
          space,
          entry,
        );
        return undefined;
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError(
        `exec generation retirement pid=${pid}`,
      );
    }
    return result;
  }

  #wakeProcessWorkersForExecRetirementWithinKernelEntry(
    pid: number,
    space: ProcessMemorySource,
    entry: KernelWorkerEntryContext,
  ): Set<number> {
    const wokenOffsets = new Set<number>();
    const registration = this.processes.get(pid);
    if (!registration) return wokenOffsets;
    if (registration.source !== space) {
      throw new Error(
        `Exec retirement generation changed for pid ${pid}`,
      );
    }
    if (registration.source instanceof GroupProcessAddressSpace) {
      const effects = MEMORY_GROUP_PROTOCOL.completion.effects;
      for (const channel of registration.channels) {
        const reply = this.#completeGroupChannel(channel, -1, EINTR_ERRNO, entry, true);
        if (reply && (reply.effect === effects.published || reply.effect === effects.observe
            || reply.effect === effects.cancelObservation)) wokenOffsets.add(channel.channelOffset);
      }
      return wokenOffsets;
    }
    const execCallers = registration.channels.filter((channel) => {
      if (channel.source !== space) return false;
      const view = processDataView(channel.source, channel.channelOffset);
      const syscall = view.getUint32(CH_SYSCALL, true);
      const status = this.loadChannelStatus(channel);
      return status === CH_PENDING
        && (syscall === SYS_EXECVE || syscall === SYS_EXECVEAT);
    });
    if (execCallers.length !== 1) {
      throw new Error(
        `Exec retirement expected exactly one execve/execveat caller for pid ${pid}, found ${execCallers.length}`,
      );
    }
    for (const channel of registration.channels) {
      if (channel.source !== space) {
        throw new Error(
          `Exec retirement found a mixed memory generation for pid ${pid}`,
        );
      }
      if (this.loadChannelStatus(channel) !== CH_PENDING) {
        // WHY: this thread is running guest code. Its next request comes from
        // the replaced image and must still reach the kernel; dropping it
        // would leave the thread waiting until its Worker is terminated.
        channel.replacedImageGeneration = registration.execGeneration;
        // It may also make none, so tell it to leave.
        this.#retireRunningChannel(channel, RETIREMENT_IMAGE_REPLACED);
        continue;
      }
      if (!this.#answerReplacedImageRequestWithinKernelEntry(channel, registration.execGeneration, entry)) {
        throw new Error(`Kernel did not retire the image exec replaced for pid ${pid}`);
      }
      wokenOffsets.add(channel.channelOffset);
    }
    return wokenOffsets;
  }

  /**
   * Answer a request published on a channel of an image exec replaced, as
   * Rust decides (`kernel_image_request`). Returns whether Rust retired it.
   */
  #answerReplacedImageRequestWithinKernelEntry(
    channel: ChannelInfo,
    generation: bigint,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const decide = this.#kernelInstanceForEntry(entry).exports.kernel_image_request as
      ((pid: number, generation: bigint) => number) | undefined;
    if (typeof decide !== "function") {
      throw new Error("Kernel missing required kernel_image_request export");
    }
    if (decide(channel.pid, generation) !== IMAGE_REQUEST_EXEC_RETIRED) return false;
    const view = processDataView(channel.source, channel.channelOffset);
    // WHY: exec has committed in Rust, but this exact old ChannelInfo can
    // remain registered until its Worker unwinds. Revoke its queued-park
    // match before the marker without cancelling the successor image's TID.
    channel.kernelWaitGeneration = undefined;
    view.setUint32(CH_SIG_SIGNUM, SIGKILL, true);
    view.setUint32(CH_SIG_HANDLER, 0, true);
    view.setUint32(CH_SIG_SI_CODE, EXEC_RETIRE_SIGNAL_CODE, true);
    // WHY: this is not an ordinary syscall completion. Exec has already
    // committed and the generation is being retired, so relistening or
    // copying scratch-backed outputs would let the discarded Worker issue
    // more work. Publish only EINTR plus the private retirement marker.
    this.completeChannelRaw(channel, -1, EINTR_ERRNO, entry);
    return true;
  }

  /**
   * Watch one channel of an image exec replaced until its thread publishes a
   * request, then hand that request to the kernel. A fence on the thread's
   * Worker (`settleRetiredChannelListeners`) ends the watch.
   */
  #watchReplacedImageChannel(channel: ChannelInfo): void {
    if (this.#kernelFatalError !== null || channel.replacedImageGeneration === undefined
      || !this.retiredChannelListeners?.has(channel)) {
      this.acknowledgeRetiredChannelListener(channel);
      return;
    }
    const status = this.loadChannelStatus(channel);
    if (status !== CH_PENDING) {
      this.#prepareChannelObservation(channel, observation => {
        this.#armChannelObservation(channel, observation, status); return undefined;
      });
      return;
    }
    this.#runOrDeferKernelEntry(`replaced image request pid=${channel.pid}`, (entry) => {
      const generation = channel.replacedImageGeneration;
      channel.replacedImageGeneration = undefined;
      // A fence that ran first cleared the generation: its Worker is gone and
      // the backing may already be reused, so nothing is written.
      if (generation !== undefined && this.loadChannelStatus(channel) === CH_PENDING) {
        this.#answerReplacedImageRequestWithinKernelEntry(channel, generation, entry);
      }
      entry.deferProtocolEffect(() => {
        this.acknowledgeRetiredChannelListener(channel); return undefined;
      });
      return undefined;
    });
  }

  /** Complete a blocked channel with EINTR and queue SIGKILL so the guest glue
   *  runs its cooperative exit. See {@link killAllBlockedForTeardown}.
   *  [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK] — see
   *  docs/jsc-terminate-atomics-wait-workaround.md. */
  /**
   * End the in-thread call that the thread of an idle channel sleeps in, if
   * it does, for a process being torn down. Returns whether it did.
   *
   * The channel stays idle: the thread makes its call again there and gets
   * the answer a thread blocked on the channel gets, which runs the program's
   * cooperative exit. `Teardown` in the status would instead make it leave
   * Wasm with no exit reported.
   */
  #endInThreadSleep(
    registration: ProcessRegistration,
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): boolean {
    // A thread of a memory group never sleeps in an in-thread call.
    if (channel.source instanceof GroupProcessAddressSpace) return false;
    const teardownTask = this.#kernelInstanceForEntry(entry).exports.kernel_direct_teardown_task as
      ((pid: number, tid: number) => number) | undefined;
    if (teardownTask?.(channel.pid, this.guestTidForChannel(channel)) !== 1) return false;
    registration.endingInThreadSleep = true;
    return true;
  }

  /**
   * Retire an idle channel of a process being torn down.
   *
   * WHY also for a thread that still counts as asleep in an in-thread call
   * once its process has exited: that exit already woke it, and it will find
   * the process dead and wait on this channel, not make its call here.
   *
   * A thread whose in-thread kernel call found its process killed by a
   * signal waits on its idle channel until the host changes it
   * (crates/syscall-submit, `park_exited`); a pending-channel wake never
   * reaches it. `Teardown` tells it to leave Wasm, so its Worker returns and
   * publishes its quiescence fence, as a woken channel wait does, instead of
   * being terminated. A thread running guest code finds it at its next call.
   * A thread that set the channel pending first is answered by the pending
   * path; one that overwrites `Teardown` with a request is served by this
   * channel's listener, as any request after exit is. Grouped address spaces
   * make no in-thread calls.
   */
  #retireIdleChannelForTeardown(channel: ChannelInfo): void {
    if (channel.source instanceof GroupProcessAddressSpace) return;
    this.#retireRunningChannel(channel, RETIREMENT_PROCESS_ENDED);
    const words = new Int32Array(channel.source.buffer, channel.channelOffset);
    const index = CH_STATUS / Int32Array.BYTES_PER_ELEMENT;
    if (Atomics.compareExchange(words, index, CH_IDLE, CHANNEL_STATUS_TEARDOWN) === CH_IDLE) {
      Atomics.notify(words, index);
    }
  }

  /**
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Clear the retirement
   * word of a thread that is not waiting for a system call, after storing
   * why: it runs guest code, and may never make another call. On
   * JavaScriptCore the program's retirement checks (retirement-checks.ts)
   * find the word clear and leave Wasm. Elsewhere nothing reads it and
   * `terminate()` stops the thread.
   *
   * WHY not only `Teardown` in the status: a thread whose call just completed
   * stores `Idle` over it, and exec does not end the channel, whose next
   * request the kernel still answers. The first reason stands: a thread that
   * exec retired reports that even if the process is then killed.
   */
  #retireRunningChannel(
    channel: ChannelInfo,
    reason: typeof RETIREMENT_PROCESS_ENDED | typeof RETIREMENT_IMAGE_REPLACED,
  ): void {
    if (channel.source instanceof GroupProcessAddressSpace) return;
    const { buffer } = channel.source;
    const stored = new Int32Array(buffer, channel.channelOffset + RETIREMENT_REASON_OFFSET, 1);
    if (Atomics.compareExchange(stored, 0, 0, reason) !== 0) return;
    Atomics.store(new BigInt64Array(buffer, channel.channelOffset + RETIREMENT_WORD_OFFSET, 1), 0, 0n);
  }

  private wakeChannelForTeardownExit(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
    alreadyExited = false,
  ): boolean {
    if (channel.source instanceof GroupProcessAddressSpace && !alreadyExited && !this.#hasEnded(channel.pid)) {
      const mark = entry.instance.exports.kernel_mark_process_failed as (pid: number, cause: number, trap: number) => number;
      const status = mark(channel.pid, hostProcessFailureCode("hostTeardown"), 0);
      if (status !== 0) throw new MemoryGroupProtocolFault(`Kernel refused grouped teardown: ${status}`);
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      this.wakeExitedChannelForRetirement(channel, entry);
      return true;
    }
    if (alreadyExited || this.#hasEnded(channel.pid)) {
      this.wakeExitedChannelForRetirement(channel, entry);
      return true;
    }
    if (channel.kernelWaitGeneration !== undefined) {
      const registration = this.processes.get(channel.pid);
      if (!registration || registration.source !== channel.source
        || !this.isRegisteredChannel(channel)) return false;
      const generation = this.#processExecGenerationWithinKernelEntry(channel.pid, entry);
      if (generation instanceof Error) {
        this.#failBlockingRetryProtocol(
          `cannot confirm teardown park generation for pid ${channel.pid}`,
          generation,
        );
      }
      // WHY: Rust exec commit precedes replacement host registration. The
      // old channel must never cancel a successor image's identically numbered
      // TID, even while that old host registration is still observable.
      if (generation !== registration.execGeneration) return false;
      // WHY: a sigsuspend (for example) can still settle on a later SIGCHLD.
      // Merely completing its mailbox leaves the Rust park authoritative:
      // that late decision can erase SIGKILL and publish a second completion.
      // Retire the exact task first, then its host match, BEFORE the marker;
      // the queued cancelled record must not re-enter signal delivery.
      if (!this.#cancelLiveTaskKernelWait(channel, entry)) {
        this.#failBlockingRetryProtocol(
          `could not retire teardown park for pid ${channel.pid}`,
        );
      }
      channel.kernelWaitGeneration = undefined;
    }
    channel.heldResult = undefined;
    const pv = processDataView(channel.source, channel.channelOffset);
    // Queue SIGKILL for the glue's post-syscall __deliver_pending_signal. The
    // syscall handlers may have called dequeueSignalForDelivery, but SIGKILL
    // is never a queued Handler signal, so this slot is ours to set. Zero the
    // handler slot too: SIGKILL is uncatchable, so it must never dispatch a
    // userspace handler — the glue keys off signum==9 and exits before reading
    // the handler, but clearing it keeps this write self-consistent.
    pv.setUint32(CH_SIG_SIGNUM, SIGKILL, true);
    pv.setUint32(CH_SIG_HANDLER, 0, true);
    // Read the still-pending syscall request and complete it with -EINTR.
    const syscallNr = pv.getUint32(CH_SYSCALL, true);
    const origArgs: number[] = [];
    for (let i = 0; i < CH_ARGS_COUNT; i++) {
      origArgs.push(Number(pv.getBigInt64(CH_ARGS + i * CH_ARG_SIZE, true)));
    }
    this.completeChannel(
      channel,
      syscallNr,
      origArgs,
      SYSCALL_ARGS[syscallNr],
      -1,
      EINTR_ERRNO,
      [],
      entry,
    );
    return true;
  }

  /**
   * Schedule re-listen on a channel.
   *
   * Uses queueMicrotask for speed (near-zero delay between syscalls).
   * Every Nth call (relistenBatchSize), yields via setImmediate so timer
   * callbacks (setTimeout/setInterval) can fire — prevents event loop
   * starvation while keeping throughput close to Node.js native setImmediate.
   *
   * The dedicated browser worker sets relistenBatchSize=1 so every relisten
   * is deferred through its MessageChannel-backed setImmediate queue. This
   * lets worker messages and timers interleave with multi-process syscall
   * traffic. Node.js retains the larger native-setImmediate batch.
   */
  private relistenCount = 0;
  /** How many syscalls to process via microtask before yielding to the event
   *  loop via setImmediate. Default 64 is tuned for Node.js. The dedicated
   *  browser worker sets this to 1 so worker messages keep progressing. */
  relistenBatchSize = 64;

  /**
   * When true, use a MessageChannel-based poller to check all channels
   * instead of per-channel Atomics.waitAsync listeners.
   *
   * This avoids a V8 bug where Atomics.waitAsync microtask chains from
   * multiple concurrent processes freeze the main thread. The poller
   * uses MessageChannel for ~0ms dispatch (bypassing the browser's 4ms
   * timer clamp on setTimeout/setInterval), with periodic setTimeout
   * yields every 4ms to keep timers and rendering alive.
   *
   * This remains a legacy opt-in for browser embeddings that run the kernel
   * on the main thread. The dedicated browser worker and Node.js both keep
   * the default event-driven Atomics.waitAsync mode.
   */
  usePolling = false;
  private pollMC: MessageChannel | null = null;
  private pollScheduled = false;
  private pollLastYield = 0;

  /** Start the channel poller. Called automatically when usePolling=true
   *  and a process is registered. */
  private startPolling(): void {
    if (this.pollMC !== null) return;
    this.pollMC = new MessageChannel();
    this.pollMC.port1.onmessage = () => this.pollTick();
    this.pollLastYield = performance.now();
    this.schedulePoll();
  }

  /** Stop the channel poller. Called when all processes are unregistered. */
  private stopPolling(): void {
    if (this.pollMC !== null) {
      this.pollMC.port1.close();
      this.pollMC = null;
      this.pollScheduled = false;
    }
  }

  /** Schedule the next poll tick. Uses MessageChannel for ~0ms dispatch,
   *  with a setTimeout yield every 4ms to prevent timer starvation. */
  private schedulePoll(): void {
    if (this.#kernelFatalError !== null || this.pollScheduled || !this.pollMC) {
      return;
    }
    this.pollScheduled = true;
    const now = performance.now();
    if (now - this.pollLastYield >= 4) {
      // Yield to timers/rendering
      this.pollLastYield = now;
      this.#registerTimeout(() => {
        this.pollScheduled = false;
        this.pollTick();
      }, 0);
    } else {
      this.pollMC.port2.postMessage(null);
    }
  }

  /** Poll all active channels for PENDING syscalls. */
  private pollTick(): void {
    this.pollScheduled = false;
    if (
      this.#kernelFatalError !== null
      || !this.pollMC
      || this.activeChannels.length === 0
    ) {
      return;
    }

    // Snapshot to handle mutations during iteration
    // (attachThreadChannel/removeChannel).
    const channels = this.activeChannels.slice();
    for (const channel of channels) {
      if (!this.isRegisteredChannel(channel)) continue;
      if (channel.handling) continue;
      if (this.loadChannelStatus(channel) === CH_PENDING) {
        channel.handling = true;
        this.handleSyscall(channel);
      }
    }

    this.schedulePoll();
  }

  private relistenChannel(channel: ChannelInfo): void {
    const testHook = this.#scratchBoundaryTestHooks?.relistenChannel;
    if (testHook) {
      testHook(channel);
      return;
    }
    if (this.#kernelFatalError !== null) {
      channel.handling = true;
      return;
    }
    if (channel.heldResult) {
      channel.heldResult.relistenRequested = true;
      return;
    }

    // Clear handling flag so the poller can pick up this channel again
    channel.handling = false;
    if (!this.isRegisteredChannel(channel)) return;
    // In polling mode, don't re-listen — the poller will pick up the next syscall
    if (this.usePolling) return;
    this.relistenCount++;
    const useImmediate = this.relistenCount >= this.relistenBatchSize;
    if (useImmediate) {
      this.relistenCount = 0;
      this.#scheduleImmediateListenerRoot(
        `channel relisten pid=${channel.pid}`,
        () => this.listenOnChannel(channel, true),
      );
    } else {
      this.#scheduleMicrotaskListenerRoot(
        `channel relisten pid=${channel.pid}`,
        () => this.listenOnChannel(channel),
      );
    }
  }

  /**
   * Complete a channel with just return value and errno (no scatter/gather).
   * Used for thread exit where we need to unblock the worker.
   */
  private completeChannelRaw(
    channel: ChannelInfo,
    retVal: number,
    errVal: number,
    entry?: KernelWorkerEntryContext,
    relistenRequested = false,
    exitHandshake: boolean | 'thread' = false,
  ): void {
    if (channel.source instanceof GroupProcessAddressSpace && !entry) {
      this.#runOrDeferKernelEntry('grouped raw completion', next => {
        this.completeChannelRaw(channel, retVal, errVal, next, relistenRequested, exitHandshake);
        return undefined;
      });
      return;
    }
    this.#releaseBlockingRetrySnapshot(channel, entry);
    this.#finishChannelRequest(channel);
    const testHook = this.#scratchBoundaryTestHooks?.completeChannelRaw;
    if (testHook) {
      testHook(channel, retVal, errVal);
      return;
    }
    this.clearSocketTimeout(channel);
    this.clearReadinessWait(channel, entry);
    const prepared: PreparedChannelCompletion = {
      kind: "raw",
      outputWrites: [],
      retVal,
      errVal,
      materialized: false,
      relistenRequested,
      exitHandshake,
    };
    this.materializePreparedChannelCompletion(channel, prepared, entry);
    const ended = this.#hasEnded(channel.pid);
    if (entry) {
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry, channel, prepared);
    } else {
      this.drainAndProcessWakeupEvents(channel, prepared);
    }
    // Its process ended just now, which answered the channel.
    if (!ended && this.#hasEnded(channel.pid)) return;
    if (channel.source instanceof GroupProcessAddressSpace) {
      this.#completeGroupChannel(channel, prepared.retVal, prepared.errVal, entry!, exitHandshake !== false);
    } else if (entry) {
      if (this.#holdIfStopped(channel, entry, prepared)) return;
      entry.deferProtocolEffect(() => { this.publishPreparedChannelCompletion(channel, prepared); });
    } else {
      this.#publishUnlessStopped(channel, prepared);
    }
  }

  /**
   * Publish a raw completion and re-arm its exact mailbox in one ordered host
   * phase when called from a scoped kernel entry.
   */
  private completeChannelRawAndRelisten(
    channel: ChannelInfo,
    retVal: number,
    errVal: number,
    entry?: KernelWorkerEntryContext,
  ): void {
    // WHY: publication and relistening are one protocol transaction. Encoding
    // the relisten request in the prepared completion prevents a publication
    // throw from being followed by a second effect that re-arms a mailbox with
    // incomplete return state.
    this.completeChannelRaw(
      channel,
      retVal,
      errVal,
      entry,
      true,
    );
  }

  /**
   * Handle EAGAIN retry for blocking syscalls.
   * The process stays blocked while we retry asynchronously.
   */
  private resolvePollReadinessIndices(
    pid: number,
    dispatch: PlannedBlockingChannelDispatch,
    entry: KernelWorkerEntryContext,
  ): { pipeIndices: number[]; acceptIndices: number[] } {
    // Prefer kernel_get_fd_pipe_idx which handles both pipes AND sockets.
    // Fall back to kernel_get_socket_recv_pipe for older kernels.
    const getFdPipeIdx = this.#kernelInstanceForEntry(entry).exports.kernel_get_fd_pipe_idx as
      ((pid: number, fd: number) => number) | undefined;
    const getRecvPipe =
      getFdPipeIdx ??
      (this.#kernelInstanceForEntry(entry).exports.kernel_get_socket_recv_pipe as
        ((pid: number, fd: number) => number) | undefined);
    const getAcceptWakeIdx = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_fd_accept_wake_idx as
      ((pid: number, fd: number) => number) | undefined;
    if (!getRecvPipe && !getAcceptWakeIdx)
      return { pipeIndices: [], acceptIndices: [] };

    const nfds = Number(dispatch.adjustedArgs[1] ?? 0);
    if (nfds === 0)
      return { pipeIndices: [], acceptIndices: [] };
    const pollfds = dispatch.plannedScratchWrites.find(
      (write) => write.argIndex === 0,
    );
    const expectedBytes = nfds * STRUCT_SIZE_WASM_POLL_FD;
    if (
      !Number.isSafeInteger(nfds)
      || nfds < 0
      || !Number.isSafeInteger(expectedBytes)
      || !pollfds
      || pollfds.inputBytes === null
      || pollfds.size !== expectedBytes
      || pollfds.inputBytes.byteLength !== expectedBytes
    ) {
      throw new KernelScratchError(
        "poll retry plan has no complete detached pollfd table",
        EIO,
      );
    }

    const indices: number[] = [];
    const acceptIndices: number[] = [];
    const pollView = new DataView(
      pollfds.inputBytes.buffer,
      pollfds.inputBytes.byteOffset,
      pollfds.inputBytes.byteLength,
    );
    const { POLLIN } = POLL_EVENTS;
    for (let i = 0; i < nfds; i++) {
      const pollfdOffset = i * STRUCT_SIZE_WASM_POLL_FD;
      const fd = pollView.getInt32(
        pollfdOffset + WASM_POLL_FD_FD_OFFSET,
        true,
      );
      if (fd < 0) continue;
      const events = pollView.getInt16(
        pollfdOffset + WASM_POLL_FD_EVENTS_OFFSET,
        true,
      );
      if (getRecvPipe) {
        const pipeIdx = getRecvPipe(pid, fd);
        if (pipeIdx >= 0) {
          indices.push(pipeIdx);
        }
      }
      if (getAcceptWakeIdx && (events & POLLIN) !== 0) {
        const acceptIdx = getAcceptWakeIdx(pid, fd);
        if (acceptIdx >= 0) {
          acceptIndices.push(acceptIdx);
        }
      }
    }
    return { pipeIndices: indices, acceptIndices };
  }

  private wakeBlockedAccept(acceptIdx: number): void {
    const matches = Array.from(this.pendingPollRetries.entries()).filter(
      ([, e]) => e.acceptIndices?.includes(acceptIdx),
    );
    for (const [key, entry] of matches) {
      if (this.pendingPollRetries.get(key) !== entry) continue;
      if (entry.timer !== null) {
        this.#cancelRegisteredTimeout(entry.timer);
      }
      this.pendingPollRetries.delete(key);
      if (this.isRegisteredChannel(entry.channel)) {
        this.retrySyscall(entry.channel);
      }
    }
  }

  private wakeBlockedPollRetriesForPipe(
    pipeIdx: number,
    pidFilter?: number,
  ): void {
    // retrySyscall runs handleSyscall synchronously, which can re-insert
    // the same key via pendingPollRetries.set when the kernel returns
    // EAGAIN. JS Map iterators are not snapshots — re-inserted entries
    // appear at the new tail and the iterator yields them, livelocking
    // wakeup-event / poll / poll-register inside one tick. Mirror
    // wakeAllBlockedRetries' snapshot-and-skip-if-replaced pattern.
    const matches = Array.from(this.pendingPollRetries.entries()).filter(
      ([, entry]) =>
        (pidFilter === undefined || entry.channel.pid === pidFilter)
        && entry.pipeIndices.includes(pipeIdx),
    );
    for (const [key, entry] of matches) {
      if (this.pendingPollRetries.get(key) !== entry) continue;
      if (entry.timer !== null) {
        this.#cancelRegisteredTimeout(entry.timer);
      }
      this.pendingPollRetries.delete(key);
      if (this.isRegisteredChannel(entry.channel)) {
        this.retrySyscall(entry.channel);
      }
    }
  }

  /**
   * Public wake helper for host-side pipe writes (TCP bridges, HTTP
   * bridges, etc.). Call this AFTER directly writing into a pipe via
   * `kernel_pipe_write` or `kernel_inject_connection`.
   *
   * In order:
   *   1. Wake any process blocked in read/recv on this pipe
   *      (`pendingPipeReaders`).
   *   2. Wake any process blocked in poll/ppoll/pselect6 whose
   *      `pipeIndices` includes this pipe (`pendingPollRetries`).
   *      Pass `pidFilter` only when ownership cannot be shared. Accepted TCP
   *      pipes omit it because fork children can inherit the same connection.
   *   3. Schedule a broad wake (`scheduleWakeBlockedRetries`) for
   *      everything else.
   *
   * Without step 2, blocked pollers wait for the fallback timer in
   * `handleBlockingRetry` to fire, which is the bug behind PR fixing
   * the WordPress LAMP demo's slow install.php (see commit history).
   */
  public notifyPipeReadable(pipeIdx: number, pidFilter?: number): void {
    this.#runOrDeferKernelEntry(
      `pipe readable notification index=${pipeIdx}`,
      (entry) => {
        this.#notifyPipeReadableWithinKernelEntry(
          pipeIdx,
          pidFilter,
          entry,
        );
        return undefined;
      },
    );
  }

  #notifyPipeReadableWithinKernelEntry(
    pipeIdx: number,
    pidFilter: number | undefined,
    entry: KernelWorkerEntryContext,
  ): void {
    // 0. Transfers parked in the kernel. A host-side write into the pipe
    // (host stdin, a TCP or exchange bridge) queued the kernel's readiness
    // event; settling it lets the kernel re-run those parked calls now
    // rather than at some unrelated later entry.
    this.#requestKernelWaitSettle();
    // 1. Blocked readers
    const readers = this.pendingPipeReaders.get(pipeIdx);
    if (readers && readers.length > 0) {
      this.pendingPipeReaders.delete(pipeIdx);
      for (const reader of readers) {
        if (this.isRegisteredChannel(reader.channel)) {
          this.retrySyscall(reader.channel);
        }
      }
    }
    // 2. Blocked pollers watching this pipe.
    this.wakeBlockedPollRetriesForPipe(pipeIdx, pidFilter);
    // 3. Broad wake for any other pending retries
    this.scheduleWakeBlockedRetries(entry);
  }

  /**
   * Public wake helper for host-side pipe reads (response pump in
   * the TCP/HTTP bridges). Call this AFTER directly reading data
   * from a pipe so any process blocked writing because the pipe was
   * full, or polling that pipe for writability, can resume. A broad
   * wake still runs for wait classes without pipe identities.
   */
  public notifyPipeWritable(pipeIdx: number): void {
    this.#runOrDeferKernelEntry(
      `pipe writable notification index=${pipeIdx}`,
      (entry) => {
        this.#notifyPipeWritableWithinKernelEntry(pipeIdx, entry);
        return undefined;
      },
    );
  }

  #notifyPipeWritableWithinKernelEntry(
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): void {
    // Kernel-parked writers too; see #notifyPipeReadableWithinKernelEntry.
    this.#requestKernelWaitSettle();
    const writers = this.pendingPipeWriters.get(pipeIdx);
    if (writers && writers.length > 0) {
      this.pendingPipeWriters.delete(pipeIdx);
      for (const writer of writers) {
        if (this.isRegisteredChannel(writer.channel)) {
          this.retrySyscall(writer.channel);
        }
      }
    }
    this.wakeBlockedPollRetriesForPipe(pipeIdx);
    this.scheduleWakeBlockedRetries(entry);
  }

  /** Cancel all pending poll retries for a given pid (used during cleanup) */
  private cleanupPendingPollRetries(pid: number): void {
    for (const [key, entry] of this.pendingPollRetries) {
      if (entry.channel.pid === pid) {
        if (entry.timer) this.#cancelRegisteredTimeout(entry.timer);
        this.pendingPollRetries.delete(key);
      }
    }
  }

  /** Cancel all pending select/pselect retries for a given pid. */
  private cleanupPendingSelectRetries(pid: number): void {
    for (const [key, entry] of this.pendingSelectRetries) {
      if (entry.channel.pid === pid) {
        if (entry.timer !== null) {
          this.#cancelRegisteredTimeout(entry.timer);
          clearImmediate(entry.timer);
        }
        this.pendingSelectRetries.delete(key);
      }
    }
  }

  /**
   * Publish every result the kernel decided for a parked channel, then keep
   * the one host timer that re-enters the kernel at its next park deadline.
   *
   * The kernel owns these waits (see `wait_completion_wire` in crates/shared):
   * the drain export itself expires due deadlines and applies pending
   * signals, so this method makes no decision. The timer is armed for the
   * kernel's *relative* answer, so the host never computes in the kernel's
   * clock domain; a timer that fires early drains nothing and re-arms.
   * That timer also serves armed timerfds (`fromKernelTimer`): their expiry
   * is a readiness event the kernel accounts here and the wake drain below
   * delivers to the waits this host keeps blocked.
   */
  #settleKernelWaitsWithinKernelEntry(
    entry: KernelWorkerEntryContext,
    fromKernelTimer = false,
  ): void {
    const MAX_RECORDS = 64;
    const bufSize = MAX_RECORDS * WAIT_COMPLETION_RECORD_BYTES;
    const records: DataView[] = [];
    for (;;) {
      const bytes = this.#requireMainScratchRegion().withLease((lease) => {
        const count = this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_drain_wait_completions",
          [lease.exportPointer(0, bufSize), bufSize, MAX_RECORDS],
        );
        if (!Number.isSafeInteger(count) || count < 0 || count > MAX_RECORDS) {
          throw new KernelScratchError(
            `wait completion drain returned invalid count ${count}`,
            EIO,
          );
        }
        return lease.copyOut(0, count * WAIT_COMPLETION_RECORD_BYTES);
      });
      for (let off = 0; off < bytes.byteLength; off += WAIT_COMPLETION_RECORD_BYTES) {
        records.push(new DataView(bytes.buffer, bytes.byteOffset + off));
      }
      if (bytes.byteLength < bufSize) break;
    }
    const F = WAIT_COMPLETION_FIELDS;
    for (const record of records) {
      const generation = Number(record.getBigUint64(F.generation.offset, true));
      const pid = record.getUint32(F.pid.offset, true);
      const tid = record.getUint32(F.tid.offset, true);
      const value = record.getInt32(F.value.offset, true);
      const flags = record.getUint32(F.flags.offset, true);
      if ((flags & WAIT_COMPLETION_FLAGS.ended) !== 0) {
        this.#processEndedWithinKernelEntry(pid, tid, value, entry);
        continue;
      }
      // Invariant 1 of wait_queue.rs: publish only into the exact park. A
      // channel that exec'd, exited or completed otherwise no longer carries
      // this generation, so a stale decision cannot reach a later request.
      const channel = this.processes.get(pid)?.channels.find(
        (candidate) => candidate.kernelWaitGeneration === generation
          && this.guestTidForChannel(candidate) === tid,
      );
      if (!channel || !this.isRegisteredChannel(channel)) continue;
      channel.kernelWaitGeneration = undefined;
      if ((flags & WAIT_COMPLETION_FLAGS.continued) !== 0) {
        this.#goOnWithinKernelEntry(channel, entry);
        continue;
      }
      // The kernel already published this result into the channel and woke
      // the task (host_publish_wait_completion). Retire what
      // completeChannelRaw would, without publishing a second time.
      if ((flags & WAIT_COMPLETION_FLAGS.published) !== 0) {
        this.#releaseBlockingRetrySnapshot(channel, entry);
        this.#finishChannelRequest(channel);
        this.clearSocketTimeout(channel);
        this.clearReadinessWait(channel, entry);
        entry.deferProtocolEffect(() => {
          channel.handling = false;
          if (this.isRegisteredChannel(channel)) this.relistenChannel(channel);
        });
        continue;
      }
      if ((flags & WAIT_COMPLETION_FLAGS.cancelled) !== 0) {
        this.pendingCancels.delete(channel);
      }
      this.#dequeueSignalForDelivery(
        channel,
        entry,
        (flags & WAIT_COMPLETION_FLAGS.suppressRestart) !== 0,
      );
      if (this.#finishSignalTermination(channel, entry)) continue;
      // Kernel-decided waits bypass ordinary marshalled completion.
      this.completeChannelRawAndRelisten(
        channel,
        value,
        value < 0 ? -value : 0,
        entry,
      );
    }

    if (fromKernelTimer) {
      // The deadline may be a timerfd's. Collecting completions above
      // accounted its expiry in the kernel, which queued an untargeted
      // readiness record; drain it now so the epoll/poll/select/read waits
      // this host keeps blocked retry at the deadline. No syscall completion
      // is guaranteed to drain it sooner. Re-arm only after that drain: the
      // kernel answers 0 once for an undrained expiry record, which would
      // only schedule a second, empty pass.
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
    }
    this.#armKernelWaitTimer((this.#kernelInstanceForEntry(entry).exports
      .kernel_wait_next_timeout_ns as () => bigint)());
  }

  /** Keep the one host timer at the kernel's earliest park deadline. */
  #armKernelWaitTimer(nextNs: bigint): void {
    if (nextNs < 0n) return;
    const delayMs = Math.min(Number((nextNs + 999_999n) / 1_000_000n), 2_147_483_647);
    const dueAt = performance.now() + delayMs;
    if (this.#kernelWaitTimer !== undefined) {
      if (this.#kernelWaitDueAt <= dueAt) return;
      this.#cancelRegisteredTimeout(this.#kernelWaitTimer);
    }
    this.#kernelWaitDueAt = dueAt;
    this.#kernelWaitTimer = this.#registerTimeout(() => {
      this.#kernelWaitTimer = undefined;
      this.#runOrDeferKernelEntry("kernel wait deadline", (timerEntry) => {
        this.#settleKernelWaitsWithinKernelEntry(timerEntry, true);
        return undefined;
      });
    }, delayMs);
  }

  /**
   * Drain kernel wakeup events and process readiness/lifecycle wakeups.
   * Called after each syscall completion. The kernel pushes events from
   * PipeBuffer operations, listener backlog changes, and datagram send-state
   * changes such as capacity, association, shutdown, close, or unlink.
   * (Advisory-lock changes re-execute kernel-parked lock requests inside the
   * kernel; the host only collects the resulting completions.)
   */
  private drainAndProcessWakeupEvents(channel?: ChannelInfo, completion?: PreparedChannelCompletion): void {
    this.#runOrDeferKernelEntry(
      "kernel wake-event drain",
      (entry) => {
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry, channel, completion);
        return undefined;
      },
      // Two drains can become one, but not two completions.
      completion ?? this,
    );
  }

  /** `completion` is what the thread of `channel` gets next. Before the kernel
   * settles anything it exchanges what that process shares with others. */

  #drainAndProcessWakeupEventsWithinKernelEntry(
    entry: KernelWorkerEntryContext,
    channel?: ChannelInfo,
    completion?: PreparedChannelCompletion,
  ): void {
    // The kernel retains this coalesced flag until it is consumed. With no
    // parked waiters, leave it there rather than adding a scoped export call
    // to every syscall. A new wait checks authoritative readiness before it
    // parks, and subsequent drains consume the retained notification.
    let ptyReadinessChanged = false;
    if (
      this.pendingPollRetries.size > 0 || this.pendingSelectRetries.size > 0
      || this.pendingPipeReaders.size > 0 || this.pendingPipeWriters.size > 0
    ) {
      const takePtyReadiness = this.#kernelInstanceForEntry(entry).exports
        .kernel_take_pty_readiness_changed as (() => number) | undefined;
      ptyReadinessChanged = takePtyReadiness?.() === 1;
    }
    if (ptyReadinessChanged) {
      // PTY waits must not sit behind an already scheduled broad wake. Retry
      // them as soon as this scope is revoked.
      entry.deferProtocolEffect(() => {
        this.wakeAllBlockedRetries();
      });
    }
    // Kandelo exchange: only while the host has exchange activity, so idle
    // machines add no export call per syscall.
    if (this.#exchangeActive()) {
      const takePending = this.#kernelInstanceForEntry(entry).exports
        .kernel_exchange_take_pending as (() => number) | undefined;
      if (takePending?.() === 1) this.#drainExchangeNotificationsWithinKernelEntry(entry);
    }
    const instance = this.#kernelInstanceForEntry(entry);
    if (!hasValidatedKernelEntryExport(instance, "kernel_drain_wakeup_events")) return;
    const exports = instance.exports;
    // Rust settles parked waits and reports whether any record is queued.
    // Lease scratch for the drain only when it is, which is rare: most
    // syscalls change no wait and queue nothing.
    const settleFn = exports.kernel_settle_wakeup_events as ((completing: number) => number) | undefined;
    // A thread of an image that exec replaced has no part in it any more.
    const completing = channel && this.processes.get(channel.pid)?.source === channel.source ? channel.pid : 0;
    const settled = settleFn ? settleFn(completing) : WAKEUP_SETTLED_STOPPED | 1;
    if (completion && (settled & WAKEUP_SETTLED_NOT_SHARED) !== 0) {
      completion.retVal = -EIO;
      completion.errVal = EIO;
    }
    this.#someoneStopped = (settled & WAKEUP_SETTLED_STOPPED) !== 0;
    const queued = settled & ~(WAKEUP_SETTLED_STOPPED | WAKEUP_SETTLED_NOT_SHARED);

    const MAX_EVENTS = 256;
    const bufSize = MAX_EVENTS * WAKEUP_EVENT_RECORD_BYTES;

    // Own the complete batch before acting on any event. STOPPED/CONTINUED
    // processing can send SIGCHLD and complete a parent wait, both of which
    // reuse this scratch allocation.
    const events: OwnedKernelWakeEvent[] = [];
    for (; queued !== 0;) {
      const batch = this.#requireMainScratchRegion().withLease((lease) => {
        const count = this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_drain_wakeup_events",
          [
            lease.exportPointer(0, bufSize),
            bufSize,
            MAX_EVENTS,
          ],
        );
        if (
          !Number.isSafeInteger(count)
          || count > MAX_EVENTS
        ) {
          throw new KernelScratchError(
            `kernel wake drain returned invalid event count ${count}`,
            EIO,
          );
        }
        return {
          count,
          bytes: count > 0
            ? lease.copyOut(0, count * WAKEUP_EVENT_RECORD_BYTES)
            : new Uint8Array(0),
        };
      });
      const { count } = batch;
      if (count <= 0) break;
      for (let i = 0; i < count; i++) {
        const off = i * WAKEUP_EVENT_RECORD_BYTES;
        const idxOffset = off + WAKEUP_EVENT_FIELDS.idx.offset;
        events.push({
          wakeIdx:
            (batch.bytes[idxOffset] |
              (batch.bytes[idxOffset + 1] << 8) |
              (batch.bytes[idxOffset + 2] << 16) |
              (batch.bytes[idxOffset + 3] << 24)) >>>
            0,
          wakeType:
            batch.bytes[off + WAKEUP_EVENT_FIELDS.wakeType.offset]
            | (batch.bytes[off + WAKEUP_EVENT_FIELDS.wakeType.offset + 1] << 8),
        });
      }
      if (count < MAX_EVENTS) break;
    }
    if (events.length === 0 && !ptyReadinessChanged) return;

    let needBroadWake = false;
    let needDatagramWriterWake = false;
    let needWaitCompletionDrain = false;
    let needDeviceNotices = false;

    for (const { wakeIdx, wakeType } of events) {
      // A reserved index names no pipe. fenceReady (a fence signaled)
      // falls through as a readable record, whose only effect is the broad
      // retry.
      if (wakeIdx === WAKEUP_EVENT_RESERVED_INDICES.deviceNotice) {
        needDeviceNotices = true;
        continue;
      }
      if (wakeType & WAKEUP_EVENT_TYPES.waitComplete) {
        needWaitCompletionDrain = true;
      }
      if (wakeType & WAKEUP_EVENT_TYPES.processStopped) {
        this.#wakeParentForSigchld(this.getParentPid(wakeIdx, entry), entry);
      }

      if (wakeType & WAKEUP_EVENT_TYPES.processContinued) {
        // The kernel lets its held threads go on with the completions below.
        needWaitCompletionDrain = true;
        this.#resumeGroupedChannels(wakeIdx, entry);
        this.#wakeParentForSigchld(this.getParentPid(wakeIdx, entry), entry);
      }

      if (wakeType & WAKEUP_EVENT_TYPES.readable) {
        // Pipe became readable — wake pending readers on this pipe
        const readers = this.pendingPipeReaders.get(wakeIdx);
        if (readers && readers.length > 0) {
          this.pendingPipeReaders.delete(wakeIdx);
          for (const reader of readers) {
            if (this.isRegisteredChannel(reader.channel)) {
              this.retrySyscall(reader.channel);
            }
          }
        }
      }

      if (wakeType & WAKEUP_EVENT_TYPES.writable) {
        // A reader drained (or closed) a host stdin pipe: feed it more.
        if (this.#hostStdinPipes.has(wakeIdx)) {
          this.#pumpHostStdin(wakeIdx, entry);
        }
        // Pipe became writable — wake pending writers on this pipe
        const writers = this.pendingPipeWriters.get(wakeIdx);
        if (writers && writers.length > 0) {
          this.pendingPipeWriters.delete(wakeIdx);
          for (const writer of writers) {
            if (this.isRegisteredChannel(writer.channel)) {
              this.retrySyscall(writer.channel);
            }
          }
        }
      }

      if (
        wakeType
        & (WAKEUP_EVENT_TYPES.readable | WAKEUP_EVENT_TYPES.writable)
      ) {
        this.wakeBlockedPollRetriesForPipe(wakeIdx);
      }

      if (wakeType & WAKEUP_EVENT_TYPES.accept) {
        this.wakeBlockedAccept(wakeIdx);
      }

      if (wakeType & WAKEUP_EVENT_TYPES.datagramWritable) {
        // Datagram queues have no pipe token that identifies every blocked
        // sender. Retry generic blocked writes synchronously so a short
        // SO_SNDTIMEO cannot win after the send has become ready or acquired
        // an immediate error. Poll, select, and epoll use the broad path
        // below.
        needDatagramWriterWake = true;
      }

      if (
        wakeType &
        (WAKEUP_EVENT_TYPES.readable
          | WAKEUP_EVENT_TYPES.writable
          | WAKEUP_EVENT_TYPES.accept
          | WAKEUP_EVENT_TYPES.datagramWritable)
      ) {
        needBroadWake = true;
      }
    }

    // Any kernel readiness event may affect poll/select retries. Every one
    // of them retries through the ordinary path, including a ppoll/pselect6
    // that installed a temporary signal mask.
    //
    // WHY masked waits are not held back: they used to be, by 50 ms, so that
    // a signal a peer sent just AFTER its write ("write, then kill") would
    // land before the wait returned readiness. POSIX does not ask for that
    // order. pselect() and ppoll() must install the mask and wait as one
    // atomic step, so a signal that the mask unblocks and that is pending or
    // generated while the call is blocked interrupts it (EINTR). Once a
    // descriptor is ready the call may complete instead, restoring the
    // caller's mask; a signal generated afterwards stays pending until the
    // caller unblocks it (XSH 2.4.1). Nothing can be lost here: the kernel
    // keeps the temporary mask installed for as long as the wait is parked,
    // and generating a signal retries parked waits at once (the
    // kill/tkill/rt_sigqueueinfo branch of syscall completion, and
    // sendSignalToProcess for host-originated signals). The delay fixed no
    // conformance case once the Sortix runners stopped claiming Kandelo
    // lacks SIGSTOP, and it cost every shell at a prompt -- bash waits for
    // input in a masked pselect6 -- up to 50 ms per keystroke.
    if (needDeviceNotices) this.#drainDeviceNoticesWithinKernelEntry(entry);
    if (needWaitCompletionDrain) {
      this.#settleKernelWaitsWithinKernelEntry(entry);
    }
    if (needDatagramWriterWake) {
      this.wakeBlockedFallbackWriters();
    }
    if (needBroadWake) {
      this.scheduleWakeBlockedRetries(entry);
    }
  }

  /** Retry write-like fallback entries that have no targetable pipe token. */
  private wakeBlockedFallbackWriters(): void {
    const matches = Array.from(this.pendingPollRetries.entries()).filter(
      ([, entry]) => entry.isWriteRetry,
    );
    for (const [key, entry] of matches) {
      if (this.pendingPollRetries.get(key) !== entry) continue;
      this.pendingPollRetries.delete(key);
      if (entry.timer !== null) this.#cancelRegisteredTimeout(entry.timer);
      if (this.isRegisteredChannel(entry.channel)) {
        this.retrySyscall(entry.channel);
      }
    }
  }

  /**
   * Schedule a microtask to wake all blocked poll/pselect6 retries.
   * Coalesced via wakeScheduled flag — multiple calls within the same
   * microtask batch result in only one wake cycle. This catches cross-process
   * pipe writes, socket connections, and other state changes that unblock
   * another process's pending poll/select.
   */
  private scheduleWakeBlockedRetries(
    entry?: KernelWorkerEntryContext,
  ): void {
    const testHook =
      this.#scratchBoundaryTestHooks?.scheduleWakeBlockedRetries;
    if (testHook) {
      testHook();
      return;
    }
    const schedule = (): undefined => {
      if (this.wakeScheduled) return undefined;
      if (this.pendingPollRetries.size === 0 && this.pendingSelectRetries.size === 0 && this.pendingPipeReaders.size === 0 && this.pendingPipeWriters.size === 0) return undefined;
      this.wakeScheduled = true;
      // Use setImmediate (not queueMicrotask) so that timer callbacks
      // (setTimeout/setInterval) can interleave.  In browsers, microtask
      // chains from queueMicrotask starve all macrotasks, breaking progress
      // updates and timeouts.  setImmediate goes through the polyfill which
      // yields to the timer queue periodically.
      setImmediate(() => {
        this.wakeScheduled = false;
        this.wakeAllBlockedRetries();
      });
      return undefined;
    };
    // WHY: scheduler callbacks are host effects and must not run while Rust
    // owns mutable kernel state. Their retry operations enter through fresh
    // public roots after this exact scope has been revoked.
    if (entry) entry.deferProtocolEffect(schedule);
    else schedule();
  }

  /**
   * Wake all blocked poll/pselect6 retries by cancelling their setImmediate
   * timers and immediately re-executing the syscalls.
   */
  private wakeAllBlockedRetries(): void {
    // Snapshot and clear — retries may re-add themselves if still not ready
    const pollEntries = Array.from(this.pendingPollRetries.entries());
    const selectEntries = Array.from(this.pendingSelectRetries.entries());
    this.pendingPollRetries.clear();
    this.pendingSelectRetries.clear();

    for (const [_key, entry] of pollEntries) {
      if (!this.isRegisteredChannel(entry.channel)) continue;
      if (entry.timer !== null) {
        this.#cancelRegisteredTimeout(entry.timer);
      }
      this.retrySyscall(entry.channel);
    }

    for (const [, entry] of selectEntries) {
      if (!this.isRegisteredChannel(entry.channel)) continue;
      // Cancel both setTimeout and setImmediate handles (one will be a no-op)
      this.#cancelRegisteredTimeout(entry.timer);
      clearImmediate(entry.timer);
      // Re-dispatch to the right handler — SYS_SELECT and SYS_PSELECT6 have
      // different time-struct shapes (timeval vs timespec).
      this.retrySyscall(entry.channel);
    }

    // Also wake all pending pipe readers — a cross-process write may have
    // made data available on pipes that readers are waiting on.
    if (this.pendingPipeReaders.size > 0) {
      const pipeEntries = Array.from(this.pendingPipeReaders.entries());
      this.pendingPipeReaders.clear();
      for (const [, readers] of pipeEntries) {
        for (const reader of readers) {
          if (this.isRegisteredChannel(reader.channel)) {
            this.retrySyscall(reader.channel);
          }
        }
      }
    }

    // Also wake all pending pipe writers — a cross-process read may have
    // drained pipe buffer space that writers are waiting on.
    if (this.pendingPipeWriters.size > 0) {
      const writerEntries = Array.from(this.pendingPipeWriters.entries());
      this.pendingPipeWriters.clear();
      for (const [, writers] of writerEntries) {
        for (const writer of writers) {
          if (this.isRegisteredChannel(writer.channel)) {
            this.retrySyscall(writer.channel);
          }
        }
      }
    }
  }

  /**
   * Remove a process's entries from pendingPipeReaders.
   * Called during process cleanup.
   */
  private cleanupPendingPipeReaders(pid: number): void {
    for (const [pipeIdx, readers] of this.pendingPipeReaders) {
      const filtered = readers.filter(r => r.pid !== pid);
      if (filtered.length === 0) {
        this.pendingPipeReaders.delete(pipeIdx);
      } else {
        this.pendingPipeReaders.set(pipeIdx, filtered);
      }
    }
  }

  private cleanupPendingPipeWriters(pid: number): void {
    for (const [pipeIdx, writers] of this.pendingPipeWriters) {
      const filtered = writers.filter(w => w.pid !== pid);
      if (filtered.length === 0) {
        this.pendingPipeWriters.delete(pipeIdx);
      } else {
        this.pendingPipeWriters.set(pipeIdx, filtered);
      }
    }
  }

  /**
   * Cancel a pending socket timeout timer for a channel.
   */
  private clearSocketTimeout(channel: ChannelInfo): void {
    const timer = this.socketTimeoutTimers.get(channel);
    if (timer !== undefined) {
      this.#cancelRegisteredTimeout(timer);
      this.socketTimeoutTimers.delete(channel);
    }
  }

  /**
   * Milliseconds left on this channel's kernel-owned wait deadline, arming it
   * on the first call for this wait.
   *
   * Returns `WAIT_REMAINING_INFINITE` when the call asked for no timeout, and
   * `0` once the deadline has passed. `timeoutMs <= 0` never arms anything:
   * zero is the caller's own non-blocking probe, handled before this point,
   * and a negative timeout means block forever.
   *
   * The kernel holds the deadline on `CLOCK_MONOTONIC`. This used to be
   * `Date.now() + timeoutMs` compared against `Date.now()`, which made every
   * timeout in the machine move with the system clock.
   */
  private waitRemainingMs(
    channel: ChannelInfo,
    timeoutMs: number,
    kind: number,
    entry?: KernelWorkerEntryContext,
  ): number {
    const testHook = this.#scratchBoundaryTestHooks?.getReadinessDeadline;
    if (testHook) {
      // The hook still speaks absolute wall-clock deadlines, which is what
      // the tests that install it assert on.
      const deadline = testHook(channel, timeoutMs);
      if (deadline <= 0) return WAIT_REMAINING_INFINITE;
      return Math.max(deadline - Date.now(), 0);
    }
    if (timeoutMs <= 0) return WAIT_REMAINING_INFINITE;
    if (channel.waitHandle === undefined) {
      const open = this.#kernelInstanceForEntry(entry).exports
        .kernel_wait_deadline_open as
        | ((pid: number, tid: number, kind: number, timeoutMs: bigint) => bigint)
        | undefined;
      if (typeof open !== "function") {
        throw new Error(
          "kernel.wasm does not export kernel_wait_deadline_open",
        );
      }
      const handle = open(
        channel.pid,
        this.guestTidForChannel(channel) ?? 0,
        kind,
        BigInt(Math.floor(timeoutMs)),
      );
      if (handle <= 0n) {
        throw new Error(
          `kernel_wait_deadline_open failed with errno ${-handle}`,
        );
      }
      channel.waitHandle = handle;
      return timeoutMs;
    }
    return this.#waitRemainingMsForHandle(channel.waitHandle, entry);
  }

  /**
   * Ask the kernel how long is left on an armed handle.
   *
   * A handle the kernel does not know is a protocol failure, not "no
   * deadline": reading it as infinite would turn the caller's finite timeout
   * into a wait that never ends, with nothing anywhere reporting why.
   */
  #waitRemainingMsForHandle(
    handle: bigint,
    entry?: KernelWorkerEntryContext,
  ): number {
    const remaining = this.#kernelInstanceForEntry(entry).exports
      .kernel_wait_deadline_remaining_ns as
      | ((handle: bigint) => bigint)
      | undefined;
    if (typeof remaining !== "function") {
      throw new Error(
        "kernel.wasm does not export kernel_wait_deadline_remaining_ns",
      );
    }
    const ns = remaining(handle);
    if (ns === WAIT_NO_DEADLINE) return WAIT_REMAINING_INFINITE;
    if (ns < 0n) {
      throw new Error(
        `kernel_wait_deadline_remaining_ns(${handle}) failed with errno ${-ns}`,
      );
    }
    if (ns === 0n) return 0;
    // Round up: a sub-millisecond remainder is still time left to wait, and
    // rounding it to zero would report a timeout that has not happened.
    return Math.max(1, Math.ceil(Number(ns) / 1_000_000));
  }

  /** Retire this channel's kernel-owned wait deadline, if it has one. */
  private closeWaitDeadline(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
  ): void {
    const handle = channel.waitHandle;
    if (handle === undefined) return;
    channel.waitHandle = undefined;
    const instance = this.#kernelInstanceIfAvailableForEntry(entry);
    if (!instance) return;
    const close = instance.exports.kernel_wait_deadline_close as
      | ((handle: bigint) => number)
      | undefined;
    if (typeof close === "function") close(handle);
  }

  /**
   * Clear readiness deadline and any still-parked retry for a completed call.
   *
   * `entry` is required wherever one is active: the kernel entry gate refuses
   * an unbound export call while a kernel entry is open, so retiring the wait
   * has to go through that entry's bound facade.
   */
  private clearReadinessWait(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
  ): void {
    this.closeWaitDeadline(channel, entry);
    channel.readinessFinalCheck = undefined;

    const pollEntry = this.pendingPollRetries.get(channel);
    if (pollEntry) {
      if (pollEntry.timer !== null) this.#cancelRegisteredTimeout(pollEntry.timer);
      this.pendingPollRetries.delete(channel);
    }

    const selectEntry = this.pendingSelectRetries.get(channel);
    if (selectEntry) {
      if (selectEntry.timer !== null) {
        this.#cancelRegisteredTimeout(selectEntry.timer);
        clearImmediate(selectEntry.timer);
      }
      this.pendingSelectRetries.delete(channel);
    }
  }

  /**
   * Remove a channel from pending pipe readers (all pipes).
   * Called when a socket timeout fires to clean up the reader registration.
   */
  private removePendingPipeReader(channel: ChannelInfo): void {
    if (!this.pendingPipeReaders) return;
    for (const [pipeIdx, readers] of this.pendingPipeReaders) {
      const filtered = readers.filter((r) => r.channel !== channel);
      if (filtered.length === 0) {
        this.pendingPipeReaders.delete(pipeIdx);
      } else if (filtered.length !== readers.length) {
        this.pendingPipeReaders.set(pipeIdx, filtered);
      }
    }
  }

  /**
   * Remove a channel from pending pipe writers (all pipes).
   */
  private removePendingPipeWriter(channel: ChannelInfo): void {
    if (!this.pendingPipeWriters) return;
    for (const [pipeIdx, writers] of this.pendingPipeWriters) {
      const filtered = writers.filter((w) => w.channel !== channel);
      if (filtered.length === 0) {
        this.pendingPipeWriters.delete(pipeIdx);
      } else if (filtered.length !== writers.length) {
        this.pendingPipeWriters.set(pipeIdx, filtered);
      }
    }
  }

  /**
   * Retry the exact write/writev mailbox selected for a caught signal.
   *
   * PCM backpressure uses the generic writable-token registry, but the signal
   * path historically retried only poll-timer entries. Leaving a PCM writer
   * here meant its handler could not run until the audio clock happened to
   * make the original write succeed. Re-entering the kernel lets it return
   * EINTR before progress, or preserve a short successful write if capacity
   * became available concurrently.
   */
  private retryPendingWriterForCaughtSignal(pid: number, tid: number): boolean {
    for (const writers of this.pendingPipeWriters.values()) {
      const writer = writers.find(({ channel }) => {
        if (
          channel.pid !== pid ||
          this.guestTidForChannel(channel) !== tid
        ) {
          return false;
        }
        const syscallNr = processDataView(channel.source, channel.channelOffset).getUint32(CH_SYSCALL, true);
        return syscallNr === SYS_WRITE || syscallNr === SYS_WRITEV;
      });
      if (!writer) continue;

      this.removePendingPipeWriter(writer.channel);
      if (this.isRegisteredChannel(writer.channel)) {
        this.retrySyscall(writer.channel);
      }
      return true;
    }
    return false;
  }

  /**
   * SYS_THREAD_CANCEL — wake a thread that is blocked in a cancellation-point
   * syscall so its glue (__syscall_cp) can observe the pending cancel flag
   * and run pthread_exit(PTHREAD_CANCELED).
   *
   * The guest pthread_cancel() overlay has already atomically set
   * target->cancel = 1 in shared memory before calling this syscall — see
   * libc/musl-overlay/src/thread/wasm32posix/pthread_cancel.c for the full flow.
   *
   * This handler's sole job is to force the target out of its Atomics.wait32
   * on CH_STATUS (if blocked). Strategy depends on what the target is
   * waiting on:
   *
   *   - a kernel-owned park (futex): the kernel's exact-task cleanup ends
   *     it with -EINTR; the host publishes that completion.
   *   - nanosleep/clock_nanosleep and rt_sigtimedwait: cancel the exact timer,
   *     discard any retained deadline/output state, and complete with -EINTR.
   *   - pipe read/write blocked on pendingPipeReaders/Writers: remove the
   *     registration and complete the channel with -EINTR.
   *   - poll/select/advisory-lock waits scheduled with a retry timer: clear
   *     the timer and complete with -EINTR.
   *   - wait-family child waits: remove the exact waiter and complete with
   *     -EINTR.
   *   - otherwise (not blocked, or already completed): no-op. The target
   *     will observe self->cancel on its next cancel-point entry.
   *
   * The self-target form is also libc's exact post-handler cleanup for a
   * non-restarted ppoll/pselect and for sigsuspend/pause. It retires only the
   * caller's Rust-owned wait state, then checks signals made deliverable by
   * final mask restoration.
   *
   * The caller's own syscall always succeeds with 0.
   */
  private handleThreadCancel(
    channel: ChannelInfo,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
  ): void {
    const targetTid = origArgs[0];
    const callerTid = this.guestTidForChannel(channel);
    const registration = this.processes.get(channel.pid);

    // pthread_cancel(self) is resolved entirely in libc and never emits this
    // syscall. Reserve the self-target form for libc's post-handler decision:
    // a non-restarted ppoll/pselect or a completed sigsuspend/pause uses it to
    // consume the exact Rust-owned saved mask only after preserving the
    // replacement mask through handler return. This is an ordinary existing
    // cleanup operation, not a second signal-mask owner or a new channel
    // protocol field.
    if (targetTid === callerTid) {
      if (!this.#cancelLiveTaskKernelWait(channel, entry)) {
        this.#failBlockingRetryProtocol(
          "self wait cancellation could not restore exact task state",
        );
      }
      this.#dequeueSignalForDelivery(channel, entry);
      if (this.#finishSignalTermination(channel, entry)) return;
      this.completeChannelRawAndRelisten(channel, 0, 0, entry);
      return;
    }

    // Always complete the caller's syscall first so pthread_cancel returns.
    this.completeChannelRawAndRelisten(channel, 0, 0, entry);

    if (!registration) return;

    // Resolve target channel: only the exact main channel may use pid as its
    // task identity. Every pthread channel must retain its kernel-allocated
    // TID mapping; silently treating an unmapped channel as the leader would
    // let host transport metadata redirect cancellation to another task.
    let target: ChannelInfo | undefined;
    for (const ch of registration.channels) {
      const effectiveTid = this.guestTidForChannel(ch);
      if (effectiveTid === targetTid) {
        target = ch;
        break;
      }
    }
    if (!target) return;

    // Arm the host-side pre-enqueue guard used by wait, sleep, a kernel park,
    // and FIFO open.
    // The guest pthread_t cancel bit remains authoritative for untracked
    // operations and is checked by __syscall_cp before/after their next
    // cancellation point.
    this.pendingCancels.add(target);
    // A thread asleep in a direct syscall (in-thread kernel) has no channel
    // request here; the kernel marks and wakes its descriptor.
    (this.#kernelInstanceForEntry(entry).exports.kernel_direct_cancel_task as
      ((pid: number, tid: number) => void) | undefined)?.(channel.pid, targetTid);
    const activeTargetRequest = this.activeChannelRequests.get(target);
    if (isWakeableCancellationPoint(activeTargetRequest)) {
      // Only a request that came through __syscall_cp may validate and retire
      // the exact task before cancellation publication. A plain syscall using
      // the same number must remain parked and keep its state unchanged.
      if (
        !this.#cancelLiveTaskKernelWait(
          target,
          entry,
        )
      ) {
        this.#failBlockingRetryProtocol(
          `cancellation cleanup failed for syscall ${activeTargetRequest.syscallNr}`,
        );
      }
    }

    // If the target has already parked in a tracked blocking wait, wake
    // it so its natural completion path runs and the guest sees the
    // cancel in __syscall_cp_check. Doing the wake via the same mechanism
    // the wait uses (cancelling the
    // retry timer, etc.) avoids racing against the handler's own
    // completion path — we never write the channel directly here.

    // 1) A kernel-owned park (futex, sleep): the exact-task cleanup above
    //    already ended it with EINTR inside the kernel. Collect that decision.
    if (target.kernelWaitGeneration !== undefined) {
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return;
    }

    // 4) Poll/ppoll retry timer — retire the tracked retry and complete the
    //    exact cancellation point with EINTR.
    const pollEntry = this.pendingPollRetries.get(target);
    if (isWakeableCancellationPoint(pollEntry)) {
      this.pendingCancels.delete(target);
      if (pollEntry.timer !== null) this.#cancelRegisteredTimeout(pollEntry.timer);
      this.pendingPollRetries.delete(target);
      this.completeChannelRawAndRelisten(
        target,
        -EINTR_ERRNO,
        EINTR_ERRNO,
        entry,
      );
      return;
    }

    // 6) Select/pselect retry timer.
    const selEntry = this.pendingSelectRetries.get(target);
    if (isWakeableCancellationPoint(selEntry)) {
      this.pendingCancels.delete(target);
      this.#cancelRegisteredTimeout(selEntry.timer);
      clearImmediate(selEntry.timer);
      this.pendingSelectRetries.delete(target);
      this.completeChannelRawAndRelisten(
        target,
        -EINTR_ERRNO,
        EINTR_ERRNO,
        entry,
      );
      return;
    }

    // 7) Pipe/socket reader/writer registration — unregister and wake.
    let wokePipe = false;
    for (const [pipeIdx, readers] of this.pendingPipeReaders) {
      const filtered = readers.filter(
        (reader) =>
          reader.channel !== target
          || !isWakeableCancellationPoint(reader),
      );
      if (filtered.length !== readers.length) {
        if (filtered.length === 0) this.pendingPipeReaders.delete(pipeIdx);
        else this.pendingPipeReaders.set(pipeIdx, filtered);
        wokePipe = true;
      }
    }
    for (const [pipeIdx, writers] of this.pendingPipeWriters) {
      const filtered = writers.filter(
        (writer) =>
          writer.channel !== target
          || !isWakeableCancellationPoint(writer),
      );
      if (filtered.length !== writers.length) {
        if (filtered.length === 0) this.pendingPipeWriters.delete(pipeIdx);
        else this.pendingPipeWriters.set(pipeIdx, filtered);
        wokePipe = true;
      }
    }
    if (wokePipe) {
      this.pendingCancels.delete(target);
      this.clearSocketTimeout(target);
      this.completeChannelRawAndRelisten(
        target,
        -EINTR_ERRNO,
        EINTR_ERRNO,
        entry,
      );
      return;
    }

    // 8) No tracked blocking state — the target either hasn't reached the
    //    blocking entry yet, or its handler is synchronous and will pick
    //    up pendingCancels the next time it enters a blocking operation.
    //    Do NOT write the channel here: the in-flight handleSyscall owns
    //    it and would race with our completeChannelRaw.
  }

  /**
   * Dump syscall profiling data to stderr. Call from your serve script:
   *   process.on('SIGINT', () => { kernelWorker.dumpProfile(); process.exit(); });
   *
   * Only produces output when WASM_POSIX_PROFILE=1 env var is set.
   */
  dumpProfile(): void {
    if (!this.profileData) {
      console.error('[profile] Profiling not enabled. Set WASM_POSIX_PROFILE=1');
      return;
    }

    const entries = Array.from(this.profileData.entries())
      .sort((a, b) => b[1].totalTimeMs - a[1].totalTimeMs);

    let totalCalls = 0;
    let totalTime = 0;
    let totalRetries = 0;

    console.error('\n=== Syscall Profile ===');
    console.error(`${'Syscall'.padEnd(8)} ${'Count'.padStart(10)} ${'Time(ms)'.padStart(12)} ${'Avg(ms)'.padStart(10)} ${'Retries'.padStart(10)}`);
    console.error('-'.repeat(52));

    for (const [nr, data] of entries) {
      totalCalls += data.count;
      totalTime += data.totalTimeMs;
      totalRetries += data.retries;
      console.error(
        `${String(nr).padEnd(8)} ${String(data.count).padStart(10)} ${data.totalTimeMs.toFixed(2).padStart(12)} ${(data.totalTimeMs / data.count).toFixed(3).padStart(10)} ${String(data.retries).padStart(10)}`
      );
    }

    console.error('-'.repeat(52));
    console.error(
      `${'TOTAL'.padEnd(8)} ${String(totalCalls).padStart(10)} ${totalTime.toFixed(2).padStart(12)} ${(totalTime / (totalCalls || 1)).toFixed(3).padStart(10)} ${String(totalRetries).padStart(10)}`
    );
    console.error(`Pending pipe readers: ${this.pendingPipeReaders.size}, writers: ${this.pendingPipeWriters.size}`);
    console.error('=== End Profile ===\n');
  }

  private flushTcpSendPipes(
    pid: number,
    entry?: KernelWorkerEntryContext,
  ): void {
    const conns = this.tcpConnections.get(pid);
    if (!conns || conns.length === 0) return;

    if (!entry) {
      // WHY: a legacy completion without an explicit entry context owns no
      // authority to read kernel pipe memory. Each connection pump opens its
      // own fresh ingress and performs the same drain there.
      for (const conn of conns) conn.schedulePump();
      return;
    }

    // Injected-connection pipes live in the global pipe table; pid=0
    // tells kernel_pipe_read to use it directly. See kernel_inject_connection.
    for (const conn of conns) {
      const chunks: Uint8Array[] = [];
      // Drain all available data from the send pipe (not just one chunk)
      for (;;) {
        const bytes = this.readPipeChunk(0, conn.sendPipeIdx, entry);
        if (!bytes) break;
        chunks.push(bytes);
      }
      const publish = (): undefined => {
        for (const bytes of chunks) {
          const outData = Buffer.from(bytes);
          if (!conn.clientSocket.destroyed) {
            conn.clientSocket.write(outData);
          }
        }
        // Schedule pump to detect pipe closure (PHP closing the socket).
        conn.schedulePump();
        return undefined;
      };
      // WHY: socket writes and pump scheduling invoke host-owned code. The
      // complete kernel pipe snapshot is already detached, so publish it only
      // after the exact entry scope has been revoked.
      entry.deferProtocolEffect(publish);
    }
  }

  /**
   * Route a host-delegated AF_INET connect that has not completed yet.
   *
   * The Rust kernel translates HostIO's internal EAGAIN sentinel into the
   * connect(2) API's EINPROGRESS (first attempt) or EALREADY (repeat attempt).
   * A non-blocking guest must observe that exact errno. A blocking guest must
   * remain asleep while the host periodically re-enters the kernel to query
   * the same connection; that retry never starts a second host connection.
   */
  #isPendingInetConnect(
    syscallNr: number,
    retVal: number,
    errVal: number,
    plannedDispatch: PlannedBlockingChannelDispatch,
  ): boolean {
    if (
      syscallNr !== SYS_CONNECT
      || retVal !== -1
      || (errVal !== EINPROGRESS && errVal !== EALREADY)
    ) {
      return false;
    }

    const address = plannedDispatch.plannedScratchWrites.find(
      (write) => write.argIndex === 1,
    );
    if (
      !address
      || address.inputBytes === null
      || address.size < 2
      || address.inputBytes.byteLength !== address.size
    ) return false;
    const AF_INET = 2;
    return new DataView(
      address.inputBytes.buffer,
      address.inputBytes.byteOffset,
      address.inputBytes.byteLength,
    ).getUint16(0, true) === AF_INET;
  }

  private handlePendingInetConnect(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    retVal: number,
    errVal: number,
    argDescs: SyscallArgDesc[] | undefined,
    plannedDispatch: PlannedBlockingChannelDispatch,
    entry: KernelWorkerEntryContext,
    retainedSnapshot?: GenericBlockingRetrySnapshot,
    deliveredSignal = 0,
    firstAttemptDisposition?: BlockingRetryDisposition,
  ): boolean {
    if (
      !this.#isPendingInetConnect(
        syscallNr,
        retVal,
        errVal,
        plannedDispatch,
      )
    ) return false;

    let snapshot = retainedSnapshot;
    if (!snapshot) {
      if (!firstAttemptDisposition) {
        this.#failBlockingRetryProtocol(
          "pending connect has no frozen blocking disposition",
        );
      }
      if (
        !this.#rememberBlockingRetrySnapshot(
          channel,
          {
            ...firstAttemptDisposition,
            kind: "generic-channel",
            syscallNr,
            origArgs: origArgs.slice(),
            argDescs,
            dispatch: plannedDispatch,
            retryToken: 0n,
          },
          entry,
        )
      ) return true;
      snapshot = this.blockingRetrySnapshots.get(channel) as
        | GenericBlockingRetrySnapshot
        | undefined;
      if (!snapshot) return true;
    }
    if (snapshot.fdWasNonblocking) {
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        argDescs,
        -1,
        errVal,
        [],
        entry,
      );
    } else if (deliveredSignal > 0) {
      // Rust created the exact connect retry binding before reporting its
      // internal pending errno. Complete only after that binding has been
      // captured above, so EINTR publication consumes it exactly once.
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        argDescs,
        -1,
        EINTR_ERRNO,
        [],
        entry,
      );
    } else {
      this.handleBlockingRetry(
        channel,
        syscallNr,
        snapshot.origArgs,
        [],
        entry,
        retainedSnapshot !== undefined,
        0,
      );
    }
    return true;
  }

  /**
   * Publish the first detached plan for one exact mailbox generation.
   *
   * A later EAGAIN pass may only continue the existing logical operation;
   * never replace its plan with state observed after the guest started
   * waiting.
   */
  #rememberBlockingRetrySnapshot(
    channel: ChannelInfo,
    snapshot: Exclude<BlockingRetrySnapshot, RecordCompactionRetrySnapshot>,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const existing = this.blockingRetrySnapshots.get(channel);
    if (existing) return true;

    const tokenForRetry = this.#kernelInstanceForEntry(entry).exports
      .kernel_blocking_retry_token as
      | ((
          pid: number,
          tid: number,
          syscallNr: number,
        ) => bigint)
      | undefined;
    if (typeof tokenForRetry !== "function") {
      this.#failBlockingRetryProtocol(
        "kernel blocking-retry token export is unavailable after EAGAIN",
      );
    }
    let retryToken: unknown;
    try {
      retryToken = tokenForRetry(
        channel.pid,
        this.guestTidForChannel(channel),
        snapshot.syscallNr,
      );
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      this.#failBlockingRetryProtocol(
        "kernel blocking-retry token query threw after EAGAIN",
        error,
      );
    }
    if (
      (
        retryToken === -BigInt(ENOENT)
        || retryToken === -BigInt(ESRCH)
      )
      && this.#retireBlockingRetryCaptureAfterExitedProcess(channel, entry)
    ) {
      return false;
    }
    if (
      typeof retryToken !== "bigint"
      || retryToken < 0n
      || retryToken > (1n << 63n) - 1n
    ) {
      this.#failBlockingRetryProtocol(
        `kernel returned invalid blocking-retry token ${String(retryToken)}`,
      );
    }
    this.blockingRetrySnapshots.set(channel, {
      ...snapshot,
      retryToken,
    });
    return true;
  }

  /**
   * Consume one kernel-owned target binding before the host forgets its exact
   * channel-generation snapshot.
   */
  #releaseBlockingRetrySnapshot(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext | undefined,
  ): void {
    const snapshot = this.blockingRetrySnapshots.get(channel);
    if (!snapshot) {
      this.blockingRetryWakeTargets.delete(channel);
      return;
    }
    if (snapshot.retryToken === 0n) {
      this.blockingRetrySnapshots.delete(channel);
      this.blockingRetryWakeTargets.delete(channel);
      return;
    }
    if (!entry) {
      this.#failBlockingRetryProtocol(
        "blocking-retry target release has no kernel entry",
      );
    }
    const release = this.#kernelInstanceForEntry(entry).exports
      .kernel_blocking_retry_release as
      | ((pid: number, tid: number, token: bigint) => number)
      | undefined;
    if (typeof release !== "function") {
      this.#failBlockingRetryProtocol(
        "kernel blocking-retry release export is unavailable",
      );
    }
    const result = release(
      channel.pid,
      this.guestTidForChannel(channel),
      snapshot.retryToken,
    );
    if (!Number.isSafeInteger(result) || result !== 0) {
      this.#failBlockingRetryProtocol(
        `kernel rejected blocking-retry release: ${result}`,
      );
    }
    this.blockingRetrySnapshots.delete(channel);
    this.blockingRetryWakeTargets.delete(channel);
  }

  /**
   * Fail closed when the host can no longer prove one retry target's identity.
   */
  #failBlockingRetryProtocol(
    message: string,
    cause?: unknown,
  ): never {
    const error = new KernelBlockingRetryProtocolError(message);
    if (cause !== undefined) {
      Object.defineProperty(error, "cause", {
        configurable: true,
        enumerable: false,
        writable: true,
        value: cause,
      });
    }
    this.#failKernelInstance(error);
    throw error;
  }

  /**
   * Forget host state only after an independently verified Rust lifecycle
   * transition already consumed the corresponding target binding.
   */
  #forgetBlockingRetrySnapshotAfterKernelLifecycle(
    channel: ChannelInfo,
  ): void {
    this.blockingRetrySnapshots.delete(channel);
    this.blockingRetryWakeTargets.delete(channel);
  }

  #forgetBlockingRetrySnapshotsAfterKernelLifecycle(pid: number): void {
    for (const channel of this.blockingRetrySnapshots.keys()) {
      if (channel.pid === pid) {
        this.blockingRetrySnapshots.delete(channel);
      }
    }
    for (const channel of this.blockingRetryWakeTargets.keys()) {
      if (channel.pid === pid) {
        this.blockingRetryWakeTargets.delete(channel);
      }
    }
  }

  /**
   * An EAGAIN result can race terminating signal delivery inside Rust: the
   * lifecycle cleanup then consumes the new pin—or the complete task—before
   * JavaScript asks for its token. Accept ENOENT/ESRCH only after the
   * independent process-state export proves that exact process is already
   * Exited.
   */
  #retireBlockingRetryCaptureAfterExitedProcess(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const getState = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_process_state as ((pid: number) => number) | undefined;
    if (
      typeof getState !== "function"
      || getState(channel.pid) !== PROCESS_STATE_EXITED
    ) {
      return false;
    }
    this.#forgetBlockingRetrySnapshotsAfterKernelLifecycle(channel.pid);
    // The kernel reports the end, which answers this channel, unless it has.
    if (!this.handleExitedProcessChannel(channel, entry)) this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
    return true;
  }

  #replayBlockingRetrySnapshot(
    channel: ChannelInfo,
    snapshot: BlockingRetrySnapshot,
    entry: KernelWorkerEntryContext,
  ): void {
    switch (snapshot.kind) {
      case "generic-channel":
        this.#replayGenericBlockingRetry(channel, snapshot, entry);
        return;
      case "guest-io":
        this.#handleGuestIo(channel, snapshot.request, entry, snapshot);
        return;
      case "record-compaction":
        this.#handleRecordSyscall(channel, snapshot.syscallNr, snapshot.origArgs, snapshot.record, "", entry);
        return;
      case "select":
        if (snapshot.syscallNr === SYS_PSELECT6) {
          this.handlePselect6(channel, snapshot.origArgs, entry, snapshot);
        } else {
          this.handleSelect(channel, snapshot.origArgs, entry, snapshot);
        }
        return;

    }
  }

  #replayGenericBlockingRetry(
    channel: ChannelInfo,
    snapshot: GenericBlockingRetrySnapshot,
    entry: KernelWorkerEntryContext,
  ): void {
    const isFinalReadinessCheck =
      channel.readinessFinalCheck === true
      && (
        snapshot.syscallNr === SYS_POLL
        || snapshot.syscallNr === SYS_PPOLL
      );
    let replayDispatch = snapshot.dispatch;
    if (isFinalReadinessCheck) {
      const adjustedArgs = snapshot.dispatch.adjustedArgs.slice();
      adjustedArgs[2] = 0;
      replayDispatch = {
        ...snapshot.dispatch,
        adjustedArgs,
        readinessTimeoutMs: 0,
      };
      channel.readinessFinalCheck = false;
      // WHY: the retained plan remains the immutable logical request. Only
      // this deadline attempt is zero-time; mutating the snapshot would erase
      // the original deadline policy and make later cleanup/replay ambiguous.
    }
    let result: PlannedChannelDispatchResult;
    try {
      result = this.#executePlannedBlockingChannelDispatch(
        channel,
        replayDispatch,
        entry,
        snapshot.retryToken,
      );
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      if (
        this.#kernelFatalError !== null
        || error instanceof KernelTransferExecuteTrapError
        || error instanceof KernelTaskBindingError
        || error instanceof KernelReentrantEntryError
      ) {
        throw error;
      }
      if (
        !this.#cancelHostOwnedKernelWait(
          channel,
          snapshot.syscallNr,
          entry,
        )
      ) {
        this.#failBlockingRetryProtocol(
          `kernel wait cleanup failed for syscall ${snapshot.syscallNr}`,
          error,
        );
      }
      this.completeChannelRawAndRelisten(channel, -1, EIO, entry);
      return;
    }

    if (this.#getProcessExitSignal(channel.pid, entry) > 0) {
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return;
    }

    const routedMqNotification =
      snapshot.syscallNr === SYS_MQ_TIMEDSEND
      && result.retVal === 0;
    if (routedMqNotification) {
      this.drainMqueueNotification(entry);
      if (this.#finishSignalTermination(channel, entry)) return;
    }
    const deliveredSignal = this.#dequeueSignalForDelivery(
      channel,
      entry,
      snapshot.applicableSocketTimeoutMs > 0,
    );
    if (this.#finishSignalTermination(channel, entry)) return;

    if (
      this.handlePendingInetConnect(
        channel,
        snapshot.syscallNr,
        snapshot.origArgs,
        result.retVal,
        result.errVal,
        snapshot.argDescs,
        replayDispatch,
        entry,
        snapshot,
        deliveredSignal,
      )
    ) return;

    if (result.retVal === -1 && result.errVal === EAGAIN) {
      this.handleBlockingRetry(
        channel,
        snapshot.syscallNr,
        snapshot.origArgs,
        result.outputWrites,
        entry,
        true,
        deliveredSignal,
        isFinalReadinessCheck ? 0 : undefined,
        this.#takeRootfsCompactionRequest(entry),
      );
      return;
    }

    this.completeChannel(
      channel,
      snapshot.syscallNr,
      snapshot.origArgs,
      snapshot.argDescs,
      result.publicationRetVal,
      result.errVal,
      result.outputWrites,
      entry,
    );
  }

  #blockingRetryNonblockingDescriptors(
    syscallNr: number,
    origArgs: readonly number[],
  ): readonly number[] {
    switch (syscallNr) {
      case SYS_READ:
      case SYS_WRITE:
      case SYS_PREAD:
      case SYS_PWRITE:
      case SYS_READV:
      case SYS_WRITEV:
      case SYS_PREADV:
      case SYS_PWRITEV:
      case SYS_PREADV2:
      case SYS_PWRITEV2:
      case SYS_RECV:
      case SYS_SEND:
      case SYS_RECVFROM:
      case SYS_SENDTO:
      case SYS_RECVMSG:
      case SYS_SENDMSG:
      case SYS_ACCEPT:
      case SYS_ACCEPT4:
      case SYS_CONNECT:
      case SYS_MQ_TIMEDSEND:
      case SYS_MQ_TIMEDRECEIVE:
        return [origArgs[0]!];
      case SYS_SENDFILE:
        return [origArgs[0]!, origArgs[1]!];
      case SYS_COPY_FILE_RANGE:
      case SYS_SPLICE:
        return [origArgs[0]!, origArgs[2]!];
      default:
        return [];
    }
  }

  #blockingRetrySocketTimeoutDirection(
    syscallNr: number,
  ): 0 | 1 | null {
    switch (syscallNr) {
      case SYS_READ:
      case SYS_PREAD:
      case SYS_READV:
      case SYS_PREADV:
      case SYS_PREADV2:
      case SYS_RECV:
      case SYS_RECVFROM:
      case SYS_RECVMSG:
      case SYS_ACCEPT:
      case SYS_ACCEPT4:
        return 1;
      case SYS_WRITE:
      case SYS_PWRITE:
      case SYS_WRITEV:
      case SYS_PWRITEV:
      case SYS_PWRITEV2:
      case SYS_SEND:
      case SYS_SENDTO:
      case SYS_SENDMSG:
      case SYS_CONNECT:
      case SYS_SENDFILE:
        return 0;
      default:
        return null;
    }
  }

  /**
   * Freeze whether the first EAGAIN operation may park and, only then, the
   * exact OFD's socket timeout.
   *
   * WHY: request flags, descriptor flags, and timeout all belong to the same
   * logical attempt. Querying any of them after a host wait could apply a
   * replacement numeric fd's policy; querying timeout before MSG_DONTWAIT or
   * O_NONBLOCK would also add avoidable Rust work to a terminal EAGAIN.
   */
  #captureBlockingRetryDisposition(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: readonly number[],
    entry: KernelWorkerEntryContext,
    retryForbiddenByCallFlags: boolean,
    persistenceBackpressure = false,
  ): BlockingRetryDisposition {
    const cancellationIdentity = {
      ...this.#cancellationPointIdentity(channel),
      persistenceBackpressure,
    };
    if (retryForbiddenByCallFlags) {
      return {
        ...cancellationIdentity,
        retryForbiddenByCallFlags: true,
        fdWasNonblocking: false,
        applicableSocketTimeoutMs: 0,
      };
    }

    const descriptors = this.#blockingRetryNonblockingDescriptors(
      syscallNr,
      origArgs,
    );
    let fdWasNonblocking = false;
    if (descriptors.length > 0) {
      const isFdNonblock = this.#kernelInstanceForEntry(entry).exports
        .kernel_is_fd_nonblock as
        ((pid: number, fd: number) => number) | undefined;
      if (typeof isFdNonblock !== "function") {
        this.#failBlockingRetryProtocol(
          "kernel descriptor nonblocking export is unavailable after EAGAIN",
        );
      }
      for (const fd of descriptors) {
        const result = isFdNonblock(channel.pid, fd);
        if (result !== 0 && result !== 1) {
          this.#failBlockingRetryProtocol(
            `kernel returned invalid nonblocking state ${result} for fd ${fd}`,
          );
        }
        fdWasNonblocking ||= result === 1;
      }
    }
    if (fdWasNonblocking) {
      return {
        ...cancellationIdentity,
        retryForbiddenByCallFlags: false,
        fdWasNonblocking: true,
        applicableSocketTimeoutMs: 0,
      };
    }

    const timeoutDirection =
      this.#blockingRetrySocketTimeoutDirection(syscallNr);
    if (timeoutDirection === null) {
      return {
        ...cancellationIdentity,
        retryForbiddenByCallFlags: false,
        fdWasNonblocking: false,
        applicableSocketTimeoutMs: 0,
      };
    }
    const getTimeout = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_socket_timeout_ms as
      | ((pid: number, fd: number, isReceive: number) => bigint)
      | undefined;
    if (typeof getTimeout !== "function") {
      this.#failBlockingRetryProtocol(
        "kernel socket-timeout export is unavailable after EAGAIN",
      );
    }
    const rawTimeout = getTimeout(
      channel.pid,
      origArgs[0]!,
      timeoutDirection,
    );
    if (
      typeof rawTimeout !== "bigint"
      || rawTimeout < -1n
      || rawTimeout > BigInt(Number.MAX_SAFE_INTEGER)
    ) {
      this.#failBlockingRetryProtocol(
        `kernel returned invalid socket timeout ${String(rawTimeout)}`,
      );
    }
    return {
      ...cancellationIdentity,
      retryForbiddenByCallFlags: false,
      fdWasNonblocking: false,
      // Rust documents -1 for a non-socket descriptor.
      applicableSocketTimeoutMs:
        rawTimeout > 0n ? Number(rawTimeout) : 0,
    };
  }

  private handleBlockingRetry(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    detachedOutput: ChannelOutputWrite[] = [],
    entry: KernelWorkerEntryContext,
    replayingDetachedSnapshot = false,
    deliveredSignal = 0,
    effectiveReadinessTimeoutMs?: number,
    persistenceBackpressure = false,
  ): void {
    const testHook = this.#scratchBoundaryTestHooks?.handleBlockingRetry;
    if (testHook) {
      testHook(channel, syscallNr, origArgs);
      return;
    }
    if (!this.isRegisteredChannel(channel)) return;
    const retainedRetrySnapshot =
      this.blockingRetrySnapshots.get(channel);
    const retainedGenericSnapshot =
      retainedRetrySnapshot?.kind === "generic-channel"
        ? retainedRetrySnapshot
        : undefined;
    const retryDisposition: BlockingRetryDisposition | undefined =
      retainedRetrySnapshot
      && "applicableSocketTimeoutMs" in retainedRetrySnapshot
        ? retainedRetrySnapshot
        : undefined;
    const cancellationIdentity: FrozenCancellationPointIdentity =
      retainedRetrySnapshot
      ?? this.#cancellationPointIdentity(channel);

    // Poll with timeout: the kernel did a non-blocking check and returned EAGAIN.
    // We retry after a short delay. If poll has timeout=0 (EAGAIN means no events),
    // we should return 0 immediately instead of retrying.
    if (syscallNr === SYS_POLL || syscallNr === SYS_PPOLL) {
      if (!retainedGenericSnapshot) {
        this.#failBlockingRetryProtocol(
          "poll retry has no immutable channel snapshot",
        );
      }
      const timeoutMs = effectiveReadinessTimeoutMs
        ?? retainedGenericSnapshot.dispatch.readinessTimeoutMs;
      if (timeoutMs === undefined) {
        if (!this.#cancelHostOwnedKernelWait(channel, syscallNr, entry)) {
          this.#failBlockingRetryProtocol(
            `poll retry cleanup failed for syscall ${syscallNr}`,
          );
        }
        this.completeChannelRawAndRelisten(channel, -1, EIO, entry);
        return;
      }
      if (timeoutMs === 0) {
        if (
          syscallNr === SYS_PPOLL
          && !this.#cancelHostOwnedKernelWait(channel, syscallNr, entry)
        ) {
          this.#failBlockingRetryProtocol(
            "ppoll could not restore its temporary mask",
          );
        }
        this.completeChannel(
          channel,
          syscallNr,
          origArgs,
          SYSCALL_ARGS[syscallNr],
          0,
          0,
          detachedOutput,
          entry,
        );
        return;
      }
      if (deliveredSignal > 0) {
        // Keep ppoll's saved pre-wait mask Rust-owned while libc runs the
        // caught handler and decides whether SA_RESTART resubmits this logical
        // wait. A final EINTR uses the exact self-target wait cancellation only
        // after that decision, restoring the original mask exactly once.
        // Cancelling here would expose the pre-wait mask to the handler and to
        // a concurrently arriving signal.
        this.completeChannel(
          channel,
          syscallNr,
          origArgs,
          SYSCALL_ARGS[syscallNr],
          -1,
          EINTR_ERRNO,
          [],
          entry,
        );
        return;
      }
      const remainingMs = this.waitRemainingMs(
        channel,
        timeoutMs,
        WAIT_KIND_POLL,
        entry,
      );
      if (remainingMs === 0) {
        // Re-enter once with timeout=0. Besides checking readiness at the
        // deadline, this lets ppoll restore its temporary signal mask.
        channel.readinessFinalCheck = true;
        this.retrySyscall(channel);
        return;
      }

      // Resolve which pipe/listener readiness tokens the polled fds map to.
      let wakeTargets = this.blockingRetryWakeTargets.get(channel);
      if (
        wakeTargets?.pollPipeIndices === undefined
        || wakeTargets.pollAcceptIndices === undefined
      ) {
        try {
          const resolved = this.resolvePollReadinessIndices(
            channel.pid,
            retainedGenericSnapshot.dispatch,
            entry,
          );
          wakeTargets = {
            ...wakeTargets,
            pollPipeIndices: resolved.pipeIndices.slice(),
            pollAcceptIndices: resolved.acceptIndices.slice(),
          };
          this.blockingRetryWakeTargets.set(channel, wakeTargets);
        } catch (error) {
          this.#rethrowKernelEntryFatal(error);
          if (!this.#cancelHostOwnedKernelWait(channel, syscallNr, entry)) {
            this.#failBlockingRetryProtocol(
              `poll retry cleanup failed for syscall ${syscallNr}`,
              error,
            );
          }
          this.#rejectScratchTransfer(channel, error, entry);
          return;
        }
      }
      const pipeIndices = [...(wakeTargets.pollPipeIndices ?? [])];
      const acceptIndices = [...(wakeTargets.pollAcceptIndices ?? [])];

      // For finite timeout, track the deadline so we return 0 (timeout) when it
      // expires instead of retrying forever. The nfds=0 case (pure sleep) is
      // optimized to skip retries entirely — just wait for the deadline.
      const nfds = Number(
        retainedGenericSnapshot.dispatch.adjustedArgs[1] ?? 0,
      );
      if (
        this.interruptPendingCancellationBeforeRegistration(
          channel,
          syscallNr,
          cancellationIdentity,
          entry,
        )
      ) return;
      if (timeoutMs > 0 && nfds === 0) {
        // Pure sleep: no fds to poll, just wait for timeout
        const sleepMs = Math.max(remainingMs, 1);
        const timer = this.#registerTimeout(() => {
          if (this.pendingPollRetries.get(channel)?.timer !== timer) return;
          this.pendingPollRetries.delete(channel);
          if (this.isRegisteredChannel(channel)) {
            channel.readinessFinalCheck = true;
            this.retrySyscall(channel);
          }
        }, sleepMs);
        this.pendingPollRetries.set(channel, {
          ...cancellationIdentity,
          timer,
          channel,
          pipeIndices,
          acceptIndices,
        });
        return;
      }

      const retryFn = () => {
        const pending = this.pendingPollRetries.get(channel);
        if (!pending || pending.timer !== timer) return;
        this.pendingPollRetries.delete(channel);
        if (!this.isRegisteredChannel(channel)) return;
        // Always run the kernel once at the deadline. If it still reports
        // EAGAIN, the branch above completes the wait with 0.
        this.retrySyscall(channel);
      };
      // With pipe/listener readiness tokens, rely on targeted wakeups for
      // instant retry. The timer is only a safety net.
      // The intended wakeup path is event-driven:
      // drainAndProcessWakeupEvents → scheduleWakeBlockedRetries
      // (setImmediate) retries the poll when any of its watched pipes
      // changes state. The timer is a fallback. Empirically the
      // 200 ms safety net was sleeping past wakeups in the browser
      // worker (WordPress install.php measured 28 s with 200 ms,
      // 1.9 s with 10 ms — a 14× difference far in excess of what
      // 5 fallback fires can explain, suggesting setImmediate-based
      // broad wakes occasionally lose against the timer in the
      // browser's MessageChannel polyfill). 10 ms matches the default
      // for read-like / write-like blocking retries.
      const hasTargetedWake = pipeIndices.length > 0 || acceptIndices.length > 0;
      const cap = hasTargetedWake ? 10 : 50;
      const retryMs = remainingMs === WAIT_REMAINING_INFINITE
        ? cap
        : Math.min(remainingMs, cap);
      const timer = this.#registerTimeout(retryFn, Math.max(retryMs, 1));
      this.pendingPollRetries.set(channel, {
        ...cancellationIdentity,
        timer,
        channel,
        pipeIndices,
        acceptIndices,
      });
      return;
    }

    // (epoll_pwait parks in the kernel;
    //  it never reaches this generic blocking-retry path.)

    const needsFrozenDescriptorPolicy =
      this.#blockingRetryNonblockingDescriptors(
        syscallNr,
        origArgs,
      ).length > 0;
    if (needsFrozenDescriptorPolicy && !retryDisposition) {
      this.#failBlockingRetryProtocol(
        `syscall ${syscallNr} retry has no frozen blocking disposition`,
      );
    }
    // Maintenance may wait even for O_NONBLOCK regular-file transfers. Keep
    // the original policy, though: a later retry may block on a pipe/socket
    // instead, in which case its public EAGAIN must still complete immediately.
    if (
      !persistenceBackpressure
      && (retryDisposition?.retryForbiddenByCallFlags || retryDisposition?.fdWasNonblocking)
    ) {
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        SYSCALL_ARGS[syscallNr],
        -1,
        EAGAIN,
        [],
        entry,
      );
      return;
    }

    // A caught handler signal interrupts only an operation that would
    // otherwise park. The call-flag and descriptor nonblocking checks above
    // retain their public EAGAIN result, while every blocking path reaches
    // completion here after its exact Rust retry binding has been captured.
    if (deliveredSignal > 0) {
      // WHY: an owned poll has a kernel receipt even though the host owns
      // its timer. Retire that exact task's wait before publishing EINTR,
      // or later cleanup could mistake it for a still-running call.
      if (
        retainedGenericSnapshot
        && isOwnedResourceDispatch(retainedGenericSnapshot.dispatch)
        && !this.#cancelHostOwnedKernelWait(channel, syscallNr, entry)
      ) {
        this.#failBlockingRetryProtocol("owned-resource signal cleanup failed");
      }
      // An interrupted ioctl publishes its in/out argument as the kernel left
      // it in this last attempt, as every other failed ioctl already does
      // and as Linux's drm_ioctl copies an _IOWR argument back on failure.
      // DRM_IOCTL_WAIT_VBLANK relies on it: the kernel rewrote a RELATIVE
      // request to its ABSOLUTE target, so libdrm's EINTR retry (and an
      // SA_RESTART resubmission) continues the same wait.
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        SYSCALL_ARGS[syscallNr],
        -1,
        EINTR_ERRNO,
        syscallNr === SYS_IOCTL ? detachedOutput : [],
        entry,
      );
      return;
    }

    // From here every path installs host-owned parked state: a socket timeout,
    // pipe/listener registration, or fallback retry timer. Delay cancellation
    // consumption until all terminal/nonblocking outcomes above are known.
    if (
      this.interruptPendingCancellationBeforeRegistration(
        channel,
        syscallNr,
        cancellationIdentity,
        entry,
      )
    ) return;

    // Socket timeout check: if a read/write-like syscall blocks on a host
    // socket with SO_RCVTIMEO or SO_SNDTIMEO set, or an accept on a listener
    // with SO_RCVTIMEO set, schedule a timer that ends it with EAGAIN, as
    // POSIX reports an expired socket timeout (ETIMEDOUT means a connection
    // timed out). A transfer on a kernel pipe-backed socket parks in the
    // kernel, which answers the same.
    if (persistenceBackpressure) {
      this.#waitForRootfsCompaction(channel, syscallNr, origArgs, entry);
      return;
    }

    const socketTimeoutMs =
      retryDisposition?.applicableSocketTimeoutMs ?? 0;
    if (
      !replayingDetachedSnapshot
      && socketTimeoutMs > 0
      && (
        READ_LIKE_SYSCALLS.has(syscallNr)
        || WRITE_LIKE_SYSCALLS.has(syscallNr)
        || syscallNr === SYS_ACCEPT
        || syscallNr === SYS_ACCEPT4
      )
      && !this.socketTimeoutTimers.has(channel)
    ) {
      const timer = this.#registerTimeout(() => {
        if (this.socketTimeoutTimers.get(channel) !== timer) return;
        this.socketTimeoutTimers.delete(channel);
        // WHY: the call is over, so nothing may retry it. A registration left
        // behind makes a later wake-up run whatever call this thread is
        // making by then a second time. Completing the call below retires its
        // readiness wait, inside a kernel entry.
        this.removePendingPipeReader(channel);
        this.removePendingPipeWriter(channel);
        if (this.isRegisteredChannel(channel)) {
          this.#runOrDeferChannelKernelEntry(
            channel,
            "socket timeout",
            (timeoutEntry) => {
              this.completeChannel(
                channel,
                syscallNr,
                origArgs,
                SYSCALL_ARGS[syscallNr],
                -1,
                EAGAIN,
                [],
                timeoutEntry,
              );
              return undefined;
            },
          );
        }
      }, socketTimeoutMs);
      this.socketTimeoutTimers.set(channel, timer);
    }

    // Event-driven pipe/socket wakeup: if this is a read-like syscall on a
    // pipe/socket fd, register the reader so a matching write can wake it
    // immediately instead of polling via setImmediate.
    if (READ_LIKE_SYSCALLS.has(syscallNr)) {
      let pipeIdx =
        this.blockingRetryWakeTargets.get(channel)?.readPipeIndex;
      if (!replayingDetachedSnapshot) {
        const getFdPipeIdx = this.#kernelInstanceForEntry(entry).exports
          .kernel_get_fd_pipe_idx as
          ((pid: number, fd: number) => number) | undefined;
        pipeIdx = getFdPipeIdx?.(channel.pid, origArgs[0]);
        if (
          pipeIdx !== undefined
          && pipeIdx >= 0
          && this.blockingRetrySnapshots.has(channel)
        ) {
          this.blockingRetryWakeTargets.set(channel, {
            ...this.blockingRetryWakeTargets.get(channel),
            readPipeIndex: pipeIdx,
          });
        }
      }
      if (pipeIdx !== undefined && pipeIdx >= 0) {
        let readers = this.pendingPipeReaders.get(pipeIdx);
        if (!readers) {
          readers = [];
          this.pendingPipeReaders.set(pipeIdx, readers);
        }
        if (!readers.some(r => r.channel === channel)) {
          readers.push({
            ...this.#cancellationPointIdentity(channel),
            channel,
            pid: channel.pid,
          });
          this.#observeSyscallBlocked(channel, syscallNr, origArgs[0], 'pipe-read', entry);
        }
        if (PROFILING) {
          const profile = this.profileData!.get(syscallNr);
          if (profile) profile.retries++;
        }
        return;
      }
    }

    // Event-driven pipe/socket wakeup for writes: if a write-like syscall
    // blocks because the pipe/socket send buffer is full, register the writer
    // so a matching read (draining the pipe) can wake it immediately.
    if (WRITE_LIKE_SYSCALLS.has(syscallNr)) {
      let pipeIdx =
        this.blockingRetryWakeTargets.get(channel)?.writePipeIndex;
      if (!replayingDetachedSnapshot) {
        const getSendPipeIdx = this.#kernelInstanceForEntry(entry).exports
          .kernel_get_fd_send_pipe_idx as
          ((pid: number, fd: number) => number) | undefined;
        pipeIdx = getSendPipeIdx?.(channel.pid, origArgs[0]);
        if (
          pipeIdx !== undefined
          && pipeIdx >= 0
          && this.blockingRetrySnapshots.has(channel)
        ) {
          this.blockingRetryWakeTargets.set(channel, {
            ...this.blockingRetryWakeTargets.get(channel),
            writePipeIndex: pipeIdx,
          });
        }
      }
      if (pipeIdx !== undefined && pipeIdx >= 0) {
        let writers = this.pendingPipeWriters.get(pipeIdx);
        if (!writers) {
          writers = [];
          this.pendingPipeWriters.set(pipeIdx, writers);
        }
        if (!writers.some(w => w.channel === channel)) {
          writers.push({
            ...this.#cancellationPointIdentity(channel),
            channel,
            pid: channel.pid,
          });
          this.#observeSyscallBlocked(channel, syscallNr, origArgs[0], 'pipe-write', entry);
        }
        if (PROFILING) {
          const profile = this.profileData!.get(syscallNr);
          if (profile) profile.retries++;
        }
        return;
      }
    }

    // Event-driven wakeup for accept/accept4: register the listening socket's
    // accept-readiness token so local connect/injected connection wakes the
    // accept immediately instead of waiting for the fallback timer.
    if (syscallNr === SYS_ACCEPT || syscallNr === SYS_ACCEPT4) {
      let acceptIdx =
        this.blockingRetryWakeTargets.get(channel)?.acceptIndex;
      if (!replayingDetachedSnapshot) {
        const fd = origArgs[0];
        const getAcceptWakeIdx = this.#kernelInstanceForEntry(entry).exports
          .kernel_get_fd_accept_wake_idx as
          ((pid: number, fd: number) => number) | undefined;
        acceptIdx = getAcceptWakeIdx?.(channel.pid, fd);
        if (
          acceptIdx !== undefined
          && acceptIdx >= 0
          && this.blockingRetrySnapshots.has(channel)
        ) {
          this.blockingRetryWakeTargets.set(channel, {
            ...this.blockingRetryWakeTargets.get(channel),
            acceptIndex: acceptIdx,
          });
        }
      }
      if (acceptIdx !== undefined && acceptIdx >= 0) {
          const retryFn = () => {
            const pending = this.pendingPollRetries.get(channel);
            if (!pending || pending.timer !== timer) return;
            this.pendingPollRetries.delete(channel);
            if (this.isRegisteredChannel(channel)) {
              this.retrySyscall(channel);
            }
          };
          const timer = this.#registerTimeout(retryFn, 10);
          this.pendingPollRetries.set(channel, {
            ...this.#cancellationPointIdentity(channel),
            timer,
            channel,
            pipeIndices: [],
            acceptIndices: [acceptIdx],
          });
          if (PROFILING) {
            const entry = this.profileData!.get(syscallNr);
            if (entry) entry.retries++;
          }
          return;
      }
    }

    if (PROFILING) {
      const entry = this.profileData!.get(syscallNr);
      if (entry) entry.retries++;
    }

    // WHY: Rust owns the poll deadline. Restarting the original timeout at
    // every retry, or using an unrelated host clock to derive it, stretches
    // short waits under load. Its detached receipt supplies only the current
    // remaining budget; the normal timer is merely a readiness safety wake.
    let retryDelayMs = 10;
    if (
      retainedGenericSnapshot
      && isOwnedResourceDispatch(retainedGenericSnapshot.dispatch)
    ) {
      let remaining: number | undefined;
      try {
        remaining = ownedPollRemainingMs(
          retainedGenericSnapshot.dispatch,
          detachedOutput,
        );
      } catch (error) {
        this.#failBlockingRetryProtocol(
          "invalid owned-resource pending receipt",
          error,
        );
      }
      if (remaining !== undefined && remaining >= 0) {
        retryDelayMs = Math.min(retryDelayMs, remaining);
      }
    }

    // Default: retry via setTimeout to avoid starving other processes.
    // Register in pendingPollRetries so wakeAllBlockedRetries can cancel
    // the timer and retry immediately when state changes.
    const retryFn = () => {
      const pending = this.pendingPollRetries.get(channel);
      if (!pending || pending.timer !== timer) return;
      this.pendingPollRetries.delete(channel);
      if (this.isRegisteredChannel(channel)) {
        this.retrySyscall(channel);
      }
    };
    const timer = this.#registerTimeout(retryFn, retryDelayMs);
    this.pendingPollRetries.set(channel, {
      ...this.#cancellationPointIdentity(channel),
      timer,
      channel,
      pipeIndices: [],
      isWriteRetry: WRITE_LIKE_SYSCALLS.has(syscallNr),
    });
  }

  /**
   * Retry one exact channel generation.
   *
   * Data-transfer snapshots bypass the mutable mailbox entirely. Legacy
   * blocking families retain their existing parser until they are migrated to
   * an equally complete operation-specific plan.
   */
  private retrySyscall(channel: ChannelInfo): void {
    const testHook = this.#scratchBoundaryTestHooks?.retrySyscall;
    if (testHook) {
      testHook(channel);
      return;
    }
    if (this.#kernelFatalError !== null) {
      channel.handling = true;
      return;
    }
    // Deferred retry callbacks can outlive an exec image. Never consult or
    // mutate the replacement generation through a discarded channel object.
    if (!this.isRegisteredChannel(channel)) return;
    this.#runOrDeferChannelKernelEntry(
      channel,
      "syscall retry",
      (entry) => {
        this.#retrySyscallWithinKernelEntry(channel, entry);
        return undefined;
      },
    );
  }

  #retrySyscallWithinKernelEntry(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): void {
    if (this.#holdIfStopped(channel, entry)) return;

    // Check if the process was killed by a signal while blocking.
    // This handles cases like sigsuspend + cross-process SIGABRT where
    // deliver_pending_signals marks the target as Exited.
    if (this.#getProcessExitSignal(channel.pid, entry) > 0) {
      this.closeWaitDeadline(channel, entry);
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      return;
    }

    const grouped = this.pendingGroupImageOperations.get(channel);
    if (grouped) {
      this.#advanceGroupMapping(grouped, entry);
      return;
    }
    const entropy = this.pendingEntropyReads.get(channel);
    if (entropy) {
      this.#advanceEntropyRead(channel, entropy, entry);
      return;
    }
    const snapshot = this.blockingRetrySnapshots.get(channel);
    if (snapshot) {
      this.#replayBlockingRetrySnapshot(channel, snapshot, entry);
      return;
    }

    // Call the already-gated body directly for non-snapshotted blockers.
    // Re-entering the public wrapper here would put this selected mailbox
    // behind itself again.
    this.#handleSyscallWithinKernelEntry(channel, entry);
  }

  // -----------------------------------------------------------------------
  // Scatter/gather I/O handling (writev/readv/pwritev/preadv)
  //
  // These syscalls use caller-width-native struct iovec arrays with nested
  // pointers. Sizes and offsets come from the generated musl layout contract.
  // Both the array and each iov_base range belong to caller process memory.
  // Validate those ranges there before staging capacity-bounded kernel copies.
  // -----------------------------------------------------------------------

  /**
   * Handle pselect6: copy fd_sets (inout), decode timeout/sigmask from
   * process memory, call kernel_handle_channel, copy fd_sets back.
   *
   * The scratch layout is three contiguous generated-size fd_sets followed by
   * one generated-size signal mask.
   */
  /**
   * select(2) — args (nfds, readfds, writefds, exceptfds, *timeval).
   *
   * Differs from pselect6 only in the time struct: select takes
   * `struct timeval { long sec; long usec; }` and has no sigmask. musl
   * routes here on wasm64 because `__NR_pselect6_time64` isn't defined for
   * that arch (unlike wasm32, which aliases it to __NR_pselect6 and lands
   * on pselect6 instead).
   *
   * We decode timeval → ms, drive the kernel with sys_select directly, and
   * mirror handlePselect6's EAGAIN/timeout bookkeeping. The hot path in our
   * own code is `select(0, NULL, NULL, NULL, &tv)` (mysys/my_sleep.c) — the
   * pure-sleep case, fast-path'd to a setTimeout.
   */
  private completeSelectSignalOutcome(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    interruptCaughtSignal: boolean,
    entry: KernelWorkerEntryContext,
  ): boolean {
    if (this.#finishSignalTermination(channel, entry)) return true;
    const deliveredSignal = this.#dequeueSignalForDelivery(channel, entry);
    if (this.#finishSignalTermination(channel, entry)) return true;
    if (interruptCaughtSignal && deliveredSignal > 0) {
      this.completeChannel(
        channel,
        syscallNr,
        origArgs,
        undefined,
        -1,
        EINTR_ERRNO,
        [],
        entry,
      );
      return true;
    }
    return false;
  }

  /**
   * Marshal one select-family attempt while holding the main scratch lease.
   *
   * WHY: retries may cross timers, but a single attempt copies caller bytes,
   * invokes Rust, and snapshots every output synchronously. No scratch view
   * survives into the asynchronous retry state.
   */
  private runSelectKernelAttempt(
    channel: ChannelInfo,
    syscallNr: number,
    nfds: number,
    readBytes: Uint8Array | null,
    writeBytes: Uint8Array | null,
    exceptBytes: Uint8Array | null,
    timeoutMs: number,
    maskBytes: Uint8Array | null,
    entry: KernelWorkerEntryContext,
  ): {
    retVal: number;
    errVal: number;
    read: Uint8Array | null;
    write: Uint8Array | null;
    except: Uint8Array | null;
  } {
    const inputs = [readBytes, writeBytes, exceptBytes];
    const kernelNfds = inputs.every(bytes => bytes === null) ? 0 : nfds;
    const slotBytes = Math.max(SELECT_FD_SET_BYTES, Math.ceil(kernelNfds / 64) * 8);
    const fdSetOffset = (index: number) => CH_DATA + index * slotBytes;
    const maskOffset = fdSetOffset(3);
    const capacity = maskOffset + (maskBytes === null ? 0 : SIGNAL_MASK_BYTES);
    const attempt = this.#executeCapacityOwnedChannel(
      channel,
      capacity,
      entry,
      (lease) => {
        const kernelView = lease.dataView(0, CH_DATA);
        kernelView.setUint32(CH_SYSCALL, syscallNr, true);
        for (let index = 0; index < CH_ARGS_COUNT; index++) {
          kernelView.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, 0n, true);
        }
        kernelView.setBigInt64(CH_ARGS, BigInt(kernelNfds), true);
        for (const [index, bytes] of inputs.entries()) {
          if (bytes === null) continue;
          const offset = fdSetOffset(index);
          // The kernel validates an aligned slot, but only examines the
          // bits below nfds. Copy only the caller's word-rounded extent.
          lease.copyFrom(bytes, offset, 0, bytes.byteLength);
          lease.writeAddress(CH_ARGS + (index + 1) * CH_ARG_SIZE, offset, slotBytes, "u64-le");
        }
        kernelView.setBigInt64(CH_ARGS + 4 * CH_ARG_SIZE, BigInt(timeoutMs), true);
        if (maskBytes !== null) {
          lease.copyFrom(maskBytes, maskOffset, 0, SIGNAL_MASK_BYTES);
          lease.writeAddress(CH_ARGS + 5 * CH_ARG_SIZE, maskOffset, SIGNAL_MASK_BYTES, "u64-le");
        }
      },
      (lease) => {
        const resultView = lease.dataView(0, CH_DATA);
        const retVal = Number(resultView.getBigInt64(CH_RETURN, true));
        const errVal = resultView.getUint32(CH_ERRNO, true);
        return {
          retVal,
          errVal,
          read: retVal >= 0 && readBytes !== null
            ? lease.copyOut(fdSetOffset(0), readBytes.byteLength)
            : null,
          write: retVal >= 0 && writeBytes !== null
            ? lease.copyOut(fdSetOffset(1), writeBytes.byteLength)
            : null,
          except: retVal >= 0 && exceptBytes !== null
            ? lease.copyOut(fdSetOffset(2), exceptBytes.byteLength)
            : null,
        };
      },
      0n,
    );
    if (attempt.value === null) {
      throw new KernelScratchError("select bitmap scratch allocation refused", attempt.errno);
    }
    return attempt.value;
  }

  /** Capture every select-family scalar and nested byte range exactly once. */
  private captureSelectBlockingRetrySnapshot(
    channel: ChannelInfo,
    syscallNr: typeof SYS_SELECT | typeof SYS_PSELECT6,
    origArgs: number[],
  ): SelectBlockingRetrySnapshot {
    const nfds = origArgs[0];
    if (
      !Number.isSafeInteger(nfds)
      || nfds < 0
      || nfds > SELECT_MAX_NFDS
    ) {
      throw new KernelScratchError(
        `${syscallNr === SYS_SELECT ? "select" : "pselect"} nfds must be between 0 and ${SELECT_MAX_NFDS}`,
        EINVAL,
      );
    }
    const processRead = captureProcessRead(channel.source);
    const guestWord = this.getPtrWidth(channel.pid);
    const setBytes = Math.ceil(nfds / (8 * guestWord)) * guestWord;
    if (setBytes > SELECT_FD_SET_BYTES) {
      // Wide immutable retry inputs can outlive the kernel scratch lease.
      // Bound their combined footprint across active channels.
      let bytes = 0;
      for (const pointer of origArgs.slice(1, 4)) {
        if (pointer !== 0) bytes += setBytes;
      }
      for (const snapshot of this.blockingRetrySnapshots.values()) {
        if (snapshot.kind !== "select" || snapshot.nfds <= SELECT_FD_SET_BYTES * 8) continue;
        bytes += (snapshot.readBytes?.byteLength ?? 0)
          + (snapshot.writeBytes?.byteLength ?? 0)
          + (snapshot.exceptBytes?.byteLength ?? 0);
      }
      if (bytes > SELECT_RETRY_BITMAP_BUDGET_BYTES) {
        throw new KernelScratchError("select retry bitmap budget exhausted", ENOMEM);
      }
    }
    const captureFdSet = (pointer: number, field: string): Uint8Array | null => {
      if (pointer === 0 || setBytes === 0) return null;
      const range = this.checkedProcessRange(
        channel,
        pointer,
        setBytes,
        field,
      );
      checkProcessWriteRange(channel.source, range.pointer, range.length);
      return processRead.readBytes(range.pointer, range.length);
    };
    const readPointer = origArgs[1];
    const writePointer = origArgs[2];
    const exceptPointer = origArgs[3];
    const readBytes = captureFdSet(
      readPointer,
      `${syscallNr === SYS_SELECT ? "select" : "pselect6"} read fd_set`,
    );
    const writeBytes = captureFdSet(
      writePointer,
      `${syscallNr === SYS_SELECT ? "select" : "pselect6"} write fd_set`,
    );
    const exceptBytes = captureFdSet(
      exceptPointer,
      `${syscallNr === SYS_SELECT ? "select" : "pselect6"} except fd_set`,
    );

    let timeoutMs = -1;
    const timeoutPointer = origArgs[4];
    if (timeoutPointer !== 0) {
      const pointerWidth = this.getPtrWidth(channel.pid);
      const timeoutBytes = syscallNr === SYS_SELECT
        ? (pointerWidth === 8 ? 16 : 8)
        : 16;
      const range = this.checkedProcessRange(
        channel,
        timeoutPointer,
        timeoutBytes,
        syscallNr === SYS_SELECT ? "select timeout" : "pselect6 timeout",
      );
      const timeoutView = processRead.dataView(range.pointer, range.length);
      if (syscallNr === SYS_SELECT) {
        const sec = pointerWidth === 8
          ? Number(timeoutView.getBigInt64(0, true))
          : timeoutView.getInt32(0, true);
        const usec = pointerWidth === 8
          ? Number(timeoutView.getBigInt64(8, true))
          : timeoutView.getInt32(4, true);
        timeoutMs = sec * 1000 + Math.floor(usec / 1_000);
        if (timeoutMs < 0) timeoutMs = 0;
      } else {
        const sec = Number(timeoutView.getBigInt64(0, true));
        const nsec = Number(timeoutView.getBigInt64(8, true));
        timeoutMs = sec * 1000 + Math.floor(nsec / 1_000_000);
      }
    }

    let maskBytes: Uint8Array | null = null;
    if (syscallNr === SYS_PSELECT6 && origArgs[5] !== 0) {
      const pointerWidth = this.getPtrWidth(channel.pid);
      const outer = this.checkedProcessRange(
        channel,
        origArgs[5],
        pointerWidth === 8 ? 16 : 8,
        "pselect6 mask descriptor",
      );
      const descriptor = processRead.dataView(outer.pointer, outer.length);
      const rawMaskPointer = pointerWidth === 8
        ? descriptor.getBigUint64(0, true)
        : descriptor.getUint32(0, true);
      const rawMaskSize = pointerWidth === 8
        ? descriptor.getBigUint64(8, true)
        : BigInt(descriptor.getUint32(4, true));
      const maskPointer = checkedWasmPointer(
        rawMaskPointer,
        pointerWidth,
        "pselect6 mask pointer",
      );
      if (maskPointer !== 0) {
        if (rawMaskSize !== BigInt(SIGNAL_MASK_BYTES)) {
          throw new KernelScratchError(
            `pselect6 sigset size must be ${SIGNAL_MASK_BYTES}`,
            EINVAL,
          );
        }
        const range = this.checkedProcessRange(
          channel,
          rawMaskPointer,
          SIGNAL_MASK_BYTES,
          "pselect6 signal mask",
        );
        maskBytes = processRead.readBytes(range.pointer, range.length);
      }
    }

    return {
      ...this.#cancellationPointIdentity(channel),
      kind: "select",
      syscallNr,
      origArgs: origArgs.slice(),
      nfds,
      readPointer,
      writePointer,
      exceptPointer,
      readBytes,
      writeBytes,
      exceptBytes,
      timeoutMs,
      maskBytes,
      retryToken: 0n,
    };
  }

  private handleSelect(
    channel: ChannelInfo,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
    retainedSnapshot?: SelectBlockingRetrySnapshot,
  ): void {
    let snapshot = retainedSnapshot;
    if (!snapshot) {
      try {
        snapshot = this.captureSelectBlockingRetrySnapshot(
          channel,
          SYS_SELECT,
          origArgs,
        );
      } catch (error) {
        this.#rejectScratchTransfer(channel, error, entry);
        return;
      }
    }
    const {
      nfds,
      readPointer: readPtr,
      writePointer: writePtr,
      exceptPointer: exceptPtr,
      timeoutMs,
    } = snapshot;
    origArgs = snapshot.origArgs;

    const finalCheck = channel.readinessFinalCheck === true;
    channel.readinessFinalCheck = false;
    const kernelTimeoutMs = finalCheck ? 0 : timeoutMs;

    // Pure-sleep fast path: select(0, NULL, NULL, NULL, &tv) is `my_sleep`.
    // The kernel can't tell us anything new — there are no fds to poll —
    // so we just wait the timeout and return 0. Tracked in
    // pendingSelectRetries so a cross-process kill can break us out early
    // (handleKill -> scheduleWakeBlockedRetries -> wakeAllBlockedRetries
    // already iterates pendingSelectRetries entries).
    if (nfds === 0 && readPtr === 0 && writePtr === 0 && exceptPtr === 0) {
      if (
        this.completeSelectSignalOutcome(
          channel,
          SYS_SELECT,
          origArgs,
          true,
          entry,
        )
      ) return;
      if (kernelTimeoutMs === 0) {
        this.completeChannel(
          channel,
          SYS_SELECT,
          origArgs,
          undefined,
          0,
          0,
          [],
          entry,
        );
        return;
      }
      if (
        !retainedSnapshot
        && !this.#rememberBlockingRetrySnapshot(channel, snapshot, entry)
      ) return;
      if (
        this.interruptPendingCancellationBeforeRegistration(
          channel,
          SYS_SELECT,
          snapshot,
          entry,
        )
      ) return;
      // Arm the deadline only now, once this sleep is known to happen.
      // Every exit above -- a caught signal, a non-blocking probe, a
      // snapshot that could not be remembered, a cancellation taken before
      // registration -- returns without one.
      const remainingMs = this.waitRemainingMs(
        channel,
        timeoutMs,
        WAIT_KIND_SELECT,
        entry,
      );
      const finite = timeoutMs > 0;
      const sleepMs = finite ? Math.max(remainingMs, 1) : -1;
      if (finite) {
        entry.deferProtocolEffect(() => {
          const timer = this.#registerTimeout(() => {
            if (this.pendingSelectRetries.get(channel)?.timer !== timer) return;
            this.pendingSelectRetries.delete(channel);
            if (this.isRegisteredChannel(channel)) {
              channel.readinessFinalCheck = true;
              this.retrySyscall(channel);
            }
          }, sleepMs);
          this.pendingSelectRetries.set(channel, {
            ...this.#cancellationPointIdentity(channel),
            timer,
            channel,
            origArgs,
            syscallNr: SYS_SELECT,
          });
        });
      } else {
        this.pendingSelectRetries.set(channel, {
          ...this.#cancellationPointIdentity(channel),
          timer: null as any,
          channel,
          origArgs,
          syscallNr: SYS_SELECT,
        });
      }
      return;
    }

    let attempt: ReturnType<typeof this.runSelectKernelAttempt>;
    try {
      attempt = this.runSelectKernelAttempt(
        channel,
        SYS_SELECT,
        nfds,
        snapshot.readBytes,
        snapshot.writeBytes,
        snapshot.exceptBytes,
        kernelTimeoutMs,
        null,
        entry,
      );
      if (attempt.read) writeProcessBytes(channel.source, readPtr, attempt.read);
      if (attempt.write) writeProcessBytes(channel.source, writePtr, attempt.write);
      if (attempt.except) writeProcessBytes(channel.source, exceptPtr, attempt.except);
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      if (
        retainedSnapshot
        && !this.#cancelHostOwnedKernelWait(channel, SYS_SELECT, entry)
      ) {
        this.#failBlockingRetryProtocol(
          "select retry cleanup failed after staging error",
          error,
        );
      }
      this.#rejectScratchTransfer(channel, error, entry);
      return;
    }
    const { retVal, errVal } = attempt;

    if (this.completeSelectSignalOutcome(
      channel,
      SYS_SELECT,
      origArgs,
      retVal === -1 && errVal === EAGAIN,
      entry,
    )) return;

    // EAGAIN retry for blocking select. Mirrors handlePselect6.
    if (retVal === -1 && errVal === EAGAIN) {
      if (timeoutMs === 0) {
        this.completeChannel(
          channel,
          SYS_SELECT,
          origArgs,
          undefined,
          0,
          0,
          [],
          entry,
        );
        return;
      }
      if (
        !retainedSnapshot
        && !this.#rememberBlockingRetrySnapshot(channel, snapshot, entry)
      ) return;
      // Arm the deadline only now, once this call is known to block. A
      // select whose fd was already ready completed above without one, as
      // did EINVAL, a real error, a caught signal and a `timeout=0` probe.
      const remainingMs = this.waitRemainingMs(
        channel,
        timeoutMs,
        WAIT_KIND_SELECT,
        entry,
      );
      if (remainingMs === 0) {
        channel.readinessFinalCheck = true;
        this.handleSelect(channel, snapshot.origArgs, entry, snapshot);
        return;
      }
      if (
        this.interruptPendingCancellationBeforeRegistration(
          channel,
          SYS_SELECT,
          snapshot,
          entry,
        )
      ) return;
      const finite = timeoutMs > 0;
      const retryMs = finite ? Math.max(remainingMs, 1) : 50;
      entry.deferProtocolEffect(() => {
        const timer = this.#registerTimeout(() => {
          const pending = this.pendingSelectRetries.get(channel);
          if (!pending || pending.timer !== timer) return;
          this.pendingSelectRetries.delete(channel);
          if (!this.isRegisteredChannel(channel)) return;
          this.retrySyscall(channel);
        }, Math.min(retryMs, 50));
        this.pendingSelectRetries.set(channel, {
          ...this.#cancellationPointIdentity(channel),
          timer,
          channel,
          origArgs,
          syscallNr: SYS_SELECT,
        });
      });
      return;
    }

    this.completeChannel(
      channel,
      SYS_SELECT,
      origArgs,
      undefined,
      retVal,
      errVal,
      [],
      entry,
    );
  }

  private handlePselect6(
    channel: ChannelInfo,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
    retainedSnapshot?: SelectBlockingRetrySnapshot,
  ): void {
    let snapshot = retainedSnapshot;
    if (!snapshot) {
      try {
        snapshot = this.captureSelectBlockingRetrySnapshot(
          channel,
          SYS_PSELECT6,
          origArgs,
        );
      } catch (error) {
        this.#rejectScratchTransfer(channel, error, entry);
        return;
      }
    }
    const {
      nfds,
      readPointer: readPtr,
      writePointer: writePtr,
      exceptPointer: exceptPtr,
      timeoutMs,
    } = snapshot;
    origArgs = snapshot.origArgs;

    const finalCheck = channel.readinessFinalCheck === true;
    channel.readinessFinalCheck = false;
    const kernelTimeoutMs = finalCheck ? 0 : timeoutMs;

    // Decode sigmask: pselect6 arg6 → pointer to {sigset_t *mask, size_t size}
    // On wasm32: {u32 mask_ptr, u32 size} = 8 bytes
    // On wasm64: {u64 mask_ptr, u64 size} = 16 bytes
    //
    // POSIX pselect6 semantics: arg6 points at `{const sigset_t *ss, size_t
    // ss_len}`. If `ss == NULL`, the syscall must NOT swap the signal mask
    // (callers like glibc's `select(2)` wrapper pass a non-NULL outer struct
    // with `ss=NULL` to use the unified syscall path without requesting a
    // mask swap). We mirror that here by treating "inner mask NULL" the same
    // as "outer struct NULL": don't pass a mask-pointer to the kernel, so
    // sys_pselect6 leaves `mask=None` and skips the temp-mask path. Without
    // this, mariadbd's `select()` from main blew its sigmask away to 0 every
    // call, letting the next kill(getpid, SIGTERM) fire the main-thread
    // handler before the dedicated `signal_hand` thread could `sigwait` it
    // — `wait_for_signal_thread_to_end` then spun forever.
    let attempt: ReturnType<typeof this.runSelectKernelAttempt>;
    try {
      attempt = this.runSelectKernelAttempt(
        channel,
        SYS_PSELECT6,
        nfds,
        snapshot.readBytes,
        snapshot.writeBytes,
        snapshot.exceptBytes,
        kernelTimeoutMs,
        snapshot.maskBytes,
        entry,
      );
      if (attempt.read) writeProcessBytes(channel.source, readPtr, attempt.read);
      if (attempt.write) writeProcessBytes(channel.source, writePtr, attempt.write);
      if (attempt.except) writeProcessBytes(channel.source, exceptPtr, attempt.except);
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      if (!this.#cancelHostOwnedKernelWait(channel, SYS_PSELECT6, entry)) {
        this.#failBlockingRetryProtocol(
          "pselect6 retry cleanup failed after staging error",
          error,
        );
      }
      this.#rejectScratchTransfer(channel, error, entry);
      return;
    }
    const { retVal, errVal } = attempt;

    if (this.completeSelectSignalOutcome(
      channel,
      SYS_PSELECT6,
      origArgs,
      retVal === -1 && errVal === EAGAIN,
      entry,
    )) return;

    // Handle EAGAIN retry for blocking select
    if (retVal === -1 && errVal === EAGAIN) {
      if (timeoutMs === 0) {
        if (
          !this.#cancelHostOwnedKernelWait(
            channel,
            SYS_PSELECT6,
            entry,
          )
        ) {
          this.#failBlockingRetryProtocol(
            "pselect6 could not restore its temporary mask",
          );
        }
        this.completeChannel(
          channel,
          SYS_PSELECT6,
          origArgs,
          undefined,
          0,
          0,
          [],
          entry,
        );
        return;
      }
      if (
        !retainedSnapshot
        && !this.#rememberBlockingRetrySnapshot(channel, snapshot, entry)
      ) return;
      // Arm the deadline only now, once this call is known to block. A
      // pselect6 whose fd was already ready completed above without one, as
      // did a real error, a caught signal and a `timeout=0` probe.
      const remainingMs = this.waitRemainingMs(
        channel,
        timeoutMs,
        WAIT_KIND_SELECT,
        entry,
      );
      if (remainingMs === 0) {
        channel.readinessFinalCheck = true;
        this.handlePselect6(channel, snapshot.origArgs, entry, snapshot);
        return;
      }
      if (
        this.interruptPendingCancellationBeforeRegistration(
          channel,
          SYS_PSELECT6,
          snapshot,
          entry,
        )
      ) return;

      // nfds=0: pure sleep/sigsuspend-like behavior.
      // With finite timeout: sleep for that duration.
      // With infinite timeout: block until signal (wakeAllBlockedRetries).
      if (nfds === 0) {
        if (timeoutMs > 0) {
          const sleepMs = Math.max(remainingMs, 1);
          entry.deferProtocolEffect(() => {
            const timer = this.#registerTimeout(() => {
              if (this.pendingSelectRetries.get(channel)?.timer !== timer) return;
              this.pendingSelectRetries.delete(channel);
              if (this.isRegisteredChannel(channel)) {
                channel.readinessFinalCheck = true;
                this.retrySyscall(channel);
              }
            }, sleepMs);
            this.pendingSelectRetries.set(channel, {
              ...this.#cancellationPointIdentity(channel),
              timer, channel, origArgs, syscallNr: SYS_PSELECT6,
            });
          });
        } else {
          // Infinite timeout with nfds=0: wait for signal delivery.
          // No timer — wakeAllBlockedRetries will trigger the retry.
          this.pendingSelectRetries.set(channel, {
            ...this.#cancellationPointIdentity(channel),
            timer: null as any, channel, origArgs, syscallNr: SYS_PSELECT6,
          });
        }
        return;
      }

      // For finite timeout with actual fds, track the deadline
      const retryMs = remainingMs === WAIT_REMAINING_INFINITE
        ? 50
        : Math.max(remainingMs, 1);
      entry.deferProtocolEffect(() => {
        const timer = this.#registerTimeout(() => {
          const pending = this.pendingSelectRetries.get(channel);
          if (!pending || pending.timer !== timer) return;
          this.pendingSelectRetries.delete(channel);
          if (!this.isRegisteredChannel(channel)) return;
          this.retrySyscall(channel);
        }, Math.min(retryMs, 50));
        this.pendingSelectRetries.set(channel, {
          ...this.#cancellationPointIdentity(channel),
          timer, channel, origArgs, syscallNr: SYS_PSELECT6,
        });
      });
      return;
    }

    this.completeChannel(
      channel,
      SYS_PSELECT6,
      origArgs,
      undefined,
      retVal,
      errVal,
      [],
      entry,
    );
  }

  /** Execute guest-address I/O in a fixed header (all grouped scalar I/O). */
  #executeGuestIo(
    channel: ChannelInfo,
    request: GuestIoRequest,
    entry: KernelWorkerEntryContext,
    retryToken: bigint,
  ): { retVal: number; errVal: number; rawRetVal: bigint } {
    this.#bindKernelTidForChannel(channel, entry);
    return this.#requireMainScratchRegion().withLease((lease) => {
      const header = lease.dataView(0, CH_DATA);
      header.setUint32(CH_SYSCALL, request.syscallNr, true);
      for (let index = 0; index < CH_ARGS_COUNT; index++) {
        header.setBigInt64(CH_ARGS + index * CH_ARG_SIZE,
          BigInt(request.adjustedArgs[index] ?? 0), true);
      }
      const previousHandlePid = this.currentHandlePid;
      this.currentHandlePid = channel.pid;
      try {
        this.#invokeEntryScratchExport(entry, lease, "kernel_handle_guest_io", [
          lease.exportPointer(0, CH_TOTAL_SIZE), CH_TOTAL_SIZE, channel.pid, retryToken,
        ]);
      } finally {
        this.currentHandlePid = previousHandlePid;
      }
      // Reacquire after dispatch: a kernel allocation may grow its memory.
      const result = lease.dataView(0, CH_DATA);
      const rawRetVal = result.getBigInt64(CH_RETURN, true);
      const errVal = result.getUint32(CH_ERRNO, true);
      if (errVal === (ENTROPY_READ_PENDING >>> 0)) {
        return { retVal: -1, errVal, rawRetVal };
      }
      const length = BigInt(request.adjustedArgs[
        request.syscallNr === ABI_SYSCALLS.Getrandom ? 1 : 2
      ] ?? 0);
      if ((errVal !== 0 && rawRetVal !== -1n)
        || (errVal === 0 && (rawRetVal < 0n || rawRetVal > length
          || rawRetVal > BigInt(MAX_REPORTABLE_TRANSFER_BYTES)))) {
        return { retVal: -1, errVal: EIO, rawRetVal };
      }
      return { retVal: Number(rawRetVal), errVal, rawRetVal };
    });
  }

  #handleGuestIo(
    channel: ChannelInfo,
    request: GuestIoRequest,
    entry: KernelWorkerEntryContext,
    replaySnapshot?: GuestIoBlockingRetrySnapshot,
  ): void {
    const { syscallNr, origArgs } = request;
    let result: { retVal: number; errVal: number; rawRetVal: bigint };
    try {
      result = this.#executeGuestIo(channel, request, entry, replaySnapshot?.retryToken ?? 0n);
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      if (this.#kernelFatalError !== null
        || error instanceof KernelTransferExecuteTrapError
        || error instanceof KernelTaskBindingError
        || error instanceof KernelReentrantEntryError) throw error;
      console.error("[kernel-worker] guest I/O failed for pid=" + channel.pid, error);
      result = { retVal: -1, errVal: EIO, rawRetVal: -1n };
    }
    if (this.#finishSignalTermination(channel, entry)) return;
    if (result.errVal === (ENTROPY_READ_PENDING >>> 0)) {
      this.#queueEntropyRead(channel, result.rawRetVal, entry);
      return;
    }
    const persistenceBackpressure = result.errVal === EAGAIN
      && this.#takeRootfsCompactionRequest(entry);
    const disposition = replaySnapshot ?? (result.errVal === EAGAIN
      ? this.#captureBlockingRetryDisposition(channel, syscallNr, origArgs, entry,
          vectorRequestForbidsEagainRetry(syscallNr, origArgs), persistenceBackpressure)
      : undefined);
    const deliveredSignal = this.#dequeueSignalForDelivery(channel, entry,
      result.retVal > 0 || (disposition?.applicableSocketTimeoutMs ?? 0) > 0);
    if (this.#finishSignalTermination(channel, entry)) return;
    if (result.retVal === -1 && result.errVal === EAGAIN) {
      if (!replaySnapshot) {
        if (!disposition) this.#failBlockingRetryProtocol("guest I/O lacks retry disposition");
        if (!this.#rememberBlockingRetrySnapshot(channel, {
          ...disposition, kind: "guest-io", syscallNr, origArgs,
          request, retryToken: 0n,
        }, entry)) return;
      }
      this.handleBlockingRetry(channel, syscallNr, origArgs, [], entry,
        replaySnapshot !== undefined, deliveredSignal, undefined, persistenceBackpressure);
      return;
    }
    this.completeChannel(channel, syscallNr, origArgs, undefined,
      result.retVal, result.errVal, [], entry);
  }

  #readGroupMemoryBreak(pid: number, tid: number, entry: KernelWorkerEntryContext): number {
    const getBreak = this.#kernelInstanceForEntry(entry).exports.kernel_group_memory_break;
    if (typeof getBreak !== "function") this.#memoryGroupProtocolError("Kernel lacks grouped heap query");
    const result = getBreak(pid, tid);
    if (typeof result !== "bigint" || result < -4095n || result > 0xffffffffn) this.#memoryGroupProtocolError("Invalid grouped heap query result");
    return Number(result);
  }
  #completeGroupMemorySyscall(channel: ChannelInfo, result: number, errno: number, entry: KernelWorkerEntryContext): void {
    this.#dequeueSignalForDelivery(channel, entry);
    if (this.#finishSignalTermination(channel, entry)) return;
    this.completeChannelRawAndRelisten(channel, result, errno, entry);
  }

  #beginGroupMapping(channel: ChannelInfo, syscall: number, args: readonly ChannelScalarValue[],
    entry: KernelWorkerEntryContext, ownedDispatch?: PlannedBlockingChannelDispatch): void {
    const previous = this.pendingGroupMappings.get(channel);
    if (previous) { this.#advanceGroupMapping(previous, entry); return; }
    const registration = this.processes.get(channel.pid), request = this.activeChannelRequests.get(channel);
    const grouped = registration?.grouped;
    if (!registration || !request || !grouped || registration.source !== channel.source) this.#memoryGroupProtocolError("Grouped mapping has no exact registered image/request");
    const generation = this.#processExecGenerationWithinKernelEntry(channel.pid, entry);
    if ((generation instanceof KernelTaskBindingError && generation.errno === ESRCH)
        || (typeof generation === "bigint" && generation !== registration.execGeneration)) return;
    if (generation instanceof Error) this.#memoryGroupProtocolError("Cannot confirm grouped mapping caller generation", generation);
    this.#bindKernelTidForChannel(channel, entry);
    const capabilities = this.#kernelInstanceForEntry(entry).exports.kernel_memory_group_capabilities as (() => number) | undefined;
    if (!capabilities || (capabilities() & MEMORY_GROUP_PROTOCOL.mapping.capability) === 0) {
      this.#completeGroupMemorySyscall(channel, -1, ERRNO.EOPNOTSUPP, entry); return;
    }
    const tid = this.guestTidForChannel(channel);
    const receipt = this.#readMemoryGroupReceiptWithinKernelEntry(channel.pid, tid, registration.execGeneration, entry);
    if (typeof receipt === "number" || receipt.group !== grouped.receipt.group) this.#memoryGroupProtocolError("Grouped mapping task no longer belongs to its registered image");
    const copied = args.map(value => BigInt.asIntN(64, BigInt(value)));
    // A query does not mutate either model or PTEs and needs no allocation or
    // all-thread barrier. It observes the committed break under kernel entry.
    if (syscall === SYS_BRK && copied[0] === 0n) {
      const result = this.#readGroupMemoryBreak(channel.pid, tid, entry);
      this.#completeGroupMemorySyscall(channel, result < 0 ? -1 : result, result < 0 ? -result : 0, entry); return;
    }
    const { promise: finished, settle: finish } = settlement();
    // Host custody is allocated before asking Rust to retain a metadata plan.
    const pending: PendingGroupMapping = { channel, registration, request, receipt, syscall, args: Object.freeze(copied),
      store: grouped.store, finished, finish, scheduled: false, done: false,
      ownedMapping: ownedDispatch ? { dispatch: ownedDispatch } : undefined };
    this.pendingGroupImageOperations.set(channel, pending);
    this.pendingGroupMappings.set(channel, pending); this.#advanceGroupMapping(pending, entry);
  }

  #groupOperationTransportCurrent(pending: PendingGroupImageOperation): boolean {
    const { channel, registration, request } = pending;
    return this.processes.get(channel.pid) === registration && channel.source === registration.source
      && channel.memory === registration.memory && this.isRegisteredChannel(channel)
      && this.activeChannelRequests.get(channel) === request && this.loadChannelStatus(channel) === CH_PENDING;
  }

  #advanceGroupMapping(pending: PendingGroupMapping, entry: KernelWorkerEntryContext): void {
    if (pending.done || pending.scheduled) return;
    const protocol = MEMORY_GROUP_PROTOCOL.driver;
    if (!this.#groupOperationTransportCurrent(pending)) pending.cancel = (ESRCH | protocol.transport_gone) >>> 0;
    let reply: GroupOperationEffect | undefined;
    try {
      if (pending.operation === undefined) {
        if (pending.cancel !== undefined) {
          this.#completeGroupDriverTransport(pending, undefined, entry); return;
        }
        const payload = pending.ownedMapping?.dispatch.plannedChannelScratchArgs.find(arg => arg.desc.argIndex === 2)?.inputBytes;
        reply = pending.store.operation(pending.receipt, protocol.commands.begin, 0n, 0, entry, {
          kind: pending.syscall === SYS_FORK ? protocol.kinds.fork
            : pending.syscall === SYS_CLONE ? protocol.kinds.clone : pending.ownedMapping ? protocol.kinds.ownedMapping : protocol.kinds.mapping,
          syscall: pending.syscall, args: pending.args, payload: payload ?? undefined,
        });
      } else {
        const cancellation = pending.cancel;
        reply = pending.store.operation(pending.receipt,
          cancellation === undefined ? protocol.commands.poll : protocol.commands.cancel,
          pending.operation, cancellation ?? 0, entry);
        pending.cancel = undefined;
      }
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      if (!(error instanceof GroupMemoryStorageRefusal) || pending.operation !== undefined) throw error;
      // Refused admission retained no Rust driver or transaction.
      this.#completeGroupDriverTransport(pending, { effect: protocol.effects.complete, flags: protocol.flags.deliver,
        operation: 0n, value: -1, errno: error.errno,
        length: 0, delay: 0, waitToken: 0n, payload: new Uint8Array(), storage: new Uint8Array(MEMORY_GROUP_PROTOCOL.storage.reply_bytes) }, entry);
      return;
    }
    if (!reply) this.#memoryGroupProtocolError('Missing kernel operation effect');
    this.#consumeGroupMappingEffect(pending, reply, entry);
  }

  #consumeGroupMappingEffect(pending: PendingGroupMapping, reply: GroupOperationEffect, entry: KernelWorkerEntryContext): void {
    const protocol = MEMORY_GROUP_PROTOCOL.driver;
    pending.operation = reply.operation;
    if (reply.effect === protocol.effects.complete) {
      pending.store.operation(pending.receipt, protocol.commands.ack, reply.operation, 0, entry);
      this.#completeGroupDriverTransport(pending, reply, entry);
      return;
    }
    pending.scheduled = true;
    if (reply.effect === protocol.effects.yield) {
      entry.deferProtocolEffect(() => { this.#queueGroupMappingTurn(pending, reply!.delay); return undefined; });
      return;
    }
    if (reply.effect === protocol.effects.operation) {
      const blocker = [...this.pendingGroupImageOperations.values()].find(other =>
        other.receipt.group === pending.receipt.group && other.operation === reply!.waitToken && !other.done);
      if (!blocker) this.#memoryGroupProtocolError('Kernel operation lost its platform wake subscription');
      entry.deferProtocolEffect(() => {
        blocker.finished.then(() => this.#queueGroupMappingTurn(pending)).catch(error => this.#failKernelInstance(error));
        return undefined;
      });
      return;
    }
    if (!reply.progress) this.#memoryGroupProtocolError('Missing native progress observation');
    const progress = reply.progress;
    entry.deferProtocolEffect(() => {
      progress().then(() => this.#queueGroupMappingTurn(pending)).catch(error => this.#failKernelInstance(error));
      return undefined;
    });
  }

  #completeGroupDriverTransport(pending: PendingGroupMapping, reply: GroupOperationEffect | undefined,
    entry: KernelWorkerEntryContext): void {
    pending.done = true;
    if (this.pendingGroupMappings.get(pending.channel) === pending) this.pendingGroupMappings.delete(pending.channel);
    if (this.pendingGroupImageOperations.get(pending.channel) === pending) this.pendingGroupImageOperations.delete(pending.channel);
    this.retiringGroupMappings.delete(pending);
    entry.deferProtocolEffect(() => { pending.finish(); return undefined; });
    if (reply && reply.flags & MEMORY_GROUP_PROTOCOL.driver.flags.threadLaunch) {
      // The kernel made the thread. If nobody waits for it any more, it is taken back.
      const launch = decodeThreadLaunch(reply.payload.subarray(0, THREAD_SLOT_LAUNCH_RECORD_BYTES));
      const { group, pid, generation } = pending.receipt;
      this.#launchThreadWithinKernelEntry(pending.channel, pending.registration, pending.request, launch,
        pending.store.workerLaunch(reply.storage, { group, pid, generation, tid: launch.tid }), pending.args.map(Number), entry);
      return;
    }
    if (!reply || !(reply.flags & MEMORY_GROUP_PROTOCOL.driver.flags.deliver) || !this.#groupOperationTransportCurrent(pending)) return;
    if (reply.flags & MEMORY_GROUP_PROTOCOL.driver.flags.ownedPacket) {
      const argument = pending.ownedMapping!.dispatch.plannedChannelScratchArgs.find(arg => arg.desc.argIndex === 2)!;
      this.#dequeueSignalForDelivery(pending.channel, entry);
      if (this.#finishSignalTermination(pending.channel, entry)) return;
      this.completeChannel(pending.channel, SYS_IOCTL, [], undefined, reply.value, reply.errno,
        [{ ptr: argument.processPointer, bytes: reply.payload }], entry);
    } else if (pending.syscall === SYS_FORK && reply.errno === 0) {
      // The kernel made the child, and launches it as any other.
      this.#launchBeganWithinKernelEntry(pending.channel, SYS_FORK, [], BigInt(reply.value), entry);
    } else this.#completeGroupMemorySyscall(pending.channel, reply.value, reply.errno, entry);
  }

  #cancelGroupMapping(pending: PendingGroupMapping, entry: KernelWorkerEntryContext): void {
    if (pending.done) return;
    pending.cancel ??= EIO;
    this.retiringGroupMappings.add(pending);
    this.#advanceGroupMapping(pending, entry);
  }

  #queueGroupMappingTurn(pending: PendingGroupMapping, delay = 0): void {
    if (pending.done || this.#kernelFatalError !== null || !this.#kernelInstance) return;
    this.#registerTimeout(() => {
      pending.scheduled = false;
      if (!pending.done) this.#runOrDeferKernelEntry('kernel group operation effect', next => {
        this.#advanceGroupMapping(pending, next);
        return undefined;
      }, pending);
    }, delay);
  }

  #queueEntropyRead(channel: ChannelInfo, token: bigint, entry: KernelWorkerEntryContext): void {
    if (token <= 0n) this.#failBlockingRetryProtocol("invalid entropy continuation token");
    const registration = this.processes.get(channel.pid);
    const request = this.activeChannelRequests.get(channel);
    if (!registration || !request) this.#failBlockingRetryProtocol("entropy read has no captured task registration");
    const pending = { token, tid: this.guestTidForChannel(channel), registration, request, timer: null };
    this.pendingEntropyReads.set(channel, pending);
    this.#scheduleEntropyRead(channel, pending, entry);
  }

  #scheduleEntropyRead(channel: ChannelInfo, pending: PendingEntropyRead, entry: KernelWorkerEntryContext): void {
    // No scratch lease, Wasm view, or lexical entry survives a worker turn.
    entry.deferProtocolEffect(() => {
      if (this.pendingEntropyReads.get(channel) !== pending) return;
      pending.timer = this.#registerTimeout(() => {
        pending.timer = null;
        this.#runOrDeferChannelKernelEntry(channel, "entropy read continuation", next => {
          this.#advanceEntropyRead(channel, pending, next);
          return undefined;
        }, pending);
      }, 0);
    });
  }

  #advanceEntropyRead(
    channel: ChannelInfo, pending: PendingEntropyRead, entry: KernelWorkerEntryContext,
  ): void {
    if (this.pendingEntropyReads.get(channel) !== pending) return;
    if (pending.timer !== null) {
      this.#cancelRegisteredTimeout(pending.timer);
      pending.timer = null;
    }
    const currentRegistration = this.processes.get(channel.pid);
    const generation = currentRegistration === pending.registration
      ? this.#processExecGenerationWithinKernelEntry(channel.pid, entry) : undefined;
    if (generation instanceof Error
      && !(generation instanceof KernelTaskBindingError && generation.errno === ESRCH)) {
      this.#failBlockingRetryProtocol("cannot confirm entropy read caller generation", generation);
    }
    if (currentRegistration !== pending.registration
      || this.activeChannelRequests.get(channel) !== pending.request
      || generation !== pending.registration.execGeneration) {
      const cancel = entry.instance.exports.kernel_entropy_read_cancel as
        (pid: number, tid: number, token: bigint) => number;
      cancel(channel.pid, pending.tid, pending.token);
      this.pendingEntropyReads.delete(channel);
      return;
    }
    if (this.#holdIfStopped(channel, entry)) return;
    let result: number = ENTROPY_READ_PENDING;
    {
      const identity = this.#cancellationPointIdentity(channel);
      const cancelled = identity.cancellationPoint && identity.cancellationWakeAllowed
        && this.pendingCancels.has(channel);
      const step = entry.instance.exports.kernel_entropy_read_step as
        (pid: number, tid: number, token: bigint, interrupted: number) => number;
      const previousHandlePid = this.currentHandlePid;
      this.currentHandlePid = channel.pid;
      try {
        result = step(channel.pid, pending.tid, pending.token,
          cancelled ? 1 : 0);
      } finally {
        this.currentHandlePid = previousHandlePid;
      }
      if (cancelled && result !== ENTROPY_READ_PENDING) this.pendingCancels.delete(channel);
    }
    if (this.#finishSignalTermination(channel, entry)) return;
    if (result === ENTROPY_READ_PENDING) {
      this.#scheduleEntropyRead(channel, pending, entry);
      return;
    }
    this.pendingEntropyReads.delete(channel);
    this.#dequeueSignalForDelivery(channel, entry, result > 0);
    if (this.#finishSignalTermination(channel, entry)) return;
    this.completeChannelRawAndRelisten(channel, result < 0 ? -1 : result, result < 0 ? -result : 0, entry);
  }

  #beginLargeTransferScratch(
    minimumCapacity: number,
    entry: KernelWorkerEntryContext,
  ): { reservation: ReservedTransferScratch | null; errno: number } {
    const kernelExports = this.#kernelInstanceForEntry(entry).exports;
    const begin = kernelExports.kernel_transfer_scratch_begin as
      ((capacity: KernelPointer) => bigint) | undefined;
    const pointer = kernelExports.kernel_transfer_scratch_pointer as
      ((token: bigint) => KernelPointer) | undefined;
    const capacity = kernelExports.kernel_transfer_scratch_capacity as
      ((token: bigint) => KernelPointer) | undefined;
    const cancel = kernelExports.kernel_transfer_scratch_cancel as
      ((token: bigint) => number) | undefined;
    if (
      typeof begin !== "function"
      || typeof pointer !== "function"
      || typeof capacity !== "function"
      || typeof cancel !== "function"
    ) {
      return { reservation: null, errno: EIO };
    }

    let token: bigint | null = null;
    let beginErrno = EIO;
    try {
      const rawToken = begin(this.toKernelPtr(minimumCapacity));
      if (typeof rawToken !== "bigint") {
        throw new KernelScratchError(
          "kernel returned a non-i64 transfer scratch token",
          EIO,
        );
      }
      if (rawToken <= 0n) {
        const rawErrno = -rawToken;
        beginErrno = rawErrno > 0n
            && rawErrno <= BigInt(MAX_KERNEL_TASK_ID)
          ? Number(rawErrno)
          : EIO;
        return { reservation: null, errno: beginErrno };
      }
      token = rawToken;
      const region = reserveKernelScratchRegion(
        this.#kernelMemory!,
        () => ({
          pointer: pointer(rawToken),
          capacity: capacity(rawToken),
        }),
        minimumCapacity,
        this.#kernelPointerWidth,
        "kernel reserved I/O transfer scratch",
        // The region factory binds allocator ownership to the persistent
        // gated façade. `entry` proves this reservation belongs to that exact
        // generation; scoped façades are deliberately non-transferable.
        this.#kernelInstance!,
      );
      return { reservation: { region, token }, errno: 0 };
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      if (this.#kernelFatalError !== null) {
        // A scoped begin/pointer/capacity export exception has already
        // poisoned the gate. Its Rust reservation state is uncertain, so it
        // must unwind to generation shutdown without guest completion or a
        // speculative cancel.
        throw new KernelTransferExecuteTrapError(
          "kernel transfer reservation query trapped",
          error,
        );
      }
      // WHY: begin returning a token transfers cleanup authority even when its
      // pointer or capacity is malformed. Keep the token so the caller can
      // cancel the reservation without ever trusting the invalid range.
      return {
        reservation: token === null ? null : { region: null, token },
        errno: beginErrno,
      };
    }
  }

  #cancelLargeTransferScratch(
    token: bigint,
    entry: KernelWorkerEntryContext,
  ): void {
    const cancel = this.#kernelInstanceForEntry(entry).exports
      .kernel_transfer_scratch_cancel as
      ((token: bigint) => number) | undefined;
    if (typeof cancel !== "function") {
      throw new KernelScratchError(
        "kernel transfer scratch cancel export is unavailable",
        EIO,
      );
    }
    const result = cancel(token);
    if (result !== 0) {
      throw new KernelScratchError(
        "kernel rejected transfer scratch cancellation: " + String(result),
        EIO,
      );
    }
  }

  /**
   * Execute one widened channel whose complete aligned footprint exceeds the
   * ordinary fixed mailbox.
   *
   * The token export receives only `{pid, tid, token}`. Rust derives the Vec's
   * base and initialized length after the Reserved → Executing transition; no
   * host pointer or capacity can replace that allocator-owned authority.
   */
  #executeReservedChannelDispatch<T>(
    channel: ChannelInfo,
    totalCapacity: number,
    entry: KernelWorkerEntryContext,
    stage: (lease: KernelScratchLease) => void,
    finish: (lease: KernelScratchLease) => T,
    retryToken = 0n,
  ): { value: T | null; errno: number } {
    if (this.#largeTransferScratchInUse) {
      throw new KernelReentrantEntryError(
        "kernel_transfer_channel_execute reservation",
      );
    }
    this.#largeTransferScratchInUse = true;

    let reservation: ReservedTransferScratch | null = null;
    let value: T | null = null;
    let errno = EIO;
    let executeStarted = false;
    let executeReturned = false;
    let pendingError: unknown;
    let fatalError: KernelTransferExecuteTrapError | null = null;
    try {
      const begun = this.#beginLargeTransferScratch(totalCapacity, entry);
      reservation = begun.reservation;
      errno = begun.errno;
      if (reservation?.region) {
        const activeToken = reservation.token;
        value = reservation.region.withLease((lease) => {
          // WHY: this is an intentionally rigid stage → execute → finish
          // transaction. Callers never receive an execute closure or entry
          // authority, so they cannot omit, duplicate, defer, or reorder the
          // one Rust transition that owns this token.
          stage(lease);
          executeStarted = true;
          const tid = this.guestTidForChannel(channel);
          const rawResult = this.#invokeEntryScratchExport(
            entry,
            lease,
            "kernel_transfer_channel_execute",
            [channel.pid, tid, activeToken, retryToken],
          );
          executeReturned = true;
          if (rawResult !== 0) {
            const transportErrno =
              Number.isInteger(rawResult) && rawResult < 0
                ? -rawResult
                : EIO;
            if (transportErrno === ESRCH) {
              throw new KernelTaskBindingError(
                channel.pid,
                tid,
                transportErrno,
                "kernel rejected reserved-channel task binding",
              );
            }
            throw new KernelScratchError(
              `kernel rejected reserved-channel transport: ${rawResult}`,
              transportErrno,
            );
          }
          return finish(lease);
        });
        errno = 0;
      }
    } catch (error) {
      if (isKernelExportFailure(error)) {
        fatalError = new KernelTransferExecuteTrapError(
          executeStarted && !executeReturned
            ? "kernel channel transfer trapped with a global reservation active"
            : "kernel channel reservation export trapped",
          error,
        );
      } else if (error instanceof KernelTransferExecuteTrapError) {
        fatalError = error;
      } else if (executeStarted && !executeReturned) {
        fatalError = new KernelTransferExecuteTrapError(
          "kernel channel transfer trapped with a global reservation active",
          error,
        );
      } else {
        pendingError = error;
      }
    } finally {
      if (reservation?.region) {
        try {
          reservation.region.revoke();
        } catch (error) {
          fatalError ??= new KernelTransferExecuteTrapError(
            "kernel channel transfer lease could not be revoked",
            error,
          );
        }
      }
      if (reservation && fatalError === null) {
        try {
          this.#cancelLargeTransferScratch(reservation.token, entry);
        } catch (error) {
          this.#rethrowKernelEntryFatal(error);
          fatalError = new KernelTransferExecuteTrapError(
            "kernel channel transfer reservation could not be settled",
            error,
          );
        }
      }
      if (fatalError === null) this.#largeTransferScratchInUse = false;
    }

    if (fatalError !== null) throw fatalError;
    if (pendingError !== undefined) throw pendingError;
    return { value, errno };
  }

  /**
   * Execute a complete channel layout in the cheap reusable mailbox when it
   * fits, otherwise in one token-owned Rust allocation.
   */
  #executeCapacityOwnedChannel<T>(
    channel: ChannelInfo,
    totalCapacity: number,
    entry: KernelWorkerEntryContext,
    stage: (lease: KernelScratchLease) => void,
    finish: (lease: KernelScratchLease) => T,
    retryToken = 0n,
  ): { value: T | null; errno: number } {
    if (totalCapacity > CH_TOTAL_SIZE) {
      return this.#executeReservedChannelDispatch(
        channel,
        totalCapacity,
        entry,
        stage,
        finish,
        retryToken,
      );
    }

    // Bind before leasing the reusable mailbox. The binding export can invoke
    // synchronous host hooks; staging first would let such a hook either
    // observe partial bytes or collide with the active lease.
    this.#bindKernelTidForChannel(channel, entry);
    const value = this.#requireMainScratchRegion().withLease((lease) => {
      // WHY: keep the fixed-mailbox path structurally identical to the
      // reservation path: all writes finish before the one kernel call, and
      // every readback occurs before the lease is revoked.
      stage(lease);
      const previousHandlePid = this.currentHandlePid;
      this.currentHandlePid = channel.pid;
      try {
        this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_handle_channel",
          [
            lease.exportPointer(0, CH_TOTAL_SIZE),
            CH_TOTAL_SIZE,
            channel.pid,
            retryToken,
          ],
        );
      } finally {
        this.currentHandlePid = previousHandlePid;
      }
      return finish(lease);
    });
    return { value, errno: 0 };
  }

  /**
   * Handle SYS_FORK and SYS_VFORK. The kernel does it, and ends the caller's
   * wait with the child's pid. What only a host can do comes as the effects of
   * a program report.
   */
  private handleFork(
    channel: ChannelInfo, syscallNr: number, origArgs: number[], mode: ProcessForkMode, entry: KernelWorkerEntryContext,
  ): void {
    if (channel.source instanceof GroupProcessAddressSpace && mode === PROCESS_FORK_MODE_FORK) {
      // The pages of the group are copied while no thread of the caller runs.
      channel.handling = true;
      this.#beginGroupMapping(channel, SYS_FORK, [], entry);
      return;
    }
    const launch = this.#kernelInstanceForEntry(entry).exports.kernel_launch_fork as (
      ...args: [number, number, number, bigint, bigint]
    ) => bigint;
    this.#launchBeganWithinKernelEntry(channel, syscallNr, origArgs, launch(
      channel.pid, this.guestTidForChannel(channel), mode, BigInt(origArgs[0]), BigInt(origArgs[1]),
    ), entry);
  }

  /** What the child of `FORK` launch `program` needs. */
  forkLaunch(program: number): ForkLaunch {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let record: Uint8Array | undefined;
    this.#runImmediateKernelEntry("fork launch", (entry) => {
      record = this.#requireMainScratchRegion().withLease((lease) => {
        const status = this.#invokeEntryScratchExport(entry, lease, "kernel_fork_launch", [
          BigInt(program), lease.exportPointer(0, FORK_LAUNCH_RECORD_BYTES), FORK_LAUNCH_RECORD_BYTES,
        ]);
        if (status < 0) throw new Error(`The kernel does not know fork launch ${program}: errno ${-status}`);
        return lease.copyOut(0, FORK_LAUNCH_RECORD_BYTES);
      });
      return undefined;
    });
    const [continuation, hasRoot, fn, argument, address, , prefixBytes, scratchBytes] =
      readRecordFields(record!, FORK_LAUNCH_RECORD_BYTES / 8);
    return {
      continuation,
      ...(hasRoot ? { root: { function: fn, argument } } : {}),
      ...(address ? { slot: { address, prefixBytes, scratchBytes } } : {}),
    };
  }

  /**
   * Handle SYS_SPAWN (path, path_len, blob, blob_len, pid_out). The kernel does
   * it, and ends the caller's wait once the child's program is committed. What
   * only a host can do comes as the effects of a program report.
   */
  #handleSpawn(channel: ChannelInfo, origArgs: number[], entry: KernelWorkerEntryContext): void {
    const [path, pathLength, blob, blobLength, pidOut] = origArgs.map((value) => BigInt(value));
    const launch = this.#kernelInstanceForEntry(entry).exports.kernel_launch_spawn as (
      ...args: [number, number, bigint, bigint, bigint, bigint, bigint]
    ) => bigint;
    this.#launchBeganWithinKernelEntry(channel, SYS_SPAWN, origArgs, launch(
      channel.pid, this.guestTidForChannel(channel), path, pathLength, blob, blobLength, pidOut,
    ), entry);
  }

  /** The kernel launches a program for the call in `channel`. `result` is the
   * generation of the caller's wait, or a negated errno. */
  #launchBeganWithinKernelEntry(
    channel: ChannelInfo, syscallNr: number, origArgs: number[], result: bigint, entry: KernelWorkerEntryContext,
  ): void {
    if (result < 0n) {
      this.completeChannel(channel, syscallNr, origArgs, undefined, -1, -Number(result), [], entry);
      return;
    }
    channel.kernelWaitGeneration = Number(result);
    this.#observeSyscallBlocked(channel, syscallNr, origArgs[0], "kernel", entry);
    // The kernel may have found at once that there is nothing to run.
    this.#settleKernelWaitsWithinKernelEntry(entry);
    this.#askAboutProgramsAfterKernelEntry(entry);
  }

  /** The kernel has something for the host to do about its programs. */
  #askAboutProgramsAfterKernelEntry(entry: KernelWorkerEntryContext): void {
    entry.deferProtocolEffect(() => { this.callbacks.onLaunch?.(); return undefined; });
  }

  /** Every entry that `exportName` has for `selector`, in order. */
  #readMetadataEntriesWithinKernelEntry(
    exportName: "kernel_exec_request_read",
    selector: number[],
    entry: KernelWorkerEntryContext,
  ): Uint8Array[] {
    const region = this.#requireMainScratchRegion();
    const entries: Uint8Array[] = [];
    for (let index = 0; ; index++) {
      const result = region.withLease((lease) => {
        const length = this.#invokeEntryScratchExport(
          entry,
          lease,
          exportName,
          [...selector, index, lease.exportPointer(0, region.capacity), region.capacity],
        );
        if (length >= 0) {
          const bytes = this.#checkedScratchProducerByteLength(length, region.capacity, exportName);
          entries.push(lease.copyOut(0, bytes));
        }
        return length;
      });
      if (result === -EINVAL) return entries;
      if (result < 0) throw new KernelScratchError(`${exportName} failed`, -result);
    }
  }

  /** Wait for bytes that a launch needs; see `awaitContent`. */
  awaitContent(): Promise<{ onTheWay: boolean; errno: number }> {
    return awaitContent(this);
  }

  /** The exec target of each launch that the host prepares. */
  readonly #launchTargets = new Map<number, number>();

  /** Bind the build of `target` that can run in a memory group, if the
   * machine has one. */
  async bindMemoryGroupProgram(pid: number, request: number, target: number): Promise<void> {
    const { buffer } = await copyPreparedExecTarget(this, pid, target);
    await this.#prepareMemoryGroupProgram(pid, request, target, buffer);
  }

  /** Compile the program that a launch found. */
  prepareProgram(
    pid: number, request: number, target: number, grouped: boolean, limits: ProcessMemoryLimits = this.processLimits,
  ): Promise<PreparedProgram> {
    return prepareProgram({
      kernel: this as PreparedExecKernel,
      pid,
      request,
      limits,
      compileModule: (bytes, contentId) => this.wasmModules.programModule(bytes, contentId),
      prepareLibraries: (module, bytes, grouped) => this.sharedLibraries.prepare(module, bytes, grouped),
      shareProgramImage: (bytes) => this.wasmModules.sharedProgramImage(bytes),
      sharedImageOf: (contentId, byteLength) => this.wasmModules.sharedImageOf(contentId, byteLength),
    }, target, grouped);
  }

  /**
   * Handle SYS_EXECVE (path, argv, envp) and SYS_EXECVEAT (dirfd, path, argv,
   * envp, flags) as `#handleSpawn` does. The wait of a caller whose program is
   * replaced ends with that program.
   */
  #handleExec(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
  ): void {
    const [dirfd, path, argv, envp, flags] = syscallNr === SYS_EXECVE
      ? [AT_FDCWD, ...origArgs.slice(0, 3), 0]
      : origArgs;
    const launch = this.#kernelInstanceForEntry(entry).exports.kernel_launch_exec as (
      ...args: [number, number, number, bigint, bigint, bigint, number]
    ) => bigint;
    this.#launchBeganWithinKernelEntry(channel, syscallNr, origArgs, launch(
      channel.pid, this.guestTidForChannel(channel), dirfd, BigInt(path), BigInt(argv), BigInt(envp), flags,
    ), entry);
  }

  /**
   * Handle SYS_CLONE: thread creation. Call the onClone callback to spawn
   * a thread Worker sharing the parent's Memory.
   */
  private handleClone(
    channel: ChannelInfo,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
  ): void {
    const cloneCallback = this.callbacks.onClone;
    if (!cloneCallback) {
      this.completeChannel(
        channel,
        SYS_CLONE,
        origArgs,
        undefined,
        -1,
        38,
        [],
        entry,
      );
      return;
    }

    if (channel.source instanceof GroupProcessAddressSpace) {
      // Making the slot takes several steps there.
      this.#beginGroupMapping(channel, SYS_CLONE, origArgs, entry);
      return;
    }
    // The kernel reads the request from the channel, checks it, makes the
    // thread with its slot and writes its id to the caller's word.
    const launch = this.#createThreadWithinKernelEntry(channel, entry);
    if (typeof launch === "number") {
      const registration = this.processes.get(channel.pid);
      if (launch === EAGAIN && registration && !registration.reportedThreadLimit) {
        registration.reportedThreadLimit = true;
        entry.deferObserverEffect(() => {
          console.warn(`[kernel-worker] pid=${channel.pid} has as many threads as it may. Rebuild it with `
            + "--kandelo-thread-slots=N, or raise the host's defaultThreadSlots.");
          return undefined;
        });
      }
      this.completeChannel(channel, SYS_CLONE, origArgs, undefined, -1, launch, [], entry);
      return;
    }
    this.#launchThreadWithinKernelEntry(channel, this.processes.get(channel.pid),
      this.activeChannelRequests.get(channel), launch, undefined, origArgs, entry);
  }

  /** The kernel made the thread that `channel` asked for. Have its Worker
   * started; the caller hears of the thread once that Worker can run. */
  #launchThreadWithinKernelEntry(
    channel: ChannelInfo,
    registration: ProcessRegistration | undefined,
    request: FrozenChannelRequest | undefined,
    launch: KernelThreadLaunch,
    place: GroupReplicaLaunch | undefined,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
  ): void {
    const { tid } = launch;
    const { attachment, pending } = createThreadChannelAttachment(
      this, channel.pid, tid, launch, place, channel.memory, channel.source, channel, request,
    );
    const cloneState: CloneRollbackState = {
      launch,
      registration,
      request,
      memory: channel.memory,
      source: channel.source,
      origArgs,
      cloneAttachment: attachment,
      pendingAttachment: pending,
    };
    // Event-driven dispatch does not otherwise need the polling flag. Here it
    // also distinguishes this suspended clone from a mailbox already woken
    // for teardown, before a later guest request can be selected.
    channel.handling = true;

    entry.deferProtocolTransactionStart(() => {
      // Destroy can complete the original mailbox while this detached start
      // waits its turn. Its Rust allocation still needs rollback even though
      // the channel-dispatch gate would now refuse that old mailbox.
      if (!this.#isCurrentCloneRequest(channel, cloneState)) {
        this.#runOrDeferAllocatedCloneCompletionKernelEntry(
          tid,
          `cancelled clone launch pid=${channel.pid}`,
          (cancellationEntry) => {
            this.#finishFailedCloneWithinKernelEntry(
              channel, cloneState, undefined, true,
              cancellationEntry,
            );
            return undefined;
          },
          cloneState,
        );
        return undefined;
      }
      let transaction: Promise<void>;
      try {
        transaction = Promise.resolve(
          this.callbacks.onClone!(attachment),
        );
      } catch (cause) {
        this.#runOrDeferAllocatedCloneCompletionKernelEntry(
          tid,
          `clone launch failure pid=${channel.pid}`,
          (failureEntry) => {
            this.#finishFailedCloneWithinKernelEntry(
              channel, cloneState, cause, false, failureEntry,
            );
            return undefined;
          },
          cloneState,
        );
        return undefined;
      }
      const completion = transaction.then(() => {
        this.#runOrDeferAllocatedCloneCompletionKernelEntry(
          tid,
          `clone launch completion pid=${channel.pid}`,
          (completionEntry) => {
              // A successful callback without an attachment is a real contract
              // failure even when teardown already retired its caller.
              if (pending.attachedChannelOffset === undefined) {
                this.#finishFailedCloneWithinKernelEntry(
                  channel, cloneState,
                  new Error(`onClone returned without attaching kernel tid ${tid}`),
                  false, completionEntry,
                );
                return undefined;
              }
              // The callback published its Worker owner before resolving. A
              // retired caller only loses result-publication authority; removing
              // this transferred channel would prevent that Worker's cooperative
              // exit and its exact memory-quiescence acknowledgement.
              cloneState.transferred = true;
              pendingThreadChannelAttachments.delete(attachment);
              if (
                !this.#isCurrentCloneImageWithinKernelEntry(
                  channel, cloneState, completionEntry,
                )
              ) {
                return undefined;
              }
              this.completeChannel(
                channel,
                SYS_CLONE,
                origArgs,
                undefined,
                tid,
                0,
                [],
                completionEntry,
              );
              return undefined;
          },
          cloneState,
        );
      }).catch((cause: unknown) => {
        this.#runOrDeferAllocatedCloneCompletionKernelEntry(
          tid,
          `clone launch rejection pid=${channel.pid}`,
          (failureEntry) => {
            this.#finishFailedCloneWithinKernelEntry(
              channel, cloneState, cause, false, failureEntry,
            );
            return undefined;
          },
          cloneState,
        );
      });
      this.#observeProtocolCompletionFailure(completion);
      return undefined;
    });
  }

  /**
   * An allocated TID needs cleanup after its caller mailbox has retired.
   * This canonical ingress therefore does not use the pending-channel gate;
   * completion bodies separately prove the exact frozen request and image.
   */
  #runOrDeferAllocatedCloneCompletionKernelEntry(
    tid: number,
    label: string,
    operation: (entry: KernelWorkerEntryContext) => undefined,
    state: CloneRollbackState,
  ): void {
    this.#kernelEntryGate.runOrDeferVoidIngress(
      `${label} tid=${tid}`,
      (scope, effects) => {
        if (this.#vfsChangeListeners.size && !this.#nativeFsDrainPending) {
          return this.#runKernelEntryOperation(scope, effects, (entry) =>
            this.#runNativeFsObservedOperation(entry, operation),
          );
        }
        return this.#runKernelEntryOperation(scope, effects, operation);
      },
      state,
    );
  }

  /** A logical completion revokes the existing frozen request identity. */
  #isCurrentCloneRequest(channel: ChannelInfo, state: CloneRollbackState): boolean {
    if (this.#terminalProcessTeardown) return false;
    const registration = state.registration;
    if (
      !registration || !state.request || state.request.syscallNr !== SYS_CLONE
      || this.processes.get(channel.pid) !== registration
      || registration.memory !== state.memory || channel.memory !== state.memory
      || registration.source !== state.source || channel.source !== state.source
      || !this.isRegisteredChannel(channel) || channel.handling !== true
      || this.activeChannelRequests.get(channel) !== state.request
    ) return false;
    return this.loadChannelStatus(channel) === CH_PENDING
      && processDataView(state.source, channel.channelOffset).getUint32(CH_SYSCALL, true) === SYS_CLONE;
  }

  #isCurrentCloneImageWithinKernelEntry(
    channel: ChannelInfo,
    state: CloneRollbackState,
    entry: KernelWorkerEntryContext,
  ): boolean {
    if (!this.#isCurrentCloneRequest(channel, state)
      || !this.#isProcessExecutionActiveWithinKernelEntry(channel.pid, entry)) return false;
    // Rust exec commit precedes replacement host registration. The old host
    // object can still match while it has already lost image authority.
    const generation = this.#processExecGenerationWithinKernelEntry(channel.pid, entry);
    if (generation instanceof Error) {
      this.#terminateForKernelProtocolFailureWithinKernelEntry(
        channel, `cannot confirm clone exec generation: ${generation.message}`, entry,
      );
      return false;
    }
    return generation === state.registration!.execGeneration;
  }

  /** Rollback owns an exact TID independently of the old mailbox's lifetime. */
  #finishFailedCloneWithinKernelEntry(
    channel: ChannelInfo,
    state: CloneRollbackState,
    cause: unknown,
    cancelled: boolean,
    entry: KernelWorkerEntryContext,
  ): void {
    const { tid } = state.launch;
    if (state.transferred) {
      // Successful launch has already made the thread observable. A later
      // publication failure cannot undo it as though no Worker ever ran.
      this.#failCloneProtocolWithinKernelEntry(
        channel, `clone completion failed after host adoption of tid ${tid}: ${String(cause)}`, entry,
      );
      return;
    }
    try {
      this.#rollbackCloneWithinKernelEntry(channel, state, entry);
    } catch (rollbackError) {
      this.#rethrowKernelEntryFatal(rollbackError);
      this.#failCloneProtocolWithinKernelEntry(
        channel,
        `could not roll back allocated tid ${tid}: ${
          rollbackError instanceof Error ? rollbackError.message : String(rollbackError)
        }`,
        entry,
      );
      return;
    }
    this.#completeFailedCloneWithinKernelEntry(channel, state, cause, cancelled, entry);
  }

  #failCloneProtocolWithinKernelEntry(channel: ChannelInfo, reason: string, entry: KernelWorkerEntryContext): void {
    this.#terminateForKernelProtocolFailureWithinKernelEntry(channel, reason, entry);
  }

  #completeFailedCloneWithinKernelEntry(channel: ChannelInfo, state: CloneRollbackState,
    cause: unknown, cancelled: boolean, entry: KernelWorkerEntryContext): void {
    // Classify refusal only after exact rollback; unknown ownership stays fatal.
    if (!cancelled && !isProcessMemoryCreatorAdmissionClosed(cause)) {
      entry.deferObserverEffect(() => {
        console.error(`[kernel-worker] onClone failed: ${String(cause)}`);
        return undefined;
      });
    }
    if (!this.#isCurrentCloneImageWithinKernelEntry(channel, state, entry)) return;
    this.completeChannel(channel, SYS_CLONE, state.origArgs, undefined, -1, ENOMEM, [], entry);
  }

  /**
   * Roll back every host and Rust owner created for one clone attempt.
   *
   * WHY: clone launch finishes from several asynchronous outcomes. The state
   * object retains only host identities; each outcome must supply its own
   * fresh lexical entry instead of a closure alias retaining old authority.
   */
  #rollbackCloneWithinKernelEntry(
    channel: ChannelInfo,
    state: CloneRollbackState,
    entry: KernelWorkerEntryContext,
  ): void {
    const { tid } = state.launch;
    pendingThreadChannelAttachments.delete(state.cloneAttachment);
    let transportRollbackError: unknown;
    const attachedChannelOffset =
      state.pendingAttachment.attachedChannelOffset;
    if (attachedChannelOffset !== undefined) {
      // A slot can be reused by another pthread in the same Memory as well
      // as by exec. Only the exact attached channel AND Rust TID are ours.
      const registration = this.processes.get(channel.pid);
      const attachedChannel = state.pendingAttachment.attachedChannel;
      if (registration?.memory === state.memory && registration.source === state.source && attachedChannel
        && attachedChannel.source === state.source
        && registration.channels.includes(attachedChannel)
        && this.channelTids.get(`${channel.pid}:${attachedChannelOffset}`) === tid) {
        try {
          // Complete withdrawal in this entry. The public wrapper would
          // queue another numeric lookup after this identity proof and Rust
          // rollback, when a replacement could already own the same slot.
          this.#removeChannelWithinKernelEntry(channel.pid, attachedChannelOffset, entry);
        } catch (error) {
          this.#rethrowKernelEntryFatal(error);
          transportRollbackError = error;
        }
      }
      state.pendingAttachment.attachedChannelOffset = undefined;
      state.pendingAttachment.attachedChannel = undefined;
    }
    this.#threadLaunchFailedWithinKernelEntry(channel.pid, tid, entry);
    // Once a channel was attached, a Worker may have been started in the
    // slot; then its owner gives the slot back, when that Worker is gone.
    if (attachedChannelOffset === undefined) {
      entry.deferProtocolEffect(() => {
        void this.giveBackThreadSlot(channel.pid, state.launch.slot.id, true)
          .catch((error) => this.#failKernelInstance(error));
        return undefined;
      });
    }
    if (transportRollbackError !== undefined) {
      throw transportRollbackError;
    }

  }

  /**
   * Handle SYS_EXIT/SYS_EXIT_GROUP: notify the kernel and clean up.
   *
   * For SYS_EXIT from a non-main channel (thread exit): notify kernel,
   * remove the channel, complete its mailbox and report logical exit.
   * For SYS_EXIT from main channel or SYS_EXIT_GROUP: current behavior.
   */
  private handleExit(
    channel: ChannelInfo,
    syscallNr: number,
    origArgs: number[],
    entry: KernelWorkerEntryContext,
  ): void {
    const exitStatus = origArgs[0];

    // Check if this is a thread exit (non-main channel + SYS_EXIT)
    const isMainChannel = this.isMainProcessChannel(channel);

    if (syscallNr === SYS_EXIT && !isMainChannel) {
      // Report logical exit after finalizing the thread and completing its
      // channel. Worker stop is proven separately.
      const tid = this.guestTidForChannel(channel);
      this.#finalizeThreadExitWithinKernelEntry(
        channel.pid,
        tid,
        channel.channelOffset,
        entry,
      );
      // Complete — never merely abandon — the channel on thread exit. This
      // flips the status word off CH_PENDING so the exiting guest's in-wasm
      // memory.atomic.wait32() returns and its waiter is removed while the
      // Worker is still alive. Only then may the browser host hard-terminate
      // it. Completing after terminate is not sufficient: browser engines may
      // leave the dead agent's waiter queued long enough to outlive the freed
      // slot. The guest wake protocol notifies exactly one waiter
      // (memory.atomic.notify(status, 1)); a stale parked waiter from the prior
      // thread then steals the reused thread's first-syscall notify, the
      // kernel's Atomics.waitAsync never fires, and the new thread wedges
      // forever. Observed as: MariaDB's connection-handler thread (cloned when
      // it accepts php-fpm's DB connection) never runs its first syscall, so
      // the WordPress-over-MariaDB demo never gets a MySQL greeting and hangs.
      this.completeChannelRaw(channel, 0, 0, entry, false, 'thread');
      return;
    }

    if (this.#finishSignalTermination(channel, entry)) return;

    // The guest-facing kernel_exit export must trap to implement `_Noreturn`.
    // The host adapter instead uses the ABI-43 returning boundary: treating an
    // arbitrary trap as a successful exit would hide a potentially half-
    // mutated kernel. Rust clears the exact task binding before this returns.
    this.#bindKernelTidForChannel(channel, entry);
    const exitExports = this.#kernelInstanceForEntry(entry).exports;
    const commitProcessExit = exitExports.kernel_commit_process_exit as
      ((status: number) => number) | undefined;
    if (!commitProcessExit) {
      throw new KernelExitCommitProtocolError(
        "Kernel missing required kernel_commit_process_exit export",
      );
    }
    let committedStatus: number;
    this.currentHandlePid = channel.pid;
    try {
      committedStatus = commitProcessExit(exitStatus);
    } finally {
      this.currentHandlePid = 0;
    }
    const expectedStatus = exitStatus & 0xff;
    if (committedStatus !== expectedStatus) {
      throw new KernelExitCommitProtocolError(
        `kernel committed exit status ${committedStatus} for process `
          + `${channel.pid}; expected ${expectedStatus}`,
      );
    }

    // A matching status alone does not prove that the process reached the
    // parent-visible zombie state. Validate the independent state transition
    // before publishing any host lifecycle effect.
    const getProcessState = exitExports.kernel_get_process_state as
      ((pid: number) => number) | undefined;
    if (!getProcessState) {
      throw new KernelExitCommitProtocolError(
        "Kernel missing required kernel_get_process_state export",
      );
    }
    const processState = getProcessState(channel.pid);
    if (processState !== PROCESS_STATE_EXITED) {
      throw new KernelExitCommitProtocolError(
        `kernel exit left process ${channel.pid} in state ${processState}`,
      );
    }
    // Rust's committed process-exit transition consumed every retry binding.
    // Drop the now-dead image's detached plans without issuing a second
    // numeric release against an Exited process.
    this.#forgetBlockingRetrySnapshotsAfterKernelLifecycle(channel.pid);
    // The kernel reports the end as it does any other, and that answers this
    // channel too.
    this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
  }

  /**
   * The kernel reported that process `pid`, a child of `parentPid`, ended with
   * `status`. Answers whatever its threads still ask, so that they leave, and
   * tells the embedder. The process may be reaped already.
   */
  #processEndedWithinKernelEntry(
    pid: number, parentPid: number, status: number, entry: KernelWorkerEntryContext,
  ): void {
    const registration = this.processes.get(pid);
    if (registration?.ended !== undefined) return;
    if (registration) registration.ended = status;
    this.#forgetBlockingRetrySnapshotsAfterKernelLifecycle(pid);
    this.#retireProcessHostTimersWithinKernelEntry(pid, entry, true);
    const running = registration !== undefined && registration.channels.length > 0;
    this.#wakeParentForSigchld(parentPid, entry);
    if (running) this.#retireExitedProcessChannels(registration, entry);
    entry.deferProtocolEffect(() => {
      // The kernel closed its descriptors, which others may wait for.
      this.scheduleWakeBlockedRetries();
      if (!running) this.cleanupTcpListeners(pid);
      this.callbacks.onExit?.(pid, status);
      return undefined;
    });
  }

  #hasEnded(pid: number): boolean {
    return this.processes.get(pid)?.ended !== undefined;
  }

  /** The exit status of process `pid`, or 128 and the signal that ended it.
   * Undefined while it lives, or if it is unknown. */
  processExitStatus(pid: number): number | undefined {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(`exit status query pid=${pid}`);
    }
    let status: number | undefined;
    this.#runImmediateKernelEntry(`exit status query pid=${pid}`, (entry) => {
      status = this.#processExitStatusWithinKernelEntry(pid, entry);
      return undefined;
    });
    return status;
  }

  #processExitStatusWithinKernelEntry(pid: number, entry: KernelWorkerEntryContext): number | undefined {
    const known = this.processes.get(pid)?.ended;
    if (known !== undefined) return known;
    const read = this.#kernelInstanceForEntry(entry).exports.kernel_get_process_exit_status as (pid: number) => number;
    const status = read(pid);
    return status < 0 ? undefined : status;
  }

  /**
   * Notify the kernel that a host worker for `pid` died asynchronously
   * (uncaught wasm trap, instantiation failure, externally terminated
   * Worker) WITHOUT going through the normal SYS_EXIT_GROUP path.
   *
   * Without this, an OOB/instantiation crash leaves the kernel
   * believing the process is still alive: any concurrent waitpid in
   * the parent then blocks until host destroy. P-06 / K-03 exposed
   * this — the child's wasm trapped during _start, the worker
   * reported it via `{type:"error"}`, the host posted `stderr` +
   * deactivated the process locally, but the kernel never marked the
   * pid as a zombie or woke the parent.
   *
   * Reports `cause` (what the host observed) to Rust, which decides the
   * signal the process dies of (`runtime_core::host_process_failure`),
   * marks the process signal-terminated, queues `SIGCHLD` on the parent, and
   * wakes any parked `waitpid` / `waitid`. An indirect-call `trap` the engine
   * reported refines the death to SIGILL.
   *
   * If the process has ended already, this does nothing: the kernel's exit
   * status wins. Host-side cleanup (channel removal, timer
   * cancellation) is still the caller's responsibility — call
   * `deactivateProcess` after this if the pid is going away.
   */
  notifyHostProcessCrashed(
    pid: number,
    cause: HostProcessFailureCause = "workerLost",
    trap?: WasmIndirectCallTrap,
  ): void {
    if (this.#hasEnded(pid)) return;
    this.#runOrDeferKernelEntry(
      "host process crash",
      (entry) => {
        this.#notifyHostProcessCrashedWithinKernelEntry(
          pid,
          cause,
          entry,
          trap,
        );
        return undefined;
      },
    );
  }

  #notifyHostProcessCrashedWithinKernelEntry(
    pid: number,
    cause: HostProcessFailureCause,
    entry: KernelWorkerEntryContext,
    trap?: WasmIndirectCallTrap,
  ): void {
    if (this.#processExitStatusWithinKernelEntry(pid, entry) !== undefined) return;
    const markFailed = entry.instance.exports
      .kernel_mark_process_failed as
      ((pid: number, cause: number, trap: number) => number) | undefined;
    if (!markFailed) {
      throw new Error("Kernel missing required kernel_mark_process_failed export");
    }
    const result = markFailed(pid, hostProcessFailureCode(cause), trap ?? 0);
    // A child that ended before it had an image may be reaped.
    if (result === -ESRCH && !this.processes.has(pid)) return;
    if (result !== 0) {
      const detail = result < 0 ? `errno ${-result}` : `invalid result ${result}`;
      throw new Error(
        `Kernel rejected signal-death transition for process ${pid}: ${detail}`,
      );
    }
    this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
  }

  #getProcessExitSignal(
    pid: number,
    entry?: KernelWorkerEntryContext,
  ): number {
    const getExitSignal = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_process_exit_signal as ((pid: number) => number) | undefined;
    if (!getExitSignal) {
      throw new Error("Kernel missing required kernel_get_process_exit_signal export");
    }
    return getExitSignal(pid);
  }

  /** Stop a channel boundary when signal delivery transitioned its process to Exited. */
  #finishSignalTermination(
    channel: ChannelInfo,
    entry?: KernelWorkerEntryContext,
  ): boolean {
    if (!this.#hasEnded(channel.pid) && this.#getProcessExitSignal(channel.pid, entry) <= 0) return false;
    // The kernel reports the end, which answers this channel.
    if (entry) this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
    else this.drainAndProcessWakeupEvents();
    return true;
  }

  private getParentPid(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): number | undefined {
    const getParentPid = this.#kernelInstanceForEntry(entry).exports.kernel_get_parent_pid as (
      pid: number,
    ) => number;
    const result = getParentPid(pid);
    return result > 0 ? result : undefined;
  }

  /**
   * The kernel may have sent the parent SIGCHLD. A thread of it that waits in
   * the host (poll, select, accept, a blocking pipe) learns of that only here,
   * until every wait is the kernel's (step 5 of
   * docs/plans/2026-09-27-guest-waits-into-rust.md).
   */
  #wakeParentForSigchld(parentPid: number | undefined, entry: KernelWorkerEntryContext): void {
    // Neither the host (0) nor synthetic init has a guest thread to interrupt.
    if (!parentPid || parentPid === SYNTHETIC_INIT_PID) return;
    this.sendSignalToProcess(parentPid, SIGCHLD, false, entry);
  }

  #validateKernelSignalTargetTid(targetTid: number): number {
    // -ESRCH is part of the export's contract: the process exited between
    // the signal queue and this interrupt attempt (e.g. a killactive close
    // racing the client teardown). Nothing is left to wake — map it to
    // "no target". Any other negative value is protocol corruption.
    if (targetTid === -ESRCH) return 0;
    if (!Number.isSafeInteger(targetTid) || targetTid < 0) {
      this.#failBlockingRetryProtocol(
        `kernel returned invalid signal target TID ${targetTid}`,
      );
    }
    return targetTid;
  }

  /**
   * Select one exact signal target through the required kernel authority.
   *
   * WHY: treating a missing export or malformed TID as "no target" could leave
   * a deliverable signal stranded while a host-owned wait remains parked.
   */
  #pickKernelSignalTargetTid(
    pid: number,
    signum: number,
    entry: KernelWorkerEntryContext,
  ): number {
    const pickSignalTarget = this.#kernelInstanceForEntry(entry).exports
      .kernel_pick_signal_target_tid as
        ((targetPid: number, signal: number) => number) | undefined;
    if (typeof pickSignalTarget !== "function") {
      this.#failBlockingRetryProtocol(
        "kernel signal-target selection export is unavailable",
      );
    }
    return this.#validateKernelSignalTargetTid(
      pickSignalTarget(pid, signum),
    );
  }

  /**
   * Query deliverability through the required kernel authority.
   *
   * Rust owns pending/blocked/ignored signal state. Only exact 0/1 results are
   * valid; truthiness would turn ABI corruption into an observable wake race.
   */
  #kernelThreadHasDeliverable(
    pid: number,
    tid: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const threadHasDeliverable = this.#kernelInstanceForEntry(entry).exports
      .kernel_thread_has_deliverable as
        ((targetPid: number, targetTid: number) => number) | undefined;
    if (typeof threadHasDeliverable !== "function") {
      this.#failBlockingRetryProtocol(
        "kernel deliverable-signal query export is unavailable",
      );
    }
    const result = threadHasDeliverable(pid, tid);
    // -ESRCH: the process (or that thread) is already gone — nothing is
    // deliverable. Part of the export's contract, not corruption.
    if (result === -ESRCH) return false;
    if (result !== 0 && result !== 1) {
      this.#failBlockingRetryProtocol(
        `kernel returned invalid deliverable-signal state ${result}`,
      );
    }
    return result === 1;
  }

  /**
   * Notify the kernel that a thread has exited.
   *
   * WHY: whole-process forced teardown retires the process memory, so it does
   * not need to publish a clear-TID wake. A surviving process must instead use
   * `finalizeThreadExit`, which clears and wakes the pointer returned by Rust.
   */
  notifyThreadExit(pid: number, tid: number): void {
    this.#runOrDeferKernelEntry(
      "thread exit",
      (entry) => {
        this.#notifyThreadExitWithinKernelEntry(pid, tid, entry);
        return undefined;
      },
    );
  }

  #notifyThreadExitWithinKernelEntry(
    pid: number,
    tid: number,
    entry?: KernelWorkerEntryContext,
    threadRan = false,
  ): number {
    const threadExit = this.#kernelInstanceForEntry(entry).exports
      .kernel_thread_exit as
      ((pid: number, tid: number, clearChildTid: number) => bigint) | undefined;
    if (!threadExit) {
      throw new Error("Kernel missing required kernel_thread_exit export");
    }
    // `threadRan` is the fact only the host knows: this thread really ran
    // and ended. The kernel then performs CLONE_CHILD_CLEARTID itself -- the
    // store and the wake of a joiner parked in its futex queue.
    const result = threadExit(pid, tid, threadRan ? 1 : 0);
    if (result < 0n) {
      const errno = Number(-result);
      throw new KernelTaskBindingError(
        pid,
        tid,
        errno,
        `Kernel could not remove tid ${tid} from process ${pid}: errno ${errno}`,
      );
    }
    const ctidPtr = Number(result);
    if (!Number.isSafeInteger(ctidPtr)) {
      throw new KernelTaskBindingError(
        pid,
        tid,
        EIO,
        `Kernel returned an invalid clear-TID pointer for tid ${tid} in process ${pid}`,
      );
    }
    return ctidPtr;
  }

  /** What the kernel needs from the host to start the thread that `channel`
   * asks for, or the errno of a request it refuses. */
  #createThreadWithinKernelEntry(
    channel: ChannelInfo,
    entry: KernelWorkerEntryContext,
  ): KernelThreadLaunch | number {
    return this.#requireMainScratchRegion().withLease((lease) => {
      const status = this.#invokeEntryScratchExport(entry, lease, "kernel_thread_create", [
        channel.pid, this.guestTidForChannel(channel), BigInt(channel.channelOffset),
        lease.exportPointer(0, THREAD_SLOT_LAUNCH_RECORD_BYTES), THREAD_SLOT_LAUNCH_RECORD_BYTES,
      ]);
      return status < 0 ? -status : decodeThreadLaunch(lease.copyOut(0, THREAD_SLOT_LAUNCH_RECORD_BYTES));
    });
  }

  /** Leave no trace of a thread that no Worker runs, up to its slot. An error other than
   * ESRCH leaves it unknown who owns the thread, and stays fatal. */
  #threadLaunchFailedWithinKernelEntry(
    pid: number,
    tid: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const launchFailed = this.#kernelInstanceForEntry(entry).exports.kernel_thread_launch_failed as (
      pid: number, tid: number,
    ) => number;
    const status = launchFailed(pid, tid);
    // An exec that replaced the program has removed the thread already.
    if (status === 0 || status === -ESRCH) return;
    throw new KernelTaskBindingError(pid, tid, -status);
  }

  /**
   * Complete kernel-side cleanup for a thread whose worker has stopped.
   * Normal pthread exit reaches this from SYS_EXIT. Crash paths use the same
   * cleanup so pthread_join waiters do not stay blocked on CLONE_CHILD_CLEARTID.
   *
   * Both identifiers matter: `channelOffset` removes the host mailbox/fork
   * context, while `tid` addresses the kernel/libc thread state and clear-TID
   * futex word used by joiners.
   */
  finalizeThreadExit(pid: number, tid: number, channelOffset: number): void {
    this.#runOrDeferKernelEntry(
      "thread exit finalization",
      (entry) => {
        this.#finalizeThreadExitWithinKernelEntry(
          pid,
          tid,
          channelOffset,
          entry,
        );
        return undefined;
      },
    );
  }

  #finalizeThreadExitWithinKernelEntry(
    pid: number,
    tid: number,
    channelOffset: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const channel = this.activeChannels.find(
      (ch) => ch.pid === pid && ch.channelOffset === channelOffset,
    );

    // Remove authoritative ThreadInfo, and let the kernel clear and wake the
    // CLONE_CHILD_CLEARTID word: a joiner is parked in the kernel's futex
    // queue, so only the kernel can wake it.
    this.#notifyThreadExitWithinKernelEntry(pid, tid, entry, true);
    if (channel) {
      // kernel_thread_exit consumed this TID's exact retry binding before it
      // removed task authority. Host retirement must not release it twice.
      this.#forgetBlockingRetrySnapshotAfterKernelLifecycle(channel);
    }
    try {
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
    } finally {
      this.#removeChannelWithinKernelEntry(pid, channelOffset, entry);
    }
  }

  /** Queue one host-scheduled expiration through the ABI-required kernel path. */
  private firePosixTimer(pid: number, timerId: number, signum: number): void {
    this.#runOrDeferKernelEntry(
      `POSIX timer expiration pid=${pid}`,
      (entry) => {
        const fire = this.#kernelInstanceForEntry(entry).exports.kernel_posix_timer_fire as (
          pid: number,
          timerId: number,
        ) => number;
        const targetTid = fire(pid, timerId);
        if (targetTid < 0) return undefined;

        if (targetTid > 0) {
          // A thread-directed expiry: the kernel's signal settle decides any
          // park of that thread (sigtimedwait, sigsuspend, futex, ...).
          this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
          return undefined;
        }

        this.sendSignalToProcess(pid, signum, false, entry);
        return undefined;
      },
    );
  }

  /** Drop every kernel-owned wait deadline belonging to `pid`. */
  #retireKernelWaitsForProcess(
    pid: number,
    entry?: KernelWorkerEntryContext,
  ): void {
    const instance = this.#kernelInstanceIfAvailableForEntry(entry);
    const retire = instance?.exports.kernel_wait_retire_process as
      | ((pid: number) => number)
      | undefined;
    if (typeof retire === "function") retire(pid);
  }

  /**
   * Deliver one host-originated signal through the authoritative kernel
   * ProcessTable. A temporarily detached host worker during exec does not make
   * the process disappear, so the host registration map cannot answer this
   * existence question truthfully.
   */
  signalProcess(pid: number, signum: number): boolean {
    if (!this.#initialized) throw new Error("Kernel not initialized");
    if (!Number.isSafeInteger(pid) || pid <= 0 || pid > MAX_KERNEL_TASK_ID) {
      throw new RangeError(`Invalid kernel process ID ${pid}`);
    }
    if (!Number.isSafeInteger(signum) || signum < 0 || signum > 64) {
      throw new RangeError(`Invalid POSIX signal number ${signum}`);
    }
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(
        `host signal delivery pid=${pid}`,
      );
    }

    let accepted: boolean | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `host signal delivery pid=${pid}`,
      (entry) => {
        accepted = this.#generateHostSignalWithinKernelEntry(
          pid,
          signum,
          entry,
        );
        if (accepted && signum !== 0) {
          this.sendSignalToProcess(pid, signum, false, entry);
        }
        return undefined;
      },
    );
    if (deferred || accepted === undefined) {
      throw new KernelReentrantEntryError(
        `host signal delivery pid=${pid}`,
      );
    }
    return accepted;
  }

  /**
   * Queue a signal on a target process through the host-owned kernel boundary.
   * The signal is recorded in the kernel's ProcessTable and will be delivered
   * via dequeueSignalForDelivery on the target's next guest checkpoint.
   */
  private sendSignalToProcess(
    targetPid: number,
    signum: number,
    queueSignal = true,
    entry?: KernelWorkerEntryContext,
  ): void {
    const testHook = this.#scratchBoundaryTestHooks?.sendSignalToProcess;
    if (testHook) {
      testHook(targetPid, signum, queueSignal);
      return;
    }
    if (!this.#kernelInstance || !this.#kernelMemory) return;
    if (!entry) {
      this.#runOrDeferKernelEntry(
        `host signal pid=${targetPid}`,
        (kernelEntry) => {
          this.sendSignalToProcess(
            targetPid,
            signum,
            queueSignal,
            kernelEntry,
          );
          return undefined;
        },
      );
      return;
    }

    // Do not gate on the host registration map: exec temporarily removes the
    // old worker registration while the same kernel Process (and its alarm)
    // remains alive. Queuing directly in the ProcessTable prevents a timer
    // that expires in that handoff window from being lost.
    if (
      queueSignal
      && !this.#generateHostSignalWithinKernelEntry(
        targetPid,
        signum,
        entry,
      )
    ) return;

    // Signal generation can synchronously stop or continue one or many
    // processes. Consume those transition events before any deliverability
    // query or blocked-syscall retry observes the target.
    this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);

    // A default action may have ended it. The drain above retired its Workers.
    if (this.#hasEnded(targetPid)) return;
    if (this.#getProcessExitSignal(targetPid, entry) > 0) return;

    // Select the exact eligible thread before waking a per-thread blocking
    // channel. A process-level "some thread accepts this" answer is not enough:
    // waking a different sleeper can complete its nanosleep early while leaving
    // the shared signal pending for the intended thread.
    const targetTid = this.#pickKernelSignalTargetTid(
      targetPid,
      signum,
      entry,
    );
    if (targetTid <= 0) return;

    // Ignored and default-ignore signals are consumed inside the kernel. Do
    // not shorten a sleep merely because its mask would have accepted a
    // signal that is no longer pending.
    if (!this.#kernelThreadHasDeliverable(targetPid, targetTid, entry)) return;

    // Signal is deliverable — wake any blocking syscall for this process

    // PCM and pipe write/writev waits live in the targeted writable registry,
    // not the poll-timer map below. Retry only the signal-selected thread.
    if (this.retryPendingWriterForCaughtSignal(targetPid, targetTid)) return;

    // 2. Pending ppoll/poll retry — wake ALL threads for this pid.
    //    Snapshot-and-skip-if-replaced: retrySyscall runs handleSyscall
    //    synchronously, and a wait that remains blocked can reinsert the SAME
    //    exact-channel key via pendingPollRetries.set. JS Map iterators are not
    //    snapshots — a deleted-then-reinserted key reappears at the tail and
    //    the raw for..of would revisit it forever, livelocking the whole
    //    kernel worker thread. Mirror wakeBlockedPoll /
    //    wakeAllBlockedRetries.
    const pollMatches = Array.from(this.pendingPollRetries.entries()).filter(
      ([, e]) => e.channel.pid === targetPid,
    );
    for (const [key, pollEntry] of pollMatches) {
      if (this.pendingPollRetries.get(key) !== pollEntry) continue;
      if (pollEntry.timer) this.#cancelRegisteredTimeout(pollEntry.timer);
      this.pendingPollRetries.delete(key);
      if (this.processes.has(targetPid)) {
        this.retrySyscall(pollEntry.channel);
      }
    }

    // 4. Pending select/pselect6 retries (same snapshot rationale).
    const selectMatches = Array.from(this.pendingSelectRetries.entries()).filter(
      ([, e]) => e.channel.pid === targetPid,
    );
    for (const [key, selectEntry] of selectMatches) {
      if (this.pendingSelectRetries.get(key) !== selectEntry) continue;
      this.#cancelRegisteredTimeout(selectEntry.timer);
      clearImmediate(selectEntry.timer);
      this.pendingSelectRetries.delete(key);
      if (!this.processes.has(targetPid)) continue;
      // A directed signal may target another pending mailbox. Re-enter that
      // exact channel through its public root after this scope unwinds.
      this.retrySyscall(selectEntry.channel);
    }
  }

  /**
   * Generate a host-owned signal while exact kernel-entry authority is live.
   * The boolean preserves ESRCH as an ordinary, truthful race outcome; every
   * other nonzero result is a host/kernel protocol failure after callers have
   * validated the PID and signal ranges.
   */
  #generateHostSignalWithinKernelEntry(
    targetPid: number,
    signum: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const generateHostSignal = this.#kernelInstanceForEntry(entry).exports
      .kernel_generate_host_signal as
        ((pid: number, signal: number) => number) | undefined;
    if (typeof generateHostSignal !== "function") {
      this.#failBlockingRetryProtocol(
        "kernel host-signal generation export is unavailable",
      );
    }
    let result: number;
    try {
      result = generateHostSignal(targetPid, signum);
    } catch (error) {
      this.#rethrowKernelEntryFatal(error);
      this.#failBlockingRetryProtocol(
        `kernel host-signal generation trapped for pid ${targetPid}`,
        error,
      );
    }
    if (result === -ESRCH) return false;
    if (!Number.isSafeInteger(result) || result !== 0) {
      this.#failBlockingRetryProtocol(
        `kernel rejected host signal ${signum} for pid ${targetPid}: ${result}`,
      );
    }
    return true;
  }

  /**
   * Make a process's memory reach `end` for the kernel, which is handing out
   * addresses there. Returns its size from before, or a negated errno.
   */
  #growProcessMemory(pid: number, end: number): number {
    const registration = this.processes.get(pid);
    if (registration === undefined || registration.source instanceof GroupProcessAddressSpace) return -ENOSYS;
    const { memory, ptrWidth } = registration;
    const before = memory.buffer.byteLength;
    if (end <= before) return before;
    try {
      growMemoryToCover(memory, end, ptrWidth);
    } catch {
      return -ENOMEM;
    }
    this.observeProcessMemoryTarget(memory, memory.buffer);
    // Growing detaches the view that a framebuffer of this process keeps.
    this.#kernel.framebuffers.rebindMemory(pid);
    return before;
  }

  /**
   * Change a process memory's mutation epoch: guest code may run on it, or
   * the host wrote it. Called for every published completion, materialized
   * completion, registered process, attached thread channel, kernel-published
   * wait completion and `host_proc_write_bytes`.
   */
  #noteGuestMayRun(source: ProcessMemorySource): void {
    this.#memoryRunEpochs.set(source, ++this.#memoryRunEpochCounter);
  }

  /**
   * `host_proc_quiescent_epoch`: the mutation epoch of `pid`'s memory if no
   * guest code of the process can be running, else -1.
   *
   * Every thread channel of the process must sit at `CH_PENDING`: a thread
   * stores it (sequentially consistent, after all its other stores) right
   * before it blocks, and only this worker's completion moves it on, so a
   * parked thread runs nothing but the glue's wait loop, which stores only
   * to a static outside every mapping. A thread that has not made its first
   * syscall has an idle channel: thread pages are zeroed before the channel
   * is attached, and the thread's Worker is created only after the attach.
   * A process with no channel, or whose memory another registration (a
   * vfork child) shares, is never quiescent. The kernel reads the bytes
   * after this load, so it sees every store the guest made before parking.
   * The proof built on this is `CleanStamp` in
   * crates/runtime-core/src/memory.rs.
   */
  #processQuiescentEpoch(pid: number): bigint {
    const registration = this.processes?.get(pid);
    if (!registration || registration.channels.length === 0) return -1n;
    // A parked channel alone cannot prove all translated replicas and their
    // writers are quiescent. Keep CleanStamp reuse disabled until that exact
    // image's execution/lifecycle barrier is integrated.
    if (registration.source instanceof GroupProcessAddressSpace) return -1n;
    for (const channel of registration.channels) {
      if (this.loadChannelStatus(channel) !== CH_PENDING) return -1n;
    }
    for (const other of this.processes.values()) {
      if (other !== registration && other.memory === registration.memory) {
        return -1n;
      }
    }
    return BigInt(this.#memoryRunEpochs.get(registration.source) ?? 0);
  }

  /**
   * Give a forked child, whose memory is registered and whose Worker has not
   * begun, its parent's shared mappings. Returns 0 or a negated errno.
   */
  inheritProcessSharedMappings(parentPid: number, childPid: number): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let result = 0;
    this.#runImmediateKernelEntry(`shared mapping inheritance child pid=${childPid}`, (entry) => {
      const inherit = this.#kernelInstanceForEntry(entry).exports.kernel_shared_mapping_inherit as (
        parentPid: number, childPid: number,
      ) => number;
      result = inherit(parentPid, childPid);
      return undefined;
    });
    return result;
  }

  /**
   * Set the mmap address space ceiling for a process.
   * Must be called before the process worker starts to prevent mmap
   * from allocating in the thread channel/TLS region.
   */
  setMaxAddr(pid: number, maxAddr: number): void {
    if (!this.#initialized) throw new Error("Kernel not initialized");
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(
        `process max-address update pid=${pid}`,
      );
    }
    let completed = false;
    const deferred = this.#runKernelEntryNowOrReject(
      `process max-address update pid=${pid}`,
      (entry) => {
        this.#setMaxAddrWithinKernelEntry(pid, maxAddr, entry);
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError(
        `process max-address update pid=${pid}`,
      );
    }
  }

  #setMaxAddrWithinKernelEntry(
    pid: number,
    maxAddr: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const setMaxAddrFn = this.#kernelInstanceForEntry(entry).exports
      .kernel_set_max_addr as
      ((pid: number, maxAddr: KernelPointer) => number) | undefined;
    if (setMaxAddrFn) {
      setMaxAddrFn(pid, this.toKernelPtr(maxAddr));
    }
  }

  /** Nothing of the host runs in thread slot `slot` of `pid` any more. `surely`
   * is false when a Worker there was ended without a sign that it had stopped.
   * Resolves to whether the rest of the program can go on without the slot. A
   * program that ended or was replaced took its slots with it. */
  async giveBackThreadSlot(pid: number, slot: number, surely: boolean): Promise<boolean> {
    if (this.#kernelFatalError !== null) return true;
    const giveBack = (surely: boolean): number => {
      let status = 0;
      this.#runImmediateKernelEntry(`give back thread slot pid=${pid}`, (entry) => {
        const giveBack = this.#kernelInstanceForEntry(entry).exports.kernel_give_back_thread_slot as
          (pid: number, slot: number, surely: number) => number;
        status = giveBack(pid, slot, surely ? 1 : 0);
        return undefined;
      });
      return status;
    };
    let status = await this.#askMemoryGroups(() => giveBack(surely), GROUP_PLACE_PATIENCE_MS);
    if (status === -EINTR_ERRNO) status = await this.#askMemoryGroups(() => giveBack(false));
    return status !== -ERRNO.EOWNERDEAD;
  }

  /**
   * Live `/dev/fb0` mappings reported by the kernel, indexed by pid.
   * Renderers (canvas in browser, no-op in Node) read from this on
   * each frame; the kernel populates it via the `host_bind_framebuffer`
   * import.
   */
  get framebuffers() {
    return this.#kernel.framebuffers;
  }

  /**
   * Return the wasm `Memory` for `pid` (or `undefined` if no such
   * process is registered). Renderers use this to build typed-array
   * views over the bound framebuffer region.
   */
  getProcessMemory(pid: number): WebAssembly.Memory | undefined {
    return this.processes.get(pid)?.memory;
  }

  /** Whether the dedicated worker has one usable, non-poisoned generation. */
  isKernelInitialized(): boolean {
    return this.#initialized
      && this.#kernelFatalError === null
      && this.#kernelInstance !== null;
  }

  /** First registered TCP listener port for bridge auto-selection. */
  firstTcpListenerPort(): number | null {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (!this.#initialized || this.#kernelInstance === null) return null;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      // WHY: listener registration publishes several host maps as one
      // protocol effect. A synchronous query cannot truthfully return while
      // that replacement is only partially committed.
      throw new KernelReentrantEntryError("first TCP listener query");
    }
    let port: number | null = null;
    let completed = false;
    const deferred = this.#runKernelEntryNowOrReject(
      "first TCP listener query",
      () => {
        const next = this.tcpListenerTargets.keys().next();
        port = next.done ? null : next.value;
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError("first TCP listener query");
    }
    return port;
  }

  /**
   * Per-process fork counter (parent side, incremented inside
   * `kernel_launch_fork`). Used by the spawn regression tests
   * to assert that a SYS_SPAWN call did NOT fall back to the fork path.
   *
   * Returns `u64::MAX` (as `bigint`) if the pid does not exist; callers
   * should compare against an explicit before-value rather than treating
   * "no process" as "0 forks".
  */
  getForkCount(pid: number): bigint {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelInstance === null) return 0n;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      // A result cannot be truthfully queued behind the export whose
      // in-progress mutation it is meant to observe.
      throw new KernelReentrantEntryError(
        `fork-count query pid=${pid}`,
      );
    }
    let count = 0n;
    let completed = false;
    const deferred = this.#runKernelEntryNowOrReject(
      `fork-count query pid=${pid}`,
      (entry) => {
        const fn = this.#kernelInstanceForEntry(entry).exports
          .kernel_get_fork_count as
          ((pid: number) => bigint) | undefined;
        count = typeof fn === "function" ? fn(pid) : 0n;
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError(
        `fork-count query pid=${pid}`,
      );
    }
    return count;
  }

  /** Kernel-owned sticky secure-execution state for one exact image. */
  // -------------------------------------------------------------------------
  // In-thread kernel (`direct-entry` kernels, the shipped default).
  //
  // A process Worker instantiates the kernel module itself, on this kernel's
  // shared memory, and runs eligible syscalls in its own thread under the big
  // kernel lock. This
  // Worker allocates each instance's thread descriptor (stack, TLS, scratch)
  // and settles what direct syscalls leave behind when they ring the
  // doorbell. Kernels without the exports never take this path.
  // -------------------------------------------------------------------------

  /**
   * Diagnostics for in-thread kernels: the deepest use of any direct
   * thread's own stack and of the shared kernel stack, and the live
   * direct-thread count.
   */
  directStats(): { maxStackBytes: number; sharedStackBytes: number; liveThreads: number } | undefined {
    let result: { maxStackBytes: number; sharedStackBytes: number; liveThreads: number } | undefined;
    const deferred = this.#runKernelEntryNowOrReject("direct stats", (entry) => {
      const stat = this.#kernelInstanceForEntry(entry).exports.kernel_direct_stat as
        ((which: number) => number) | undefined;
      if (typeof stat === "function") {
        result = { maxStackBytes: stat(4) >>> 0, sharedStackBytes: stat(6) >>> 0, liveThreads: stat(5) >>> 0 };
      }
      return undefined;
    });
    return deferred ? undefined : result;
  }

  /**
   * Per syscall number, how many calls the in-thread kernel served directly
   * and how many it sent back to the channel (diagnostics; only syscalls
   * with at least one call). Undefined without direct entries, or when the
   * kernel is busy and the read had to be deferred.
   */
  directSyscallCounts(): { nr: number; direct: number; fallback: number }[] | undefined {
    let result: { nr: number; direct: number; fallback: number }[] | undefined;
    const deferred = this.#runKernelEntryNowOrReject("direct syscall counts", (entry) => {
      const counts = this.#kernelInstanceForEntry(entry).exports.kernel_direct_syscall_counts as
        ((nr: number) => bigint) | undefined;
      if (typeof counts !== "function") return undefined;
      result = [];
      for (let nr = 0; nr < 512; nr++) {
        const packed = counts(nr);
        const direct = Number(packed & 0xffff_ffffn);
        const fallback = Number(packed >> 32n);
        if (direct !== 0 || fallback !== 0) result.push({ nr, direct, fallback });
      }
      return undefined;
    });
    return deferred ? undefined : result;
  }

  /** Current size of the kernel's linear memory (it never shrinks). */
  get kernelMemoryBytes(): number {
    return this.#kernelMemory?.buffer.byteLength ?? 0;
  }

  /**
   * Whether process and pthread Workers may run eligible syscalls in their
   * own kernel instance (docs/in-thread-kernel.md): `KernelConfig.directSyscalls`
   * (default true), and on Node `KANDELO_DIRECT_SYSCALLS=0` turns it off.
   * Off, no Worker gets an attachment, so each links the syscall submit
   * module's channel export (host/src/syscall-submit.ts).
   */
  get #directSyscallsEnabled(): boolean {
    return this.config.directSyscalls !== false
      && (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
        ?.KANDELO_DIRECT_SYSCALLS !== "0";
  }
  #directDoorbellArmed = false;

  /**
   * Owners of in-thread kernel descriptors: one per process or pthread
   * Worker, named in its attachment. Process Workers create their own
   * descriptors (stack, TLS, scratch in kernel memory) when they attach, so
   * the kernel keeps the registry; this Worker only says when a Worker is
   * gone. Keyed by owner id, each Worker's kernel lock identity; the
   * generation is its pid and process Memory (a vfork child shares its
   * parent's Memory under its own pid).
   */
  #directOwners = new Map<number, { pid: number; tid: number; space: ProcessMemorySource }>();
  #nextDirectOwner = 1;
  /**
   * Names this kernel's life locks (`DirectKernelAttachment.lifeLock`). Web
   * Locks are shared by every kernel of an origin (browser) or process
   * (Node), so a per-realm counter could name another kernel's Worker.
   */
  readonly #directLifeLockScope = globalThis.crypto.randomUUID();

  /**
   * Free the in-thread kernel descriptors of the retired generation (`pid`,
   * `space`). The host's generation ledger calls this once that exact
   * generation's Worker is retired, including an exec's superseded image,
   * which never reaches a kernel detach.
   */
  releaseDirectGeneration(pid: number, space: ProcessMemorySource): void {
    this.#releaseDirectOwners(pid, space);
  }

  /**
   * Free the descriptors of thread `tid`'s Worker in the generation (`pid`,
   * `space`) once that thread's Worker is gone; the process keeps running.
   */
  releaseDirectThread(pid: number, tid: number, space: ProcessMemorySource): void {
    this.#releaseDirectOwners(pid, space, tid);
  }

  /** The process (and thread) of Worker `owner`, for failure messages. */
  #directOwnerName(owner: number): string | undefined {
    const generation = this.#directOwners.get(owner);
    if (generation === undefined) return undefined;
    return generation.tid === generation.pid
      ? `process ${generation.pid}'s Worker`
      : `the Worker of thread ${generation.tid} of process ${generation.pid}`;
  }

  /**
   * The Worker of thread `tid` of generation (`pid`, `space`), or without
   * `tid` each of its Workers, has ended or failed. If it still holds the kernel lock it died
   * inside kernel code, and the kernel state it was changing is unknown:
   * poison the lock, fail the kernel instance, and return true.
   *
   * The Worker supervisor has already poisoned the lock for such a Worker
   * before it forwarded the event (host/src/worker-supervisor.ts), which
   * also ended any wait for the lock here; this names the process when the
   * kernel Worker was not waiting. Call it before any kernel entry made on
   * that Worker's behalf, which would trap on the poisoned lock. Lock-free:
   * it reads the lock word and touches only the lock's atomics.
   */
  failIfDirectWorkerHeldLock(pid: number, space: ProcessMemorySource, tid?: number): boolean {
    const access = getWasmPosixKernelRuntimeAccess(this.#kernel);
    for (const [owner, generation] of this.#directOwners) {
      if (generation.pid !== pid || generation.space !== space) continue;
      if (tid !== undefined && generation.tid !== tid) continue;
      if (access.directPoisonIfHolder(owner)) {
        this.#failKernelInstance(new Error(
          `${tid === undefined || tid === pid ? `process ${pid}'s` : `thread ${tid} of process ${pid}: its`} Worker ended `
          + "while holding the kernel lock inside a direct syscall; the kernel state it was changing is unknown",
        ));
        return true;
      }
    }
    return false;
  }

  #releaseDirectOwners(pid: number, space: ProcessMemorySource, tid?: number): void {
    // Checked before the locked entry below (see failIfDirectWorkerHeldLock).
    if (this.failIfDirectWorkerHeldLock(pid, space, tid)) return;
    const owners: number[] = [];
    for (const [owner, generation] of this.#directOwners) {
      if (generation.pid !== pid || generation.space !== space) continue;
      if (tid !== undefined && generation.tid !== tid) continue;
      owners.push(owner);
    }
    if (owners.length === 0) return;
    this.#runOrDeferKernelEntry(`direct descriptor release pid=${pid}${tid === undefined ? "" : ` tid=${tid}`}`, (entry) => {
      this.#releaseDirectDescriptorsWithinKernelEntry(owners, entry);
      return undefined;
    });
  }

  /** Every owner (process and thread Workers) of the generation (`pid`, `space`). */
  #directOwnersOf(pid: number, space: ProcessMemorySource): number[] {
    const owners: number[] = [];
    for (const [owner, generation] of this.#directOwners) {
      if (generation.pid === pid && generation.space === space) owners.push(owner);
    }
    return owners;
  }

  /**
   * Free the descriptors of `owners`, Workers that have been terminated.
   * Called from `releaseDirectGeneration` and `releaseDirectThread`.
   */
  #releaseDirectDescriptorsWithinKernelEntry(
    owners: readonly number[],
    entry: KernelWorkerEntryContext,
  ): void {
    const release = this.#kernelInstanceForEntry(entry).exports.kernel_direct_release_owner as
      ((owner: number) => number) | undefined;
    for (const owner of owners) {
      if (!this.#directOwners.delete(owner)) continue;
      release?.(owner);
    }
  }

  /**
   * The compiled syscall submit modules a process or thread Worker
   * instantiates on its program's memory, the one of the program's width, to
   * supply the program's `kandelo.syscall-submit.v1` or `.v2` import
   * (host/src/syscall-submit.ts).
   */
  syscallSubmitModules(): SyscallSubmitModules {
    if (this.#syscallSubmitModules === null) {
      throw new Error("syscall submit modules requested before kernel initialization");
    }
    return this.#syscallSubmitModules;
  }

  /**
   * What a spare Worker needs to instantiate a kernel instance before it is
   * given a process (`prepareDirectKernel` in
   * host/src/direct/direct-kernel-instance.ts), or undefined when this
   * kernel or host does not run direct syscalls.
   */
  directPreparation(): DirectKernelPreparation | undefined {
    if (!this.#directSyscallsEnabled) return undefined;
    // The syscall log prints each channel call as the kernel Worker serves
    // it; a direct call never passes through here, so while the log covers
    // wasm32 processes (the only ones that call directly) every call takes
    // the channel and the log stays complete.
    if (this.config.enableSyscallLog || this.config.syscallLogPtrWidth === 4) return undefined;
    const access = getWasmPosixKernelRuntimeAccess(this.#kernel);
    const module = access.module();
    const memory = this.#kernelMemory;
    const growGate = access.directGrowGate();
    if (module === null || access.directTls() === null || memory === null || growGate === null) return undefined;
    let kernelId = directKernelIds.get(memory);
    if (kernelId === undefined) directKernelIds.set(memory, kernelId = ++lastDirectKernelId);
    return { kernelId, module, memory, imports: access.directImports() ?? [], growGate };
  }

  /**
   * The kernel's compiled fork resume generator (crates/fork-resume), which
   * the generator Worker instantiates (host/src/fork-resume-service.ts).
   */
  forkResumeModule(): WebAssembly.Module {
    if (this.#forkResumeModule === null) {
      throw new Error("fork resume module requested before kernel initialization");
    }
    return this.#forkResumeModule;
  }

  /**
   * The rewriter each launched Worker adds retirement checks with to the
   * modules it compiles itself, or undefined where the engine needs none.
   */
  retirementChecksModule(): WebAssembly.Module | undefined {
    return this.#retirementChecks?.module;
  }

  /** The generator status buffer every launch gets (`forkResumeStatus`). */
  forkResumeStatus(): SharedArrayBuffer {
    return this.#forkResumeService.status;
  }

  /**
   * Hand a Worker's channel to the kernel's fork resume generator, starting
   * its Worker if none runs. The caller has checked the message came from
   * the process's current Worker; anything else is refused.
   */
  connectForkResume(message: ForkResumeConnectMessage): void {
    if (!(message.response instanceof SharedArrayBuffer)
        || message.response.byteLength !== FORK_RESUME_RESPONSE_BYTES
        || typeof message.port?.postMessage !== "function") {
      throw new Error(`pid=${message.pid}: malformed fork resume connection`);
    }
    this.#forkResumeService.connect(message);
  }

  /**
   * The resume modules Workers have compiled for `program`, for a launch's
   * `forkResumeModules`, or undefined when there are none.
   */
  forkResumeModules(program: WebAssembly.Module | undefined): ForkResumeModuleEntry[] | undefined {
    if (program === undefined) return undefined;
    const entries = this.#forkResumeModules.get(program)?.entries();
    return entries !== undefined && entries.length > 0 ? entries : undefined;
  }

  /**
   * Keep a resume module a Worker running `program` reported compiling.
   * The caller has checked the message came from that program's current
   * Worker. Anything that is not a module and a shape is refused, since the
   * module will be instantiated by the program's other Workers.
   */
  rememberForkResumeModule(program: WebAssembly.Module, message: ForkResumeModuleMessage): void {
    if (typeof message.shape !== "string" || !(message.module instanceof WebAssembly.Module)) {
      throw new Error(`pid=${message.pid}: malformed fork resume module report`);
    }
    let cache = this.#forkResumeModules.get(program);
    if (cache === undefined) {
      cache = new ForkResumeModuleCache();
      this.#forkResumeModules.set(program, cache);
    }
    cache.set(message.shape, message.module);
  }

  /**
   * What a process Worker needs to run direct syscalls, or undefined when
   * this kernel or host does not run them. Nothing is allocated here: the
   * Worker attaches lazily, creating its own descriptor in kernel memory on
   * its first eligible syscall (see host/src/direct/direct-kernel-instance.ts).
   */
  directAttachment(
    pid: number,
    tid: number,
    space: ProcessMemorySource,
  ): DirectKernelAttachment | undefined {
    const preparation = this.directPreparation();
    if (preparation === undefined) return undefined;
    // An owner id is the Worker's kernel lock identity: 0 means free, 1 is
    // this Worker, and bit 31 marks waiters (crates/runtime-core/src/
    // kernel_sync), so ids run from 2 to 2^31 - 1. They wrap long before
    // that matters in practice, and a live id is never reissued.
    let owner = this.#nextDirectOwner;
    do owner = owner >= 0x7fff_ffff ? 2 : owner + 1; while (this.#directOwners.has(owner));
    this.#nextDirectOwner = owner;
    this.#directOwners.set(owner, { pid, tid, space });
    // The process Worker computes CLOCK_MONOTONIC and CLOCK_REALTIME itself,
    // on this Worker's time base, so a direct clock_gettime agrees with one
    // the channel answers.
    const toNs = (t: { sec: number; nsec: number }): bigint => BigInt(t.sec) * 1_000_000_000n + BigInt(t.nsec);
    const mono = toNs(this.io.clockGettime(1));
    const real = toNs(this.io.clockGettime(0));
    return {
      ...preparation, pid, tid, owner,
      lifeLock: `kandelo-worker-life:${this.#directLifeLockScope}:${owner}`,
      clock: {
        timeOrigin: performance.timeOrigin,
        realtime: this.getWorkerRealtimeClock(),
        realtimeMinusMonotonicNs: real - mono,
      },
    };
  }

  /** Arm the doorbell direct syscalls ring (in-thread kernels only). */
  #armDirectDoorbellAtInit(): void {
    if (getWasmPosixKernelRuntimeAccess(this.#kernel).directTls() === null) return;
    this.#runOrDeferKernelEntry("direct syscall doorbell setup", (entry) => {
      const address = this.#kernelInstanceForEntry(entry).exports.kernel_direct_doorbell_addr as
        (() => number) | undefined;
      if (typeof address === "function") this.#armDirectDoorbell(address());
      return undefined;
    });
  }

  #armDirectDoorbell(address: number): void {
    if (this.#directDoorbellArmed || address === 0 || this.#kernelMemory === null) return;
    // Diagnostic only: measure direct syscalls without the doorbell drain.
    if ((globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
      ?.KANDELO_DIRECT_NO_DOORBELL === "1") return;
    // The doorbell is a static in low kernel memory, so a view of the current
    // buffer stays valid when the memory grows. The kernel reported its
    // address; a misaligned or out-of-range one is a broken kernel artifact.
    if (address % 4 !== 0 || address + 4 > this.#kernelMemory.buffer.byteLength) {
      throw new Error(`kernel direct doorbell address ${address} is outside kernel memory`);
    }
    this.#directDoorbellArmed = true;
    const words = new Int32Array(this.#kernelMemory.buffer);
    const index = address >>> 2;
    const listen = (): void => {
      if (this.#kernelFatalError !== null) return;
      const seen = Atomics.load(words, index);
      const waited = Atomics.waitAsync(words, index, seen);
      const next = waited.async ? waited.value : Promise.resolve("not-equal");
      void next.then(() => {
        this.#runOrDeferKernelEntry("direct syscall doorbell", (entry) => {
          this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
          return undefined;
        });
        listen();
      });
    };
    listen();
  }

  processSecureExec(pid: number): boolean {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelInstance === null) {
      throw new Error("kernel_process_secure_exec export is unavailable");
    }
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError(
        `secure-exec query pid=${pid}`,
      );
    }
    let marker: boolean | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `secure-exec query pid=${pid}`,
      (entry) => {
        marker = this.#processSecureExecWithinKernelEntry(pid, entry);
        return undefined;
      },
    );
    if (deferred || marker === undefined) {
      throw new KernelReentrantEntryError(
        `secure-exec query pid=${pid}`,
      );
    }
    return marker;
  }

  #processSecureExecWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const query = this.#kernelInstanceForEntry(entry).exports
      .kernel_process_secure_exec as ((pid: number) => number) | undefined;
    if (typeof query !== "function") {
      throw new Error("kernel_process_secure_exec export is unavailable");
    }
    const raw = query(pid);
    if (raw !== 0 && raw !== 1) {
      throw new Error(
        `kernel_process_secure_exec rejected pid=${pid}: ${raw}`,
      );
    }
    return raw === 1;
  }

  /**
   * Current size of the kernel's own Wasm linear memory in 64 KiB pages.
   *
   * This deliberately reports kernel memory, not any guest process memory.
   * Hosts use it for bounded-lifetime diagnostics such as proving that
   * repeated pipe/fork teardown reuses allocator-owned chunks.
  */
  getKernelMemoryPages(): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelInstance === null) {
      throw new Error("kernel_get_memory_pages export is unavailable");
    }
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("kernel memory-page query");
    }
    let pages = 0;
    let exportMissing = false;
    let completed = false;
    const deferred = this.#runKernelEntryNowOrReject(
      "kernel memory-page query",
      (entry) => {
        const fn = this.#kernelInstanceForEntry(entry).exports
          .kernel_get_memory_pages as (() => number) | undefined;
        if (typeof fn !== "function") {
          exportMissing = true;
        } else {
          pages = fn() >>> 0;
        }
        completed = true;
        return undefined;
      },
    );
    if (deferred || !completed) {
      throw new KernelReentrantEntryError("kernel memory-page query");
    }
    // Missing same-version exports are ordinary mismatch diagnostics. Raise
    // them after scope revocation so the query does not poison the generation.
    if (exportMissing) {
      throw new Error("kernel_get_memory_pages export is unavailable");
    }
    return pages;
  }

  /** Events at the host's keyboard and pointer, as `input/host-input.ts` encodes them. */
  reportInput(records: Uint8Array): void {
    this.#runOrDeferKernelEntry("input report and wake", (entry) => {
      this.#requireMainScratchRegion().withLease((lease) => {
        lease.copyFrom(records, 0, 0, records.byteLength);
        const result = this.#invokeEntryScratchExport(entry, lease, "kernel_input_report",
          [lease.exportPointer(0, records.byteLength), records.byteLength]);
        if (result !== 0) console.warn(`[kernel-worker] kernel_input_report returned ${result}`);
      });
      this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      this.scheduleWakeBlockedRetries(entry);
    });
  }

  /** Offers by sequence number, and waits for a selection by ticket, that the
   *  kernel has not ended yet. */
  readonly #clipboardOffers = new Map<number, (result: ClipboardOfferResult) => void>();
  readonly #clipboardWaits = new Map<number, (result: GuestClipboardResult) => void>();

  /** Hand each device notice the kernel queued to the request it ends. */
  #drainDeviceNoticesWithinKernelEntry(entry: KernelWorkerEntryContext): void {
    const { record_size: recordSize, offsets, kinds } = DEVICE_NOTICE_WIRE;
    const room = 16 * recordSize;
    for (;;) {
      const bytes = this.#requireMainScratchRegion().withLease((lease) =>
        lease.copyOut(0, recordSize * this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_take_device_notices",
          [lease.exportPointer(0, room), room],
        )));
      const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      for (let at = 0; at < bytes.byteLength; at += recordSize) {
        const kind = view.getUint32(at + offsets.kind, true);
        const id = view.getUint32(at + offsets.id, true);
        const status = view.getInt32(at + offsets.status, true);
        if (kind === kinds.clipboardOffer) {
          this.#clipboardOffers.get(id)?.(
            status === 0 ? { ok: true, seq: id } : clipboardAckFailure(status),
          );
          this.#clipboardOffers.delete(id);
        } else if (kind === kinds.clipboardGuestText) {
          this.#clipboardWaits.get(id)?.(status === 0
            ? this.#readGuestClipboardWithinKernelEntry(entry)
            : { ok: false, reason: "timeout" });
          this.#clipboardWaits.delete(id);
        } else if (kind === kinds.audioState) {
          entry.deferObserverEffect(() => {
            this.#audioStateListener?.(status as PcmStreamState);
          });
        } else if (kind === kinds.gpuState) {
          entry.deferObserverEffect(() => { this.#kgpuHost?.onState(status, id); });
        } else if (kind === kinds.gpuWorker && status === DEVICE_NOTICE_WIRE.gpuWorker.stop) {
          entry.deferObserverEffect(() => { this.#kgpuHost?.onStop(id); });
        } else if (kind === kinds.gpuWorker) {
          const readBacking = this.#kernelInstanceForEntry(entry).exports.kernel_kgpu_backing as () => bigint;
          const backing = readBacking();
          const memory = backing === 0n ? null
            : getWasmPosixKernelRuntimeAccess(this.#kernel).groupMemory(BigInt.asUintN(64, backing));
          entry.deferObserverEffect(() => { this.#kgpuHost?.onStart(id, memory); });
        }
      }
      if (bytes.byteLength < room) return;
    }
  }

  /**
   * Offer host clipboard text to the guest's clipboard agent through
   * `/dev/kandelo/clipboard`, and resolve with how the offer ended.
   *
   * The text is staged into the kernel in main-scratch-sized chunks and
   * committed as one offer inside a single kernel entry. `text` is UTF-8;
   * callers normalize line endings first (see `encodeClipboardText`).
   */
  offerClipboardText(
    text: Uint8Array,
    options: { timeoutMs?: number } = {},
  ): Promise<ClipboardOfferResult> {
    if (text.byteLength > KANDELO_CLIPBOARD_MAX_TEXT_BYTES) {
      return Promise.resolve({ ok: false, reason: "too-large" });
    }
    // The entry may run later; never read the caller's buffer after return.
    const bytes = text.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("clipboard offer and wake", (entry) => {
        const scratch = this.#requireMainScratchRegion();
        let staged = 0;
        scratch.withLease((lease) => {
          let offset = 0;
          // At least one call, so an empty text still restarts staging.
          do {
            const length = Math.min(bytes.byteLength - offset, scratch.capacity);
            if (length > 0) lease.copyFrom(bytes, 0, offset, length);
            staged = this.#invokeEntryScratchExport(
              entry,
              lease,
              "kernel_clipboard_stage",
              [lease.exportPointer(0, length), length, offset],
            );
            if (staged !== 0) return;
            offset += length;
          } while (offset < bytes.byteLength);
        });
        const seq = staged !== 0 ? staged : (entry.instance.exports
          .kernel_clipboard_offer as (timeoutMs: number) => number)(options.timeoutMs ?? 0);
        if (seq <= 0) {
          resolve(clipboardOfferFailure(seq));
          return undefined;
        }
        this.#clipboardOffers.set(seq, resolve);
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        return undefined;
      });
    });
  }

  // ---- Kandelo exchange (see crates/runtime-core/src/exchange) ----------

  readonly #exchangeSources = new ExchangeSourceCache((source, offset, length) => {
    this.#exchangeRangeRequester?.(source, offset, length);
  });
  #exchangeRangeRequester: ExchangeRangeRequester | null = null;
  #exchangeNotificationListener: ((notifications: ExchangeNotification[]) => void) | null = null;
  /** Reasons the host wants notifications: listener, offers, leases, watchers. */
  #exchangeInterest = 0;
  #exchangeByteLimit: number | null = null;
  #exchangeActivation: ExchangeActivation = "on-demand";
  /** The kernel's last consumer report. */
  #exchangeConsumerState: ExchangeConsumerState | null = null;

  #exchangeActive(): boolean {
    return this.#exchangeInterest > 0;
  }

  /**
   * Route exchange traffic: range requests go to the side that offered the
   * source, decoded notifications to the host's exchange state.
   */
  setExchangeHandlers(handlers: {
    requestRange: ExchangeRangeRequester;
    onNotifications: (notifications: ExchangeNotification[]) => void;
  }): void {
    this.#exchangeRangeRequester = handlers.requestRange;
    this.#exchangeNotificationListener = handlers.onNotifications;
  }

  /** The embedder's `exchange.activation`, applied at boot. */
  setExchangeActivation(mode: ExchangeActivation): void {
    this.#exchangeActivation = mode;
  }

  /** The quota for `work/` and `outbox/`, applied at boot. */
  setExchangeByteLimit(bytes: number): void {
    this.#exchangeByteLimit = bytes;
  }

  /** Count (+1) or uncount (-1) a reason to receive exchange notifications. */
  adjustExchangeInterest(delta: 1 | -1): void {
    this.#exchangeInterest = Math.max(0, this.#exchangeInterest + delta);
  }

  #initExchange(instance: WebAssembly.Instance): void {
    const init = instance.exports.kernel_exchange_init as
      | ((lo: number, hi: number) => number)
      | undefined;
    if (typeof init !== "function") {
      throw new Error("kernel lacks kernel_exchange_init; rebuild the kernel for this ABI");
    }
    const nonce = new Uint32Array(2);
    globalThis.crypto.getRandomValues(nonce);
    init(nonce[0]!, nonce[1]!);
    if (this.#exchangeByteLimit !== null) {
      const configure = instance.exports.kernel_exchange_configure as
        (lo: number, hi: number) => number;
      const limit = this.#exchangeByteLimit;
      const result = configure(limit >>> 0, Math.floor(limit / 0x1_0000_0000));
      if (result < 0) throw new Error(`kernel_exchange_configure failed with errno ${-result}`);
    }
    const configureActivation = instance.exports.kernel_exchange_configure_activation as
      (mode: number) => number;
    const configured = configureActivation(this.#exchangeActivation === "on-demand" ? 1 : 0);
    if (configured < 0) throw new Error(`kernel_exchange_configure_activation failed with errno ${-configured}`);
    this.#kernel.setExchangeSourceProvider((source, offset, dest) =>
      this.#exchangeSources.read(source, offset, dest));
  }

  /** The side that offered `source` answered a range request. */
  exchangeFulfillRange(source: bigint, offset: bigint, requested: number, bytes: Uint8Array): void {
    this.#exchangeSources.fulfill(source, offset, requested, bytes);
    this.#runOrDeferKernelEntry("exchange source bytes and wake", (entry) => {
      this.scheduleWakeBlockedRetries(entry);
      return undefined;
    });
  }

  /** The side that offered `source` can no longer read it (EIO by default). */
  exchangeFailRange(source: bigint, errno?: number): void {
    this.#exchangeSources.fail(source, errno);
    this.#runOrDeferKernelEntry("exchange source failure and wake", (entry) => {
      this.scheduleWakeBlockedRetries(entry);
      return undefined;
    });
  }

  /**
   * Run one exchange request from the main thread. Both worker entries call
   * this public ingress rather than handing the worker to a helper.
   */
  exchangeRequest(request: ExchangeWorkerRequest): Promise<unknown> {
    return runExchangeRequest(this, request);
  }

  /** Tell the kernel whether a host output listener exists. */
  exchangeSetListener(present: boolean): Promise<void> {
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange listener", (entry) => {
        // Required exports: kernel instantiation already proved they exist.
        const setListener = entry.instance.exports.kernel_exchange_set_listener as (present: number) => number;
        setListener(present ? 1 : 0);
        // The consumer may be parked reading `events`; the new line wakes it.
        this.scheduleWakeBlockedRetries(entry);
        resolve();
        return undefined;
      });
    });
  }

  /**
   * The kernel's consumer state, current as of this call: the kernel decides
   * about activation first, so the answer reflects the agent path now.
   */
  exchangeConsumerState(): Promise<ExchangeConsumerState | null> {
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange consumer state", (entry) => {
        this.#activateExchangeAgentWithinKernelEntry(entry);
        this.#drainExchangeNotificationsWithinKernelEntry(entry);
        resolve(this.#exchangeConsumerState);
        return undefined;
      });
    });
  }

  /** Whether a consumer holds `events`. */
  exchangeConsumerPresent(): Promise<boolean> {
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange consumer", (entry) => {
        const consumerPresent = entry.instance.exports.kernel_exchange_consumer_present as () => number;
        resolve(consumerPresent() === 1);
        return undefined;
      });
    });
  }

  /**
   * Stage a batch and commit it, in one kernel entry. Resolves with the IDs
   * and whether the batch is visible now or waits for a consumer; on any
   * failure the partly staged batch is cancelled.
   */
  exchangeOffer(offer: {
    label: string;
    entries: readonly Omit<ExchangeEntryRecord, "batch">[];
  }): Promise<
    | { ok: true; batch: Uint8Array; entries: Uint8Array[]; committed: boolean }
    | { ok: false; errno: number; stage: "begin" | "entry" | "commit"; index?: number }
  > {
    const label = new TextEncoder().encode(offer.label);
    // Encode every record before entering the kernel: a throw inside a
    // kernel entry fails the whole machine, while a malformed offer (an
    // oversized name, a non-finite time) is just a refused offer (EINVAL).
    // The batch ID is patched into each record's first 16 bytes later.
    let records: Uint8Array[];
    try {
      if (label.byteLength > 64) throw new RangeError("exchange source label too long");
      records = offer.entries.map((entry) => {
        if (!Number.isFinite(entry.mtimeMs)) throw new RangeError("exchange mtime is not finite");
        return encodeEntryRecord({ ...entry, batch: new Uint8Array(EXCHANGE_ID_BYTES) });
      });
    } catch {
      return Promise.resolve({ ok: false as const, errno: EINVAL, stage: "entry" as const });
    }
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange offer", (entry) => {
        const scratch = this.#requireMainScratchRegion();
        const now = Date.now();
        const nowLo = now >>> 0;
        const nowHi = Math.floor(now / 0x1_0000_0000);
        const result = scratch.withLease((lease) => {
          const idOffset = 0;
          const dataOffset = EXCHANGE_ID_BYTES * 2;
          lease.copyFrom(label, dataOffset);
          const begun = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_begin", [
            lease.exportPointer(dataOffset, label.byteLength), label.byteLength,
            lease.exportPointer(idOffset, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES, nowLo, nowHi,
          ]);
          if (begun !== 0) return { ok: false as const, errno: -begun, stage: "begin" as const };
          const batch = lease.copyOut(idOffset, EXCHANGE_ID_BYTES);
          const ids: Uint8Array[] = [];
          let failure: { ok: false; errno: number; stage: "entry" | "commit"; index?: number } | null = null;
          for (let index = 0; index < records.length; index++) {
            const record = records[index]!;
            record.set(batch, 0);
            if (dataOffset + record.byteLength > scratch.capacity) {
              failure = { ok: false, errno: 7, stage: "entry", index }; // E2BIG
              break;
            }
            lease.copyFrom(record, dataOffset);
            const added = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_add_entry", [
              lease.exportPointer(dataOffset, record.byteLength), record.byteLength,
              lease.exportPointer(EXCHANGE_ID_BYTES, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES, nowLo, nowHi,
            ]);
            if (added !== 0) {
              failure = { ok: false, errno: -added, stage: "entry", index };
              break;
            }
            ids.push(lease.copyOut(EXCHANGE_ID_BYTES, EXCHANGE_ID_BYTES));
          }
          if (failure === null) {
            lease.copyFrom(batch, 0);
            const committed = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_commit", [
              lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
            ]);
            if (committed >= 0) {
              return { ok: true as const, batch, entries: ids, committed: committed === 0 };
            }
            failure = { ok: false, errno: -committed, stage: "commit" };
          }
          // Nothing of a failed offer stays staged.
          lease.copyFrom(batch, 0);
          this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_cancel", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
          ]);
          return failure;
        });
        if (result.ok) {
          // A consumer parked on `events` must see the new line.
          this.scheduleWakeBlockedRetries(entry);
          this.#drainExchangeNotificationsWithinKernelEntry(entry);
        }
        resolve(result);
        return undefined;
      });
    });
  }

  /** Cancel a batch at any stage; resolves with 0 or a negative errno. */
  exchangeCancel(batch: Uint8Array): Promise<number> {
    const id = batch.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange cancel", (entry) => {
        const result = this.#requireMainScratchRegion().withLease((lease) => {
          lease.copyFrom(id, 0);
          return this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_cancel", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
          ]);
        });
        this.#drainExchangeNotificationsWithinKernelEntry(entry);
        resolve(result);
        return undefined;
      });
    });
  }

  /** Read up to `length` bytes of a published output; a negative errno on failure. */
  exchangeReadOutput(output: Uint8Array, offset: number, length: number): Promise<Uint8Array | number> {
    const id = output.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange output read", (entry) => {
        const scratch = this.#requireMainScratchRegion();
        const capacity = Math.min(length, scratch.capacity - EXCHANGE_ID_BYTES);
        const result = scratch.withLease((lease) => {
          lease.copyFrom(id, 0);
          const count = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_read_output", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES, offset >>> 0, Math.floor(offset / 0x1_0000_0000),
            lease.exportPointer(EXCHANGE_ID_BYTES, capacity), capacity,
          ]);
          return count < 0 ? count : lease.copyOut(EXCHANGE_ID_BYTES, count);
        });
        resolve(result);
        return undefined;
      });
    });
  }

  /** End the host's lease on an output; resolves with 0 or a negative errno. */
  exchangeReleaseOutput(output: Uint8Array): Promise<number> {
    const id = output.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange output release", (entry) => {
        const result = this.#requireMainScratchRegion().withLease((lease) => {
          lease.copyFrom(id, 0);
          return this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_release_output", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
          ]);
        });
        // A stream's writers parked on a full FIFO now get EPIPE.
        this.#wakeExchangeReadersWithinKernelEntry(entry);
        resolve(result);
        return undefined;
      });
    });
  }

  /**
   * Write host bytes into an input stream's FIFO; resolves with how many fit
   * (possibly 0) or a negative errno. Readers parked on it are woken.
   */
  exchangeStreamPush(source: bigint, bytes: Uint8Array): Promise<number> {
    const data = bytes.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange stream push", (entry) => {
        const scratch = this.#requireMainScratchRegion();
        const length = Math.min(data.byteLength, scratch.capacity);
        const result = scratch.withLease((lease) => {
          lease.copyFrom(data.subarray(0, length), 0);
          return this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_stream_push", [
            lease.exportPointer(0, length), length,
            Number(source & 0xffff_ffffn), Number(source >> 32n),
          ]);
        });
        if (result > 0) this.#wakeExchangeReadersWithinKernelEntry(entry);
        this.#drainExchangeIfPendingWithinKernelEntry(entry);
        resolve(result);
        return undefined;
      });
    });
  }

  /** The host stream behind an input ended, cleanly or not. */
  exchangeStreamEnd(source: bigint, failed: boolean): Promise<number> {
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange stream end", (entry) => {
        // Required export: kernel instantiation already proved it exists.
        const end = entry.instance.exports.kernel_exchange_stream_end as
          (sourceLo: number, sourceHi: number, failed: number) => number;
        const result = end(Number(source & 0xffff_ffffn), Number(source >> 32n), failed ? 1 : 0);
        this.#wakeExchangeReadersWithinKernelEntry(entry);
        this.#drainExchangeIfPendingWithinKernelEntry(entry);
        resolve(result);
        return undefined;
      });
    });
  }

  /** Become a streamed output's reader; a writer waiting in open proceeds. */
  exchangeStreamStart(output: Uint8Array): Promise<number> {
    const id = output.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange stream start", (entry) => {
        const result = this.#requireMainScratchRegion().withLease((lease) => {
          lease.copyFrom(id, 0);
          return this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_stream_start", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
          ]);
        });
        this.#wakeExchangeReadersWithinKernelEntry(entry);
        resolve(result);
        return undefined;
      });
    });
  }

  /**
   * Read a streamed output: bytes, an empty array at its end, or a negative
   * errno (`-EAGAIN` while a writer may still write). Writers parked on a
   * full FIFO are woken.
   */
  exchangeStreamRead(output: Uint8Array, length: number): Promise<Uint8Array | number> {
    const id = output.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange stream read", (entry) => {
        const scratch = this.#requireMainScratchRegion();
        const capacity = Math.max(1, Math.min(length, scratch.capacity - EXCHANGE_ID_BYTES));
        const result = scratch.withLease((lease) => {
          lease.copyFrom(id, 0);
          const count = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_stream_read", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
            lease.exportPointer(EXCHANGE_ID_BYTES, capacity), capacity,
          ]);
          return count < 0 ? count : lease.copyOut(EXCHANGE_ID_BYTES, count);
        });
        if (result instanceof Uint8Array && result.byteLength > 0) this.#wakeExchangeReadersWithinKernelEntry(entry);
        resolve(result);
        return undefined;
      });
    });
  }

  /** A streamed output's `user.kandelo.end`, or a negative errno (`-ENODATA`: none). */
  exchangeOutputEnd(output: Uint8Array): Promise<Uint8Array | number> {
    const id = output.slice();
    return new Promise((resolve) => {
      this.#runOrDeferKernelEntry("exchange output end", (entry) => {
        const scratch = this.#requireMainScratchRegion();
        const capacity = Math.min(1024, scratch.capacity - EXCHANGE_ID_BYTES);
        const result = scratch.withLease((lease) => {
          lease.copyFrom(id, 0);
          const count = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_output_end", [
            lease.exportPointer(0, EXCHANGE_ID_BYTES), EXCHANGE_ID_BYTES,
            lease.exportPointer(EXCHANGE_ID_BYTES, capacity), capacity,
          ]);
          return count < 0 ? count : lease.copyOut(EXCHANGE_ID_BYTES, count);
        });
        resolve(result);
        return undefined;
      });
    });
  }

  /**
   * An exchange operation changed a FIFO whose other end is the host. A guest
   * transfer blocked on it is parked in the kernel, which re-runs it when its
   * readiness event is drained; drain now, then wake the host-owned waits
   * (poll, select) as before.
   */
  #wakeExchangeReadersWithinKernelEntry(entry: KernelWorkerEntryContext): void {
    this.#requestKernelWaitSettle();
    this.scheduleWakeBlockedRetries(entry);
  }

  #kernelWaitSettleScheduled = false;

  /**
   * Drain the kernel's wake events in an entry of their own, soon.
   *
   * A host operation that writes into or reads from a kernel pipe directly
   * (host stdin, the TCP, HTTP and exchange bridges) changes readiness that a
   * transfer parked in the kernel waits on; the kernel re-runs such a park
   * when its wake events are drained. The drain can complete channels and
   * retire processes, so it runs as its own entry rather than in the middle
   * of the caller's, whose detached effects must keep their order.
   */
  #requestKernelWaitSettle(): void {
    if (this.#kernelWaitSettleScheduled) return;
    this.#kernelWaitSettleScheduled = true;
    setImmediate(() => {
      this.#kernelWaitSettleScheduled = false;
      this.#runOrDeferKernelEntry("kernel wait settle", (entry) => {
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        return undefined;
      });
    });
  }

  #drainExchangeIfPendingWithinKernelEntry(entry: KernelWorkerEntryContext): void {
    const takePending = entry.instance.exports.kernel_exchange_take_pending as () => number;
    if (takePending() === 1) this.#drainExchangeNotificationsWithinKernelEntry(entry);
  }

  #drainExchangeNotificationsWithinKernelEntry(entry: KernelWorkerEntryContext): void {
    const scratch = this.#requireMainScratchRegion();
    const notifications: ExchangeNotification[] = [];
    // Activation can queue more notifications (its state, a backoff timer);
    // each round decides at most once, so this ends.
    for (let round = 0; round < 8; round++) {
      const start = notifications.length;
      for (;;) {
        const bytes = scratch.withLease((lease) => {
          const written = this.#invokeEntryScratchExport(entry, lease, "kernel_exchange_drain_notifications", [
            lease.exportPointer(0, scratch.capacity), scratch.capacity,
          ]);
          return written > 0 ? lease.copyOut(0, written) : null;
        });
        if (bytes === null) break;
        notifications.push(...decodeNotifications(bytes));
      }
      if (!notifications.slice(start).some((n) => n.kind === "activation-check")) break;
      this.#activateExchangeAgentWithinKernelEntry(entry);
    }
    const forwarded: ExchangeNotification[] = [];
    for (const notification of notifications) {
      switch (notification.kind) {
        case "source-released":
          this.#exchangeSources.release(notification.source);
          forwarded.push(notification);
          break;
        case "activation-check":
          break;
        case "activation-timer":
          setTimeout(() => {
            this.#runOrDeferKernelEntry("exchange activation backoff", (timerEntry) => {
              this.#activateExchangeAgentWithinKernelEntry(timerEntry);
              this.#drainExchangeIfPendingWithinKernelEntry(timerEntry);
              return undefined;
            });
          }, notification.delayMs);
          break;
        case "consumer-state":
          this.#exchangeConsumerState = notification.consumer;
          forwarded.push(notification);
          break;
        default:
          forwarded.push(notification);
      }
    }
    if (forwarded.length > 0) this.#exchangeNotificationListener?.(forwarded);
  }

  /**
   * Ask the kernel to decide about activation now. It launches the agent as
   * it does a posix_spawn child, with init as the parent.
   */
  #activateExchangeAgentWithinKernelEntry(entry: KernelWorkerEntryContext): void {
    const activate = entry.instance.exports.kernel_exchange_activate as
      (nowLo: number, nowHi: number) => number;
    const now = Date.now();
    if (activate(now >>> 0, Math.floor(now / 0x1_0000_0000)) > 0) this.#askAboutProgramsAfterKernelEntry(entry);
  }

  /**
   * Copy-out: resolve with the next desktop selection the guest's clipboard
   * agent reports, or `timeout`. Callers send this before delivering the copy
   * chord, so the guest's copy is the change it waits for.
   */
  waitForGuestClipboardText(
    options: { timeoutMs?: number } = {},
  ): Promise<GuestClipboardResult> {
    return new Promise((resolve, reject) => {
      this.#runOrDeferKernelEntry("clipboard guest wait", (entry) => {
        const ticket = (entry.instance.exports.kernel_clipboard_await_guest_text as
          (timeoutMs: number) => number)(options.timeoutMs ?? 0);
        if (ticket <= 0) {
          reject(new Error(`kernel_clipboard_await_guest_text returned ${ticket}`));
          return undefined;
        }
        this.#clipboardWaits.set(ticket, resolve);
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        return undefined;
      });
    });
  }

  /** The reported selection, read in scratch-sized chunks inside one entry, so
   *  the text cannot change between chunks. */
  #readGuestClipboardWithinKernelEntry(entry: KernelWorkerEntryContext): GuestClipboardResult {
    const chunks: Uint8Array[] = [];
    let total = 0;
    let dropped = false;
    const scratch = this.#requireMainScratchRegion();
    scratch.withLease((lease) => {
      for (;;) {
        const n = this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_clipboard_guest_read",
          [lease.exportPointer(0, scratch.capacity), scratch.capacity, total],
        );
        // -ENOENT: the agent released the device after reporting, which
        // drops the text. Reading it as "" would empty the host clipboard.
        if (n < 0) { dropped = true; return; }
        if (n === 0) return;
        chunks.push(lease.copyOut(0, n));
        total += n;
      }
    });
    if (dropped) return { ok: false, reason: "no-agent" };
    const bytes = new Uint8Array(total);
    let at = 0;
    for (const c of chunks) { bytes.set(c, at); at += c.byteLength; }
    try {
      return { ok: true, text: new TextDecoder("utf-8", { fatal: true }).decode(bytes) };
    } catch {
      return { ok: false, reason: "invalid-text" };
    }
  }

  /**
   * Say who plays the machine's sound, and return its versioned shared ring.
   * If the host plays it, this Worker observes the AudioWorklet's cursor.
   * Otherwise the kernel plays it to nowhere, in real time.
   */
  claimPcmTransport(hostPlays: boolean): PcmTransportDescriptor {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#pcmTransportDescriptor) return this.#pcmTransportDescriptor;
    if (
      !this.#initialized ||
      this.#kernelInstance === null ||
      this.#kernelMemory === null
    ) {
      throw new Error("kernel is not initialized for PCM transport claim");
    }

    let descriptor: PcmTransportDescriptor | null = null;
    let claimResult: number | null = null;
    let exportMissing = false;
    this.#runImmediateKernelEntry("PCM transport claim", (entry) => {
      const exports = this.#kernelInstanceForEntry(entry).exports;
      const ptrFn = exports.kernel_pcm_transport_ptr as
        | (() => number | bigint)
        | undefined;
      const lenFn = exports.kernel_pcm_transport_len as
        | (() => number)
        | undefined;
      const claimFn = exports.kernel_pcm_claim_transport as
        | ((mode: number) => number)
        | undefined;
      if (
        typeof ptrFn !== "function" ||
        typeof lenFn !== "function" ||
        typeof claimFn !== "function"
      ) {
        exportMissing = true;
        return undefined;
      }

      const controlOffset = checkedKernelExportPointer(
        ptrFn(),
        this.#kernelPointerWidth,
        "PCM transport pointer",
      );
      const totalBytes = lenFn();
      if (
        !Number.isSafeInteger(totalBytes) ||
        totalBytes <= PCM_CONTROL_BYTES
      ) {
        throw new KernelScratchError(
          `kernel returned invalid PCM transport length ${totalBytes}`,
          EIO,
        );
      }
      const range = checkedMemoryRange(
        this.#kernelMemory!,
        controlOffset,
        totalBytes,
        this.#kernelPointerWidth,
        "PCM transport",
      );
      // WHY: SharedArrayBuffer cannot lend a bounded subrange. The trusted
      // machine-level audio driver receives the backing plus checked offsets;
      // its protocol exposes only this validated control-and-ring window.
      const buffer = this.#kernelMemory!.buffer as ArrayBufferLike;
      if (!(buffer instanceof SharedArrayBuffer)) {
        throw new KernelScratchError(
          "PCM transport is not backed by shared kernel memory",
          EIO,
        );
      }

      const candidate = Object.freeze({
        buffer,
        controlOffset: range.pointer,
        controlBytes: PCM_CONTROL_BYTES,
        dataOffset: range.pointer + PCM_CONTROL_BYTES,
        dataBytes: range.length - PCM_CONTROL_BYTES,
      }) as PcmTransportDescriptor;
      validatePcmTransport(candidate);
      descriptor = candidate;
      claimResult = claimFn(hostPlays ? PcmTransportMode.SharedClock : PcmTransportMode.Silent);
      return undefined;
    });

    if (exportMissing) {
      throw new Error("kernel does not expose a shared PCM transport");
    }
    if (descriptor === null || claimResult === null) {
      throw new Error("kernel did not complete the PCM transport claim");
    }
    if (!Number.isSafeInteger(claimResult) || claimResult > 0) {
      throw new Error(
        `kernel returned invalid PCM transport claim result ${claimResult}`,
      );
    }
    if (claimResult < 0) {
      throw new Error(
        `failed to claim PCM transport: errno ${-claimResult}`,
      );
    }
    this.#pcmTransportDescriptor = descriptor;
    if (hostPlays) this.startPcmWakeObserver(descriptor);
    return descriptor;
  }

  #audioStateListener: ((state: PcmStreamState) => void) | null = null;

  /** Call `listener` at each change of the sound device's state. It is closed
   *  until a program opens it. */
  onAudioState(listener: (state: PcmStreamState) => void): void {
    this.#audioStateListener = listener;
  }

  /** Stop host-side observation before terminating a kernel worker. */
  shutdownPcmTransport(): void {
    this.#pcmWakeObserverGeneration++;
    const descriptor = this.#pcmTransportDescriptor;
    this.#pcmTransportDescriptor = null;
    if (descriptor) {
      const words = pcmControlWords(descriptor);
      // Pair the notification with a sequence change so an observer racing
      // between its lifecycle check and waitAsync cannot miss shutdown.
      Atomics.add(words, PCM_CONTROL.wakeSeq, 1);
      Atomics.notify(words, PCM_CONTROL.wakeSeq);
    }
  }

  /**
   * Give the physical audio clock a bounded chance to consume an orphaned
   * close tail before machine teardown. A suspended browser context times out
   * truthfully; ordinary descriptor close/SYNC remains unbounded in the guest.
   */
  async waitForPcmDrain(timeoutMs: number): Promise<boolean> {
    const descriptor = this.#pcmTransportDescriptor;
    if (!descriptor) return true;
    const words = pcmControlWords(descriptor);
    const deadline = performance.now() + Math.max(0, timeoutMs);
    let observed = Atomics.load(words, PCM_CONTROL.wakeSeq);
    while (true) {
      // Reconcile before testing the cursor or arming a wait. In particular,
      // the final AudioWorklet quantum may already have published its cursor
      // and one-shot notification before this continuation gets to run.
      this.#reconcilePcmTransport(
        "PCM teardown-drain reconciliation",
        descriptor,
      );

      if (
        readProducerPosition(words) <= readEffectiveConsumerPosition(words)
      ) {
        return true;
      }
      const remaining = deadline - performance.now();
      if (remaining <= 0) return false;

      const current = Atomics.load(words, PCM_CONTROL.wakeSeq);
      if (current !== observed) {
        observed = current;
        continue;
      }

      // waitAsync compares and arms atomically. A sequence change after the
      // load therefore either returns "not-equal" or wakes this waiter.
      const wait = Atomics.waitAsync(
        words,
        PCM_CONTROL.wakeSeq,
        observed,
        remaining,
      );
      if (wait.async) await wait.value;
      observed = Atomics.load(words, PCM_CONTROL.wakeSeq);
    }
  }

  private startPcmWakeObserver(descriptor: PcmTransportDescriptor): void {
    const observerGeneration = ++this.#pcmWakeObserverGeneration;
    const words = pcmControlWords(descriptor);
    void (async () => {
      let observed = Atomics.load(words, PCM_CONTROL.wakeSeq);
      while (
        observerGeneration === this.#pcmWakeObserverGeneration &&
        descriptor === this.#pcmTransportDescriptor
      ) {
        // Reconcile first: the sequence may already reflect a final quantum
        // whose notification ran before this observer continuation.
        this.#reconcilePcmTransport(
          "PCM consumer-wake reconciliation",
          descriptor,
        );

        if (
          observerGeneration !== this.#pcmWakeObserverGeneration ||
          descriptor !== this.#pcmTransportDescriptor
        ) {
          return;
        }

        const current = Atomics.load(words, PCM_CONTROL.wakeSeq);
        if (current !== observed) {
          observed = current;
          continue;
        }

        const wait = Atomics.waitAsync(words, PCM_CONTROL.wakeSeq, observed);
        if (wait.async) await wait.value;
        observed = Atomics.load(words, PCM_CONTROL.wakeSeq);
      }
    })().catch((error) => {
      console.error("[kernel-worker] PCM wake observer failed", error);
    });
  }

  /**
   * Reconcile a host-published consumer cursor under the same serialized entry
   * that drains its resulting writer wakeups.
   *
   * WHY: browser AudioWorklet progress arrives through an async host observer.
   * The cursor lives in shared memory, but Rust's open-file-description and
   * wake queues remain kernel-owned. Treating reconciliation as a bare export
   * would let it interleave with scratch transfer or fork entry and split those
   * two authoritative views.
   */
  #reconcilePcmTransport(
    label: string,
    descriptor: PcmTransportDescriptor,
  ): void {
    this.#runOrDeferKernelEntry(
      label,
      (entry) => {
        if (descriptor !== this.#pcmTransportDescriptor) return undefined;
        const reconcile = this.#kernelInstanceForEntry(entry).exports
          .kernel_pcm_reconcile as (() => number) | undefined;
        if (typeof reconcile !== "function") {
          throw new Error("kernel_pcm_reconcile export is unavailable");
        }
        const result = reconcile();
        if (result !== 0 && result !== 1) {
          throw new Error(
            `kernel returned invalid PCM reconciliation result ${result}`,
          );
        }
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
        this.scheduleWakeBlockedRetries(entry);
        return undefined;
      },
      descriptor,
    );
  }

  /**
   * ABI version the kernel advertised at startup via its
   * `__abi_version` export. Worker processes compare against this
   * and refuse to run programs built against an incompatible ABI.
   */
  getKernelAbiVersion(): number {
    return this.kernelAbiVersion;
  }

  getWorkerRealtimeClock(): PlatformIO["workerRealtimeClock"] {
    return this.config.imageBuildDeterminism ? undefined : this.io.workerRealtimeClock;
  }

  /**
   * ABI-contract digest the running kernel was built against, read from its
   * own `kandelo.abi.contract` custom section at startup, or null if the
   * kernel build predates the stamp. Worker processes compare each guest's
   * stamp against this to refuse a stale guest even when the ABI version
   * numbers coincide.
   */
  getKernelAbiContractDigest(): Uint8Array | null {
    return this.kernelAbiContractDigest;
  }

  readonly #programArtifactPolicies = new WeakMap<WebAssembly.Module, WasmArtifactPolicyInspection>();

  /**
   * The policy check a process Worker makes of its program before running
   * it, against this kernel's ABI version and contract digest, made once
   * per compiled module.
   *
   * WHY: every fork child and exec replacement starts in a fresh Worker,
   * which parsed the whole module to check it again: about 4 ms of each
   * Worker's startup, mostly compiling the parser in a cold isolate. A
   * launch sends the module compiled from exactly these bytes, so the
   * result of checking them belongs to the module. The Worker still
   * refuses a program the check failed. A program in a memory group may use
   * extensions that others may not; its module is never an ordinary one.
   */
  programArtifactPolicy(
    module: WebAssembly.Module,
    bytes: ProgramBytes,
    grouped: boolean,
  ): WasmArtifactPolicyInspection {
    let inspection = this.#programArtifactPolicies.get(module);
    if (inspection === undefined) {
      inspection = inspectWasmArtifactPolicy(bytes, {
        expectedAbi: this.kernelAbiVersion,
        expectedAbiContractDigest: this.kernelAbiContractDigest ?? undefined,
        supportedProgramExtensions: grouped ? GROUPED_WORKER_EXTENSIONS : undefined,
      });
      this.#programArtifactPolicies.set(module, inspection);
    }
    return inspection;
  }

  /**
   * Reap a fully exited and detached job through the serialized kernel entry.
   *
   * WHY: the dedicated worker owns the kernel instance and its entry gate.
   * Exposing the raw instance to browser or Node teardown would bypass scratch
   * and reentrancy ownership; callers receive only the detached result.
   */
  reapOwnedJobExitedProcesses(family: ReadonlySet<number>): void {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    this.#runImmediateKernelEntry(
      "owned job process reap",
      (entry) => {
        reapOwnedJobExitedProcessesFromKernel(entry.instance, family);
        return undefined;
      },
    );
  }

  /** Whether there is a kernel that can take a `programReport`. */
  get canReportPrograms(): boolean {
    return this.#kernelInstance !== null && this.#kernelFatalError === null;
  }

  /**
   * Tell the kernel what the host saw of the machine's programs, as encoded
   * facts, and hand `perform` the effects it answers with
   * (`shared::program_control`; `program-driver.ts` is the only caller).
   *
   * Reports are taken in the order of the calls, now or once the kernel is
   * free. `perform` runs after the entry has ended, so it may enter the
   * kernel again. After a fatal kernel failure nothing is reported: the host
   * then ends every Worker itself.
   */
  programReport(facts: Uint8Array, perform: (effects: ProgramRecord[]) => void): void {
    if (this.#kernelFatalError !== null) return;
    this.#runOrDeferKernelEntry("program report", (entry) => {
      const region = this.#requireMainScratchRegion();
      const outAt = Math.ceil(region.capacity / 2 / PROGRAM_CONTROL.record_bytes) * PROGRAM_CONTROL.record_bytes;
      const outBytes = Math.floor((region.capacity - outAt) / PROGRAM_CONTROL.record_bytes) * PROGRAM_CONTROL.record_bytes;
      if (facts.byteLength > outAt) {
        throw new Error(`Program report of ${facts.byteLength} bytes exceeds the kernel's ${outAt}`);
      }
      const effects: Uint8Array[] = [];
      for (let written = outBytes, report = facts; written === outBytes; report = report.subarray(0, 0)) {
        effects.push(region.withLease((lease) => {
          if (report.byteLength > 0) lease.copyFrom(report, 0, 0, report.byteLength);
          written = this.#invokeEntryScratchExport(entry, lease, "kernel_program_report", [
            lease.exportPointer(0, report.byteLength), report.byteLength, lease.exportPointer(outAt, outBytes), outBytes,
          ]);
          if (written < 0) throw new Error(`Kernel refused a program report: errno ${-written}`);
          return lease.copyOut(outAt, written);
        }));
      }
      const answer = effects.flatMap(decodeProgramRecords);
      if ([...answer, ...decodeProgramRecords(facts)].some(({ program }) => program >= PROGRAM_CONTROL.kernel_programs)) {
        for (const effect of answer) this.#followLaunchWithinKernelEntry(effect, entry);
        // A launch ends its caller's wait, and can end others'.
        this.#drainAndProcessWakeupEventsWithinKernelEntry(entry);
      }
      entry.deferProtocolEffect(() => { perform(answer); return undefined; });
      return undefined;
    });
  }

  /** Keep what this host has for a process in step with a launch, before
   * anything else can use the kernel. */
  #followLaunchWithinKernelEntry({ kind, program, task: pid, a, b, c }: ProgramRecord, entry: KernelWorkerEntryContext): void {
    const { child, prepare, start, drop } = PROGRAM_CONTROL.effects;
    // A child shares its parent's descriptors.
    if (kind === child) return this.inheritHostFdMirrors(a, pid, entry);
    if (kind === prepare) this.#launchTargets.set(program, a);
    if (kind !== start && kind !== drop) return;
    const target = this.#launchTargets.get(program);
    this.#launchTargets.delete(program);
    // A `fork` child runs what its parent does.
    if (kind === drop || target === undefined) return;
    if (c === 1) this.#retireReplacedImageWithinKernelEntry(pid, target, b === 1, entry);
    // The commit closed some of them.
    const wakes = this.#snapshotExecTcpListenerWakeIdsWithinKernelEntry(pid, entry);
    const plan = this.#prepareExecFdMirrorPruneWithinKernelEntry(pid, wakes, entry);
    if (plan === null) return;
    entry.deferProtocolEffect(() => { this.#publishExecFdMirrorPrune(plan); return undefined; });
  }

  /** The kernel committed exec target `target` in the place of what `pid`
   * runs. Tell the old Workers to leave, and end what the old memory shared. */
  #retireReplacedImageWithinKernelEntry(pid: number, target: number, secureExec: boolean, entry: KernelWorkerEntryContext): void {
    const registration = this.processes.get(pid);
    if (!registration) throw new Error(`exec commit has no registered old image for pid=${pid}`);
    const { source: space } = registration;
    const retiredChannelOffsets = this.#wakeProcessWorkersForExecRetirementWithinKernelEntry(
      pid, space, entry,
    );
    this.committedExecTransitions.set(pid, { secureExec, space, retiredChannelOffsets });
    if (registration.grouped) {
      entry.deferProtocolEffect(() => { void this.#stopGroupProgram(registration); return undefined; });
    }
  }

  /** Reap one exited top-level process through the serialized kernel entry. */
  reapHostOwnedExitedProcess(pid: number): HostOwnedProcessReapResult {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    let result: HostOwnedProcessReapResult | undefined;
    this.#runImmediateKernelEntry(
      `host-owned process reap pid=${pid}`,
      (entry) => {
        result = reapHostOwnedExitedProcessFromKernel(entry.instance, pid);
        return undefined;
      },
    );
    return result!;
  }

  // ---------------------------------------------------------------------------
  // TCP bridge — injects real TCP connections into kernel pipe-buffer sockets
  // ---------------------------------------------------------------------------

  /**
   * Start a TCP server for a listening socket, bridging real TCP connections
   * into the kernel's pipe-buffer-backed accept path.
   */
  private reconcileReusedTcpListenerKey(
    pid: number,
    fd: number,
    newPort: number,
    oldTarget: TcpListenerTarget | undefined,
    existing: TcpListenerBridge,
    oldAlias: Readonly<{ fd: number; acceptWakeIdx?: number }> | null,
  ): TcpListenerBridge | undefined {
    const oldPort = existing.port;
    const oldTargets = this.tcpListenerTargets.get(oldPort) ?? [];
    const retained = oldTargets.filter(target =>
      !(target.pid === pid && target.fd === fd));
    if (
      oldTarget
      && oldAlias
      && oldAlias.fd !== fd
      && !retained.some(target =>
        target.pid === pid && target.fd === oldAlias.fd)
    ) {
      retained.push({ pid, ...oldAlias });
    }

    if (retained.length === 0) {
      this.tcpListenerTargets.delete(oldPort);
      if (oldPort !== newPort) {
        const virtualKey = this.tcpVirtualListenerKeys.get(oldPort);
        if (virtualKey) {
          this.io.network?.closeTcpListener?.(virtualKey);
          this.tcpVirtualListenerKeys.delete(oldPort);
        }
      }
    } else {
      this.tcpListenerTargets.set(oldPort, retained);
    }

    const oldKey = `${pid}:${fd}`;
    this.tcpListeners.delete(oldKey);
    if (oldTarget && oldAlias && oldAlias.fd !== fd) {
      const aliasKey = `${pid}:${oldAlias.fd}`;
      if (!this.tcpListeners.has(aliasKey)) {
        this.tcpListeners.set(aliasKey, existing);
      }
    } else if (retained.length > 0) {
      const replacement = retained[0]!;
      const replacementKey = `${replacement.pid}:${replacement.fd}`;
      if (!this.tcpListeners.has(replacementKey)) {
        this.tcpListeners.set(replacementKey, {
          ...existing,
          pid: replacement.pid,
        });
      }
    } else if (oldPort !== newPort) {
      existing.server.close();
    }

    // A listener on the same port can keep using the already-bound Node
    // server while the target identity moves to the newly reused fd.
    return oldPort === newPort ? existing : undefined;
  }

  #prepareTcpListenerRegistration(
    pid: number,
    fd: number,
    _port: number,
    entry: KernelWorkerEntryContext,
  ): TcpListenerRegistrationPlan {
    const key = `${pid}:${fd}`;
    const getAcceptWake = this.#kernelInstanceForEntry(entry).exports
      .kernel_get_fd_accept_wake_idx as
      ((pid: number, fd: number) => number) | undefined;
    const liveWakeIdx = getAcceptWake?.(pid, fd) ?? -1;
    const existing = this.tcpListeners.get(key);
    const oldTarget = existing
      ? this.tcpListenerTargets
        .get(existing.port)
        ?.find((target) => target.pid === pid && target.fd === fd)
      : undefined;
    const resolvedOldAlias = oldTarget?.acceptWakeIdx !== undefined
      ? this.resolveInheritedListenerFd(
        pid,
        fd,
        oldTarget.acceptWakeIdx,
        entry,
      )
      : null;
    const oldAlias = resolvedOldAlias === null
      ? null
      : Object.freeze({ ...resolvedOldAlias });
    // WHY: host listener publication runs only after the entry token is
    // revoked. Carry an immutable scalar identity, never a live kernel view or
    // a mutable target-map entry, across that boundary.
    return Object.freeze({ liveWakeIdx, oldAlias });
  }

  #startTcpListenerHostPhase(
    pid: number,
    fd: number,
    port: number,
    addr: [number, number, number, number] = [0, 0, 0, 0],
    plan: TcpListenerRegistrationPlan,
  ): void {
    const { liveWakeIdx, oldAlias } = plan;
    const key = `${pid}:${fd}`;
    let reusableListener: TcpListenerBridge | undefined;
    const existing = this.tcpListeners.get(key);
    if (existing) {
      const existingTarget = this.tcpListenerTargets
        .get(existing.port)
        ?.find((target) => target.pid === pid && target.fd === fd);
      const existingWakeIdx = existingTarget?.acceptWakeIdx;
      if (
        (existingWakeIdx === undefined && existing.port === port) ||
        (existingWakeIdx !== undefined && existingWakeIdx === liveWakeIdx)
      ) {
        if (
          existingTarget &&
          existingWakeIdx === undefined &&
          liveWakeIdx >= 0
        ) {
          existingTarget.acceptWakeIdx = liveWakeIdx;
        }
        return;
      }
      reusableListener = this.reconcileReusedTcpListenerKey(
        pid,
        fd,
        port,
        existingTarget,
        existing,
        oldAlias,
      );
    }

    // Register this pid:fd as a fallback/readiness target for this port.
    // Runtime target selection is Rust-owned; Node and browser still need this
    // mirror to retain bridge resources and stable accept-wakeup identities.
    if (!this.tcpListenerTargets.has(port)) {
      this.tcpListenerTargets.set(port, []);
    }
    const targets = this.tcpListenerTargets.get(port)!;
    if (!targets.some(t => t.pid === pid && t.fd === fd)) {
      targets.push({
        pid,
        fd,
        ...(liveWakeIdx >= 0 ? { acceptWakeIdx: liveWakeIdx } : {}),
      });
    }

    if (this.io.network?.listenTcp && !this.tcpVirtualListenerKeys.has(port)) {
      const result = this.io.network.listenTcp(
        key,
        new Uint8Array(addr),
        port,
        {
          accept: (peer, local, remote) => {
            const target = this.pickListenerTarget(port);
            if (!target) return EHOSTUNREACH;
            return this.handleIncomingVirtualTcpConnection(
              target.pid,
              target.fd,
              peer,
              remote,
              local,
            );
          },
        },
      );
      if (result !== 0) {
        console.warn(`virtual TCP listener registration failed on port ${port}: errno ${result}`);
      } else {
        this.tcpVirtualListenerKeys.set(port, key);
      }
    }

    // A guest virtual link has its own TCP namespace. Opening a physical
    // listener here would make independent machines contend for the same
    // host port and expose a virtual-only service outside its link.
    if (this.io.network?.ownsTcpListener?.(new Uint8Array(addr))) return;
    if (!this.netModule) return; // Native listener publication is unavailable.
    if (reusableListener) {
      this.tcpListeners.set(key, {
        ...reusableListener,
        pid,
        port,
      });
      return;
    }

    // If another process already has a TCP server on this port, share it
    for (const [, listener] of this.tcpListeners) {
      if (listener.port === port) {
        this.tcpListeners.set(key, listener);
        return;
      }
    }

    const net = this.netModule;

    const connections = new Set<import("net").Socket>();
    const server = net.createServer({ allowHalfOpen: true }, (clientSocket) => {
      this.handleIncomingTcpConnection(port, clientSocket, connections);
    });

    server.listen(port, "0.0.0.0", () => {
      // Server is ready
    });

    server.on("error", (err) => {
      console.error(`TCP listener error on port ${port}:`, err);
    });

    this.tcpListeners.set(key, { server, pid, port, connections });
  }

  /** Select the Rust-authoritative listener target for host-side injection. */
  pickListenerTarget(port: number): { pid: number; fd: number } | null {
    if (!Number.isSafeInteger(port) || port < 0 || port > 0xffff) {
      throw new RangeError(`invalid listener port ${String(port)}`);
    }
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("listener target selection");
    }
    let result: TcpListenerTarget | null | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `listener target selection port=${port}`,
      (entry) => {
        result = this.#pickListenerTargetWithinKernelEntry(port, entry);
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("listener target selection");
    }
    return result === null ? null : { pid: result.pid, fd: result.fd };
  }

  #pickListenerTargetWithinKernelEntry(
    port: number,
    entry: KernelWorkerEntryContext,
    excludePid = 0,
  ): TcpListenerTarget | null {
    const scratch = this.#requireMainScratchRegion();
    return scratch.withLease((lease) => {
      const result = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_pick_tcp_listener_target",
        [port, excludePid, lease.exportPointer(0, 8), 8],
      );
      if (result < 0) {
        throw new KernelScratchError(
          `kernel listener target selection failed: ${result}`,
          -result,
        );
      }
      if (result === 0) return null;
      if (result !== 1) {
        throw new KernelScratchError(
          `kernel returned invalid listener target count ${result}`,
          EIO,
        );
      }

      const bytes = lease.copyOut(0, 8);
      const view = new DataView(
        bytes.buffer,
        bytes.byteOffset,
        bytes.byteLength,
      );
      const pid = view.getUint32(0, true);
      const fd = view.getInt32(4, true);
      if (pid === 0 || fd < 0) {
        throw new KernelScratchError(
          `kernel returned invalid listener target pid=${pid} fd=${fd}`,
          EIO,
        );
      }
      return { pid, fd };
    });
  }

  // ---------------------------------------------------------------------------
  // External HTTP request bridge (host → in-kernel server, no real TCP)
  // ---------------------------------------------------------------------------

  /**
   * Send an HTTP/1.1 request to a server running inside the kernel and
   * resolve with the parsed response. Bypasses real TCP — uses
   * `kernel_inject_connection` + `kernel_pipe_*` directly.
   *
   * Used by both the browser service-worker bridge and the Node host's
   * `fetchInKernel` API (see
   * docs/plans/2026-04-30-external-kernel-http-request-interface.md).
   */
  async sendHttpRequest(
    port: number,
    request: HttpRequest,
    opts: SendHttpRequestOptions = {},
  ): Promise<HttpResponse> {
    const started = Date.now();
    const timeoutMs = opts.timeoutMs ?? 60_000;
    const ordinaryIoBytes = Math.max(0, selectRootfsIoBytes(this.config.kernelMaxPages) - 2 * 1024 * 1024);
    const concurrent = Math.max(1, Math.min(16, Math.floor(ordinaryIoBytes / (1024 * 1024))));
    const release = await this.#httpAdmission.acquire(concurrent, timeoutMs);
    if (release === null) return { status: 504, headers: {}, body: new Uint8Array(0) };
    let response: HttpResponse;
    try {
      const remaining = timeoutMs - (Date.now() - started);
      if (remaining <= 0) return { status: 504, headers: {}, body: new Uint8Array(0) };
      response = await this.#sendAdmittedHttpRequest(port, request, { ...opts, timeoutMs: remaining });
    } finally {
      release();
    }
    const retryBudget = opts.emptyResponseRetries ?? 1;
    if (retryBudget > 0 && (request.method === "GET" || request.method === "HEAD")
      && response.status === 200 && Object.keys(response.headers).length === 0 && response.body.length === 0) {
      return this.sendHttpRequest(port, request, { ...opts, emptyResponseRetries: retryBudget - 1,
        timeoutMs: Math.max(0, timeoutMs - (Date.now() - started)) });
    }
    return response;
  }

  async #sendAdmittedHttpRequest(
    port: number,
    request: HttpRequest,
    opts: SendHttpRequestOptions,
  ): Promise<HttpResponse> {
    const timeoutMs = opts.timeoutMs ?? 60_000;
    const maxResponseBytes = opts.maxResponseBytes ?? Number.MAX_SAFE_INTEGER;
    if (!Number.isSafeInteger(maxResponseBytes) || maxResponseBytes < 1) {
      throw new Error("in-kernel HTTP response bound must be a positive safe integer");
    }
    const label = opts.debugLabel ?? `${request.method} ${request.url}`;
    const rawRequest = buildRawHttpRequest(request);

    const target = this.pickListenerTarget(port);
    if (!target) {
      throw new Error(`No in-kernel listener for port ${port}`);
    }

    // Synthetic remote — picked from the ephemeral range so the kernel
    // doesn't think two simultaneous external calls share a 4-tuple.
    const remotePort = 1024 + Math.floor(Math.random() * 60_000);
    const { recvPipeIdx, connectionId } = this.#injectHttpConnection(target, remotePort, label);
    const sendPipeIdx = recvPipeIdx + 1;
    const globalPipePid = 0;

    // Pump the response.
    const response = await this.pumpHttpResponse(
      globalPipePid,
      sendPipeIdx,
      recvPipeIdx,
      timeoutMs,
      maxResponseBytes,
      request.method,
      label,
      rawRequest,
      connectionId,
    );
    return response;
  }

  #injectHttpConnection(target: { pid: number; fd: number }, remotePort: number, label: string): {
    recvPipeIdx: number; connectionId: number;
  } {
    let connection: { recvPipeIdx: number; connectionId: number } | undefined;
    this.#runImmediateKernelEntry(`host HTTP connection injection ${label}`, entry => {
      const recvPipeIdx = this.#injectIncomingVirtualTcpConnection(target,
        [127, 0, 0, 1], remotePort, [127, 0, 0, 1], entry);
      if (recvPipeIdx < 0) {
        connection = { recvPipeIdx, connectionId: 0 };
        return undefined;
      }
      const identify = entry.instance.exports.kernel_tcp_connection_id as (recv: number, send: number) => number;
      const connectionId = identify(recvPipeIdx, recvPipeIdx + 1);
      if (!Number.isSafeInteger(connectionId) || connectionId <= 0) {
        const failure = new Error("HTTP injection did not mint its backing identity");
        this.#failKernelInstance(failure);
        throw failure;
      }
      connection = { recvPipeIdx, connectionId };
      entry.deferProtocolEffect(() => { this.scheduleWakeBlockedRetries(); return undefined; });
      return undefined;
    });
    if (connection === undefined) throw new Error("HTTP injection did not return owned backing");
    if (connection.recvPipeIdx < 0) {
      throw new Error(`[in-kernel-http ${label}] kernel_inject_connection failed (${connection.recvPipeIdx})`);
    }
    return connection;
  }

  #retireHttpConnection(
    recvPipeIdx: number, sendPipeIdx: number, connectionId: number, abort: boolean,
    complete: () => void,
  ): void {
    const refuse = (error: unknown) => {
      this.#failKernelInstance(error instanceof Error ? error : new Error(String(error)));
      this.#rethrowKernelEntryFatal(error);
    };
    if (this.#kernelFatalError !== null) return;
    try {
      this.#runOrDeferKernelEntry("retire injected HTTP connection", entry => {
        try {
          const identify = entry.instance.exports.kernel_tcp_connection_id as (recv: number, send: number) => number;
          if (identify(recvPipeIdx, sendPipeIdx) !== connectionId) {
            throw new Error("HTTP connection no longer owns its pipe backing");
          }
          if (abort) {
            const reset = entry.instance.exports.kernel_reset_tcp_connection as (recv: number, send: number, token: number) => number;
            const status = reset(recvPipeIdx, sendPipeIdx, connectionId);
            if (status !== 0) throw new Error(`HTTP connection reset failed (${status})`);
          }
          this.#closeTcpPipeReadWithinKernelEntry(sendPipeIdx, entry);
          this.#closeTcpPipeWriteWithinKernelEntry(recvPipeIdx, entry);
          entry.deferProtocolEffect(() => {
            this.notifyPipeReadable(recvPipeIdx);
            this.scheduleWakeBlockedRetries();
            complete();
            return undefined;
          });
        } catch (error) { this.#rethrowKernelEntryFatal(error); refuse(error); }
        return undefined;
      });
    } catch (error) { this.#rethrowKernelEntryFatal(error); refuse(error); }
  }

  /**
   * Synchronously cancel any pending poll/ppoll waiting on the given pid
   * so the in-kernel server's accept loop fires this tick. Used by
   * sendHttpRequest right after injecting a connection.
   */
  private wakeTargetPollNow(pid: number): void {
    for (const [key, entry] of this.pendingPollRetries) {
      if (entry.channel.pid !== pid) continue;
      if (entry.timer !== null) this.#cancelRegisteredTimeout(entry.timer);
      this.pendingPollRetries.delete(key);
      if (this.isRegisteredChannel(entry.channel)) this.retrySyscall(entry.channel);
      break;
    }
  }

  /**
   * Write `data` through the TCP scratch buffer, looping until either the
   * pipe stops accepting or we've written everything. Returns total bytes
   * written.
   */
  private readPipeChunk(
    pid: number,
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): Uint8Array | null {
    const scratch = this.#requireTcpScratchRegion();
    return scratch.withLease((lease) => {
      const n = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_pipe_read",
        [
          pid,
          pipeIdx,
          lease.exportPointer(0, scratch.capacity),
          scratch.capacity,
        ],
      );
      if (n < 0) {
        throw new Error(
          `kernel lost host-owned pipe read reference ${pipeIdx}: ${n}`,
        );
      }
      if (n === 0) return null;
      if (!Number.isSafeInteger(n) || n > scratch.capacity) {
        throw new KernelScratchError(
          "kernel pipe read exceeded TCP scratch capacity",
          EIO,
        );
      }
      return lease.copyOut(0, n);
    });
  }

  private writePipeChunked(
    pid: number,
    pipeIdx: number,
    data: Uint8Array,
    entry: KernelWorkerEntryContext,
  ): number {
    const exactData = plainUint8Array(data, "kernel pipe input");
    const scratch = this.#requireTcpScratchRegion();
    let written = 0;
    while (written < exactData.byteLength) {
      const chunk = Math.min(
        exactData.byteLength - written,
        scratch.capacity,
      );
      const n = scratch.withLease((lease) => {
        lease.copyFrom(exactData, 0, written, chunk);
        return this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_pipe_write",
          [
            pid,
            pipeIdx,
            lease.exportPointer(0, chunk),
            chunk,
          ],
        );
      });
      if (!Number.isSafeInteger(n) || n < 0 || n > chunk) {
        throw new Error(
          `kernel returned invalid host-owned pipe write result ${String(n)}`,
        );
      }
      if (n === 0) break;
      written += n;
    }
    return written;
  }

  /** Drain all currently available bytes from one raw kernel pipe. */
  readPipeAvailable(pid: number, pipeIdx: number): Uint8Array | null {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("host pipe read");
    }
    let result: Uint8Array | null | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "host pipe read",
      (entry) => {
        const chunks: Uint8Array[] = [];
        for (;;) {
          const chunk = this.readPipeChunk(pid, pipeIdx, entry);
          if (!chunk) break;
          chunks.push(chunk);
        }
        result = chunks.length > 0 ? concatChunksLocal(chunks) : null;
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("host pipe read");
    }
    return result;
  }

  /** Write through one raw kernel pipe using the capacity-checked TCP scratch. */
  writePipeData(pid: number, pipeIdx: number, data: Uint8Array): number {
    const exactData = plainUint8Array(data, "host pipe input");
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("host pipe write");
    }
    let result: number | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "host pipe write",
      (entry) => {
        result = this.writePipeChunked(pid, pipeIdx, exactData, entry);
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("host pipe write");
    }
    return result;
  }

  closePipeRead(pid: number, pipeIdx: number): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("host pipe read close");
    }
    let result: number | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "host pipe read close",
      (entry) => {
        result = (
          entry.instance.exports.kernel_pipe_close_read as
            (pid: number, pipeIdx: number) => number
        )(pid, pipeIdx);
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("host pipe read close");
    }
    return result;
  }

  closePipeWrite(pid: number, pipeIdx: number): number {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("host pipe write close");
    }
    let result: number | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "host pipe write close",
      (entry) => {
        result = (
          entry.instance.exports.kernel_pipe_close_write as
            (pid: number, pipeIdx: number) => number
        )(pid, pipeIdx);
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("host pipe write close");
    }
    return result;
  }

  isPipeWriteOpen(pid: number, pipeIdx: number): boolean {
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("host pipe writer query");
    }
    let result: boolean | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      "host pipe writer query",
      (entry) => {
        const rawResult = (
          entry.instance.exports.kernel_pipe_is_write_open as
            (pid: number, pipeIdx: number) => number
        )(pid, pipeIdx);
        if (rawResult !== 0 && rawResult !== 1) {
          throw new Error(
            `kernel returned invalid pipe writer state ${rawResult}`,
          );
        }
        result = rawResult === 1;
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("host pipe writer query");
    }
    return result;
  }

  injectConnection(
    pid: number,
    fd: number,
    peerAddr: readonly [number, number, number, number],
    peerPort: number,
  ): number {
    if (!Number.isSafeInteger(peerPort) || peerPort < 0 || peerPort > 0xffff) {
      throw new RangeError(`invalid peer port ${String(peerPort)}`);
    }
    const addressLength = peerAddr.length;
    const address: [number, number, number, number] = [
      peerAddr[0],
      peerAddr[1],
      peerAddr[2],
      peerAddr[3],
    ];
    if (addressLength !== 4) {
      throw new RangeError("peer address must contain exactly four octets");
    }
    for (const octet of address) {
      if (!Number.isSafeInteger(octet) || octet < 0 || octet > 0xff) {
        throw new RangeError(`invalid peer address octet ${String(octet)}`);
      }
    }
    if (this.#kernelFatalError !== null) throw this.#kernelFatalError;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) {
      throw new KernelReentrantEntryError("host connection injection");
    }
    let result: number | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `host connection injection pid=${pid} fd=${fd}`,
      (entry) => {
        const inject = entry.instance.exports.kernel_inject_connection as
          (pid: number, fd: number, a: number, b: number, c: number,
            d: number, peerPort: number) => number;
        result = inject(
          pid,
          fd,
          address[0]!,
          address[1]!,
          address[2]!,
          address[3]!,
          peerPort,
        );
        if (result >= 0) {
          entry.deferProtocolEffect(() => {
            this.scheduleWakeBlockedRetries();
            return undefined;
          });
        }
      },
    );
    if (deferred || result === undefined) {
      throw new KernelReentrantEntryError("host connection injection");
    }
    return result;
  }

  wakeBlockedReaders(pipeIdx: number): void {
    this.#runOrDeferKernelEntry(
      `external pipe readable wake index=${pipeIdx}`,
      (entry) => {
        // Keep direct-reader, poller, and broad wake sequencing identical to
        // every other host-side pipe write.
        this.#notifyPipeReadableWithinKernelEntry(
          pipeIdx,
          undefined,
          entry,
        );
        return undefined;
      },
    );
  }

  wakeBlockedWriters(pipeIdx: number): void {
    this.#runOrDeferKernelEntry(
      `external pipe writable wake index=${pipeIdx}`,
      (entry) => {
        this.#notifyPipeWritableWithinKernelEntry(pipeIdx, entry);
        return undefined;
      },
    );
  }

  /**
   * Pump response bytes out of `sendPipeIdx` until the server closes its
   * write end. Resolves with the parsed response, or with status 504 on
   * timeout. Closes both pipe ends before resolving.
   */
  private pumpHttpResponse(
    pid: number,
    sendPipeIdx: number,
    recvPipeIdx: number,
    timeoutMs: number,
    maxResponseBytes: number,
    requestMethod: string,
    label: string,
    rawRequest: Uint8Array,
    connectionId: number,
  ): Promise<HttpResponse> {
    return new Promise<HttpResponse>((resolve, reject) => {
      const chunks = new BoundedHttpResponseChunks(maxResponseBytes);
      const start = Date.now();
      let settled = false;
      let settling = false;
      let timer: ReturnType<typeof setTimeout> | null = null;
      let requestOffset = 0;
      let operationFailure: { cause: unknown } | undefined;
      const refuse = (cause: unknown) => reject(new Error(`[in-kernel-http ${label}] response pump failed`, { cause }));
      const failedKernel = (error: Error) => {
        if (settled) return;
        settled = true;
        settling = true;
        if (timer !== null) this.#cancelRegisteredTimeout(timer);
        this.#httpRequests.delete(failedKernel);
        const cause = operationFailure === undefined ? error
          : new AggregateError([operationFailure.cause, error], "HTTP request and connection cleanup failed");
        this.#scheduleMicrotaskListenerRoot("HTTP request fatal rejection", () => refuse(cause), true);
      };
      this.#httpRequests.add(failedKernel);
      if (this.#kernelFatalError !== null) { failedKernel(this.#kernelFatalError); return; }
      const finish = (response: HttpResponse | undefined, failure: { cause: unknown } | undefined, abort: boolean) => {
        if (settled || settling) return;
        settling = true;
        operationFailure = failure;
        if (timer !== null) this.#cancelRegisteredTimeout(timer);
        this.#retireHttpConnection(recvPipeIdx, sendPipeIdx, connectionId, abort,
          () => {
            if (settled) return;
            settled = true;
            this.#httpRequests.delete(failedKernel);
            if (failure !== undefined) refuse(failure.cause);
            else if (response !== undefined) resolve(response);
          });
      };

      const tick = () => {
        if (settled || settling) return;
        // Drain whatever is currently in the pipe.
        try {
          if (Date.now() - start > timeoutMs) {
            finish({ status: 504, headers: {}, body: new Uint8Array(0) }, undefined, true);
            return;
          }
          const chunk = this.readPipeAvailable(pid, sendPipeIdx);
          const gotData = chunk !== null;
          if (chunk) {
            chunks.push(chunk);
            this.notifyPipeWritable(sendPipeIdx);
          }

          const writeOpen = this.isPipeWriteOpen(pid, sendPipeIdx);

          if (!writeOpen && !gotData) {
            // Server closed its end and we drained all bytes.
            const raw = chunks.concat();
            finish(parseRawHttpResponse(raw, requestMethod), undefined, false);
            return;
          }

          let wroteData = false;
          if (writeOpen && requestOffset < rawRequest.byteLength) {
            const count = this.writePipeData(pid, recvPipeIdx, rawRequest.subarray(requestOffset));
            requestOffset += count;
            wroteData = count > 0;
            if (wroteData) this.notifyPipeReadable(recvPipeIdx);
          }

          // Re-arm. Tight when bytes were flowing, slower poll otherwise.
          const nextTimer = this.#registerTimeout(() => {
            if (timer !== nextTimer) return;
            timer = null;
            tick();
          }, gotData || wroteData ? 0 : 2);
          timer = nextTimer;
        } catch (cause) {
          this.#rethrowKernelEntryFatal(cause);
          if (cause instanceof KernelReentrantEntryError) {
            // Another entry, or a process Worker in its in-thread kernel,
            // owns the kernel; a refused pipe entry had no effect, so poll
            // again on a later turn.
            const nextTimer = this.#registerTimeout(() => {
              if (timer !== nextTimer) return;
              timer = null;
              tick();
            }, 1);
            timer = nextTimer;
            return;
          }
          finish(undefined, { cause }, true);
        }
      };

      tick();
    });
  }

  /**
   * Handle an incoming TCP connection: inject it into the kernel's listening
   * socket's backlog and pump data between the real socket and kernel pipes.
   */
  private handleIncomingTcpConnection(
    port: number,
    clientSocket: import("net").Socket,
    connections: Set<import("net").Socket>,
  ): void {
    connections.add(clientSocket);

    const remoteAddr = clientSocket.remoteAddress || "127.0.0.1";
    const remotePort = clientSocket.remotePort || 0;
    const parts = remoteAddr.replace("::ffff:", "").split(".");
    const address = [0, 1, 2, 3].map((index) => {
      const value = Number(parts[index]);
      return Number.isInteger(value) && value >= 0 && value <= 0xff
        ? value
        : [127, 0, 0, 1][index]!;
    }) as [number, number, number, number];

    this.#runOrDeferKernelEntry(
      `Node TCP accept port=${port}`,
      (entry) => {
        const target = this.#pickListenerTargetWithinKernelEntry(port, entry);
        if (!target) {
          entry.deferProtocolEffect(() => {
            connections.delete(clientSocket);
            clientSocket.destroy();
            return undefined;
          });
          return;
        }
        const recvPipeIdx = (
          entry.instance.exports.kernel_inject_connection as (
            pid: number,
            listenerFd: number,
            a: number,
            b: number,
            c: number,
            d: number,
            port: number,
          ) => number
        )(
          target.pid,
          target.fd,
          address[0],
          address[1],
          address[2],
          address[3],
          remotePort,
        );
        if (recvPipeIdx < 0) {
          entry.deferProtocolEffect(() => {
            connections.delete(clientSocket);
            clientSocket.destroy();
            return undefined;
          });
          return;
        }
        const connectionId = this.#tcpConnectionIdWithinKernelEntry(recvPipeIdx, entry);
        entry.deferProtocolEffect(() => {
          this.#startNodeTcpConnectionPump(
            target.pid,
            recvPipeIdx,
            connectionId,
            clientSocket,
            connections,
          );
          this.wakeTargetPollNow(target.pid);
          this.scheduleWakeBlockedRetries();
          return undefined;
        });
      },
    );
  }

  #closeTcpPipeWriteWithinKernelEntry(
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const result = (
      entry.instance.exports.kernel_pipe_close_write as
        (pid: number, pipeIdx: number) => number
    )(0, pipeIdx);
    if (result < 0) {
      throw new Error(
        `kernel lost TCP receive write reference ${pipeIdx}: ${result}`,
      );
    }
  }

  #closeTcpPipeReadWithinKernelEntry(
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const result = (
      entry.instance.exports.kernel_pipe_close_read as
        (pid: number, pipeIdx: number) => number
    )(0, pipeIdx);
    if (result < 0) {
      throw new Error(
        `kernel lost TCP send read reference ${pipeIdx}: ${result}`,
      );
    }
  }

  #tcpPipeReadOpenWithinKernelEntry(
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const result = (
      entry.instance.exports.kernel_pipe_is_read_open as
        (pid: number, pipeIdx: number) => number
    )(0, pipeIdx);
    if (result !== 0 && result !== 1) {
      throw new Error(
        `kernel returned invalid TCP read-open state for ${pipeIdx}: ${result}`,
      );
    }
    return result === 1;
  }

  #tcpPipeWriteOpenWithinKernelEntry(
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const result = (
      entry.instance.exports.kernel_pipe_is_write_open as
        (pid: number, pipeIdx: number) => number
    )(0, pipeIdx);
    if (result !== 0 && result !== 1) {
      throw new Error(
        `kernel returned invalid TCP write-open state for ${pipeIdx}: ${result}`,
      );
    }
    return result === 1;
  }

  #tcpPipeHasReadersWithinKernelEntry(
    pipeIdx: number,
    entry: KernelWorkerEntryContext,
  ): boolean {
    const result = (
      entry.instance.exports.kernel_pipe_has_readers as
        (pid: number, pipeIdx: number) => number
    )(0, pipeIdx);
    if (result !== 0 && result !== 1) {
      throw new Error(
        `kernel returned invalid TCP reader state for ${pipeIdx}: ${result}`,
      );
    }
    return result === 1;
  }

  #tcpConnectionIdWithinKernelEntry(recvPipeIdx: number, entry: KernelWorkerEntryContext): number {
    const identify = this.#kernelInstanceForEntry(entry).exports.kernel_tcp_connection_id as (recv: number, send: number) => number;
    const connectionId = identify(recvPipeIdx, recvPipeIdx + 1);
    if (!connectionId) throw new Error("TCP injection did not mint its backing identity");
    return connectionId;
  }

  /** Whether the guest's end closed this accepted connection with a reset. */
  #tcpOwnerResetWithinKernelEntry(sendPipeIdx: number, connectionId: number, entry: KernelWorkerEntryContext): boolean {
    const query = this.#kernelInstanceForEntry(entry).exports.kernel_tcp_connection_owner_reset as (send: number, token: number) => number;
    return query(sendPipeIdx, connectionId) === 1;
  }

  #reportTcpPeerResetWithinKernelEntry(
    recvPipeIdx: number,
    connectionId: number,
    drained: boolean,
    entry: KernelWorkerEntryContext,
  ): void {
    const report = this.#kernelInstanceForEntry(entry).exports.kernel_report_tcp_peer_reset as (
      recv: number, send: number, token: number, receiveDrained: number,
    ) => number;
    if (report(recvPipeIdx, recvPipeIdx + 1, connectionId, Number(drained)) !== 0) {
      throw new Error("TCP bridge lost its owned socket backing during peer reset");
    }
  }

  #startNodeTcpConnectionPump(
    pid: number,
    recvPipeIdx: number,
    connectionId: number,
    clientSocket: import("net").Socket,
    connections: Set<import("net").Socket>,
  ): void {
    const sendPipeIdx = recvPipeIdx + 1;
    const inboundQueue: Uint8Array[] = [];
    let clientEnded = false;
    let clientClosed = false;
    let guestWriteEnded = false;
    let recvPipeWriteClosed = false;
    let sendPipeReadClosed = false;
    let abortRequested = false;
    let peerReset = false;
    let resetReported = false;
    let ownerReset = false;
    let cleaned = false;
    let scheduled: ReturnType<typeof setImmediate> | null = null;

    const schedulePump = (): void => {
      if (scheduled !== null || cleaned) return;
      const handle = setImmediate(() => {
        if (scheduled !== handle) return;
        scheduled = null;
        pump();
      });
      scheduled = handle;
    };

    const finalizeHostCleanup = (): void => {
      if (cleaned) return;
      cleaned = true;
      inboundQueue.length = 0;
      connections.delete(clientSocket);
      const arr = this.tcpConnections.get(pid);
      if (arr) {
        const index = arr.indexOf(connEntry);
        if (index >= 0) arr.splice(index, 1);
        if (arr.length === 0) this.tcpConnections.delete(pid);
      }
      if (!clientSocket.destroyed) {
        if (ownerReset) clientSocket.resetAndDestroy();
        else clientSocket.destroySoon();
      }
    };

    const pump = (): void => {
      if (cleaned) return;
      this.#runOrDeferKernelEntry(
        `Node TCP pump pid=${pid}`,
        (entry) => {
          let wroteAny = false;
          let closedRecvPipeWrite = false;
          let closedSendPipeRead = false;
          const outbound: Uint8Array[] = [];
          if (
            !recvPipeWriteClosed
            && !abortRequested
            && this.#tcpPipeReadOpenWithinKernelEntry(recvPipeIdx, entry)
          ) {
            while (inboundQueue.length > 0) {
              const chunk = inboundQueue[0]!;
              const written = this.writePipeChunked(
                0,
                recvPipeIdx,
                chunk,
                entry,
              );
              if (written <= 0) break;
              wroteAny = true;
              if (written >= chunk.byteLength) inboundQueue.shift();
              else inboundQueue[0] = chunk.subarray(written);
            }
          } else {
            inboundQueue.length = 0;
          }
          if (
            !peerReset && ((clientEnded && inboundQueue.length === 0) || abortRequested)
          ) {
            if (!recvPipeWriteClosed) {
              this.#closeTcpPipeWriteWithinKernelEntry(recvPipeIdx, entry);
              recvPipeWriteClosed = true;
              closedRecvPipeWrite = true;
            }
          }

          if (!abortRequested && !peerReset && !sendPipeReadClosed) {
            for (;;) {
              const bytes = this.readPipeChunk(0, sendPipeIdx, entry);
              if (!bytes) break;
              outbound.push(bytes);
            }
          }
          // WHY: closing the host endpoint can synchronously reclaim the
          // global pipe slot once the guest endpoint is already closed. The
          // local ownership bits are authoritative after that transition;
          // querying or notifying the raw index again could target a later
          // reused pipe.
          const writeOpen =
            !sendPipeReadClosed
            && this.#tcpPipeWriteOpenWithinKernelEntry(sendPipeIdx, entry);
          const hasReaders =
            !recvPipeWriteClosed
            && this.#tcpPipeHasReadersWithinKernelEntry(recvPipeIdx, entry);
          ownerReset ||= !peerReset && !sendPipeReadClosed
            && this.#tcpOwnerResetWithinKernelEntry(sendPipeIdx, connectionId, entry);
          const resetDrained = peerReset && inboundQueue.length === 0;
          const shouldReportReset = peerReset && (!resetReported || resetDrained);
          if (shouldReportReset) {
            this.#reportTcpPeerResetWithinKernelEntry(recvPipeIdx, connectionId, resetDrained, entry);
            resetReported = true;
          }
          const shouldEndGuestWrite =
            !peerReset
            && !ownerReset
            && !writeOpen
            && outbound.length === 0
            && !guestWriteEnded;
          const shouldCleanup = peerReset ? resetDrained : (
            abortRequested
            || ownerReset
            || (!writeOpen && !hasReaders)
            || (guestWriteEnded && clientEnded && inboundQueue.length === 0)
            || (clientClosed && inboundQueue.length === 0)
          );
          if (shouldCleanup) {
            if (!recvPipeWriteClosed) {
              this.#closeTcpPipeWriteWithinKernelEntry(recvPipeIdx, entry);
              recvPipeWriteClosed = true;
              closedRecvPipeWrite = true;
            }
            if (!sendPipeReadClosed) {
              this.#closeTcpPipeReadWithinKernelEntry(sendPipeIdx, entry);
              sendPipeReadClosed = true;
              closedSendPipeRead = true;
            }
          }

          entry.deferProtocolEffect(() => {
            if (wroteAny || closedRecvPipeWrite || shouldReportReset) {
              this.notifyPipeReadable(recvPipeIdx);
            }
            if (outbound.length > 0 || closedSendPipeRead || shouldReportReset) {
              this.notifyPipeWritable(sendPipeIdx);
            }
            for (const bytes of outbound) {
              if (!clientSocket.destroyed) {
                clientSocket.write(Buffer.from(bytes));
              }
            }
            if (shouldEndGuestWrite) {
              guestWriteEnded = true;
              if (!clientSocket.destroyed && !clientSocket.writableEnded) {
                clientSocket.end();
              }
            }
            if (shouldCleanup) finalizeHostCleanup();
            else schedulePump();
            return undefined;
          });
        },
      );
    };

    clientSocket.on("data", (chunk: Buffer) => {
      if (cleaned) return;
      inboundQueue.push(new Uint8Array(chunk));
      schedulePump();
    });
    clientSocket.on("end", () => {
      clientEnded = true;
      schedulePump();
    });
    clientSocket.on("error", (error: NodeJS.ErrnoException) => {
      clientEnded = true;
      peerReset = error.code === "ECONNRESET";
      abortRequested = !peerReset;
      clientSocket.destroy();
      schedulePump();
    });
    clientSocket.on("close", () => {
      clientClosed = true;
      clientEnded = true;
      schedulePump();
    });

    let conns = this.tcpConnections.get(pid);
    if (!conns) {
      conns = [];
      this.tcpConnections.set(pid, conns);
    }
    const connEntry = {
      sendPipeIdx,
      clientSocket,
      recvPipeIdx,
      schedulePump,
    };
    conns.push(connEntry);
    schedulePump();
  }

  /**
   * Handle an incoming virtual-network TCP connection by injecting it into the
   * kernel's normal AF_INET accept path and pumping bytes between the virtual
   * stream peer and the accepted socket's global pipe pair.
   */
  #snapshotVirtualNetworkAddress(remote: NetworkAddress): {
    readonly addr: [number, number, number, number];
    readonly port: number;
  } {
    const exactAddr = plainUint8Array(
      remote.addr,
      "virtual TCP remote address",
    );
    const port = remote.port;
    if (exactAddr.byteLength !== 4) {
      throw new RangeError("virtual TCP remote address must contain four octets");
    }
    if (!Number.isSafeInteger(port) || port < 0 || port > 0xffff) {
      throw new RangeError(`invalid virtual TCP remote port ${String(port)}`);
    }
    return {
      addr: [
        exactAddr[0]!,
        exactAddr[1]!,
        exactAddr[2]!,
        exactAddr[3]!,
      ],
      port,
    };
  }

  private handleIncomingVirtualTcpConnection(
    pid: number,
    listenerFd: number,
    peer: TcpConnectionPeer,
    remote: NetworkAddress,
    local: NetworkAddress,
  ): number {
    if (!this.#initialized || this.#kernelInstance === null) return 107;
    let localSnapshot: {readonly addr: [number,number,number,number]; readonly port:number};
    let remoteSnapshot: {
      readonly addr: [number, number, number, number];
      readonly port: number;
    };
    try {
      remoteSnapshot = this.#snapshotVirtualNetworkAddress(remote);
      localSnapshot = this.#snapshotVirtualNetworkAddress(local);
    } catch {
      return EIO;
    }
    if (this.#kernelFatalError !== null) return EIO;
    if (this.#kernelEntryGate.shouldDeferVoidIngress) return EIO;

    let result: number | undefined;
    const deferred = this.#runKernelEntryNowOrReject(
      `virtual TCP accept pid=${pid} fd=${listenerFd}`,
      (entry) => {
        const recvPipeIdx = this.#injectIncomingVirtualTcpConnection(
          { pid, fd: listenerFd },
          remoteSnapshot.addr,
          remoteSnapshot.port,
          localSnapshot.addr,
          entry,
        );
        if (recvPipeIdx < 0) {
          result = -recvPipeIdx;
          return;
        }
        const connectionId = this.#tcpConnectionIdWithinKernelEntry(recvPipeIdx, entry);
        result = 0;
        entry.deferProtocolEffect(() => {
          this.wakeTargetPollNow(pid);
          this.scheduleWakeBlockedRetries();
          this.#startIncomingVirtualTcpConnectionPump(
            pid,
            recvPipeIdx,
            peer,
            connectionId,
          );
          return undefined;
        });
      },
    );
    return deferred || result === undefined ? EIO : result;
  }

  #injectIncomingVirtualTcpConnection(
    target: TcpListenerTarget,
    remoteAddr: readonly [number, number, number, number],
    remotePort: number,
    localAddr: readonly [number,number,number,number],
    entry: KernelWorkerEntryContext,
  ): number {
    return (
      this.#kernelInstanceForEntry(entry).exports.kernel_inject_connection as (
        pid: number,
        listenerFd: number,
        a: number,
        b: number,
        c: number,
        d: number,
        port: number,
        local: number,
      ) => number
    )(
      target.pid,
      target.fd,
      remoteAddr[0],
      remoteAddr[1],
      remoteAddr[2],
      remoteAddr[3],
      remotePort,
      ((localAddr[0] << 24) | (localAddr[1] << 16) | (localAddr[2] << 8) | localAddr[3]) >>> 0,
    );
  }

  #startIncomingVirtualTcpConnectionPump(
    targetPid: number,
    recvPipeIdx: number,
    peer: TcpConnectionPeer,
    connectionId: number,
  ): void {
    const sendPipeIdx = recvPipeIdx + 1;
    let cleaned = false;
    let abortRequested = false;
    let peerReset = false;
    let resetReported = false;
    let peerSendClosed = false;
    let peerReceiveEnded = false;
    let guestReadShutdown = false;
    let guestWriteShutdown = false;
    let recvPipeWriteOpen = true;
    let sendPipeReadOpen = true;
    let pendingInbound: Uint8Array | null = null;
    let pendingOutbound: Uint8Array | null = null;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const schedulePump = (delayMs = 0): void => {
      if (timer !== null || cleaned) return;
      const nextTimer = this.#registerTimeout(() => {
        if (timer !== nextTimer) return;
        timer = null;
        pumpHostPhase();
      }, delayMs);
      timer = nextTimer;
    };

    const pumpHostPhase = (): void => {
      if (cleaned) return;
      let madeProgress = false;

      // Peer methods are arbitrary host code. Flush/receive only while no
      // kernel entry is live and retain exact copied suffixes across retries.
      if (pendingOutbound && !abortRequested && !peerReset) {
        try {
          const sent = peer.send(pendingOutbound, 0);
          if (
            !Number.isSafeInteger(sent)
            || sent < 0
            || sent > pendingOutbound.byteLength
          ) {
            throw new Error(
              `virtual TCP peer returned invalid send length ${String(sent)}`,
            );
          }
          if (sent > 0) {
            madeProgress = true;
            pendingOutbound =
              sent === pendingOutbound.byteLength
                ? null
                : pendingOutbound.subarray(sent);
          }
        } catch (error) {
          const errno = (error as { errno?: unknown })?.errno;
          if (errno === ECONNRESET) {
            // The send queue can fail while the peer still owns bytes that
            // arrived before the reset. Stop sending and keep pulling them.
            peerReset = true;
            pendingOutbound = null;
          } else if (errno === EPIPE) {
            peerSendClosed = true;
            pendingOutbound = null;
          } else if (errno !== EAGAIN) {
            abortRequested = true;
          }
        }
      }

      if (
        !pendingInbound
        && !peerReceiveEnded
        && !guestReadShutdown
        && !abortRequested
      ) {
        try {
          const received = plainUint8Array(
            peer.recv(65536, 0),
            "virtual TCP peer receive",
          );
          if (received.byteLength === 0) {
            peerReceiveEnded = true;
            madeProgress = true;
          } else {
            pendingInbound = new Uint8Array(received);
            madeProgress = true;
          }
        } catch (error) {
          const errno = (error as { errno?: unknown })?.errno;
          if (errno === ECONNRESET) {
            peerReset = true;
            peerReceiveEnded = true;
            pendingOutbound = null;
          } else if (errno !== EAGAIN) {
            abortRequested = true;
          }
        }
      }

      this.#runOrDeferKernelEntry(
        `virtual TCP pump pid=${targetPid} pipe=${recvPipeIdx}`,
        (entry) => {
          let notifyReadable = false;
          let notifyWritable = false;
          let shutdownPeerRead = false;
          let shutdownPeerWrite = false;
          let closePeer = false;
          let ownerReset = false;

          if (peerSendClosed && sendPipeReadOpen) {
            this.#closeTcpPipeReadWithinKernelEntry(sendPipeIdx, entry);
            sendPipeReadOpen = false; notifyWritable = true;
          }
          if (!abortRequested) {
            const readOpen = recvPipeWriteOpen
              ? this.#tcpPipeReadOpenWithinKernelEntry(
                  recvPipeIdx,
                  entry,
                )
              : false;
            const hasReaders = recvPipeWriteOpen
              ? this.#tcpPipeHasReadersWithinKernelEntry(
                  recvPipeIdx,
                  entry,
                )
              : false;
            if (!readOpen) {
              pendingInbound = null;
              if (!guestReadShutdown) {
                guestReadShutdown = true;
                shutdownPeerRead = true;
              }
              if (recvPipeWriteOpen && !peerReset) {
                this.#closeTcpPipeWriteWithinKernelEntry(
                  recvPipeIdx,
                  entry,
                );
                recvPipeWriteOpen = false;
                notifyReadable = true;
              }
            } else if (pendingInbound) {
              const written = this.writePipeChunked(
                0,
                recvPipeIdx,
                pendingInbound,
                entry,
              );
              if (written > 0) {
                madeProgress = true;
                notifyReadable = true;
                pendingInbound =
                  written === pendingInbound.byteLength
                    ? null
                    : pendingInbound.subarray(written);
              }
            }

            if (
              !peerReset
              && peerReceiveEnded
              && pendingInbound === null
              && recvPipeWriteOpen
            ) {
              this.#closeTcpPipeWriteWithinKernelEntry(
                recvPipeIdx,
                entry,
              );
              recvPipeWriteOpen = false;
              madeProgress = true;
              notifyReadable = true;
            }

            if (!peerReset && pendingOutbound === null && sendPipeReadOpen) {
              pendingOutbound = this.readPipeChunk(
                0,
                sendPipeIdx,
                entry,
              );
              if (pendingOutbound) notifyWritable = true;
              if (pendingOutbound) madeProgress = true;
            }

            const writeOpen = sendPipeReadOpen
              ? this.#tcpPipeWriteOpenWithinKernelEntry(
                  sendPipeIdx,
                  entry,
                )
              : false;
            if (
              !peerReset
              && !writeOpen
              && pendingOutbound === null
              && !guestWriteShutdown
            ) {
              guestWriteShutdown = true;
              madeProgress = true;
              shutdownPeerWrite = true;
            }
            ownerReset = !peerReset && sendPipeReadOpen
              && this.#tcpOwnerResetWithinKernelEntry(sendPipeIdx, connectionId, entry);
            if (ownerReset) pendingOutbound = null;
            closePeer = !peerReset && (
              ownerReset
              || (!writeOpen && !hasReaders && pendingOutbound === null)
              || (guestWriteShutdown && !recvPipeWriteOpen && pendingOutbound === null)
            );
          }

          if (abortRequested) {
            const reset = this.#kernelInstanceForEntry(entry).exports.kernel_reset_tcp_connection as (recv: number, send: number, token: number) => number;
            if (reset(recvPipeIdx, sendPipeIdx, connectionId) !== 0) throw new Error("TCP bridge lost its owned socket backing during reset");
          }
          const resetDrained = peerReset && (
            guestReadShutdown || (peerReceiveEnded && pendingInbound === null)
          );
          if (!abortRequested && peerReset && (!resetReported || resetDrained)) {
            this.#reportTcpPeerResetWithinKernelEntry(recvPipeIdx, connectionId, resetDrained, entry);
            resetReported = true;
            notifyReadable = true;
            notifyWritable = true;
          }
          if (abortRequested || closePeer || resetDrained) {
            if (recvPipeWriteOpen) {
              this.#closeTcpPipeWriteWithinKernelEntry(
                recvPipeIdx,
                entry,
              );
              recvPipeWriteOpen = false;
              madeProgress = true;
              notifyReadable = true;
            }
            if (sendPipeReadOpen) {
              this.#closeTcpPipeReadWithinKernelEntry(
                sendPipeIdx,
                entry,
              );
              sendPipeReadOpen = false;
              madeProgress = true;
              notifyWritable = true;
            }
            cleaned = true;
          }

          entry.deferProtocolEffect(() => {
            // These notifications run before another entry can reuse a raw
            // index; nonterminal records still own both referenced slots.
            if (notifyReadable) {
              this.notifyPipeReadable(recvPipeIdx);
            }
            if (notifyWritable) {
              this.notifyPipeWritable(sendPipeIdx);
            }
            try {
              if (abortRequested) {
                peer.abort();
              } else if (cleaned) {
                peer.close(ownerReset);
              } else if (!peerReset) {
                if (shutdownPeerRead) peer.shutdown(0);
                if (shutdownPeerWrite) peer.shutdown(1);
              }
            } catch {
              abortRequested = true;
            }
            this.scheduleWakeBlockedRetries();
            if (!cleaned) {
              // Zero-length/EAGAIN/full-pipe states retain owned bytes but
              // back off instead of spinning a zero-delay timer forever.
              schedulePump(madeProgress ? 0 : 2);
            }
            return undefined;
          });
        },
      );
    };

    // First pump handoff is synchronous host-only setup. It cannot strand an
    // injected backlog entry behind a fallible timer registration.
    pumpHostPhase();
  }

  /**
   * Inject a routed virtual-network UDP datagram into the kernel's normal
   * SOCK_DGRAM receive queue for the destination process.
   */
  private injectUdpDatagram(pid: number, datagram: UdpDatagram): number {
    if (!this.#kernelInstance || !this.processes.has(pid)) return 113; // EHOSTUNREACH
    let exactData: Uint8Array;
    let srcAddr: Uint8Array;
    let dstAddr: Uint8Array;
    try {
      exactData = plainUint8Array(
        datagram.data,
        "virtual UDP datagram",
      );
      srcAddr = plainUint8Array(
        datagram.srcAddr,
        "UDP source address",
      );
      dstAddr = plainUint8Array(
        datagram.dstAddr,
        "UDP destination address",
      );
    } catch {
      return EIO;
    }
    if (exactData.byteLength > 65536) return 90; // EMSGSIZE
    const mustOwnInput = this.#kernelEntryGate.mayDeferVoidIngress;
    const ownedDatagram: UdpDatagram = {
      srcAddr: mustOwnInput ? new Uint8Array(srcAddr) : srcAddr,
      srcPort: datagram.srcPort,
      dstAddr: mustOwnInput ? new Uint8Array(dstAddr) : dstAddr,
      dstPort: datagram.dstPort,
      data: mustOwnInput ? new Uint8Array(exactData) : exactData,
    };
    let synchronous = true;
    let immediateErrno = 0;
    let deliveryErrno = 0;
    // A deferred datagram is still delivered, in order: this caller accepts a
    // later run, so it defers rather than rejecting.
    const deferred = this.#runOrDeferKernelEntry(
      "virtual UDP datagram",
      (entry) => {
        deliveryErrno = this.#injectUdpDatagramWithinKernelEntry(
          pid,
          ownedDatagram,
          entry,
        );
        if (synchronous) {
          immediateErrno = deliveryErrno;
        }
        entry.deferObserverEffect(() => {
          if (!synchronous && deliveryErrno !== 0) {
            console.warn(
              `[kernel-worker] deferred UDP delivery failed: errno ${deliveryErrno}`,
            );
          }
        });
      },
    );
    synchronous = false;
    // The virtual network has already routed a deferred datagram. Delivery is
    // a void notification at that boundary; a later failure is logged.
    return deferred ? 0 : immediateErrno;
  }

  #injectUdpDatagramWithinKernelEntry(
    pid: number,
    datagram: UdpDatagram,
    entry: KernelWorkerEntryContext,
  ): number {
    const injectDatagram = entry.instance.exports.kernel_inject_datagram as
      ((pid: number,
        dstA: number, dstB: number, dstC: number, dstD: number, dstPort: number,
        srcA: number, srcB: number, srcC: number, srcD: number, srcPort: number,
        dataPtr: KernelPointer, dataLen: number) => number) | undefined;
    if (!injectDatagram) return 38; // ENOSYS

    const exactData = datagram.data;
    const result = this.#requireTcpScratchRegion().withLease((scratch) => {
      scratch.copyFrom(exactData);
      return this.#invokeEntryScratchExport(
        entry,
        scratch,
        "kernel_inject_datagram",
        [
          pid,
          datagram.dstAddr[0] ?? 0,
          datagram.dstAddr[1] ?? 0,
          datagram.dstAddr[2] ?? 0,
          datagram.dstAddr[3] ?? 0,
          datagram.dstPort,
          datagram.srcAddr[0] ?? 0,
          datagram.srcAddr[1] ?? 0,
          datagram.srcAddr[2] ?? 0,
          datagram.srcAddr[3] ?? 0,
          datagram.srcPort,
          scratch.exportPointer(0, exactData.byteLength),
          exactData.byteLength,
        ],
      );
    });
    if (result < 0) return -result;
    this.scheduleWakeBlockedRetries(entry);
    return 0;
  }

  /**
   * Materialize and publish all process-owned network cleanup as one detached
   * protocol transaction.
   *
   * WHY: unbind/close callbacks are host-owned and may synchronously re-enter
   * public roots. UDP and TCP state therefore has to become authoritative as
   * one replacement after this exact entry is revoked and before the first
   * callback can observe it.
   */
  #cleanupProcessNetworkWithinKernelEntry(
    pid: number,
    entry: KernelWorkerEntryContext,
  ): void {
    const udpPlan = this.#prepareUdpBindingCleanup(pid);
    const tcpPlan = this.#prepareTcpListenerCleanup(pid);
    entry.deferProtocolEffect(() => {
      this.#publishProcessNetworkCleanup(pid, udpPlan, tcpPlan);
      return undefined;
    });
  }

  #prepareUdpBindingCleanup(pid: number): UdpBindingCleanupPlan {
    const prefix = `${pid}:`;
    const nextBindings = new Set(this.udpBindings);
    const endpointKeysToUnbind: string[] = [];
    for (const key of this.udpBindings) {
      if (!key.startsWith(prefix)) continue;
      nextBindings.delete(key);
      endpointKeysToUnbind.push(key);
    }
    return {
      udpBindings: nextBindings,
      endpointKeysToUnbind,
    };
  }

  /**
   * Build a complete TCP mirror replacement without invoking host callbacks.
   */
  #prepareTcpListenerCleanup(pid: number): TcpListenerCleanupPlan {
    const nextTargets = new Map(this.tcpListenerTargets);
    const nextVirtualKeys = new Map(this.tcpVirtualListenerKeys);
    const virtualListenerKeysToClose = new Set<string>();

    // Remove this pid from listener targets
    for (const [port, targets] of this.tcpListenerTargets) {
      const filtered = targets.filter(t => t.pid !== pid);
      if (filtered.length === 0) {
        nextTargets.delete(port);
        const virtualKey = nextVirtualKeys.get(port);
        if (virtualKey) {
          virtualListenerKeysToClose.add(virtualKey);
          nextVirtualKeys.delete(port);
        }
      } else {
        nextTargets.set(port, filtered);
      }
    }

    const nextListeners = new Map(this.tcpListeners);
    const listenerServersToClose = new Set<import("net").Server>();
    const keyPrefix = `${pid}:`;
    for (const [key, entry] of Array.from(this.tcpListeners)) {
      if (!key.startsWith(keyPrefix)) continue;
      nextListeners.delete(key);
      // Accepted sockets have independent pipe ownership and may still belong
      // to a fork child. Their pumps close them when the final pipe references
      // disappear; listener teardown only stops new accepts.
      const remainingTargets = nextTargets.get(entry.port);
      if (!remainingTargets || remainingTargets.length === 0) {
        listenerServersToClose.add(entry.server);
      } else {
        // Fork inheritance adds listener targets without re-running listen(2).
        // Keep the shared server reachable under a surviving owner's key so
        // final-owner cleanup can close it instead of leaking the port.
        const replacement = remainingTargets[0]!;
        const replacementKey = `${replacement.pid}:${replacement.fd}`;
        if (!nextListeners.has(replacementKey)) {
          nextListeners.set(replacementKey, {
            ...entry,
            pid: replacement.pid,
          });
        }
      }
    }

    return {
      tcpListenerTargets: nextTargets,
      tcpListeners: nextListeners,
      tcpVirtualListenerKeys: nextVirtualKeys,
      virtualListenerKeysToClose: [...virtualListenerKeysToClose],
      listenerServersToClose: [...listenerServersToClose],
    };
  }

  #publishTcpListenerCleanup(
    pid: number,
    plan: TcpListenerCleanupPlan,
  ): void {
    this.tcpListenerTargets = plan.tcpListenerTargets;
    this.tcpListeners = plan.tcpListeners;
    this.tcpVirtualListenerKeys = plan.tcpVirtualListenerKeys;
    this.tcpConnections.delete(pid);
    for (const key of plan.virtualListenerKeysToClose) {
      this.io.network?.closeTcpListener?.(key);
    }
    for (const server of plan.listenerServersToClose) {
      server.close();
    }
  }

  #publishProcessNetworkCleanup(
    pid: number,
    udpPlan: UdpBindingCleanupPlan,
    tcpPlan: TcpListenerCleanupPlan,
  ): void {
    // Publish every replacement before the first callback. Reentrant void
    // ingress can join the gate after this complete record; roots that owe a
    // synchronous result reject reentrancy rather than returning a fiction.
    this.udpBindings = udpPlan.udpBindings;
    this.tcpListenerTargets = tcpPlan.tcpListenerTargets;
    this.tcpListeners = tcpPlan.tcpListeners;
    this.tcpVirtualListenerKeys = tcpPlan.tcpVirtualListenerKeys;
    this.tcpConnections.delete(pid);

    for (const key of udpPlan.endpointKeysToUnbind) {
      this.io.network?.unbindUdp?.(key);
    }
    for (const key of tcpPlan.virtualListenerKeysToClose) {
      this.io.network?.closeTcpListener?.(key);
    }
    for (const server of tcpPlan.listenerServersToClose) {
      server.close();
    }
  }

  /**
   * Clean up all TCP listeners and connections from an already detached host
   * phase. Scoped callers use #cleanupProcessNetworkWithinKernelEntry.
   */
  private cleanupTcpListeners(pid: number): void {
    this.#publishTcpListenerCleanup(
      pid,
      this.#prepareTcpListenerCleanup(pid),
    );
  }

  /** Run a system call the program did not ask for, as the thread of `channel`. */
  private runSyntheticMemorySyscall(
    channel: ChannelInfo,
    syscallNr: number,
    args: number[],
    entry: KernelWorkerEntryContext,
  ): { retVal: number; errVal: number } {
    const previousPid = this.currentHandlePid;
    this.#bindKernelTidForChannel(channel, entry);
    this.currentHandlePid = channel.pid;
    let captured: { retVal: number; errVal: number };
    try {
      captured = this.#requireMainScratchRegion().withLease((lease) => {
        const kernelView = lease.dataView(0, CH_TOTAL_SIZE);
        kernelView.setUint32(CH_SYSCALL, syscallNr, true);
        for (let i = 0; i < CH_ARGS_COUNT; i++) {
          kernelView.setBigInt64(
            CH_ARGS + i * CH_ARG_SIZE,
            BigInt(args[i] ?? 0),
            true,
          );
        }
        this.#invokeEntryScratchExport(
          entry,
          lease,
          "kernel_handle_channel",
          [
            lease.exportPointer(0, CH_TOTAL_SIZE),
            CH_TOTAL_SIZE,
            channel.pid,
            0n,
          ],
        );
        const resultView = lease.dataView(0, CH_TOTAL_SIZE);
        const rawRetVal = resultView.getBigInt64(CH_RETURN, true);
        return this.normalizeKernelSyscallResult(
          channel,
          syscallNr,
          rawRetVal,
          resultView.getUint32(CH_ERRNO, true),
        );
      });
    } finally {
      this.currentHandlePid = previousPid;
    }
    if (this.#finishSignalTermination(channel, entry)) {
      return { retVal: -EINTR_ERRNO, errVal: EINTR_ERRNO };
    }
    return captured;
  }

  // =========================================================================
  // POSIX mqueue notification drain
  // =========================================================================

  /**
   * After mq_timedsend, check if the kernel has a pending notification
   * (a signal to deliver when a message arrives on a previously empty queue).
   * The notification is stored in the kernel's MqueueTable and drained here.
   */
  private drainMqueueNotification(
    entry?: KernelWorkerEntryContext,
  ): void {
    const drain = this.#kernelInstanceForEntry(entry).exports.kernel_mq_drain_notification as
      ((
        outPtr: KernelPointer,
        outCapacity: number,
      ) => number) | undefined;
    if (!drain) return;

    const notification = this.#requireMainScratchRegion().withLease((lease) => {
      const hasPending = this.#invokeEntryScratchExport(
        entry,
        lease,
        "kernel_mq_drain_notification",
        [
          lease.exportPointer(
            0,
            KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES,
          ),
          KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES,
        ],
      );
      if (
        !Number.isSafeInteger(hasPending)
        || hasPending < 0
        || hasPending > 1
      ) {
        // WHY: a negative errno is not a truthy "pending" result. Decoding
        // the unchanged reusable bytes would fabricate a notification from a
        // previous operation.
        throw new KernelScratchError(
          `kernel mqueue notification drain returned invalid result ${hasPending}`,
          Number.isSafeInteger(hasPending) && hasPending < 0
            ? -hasPending
            : EIO,
        );
      }
      if (hasPending === 0) return null;
      const view = lease.dataView(
        0,
        KERNEL_SCRATCH_MQUEUE_NOTIFICATION_BYTES,
      );
      return {
        pid: view.getUint32(0, true),
        signo: view.getUint32(4, true),
      };
    });
    // Rust has already queued SI_MESGQ with its full-width sigval.
    // sendSignalToProcess reuses main scratch, so release the output lease
    // before waking and processing the detached notification.
    if (notification && notification.signo > 0) {
      this.sendSignalToProcess(
        notification.pid,
        notification.signo,
        false,
        entry,
      );
    }
  }

  // ---- DRI/KMS presenter wiring ------------------------------------------

  get kms() {
    return this.#kernel.kms;
  }

  /** Report the display a CRTC is shown on. The kernel derives the
   *  connector's preferred mode from it (`kernel_kms_report_display`,
   *  `runtime_core::dri::modes::preferred_mode_size`); this resolves with
   *  that mode and the size presenters draw at, once the kernel has it.
   *
   *  - Without `grid`, `width` x `height` is the display in device pixels
   *    (a ResizeObserver's `devicePixelContentBoxSize`): presenters draw
   *    at it, and `physicalMm`, when given, is its physical size, from
   *    which a compositor derives its output scale.
   *  - With `grid`, it is a reference grid (CSS pixels over the image's
   *    scale) and `grid.maximum` the image's declared maximum mode, if
   *    any. Presenters draw at the derived mode, and the connector
   *    reports it at the CSS reference density; `physicalMm` is unused.
   *
   *  A zero or negative size (a hidden pane) changes nothing: the kernel
   *  keeps the last mode, and this resolves with it. The pointer's fixed
   *  device range remains independent of this size; SDL and libinput
   *  cache it before the first frame and across modesets. */
  setKmsDisplaySize(
    crtc_id: number,
    width: number,
    height: number,
    physicalMm?: { width: number; height: number },
    grid?: KmsDisplayGrid,
  ): Promise<KmsDisplayReportResult | undefined> {
    const visible = width >= 1 && height >= 1;
    // In 1/256 pixel, bounded to the u32 the export takes.
    const subpixels = (value: number) => visible
      ? Math.min(Math.round(value * 256), 0xffff_ffff) >>> 0 : 0;
    const whole = (value: number | undefined) =>
      Number.isFinite(value) && value! >= 1 ? Math.min(Math.round(value!), 0xffff_ffff) >>> 0 : 0;
    return new Promise((resolve, reject) => {
      this.#runOrDeferKernelEntry("KMS display report", (entry) => {
        const report = this.#kernelInstanceForEntry(entry).exports.kernel_kms_report_display as
          | ((crtc: number, w: number, h: number, maxW: number, maxH: number,
              mmW: number, mmH: number, flags: number) => number)
          | undefined;
        if (typeof report !== "function") {
          reject(new Error("kernel has no kernel_kms_report_display export"));
          return undefined;
        }
        const w = subpixels(width), h = subpixels(height);
        const maxW = whole(grid?.maximum?.width), maxH = whole(grid?.maximum?.height);
        const mmW = grid ? 0 : whole(physicalMm?.width), mmH = grid ? 0 : whole(physicalMm?.height);
        const flags = grid ? 1 : 0;
        const packed = report(crtc_id, w, h, maxW, maxH, mmW, mmH, flags) >>> 0;
        if (packed === 0) {
          resolve(undefined);
          return undefined;
        }
        const mode = { width: packed >>> 16, height: packed & 0xffff };
        this.kmsModeSizes.set(crtc_id, mode);
        if (visible) {
          // Sanity cap: a bogus resize report must not allocate an absurd
          // drawing buffer.
          const display = grid ? mode : {
            width: Math.min(Math.round(width), 4096),
            height: Math.min(Math.round(height), 4096),
          };
          this.kmsDisplaySizes.set(crtc_id, display);
          this.#setKgpuDisplaySize(crtc_id, display.width, display.height);
        }
        const display = this.kmsDisplaySizes.get(crtc_id);
        resolve({ mode, ...(display ? { display: { ...display } } : {}) });
        return undefined;
      });
    });
  }

  /** Attach a stats SAB for a CRTC. The GPU worker's presenter writes
   *  slots 0-4 and 7 (`#kgpuFrameStats`); the kernel's commit count, last
   *  frame interval, master pid and scanout state (5, 6, 8, 9) are written
   *  after each display vblank (`#afterDisplayVblank`). */
  attachKmsStats(crtc_id: number, statsSab: SharedArrayBuffer): void {
    this.kmsStatsViews.set(
      crtc_id,
      new Int32Array(statsSab),
    );
  }
}

/**
 * Identifies one kernel memory, so a Worker never attaches an instance it
 * prepared on another (a kernel Worker can boot a new kernel).
 */
const directKernelIds = new WeakMap<WebAssembly.Memory, number>();
let lastDirectKernelId = 0;

/** What a Worker needs to instantiate a kernel instance before its process exists. */
export interface DirectKernelPreparation {
  kernelId: number;
  module: WebAssembly.Module;
  memory: WebAssembly.Memory;
  imports: ImportSignature[];
  /** Address of the kernel memory's grow gate (`kernel_memory_grow_gate_addr`). */
  growGate: number;
}

/** What a process Worker needs to run its own kernel instance. */
export interface DirectKernelAttachment extends DirectKernelPreparation {
  pid: number;
  tid: number;
  /**
   * The Worker's owner id: the descriptor this attach creates belongs to it,
   * and it is the thread's kernel lock identity (2 to 2^31 - 1).
   */
  owner: number;
  /**
   * The Web Lock the Worker holds while it can run kernel code; the Worker
   * supervisor watches it (host/src/worker-life-lock.ts).
   */
  lifeLock: string;
  clock: {
    timeOrigin: number;
    /** The shared realtime clock; absent when the host supplies its own time. */
    realtime?: RealtimeClockBinding;
    /** Used without `realtime`: realtime minus monotonic when attached. */
    realtimeMinusMonotonicNs: bigint;
  };
}

/** Control-arm spin budget before arming waitAsync (0 = off). */
const CHANNEL_SPIN_NS = Number(
  (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
    ?.KANDELO_CHANNEL_SPIN_NS ?? 0,
);
