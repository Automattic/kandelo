import type { MemoryGroupLaunch, MemoryGroupMachineOptions } from './memory-group-launch';
import type { ProcessGenerationEventMessage } from "./kernel-protocol-shared";
import type {
  ExchangeNotificationsMessage,
  ExchangeRangeMessage,
  ExchangeRangeRequestMessage,
  ExchangeRequestMessage,
} from "./exchange-host";
import type { RemoteSegmentInit } from "./networking/remote-segment-port";
import type { ForkAddressSpaceCopy } from "./process-memory";
import type { VfsChangeEvent } from "./vfs/types";
// Shared verbatim with the peer host protocol. See kernel-protocol-shared.ts
// for which types are NOT shared and why.
export type {
  SignalProcessMessage,
  GetForkCountRequestMessage,
  GetKernelMemoryPagesRequestMessage,
  GetMemoryGroupUsageRequestMessage,
  GetStorageMetadataMemoryUsageRequestMessage,
  GetWasmModuleCacheStatsRequestMessage,
  RestartGpuRequestMessage,
  GetGpuStatusRequestMessage,
  GetDirectSyscallCountsRequestMessage,
  GpuDeviceStateMessage,
  EnumProcsRequestMessage,
  ReadProcMapsRequestMessage,
  SetSyscallTraceMessage,
  DrainSyscallTraceMessage,
  KmsAttachStatsMessage,
  InitErrorMessage,
  KernelFatalMessage,
  ResponseMessage,
  StdoutMessage,
  StderrMessage,
  PtyOutputMessage,
  LazyDownloadMessage,
  AppendStdinDataMessage,
  DestroyMessage,
  ExportRootfsImageMessage,
  InjectConnectionMessage,
  PickListenerTargetMessage,
  PipeCloseReadMessage,
  PipeCloseWriteMessage,
  PipeIsWriteOpenMessage,
  PipeReadMessage,
  PipeWriteMessage,
  PtyResizeMessage,
  PtyWriteMessage,
  SetStdinDataMessage,
  TerminateProcessMessage,
  WakeBlockedReadersMessage,
  WakeBlockedWritersMessage,
  HttpRequestMessage,
  PrepareVfsDirectoryMessage,
  WriteVfsFileMessage,
  ReadVfsFileRangeMessage,
  ProcEventMessage,
  AttachRemotePeerMessage,
  RemoteNetworkSnapshotMessage,
  RemoteNetworkHostMessage,
  RemoteNetworkJoinMessage,
  RemoteNetworkLeaveMessage,
  HostTcpServiceAddMessage,
} from "./kernel-protocol-shared";
import type {
  SignalProcessMessage,
  GetForkCountRequestMessage,
  GetKernelMemoryPagesRequestMessage,
  GetMemoryGroupUsageRequestMessage,
  GetStorageMetadataMemoryUsageRequestMessage,
  GetWasmModuleCacheStatsRequestMessage,
  RestartGpuRequestMessage,
  GetGpuStatusRequestMessage,
  GetDirectSyscallCountsRequestMessage,
  GpuDeviceStateMessage,
  EnumProcsRequestMessage,
  ReadProcMapsRequestMessage,
  SetSyscallTraceMessage,
  DrainSyscallTraceMessage,
  KmsAttachStatsMessage,
  InitErrorMessage,
  KernelFatalMessage,
  ResponseMessage,
  StdoutMessage,
  StderrMessage,
  PtyOutputMessage,
  LazyDownloadMessage,
  AppendStdinDataMessage,
  DestroyMessage,
  ExportRootfsImageMessage,
  InjectConnectionMessage,
  PickListenerTargetMessage,
  PipeCloseReadMessage,
  PipeCloseWriteMessage,
  PipeIsWriteOpenMessage,
  PipeReadMessage,
  PipeWriteMessage,
  PtyResizeMessage,
  PtyWriteMessage,
  SetStdinDataMessage,
  TerminateProcessMessage,
  WakeBlockedReadersMessage,
  WakeBlockedWritersMessage,
  HttpRequestMessage,
  PrepareVfsDirectoryMessage,
  WriteVfsFileMessage,
  ReadVfsFileRangeMessage,
  ProcEventMessage,
  AttachRemotePeerMessage,
  RemoteNetworkSnapshotMessage,
  RemoteNetworkHostMessage,
  RemoteNetworkJoinMessage,
  RemoteNetworkLeaveMessage,
  HostTcpServiceAddMessage,
} from "./kernel-protocol-shared";

/**
 * Message protocol for Node.js main thread ↔ kernel worker_thread communication.
 *
 * Mirrors browser-kernel-protocol.ts but adapted for Node.js:
 * - No SharedArrayBuffer VFS (Node uses real filesystem via NodePlatformIO)
 * - No worker entry URLs (Node uses NodeWorkerAdapter)
 * - Pipe/inject operations match the browser peer for protected in-kernel
 *   protocol clients; ambient outbound TCP still uses NodePlatformIO.
 *
 * The `http_request` message is a host-driven HTTP request injected
 * straight into an in-kernel server's accept queue, bypassing real TCP.
 * See docs/plans/2026-04-30-external-kernel-http-request-interface.md.
 */
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import type { HostDiagnosticMessage } from "./host-diagnostic";
import type { ImageBuildDeterminism, MachineUsage } from "./types";
import type {
  ClosedLazyAsset,
  ClosedLazyAssetSource,
} from "./vfs/closed-lazy-assets";
import type { MountSpec } from "./vfs/default-mounts";
import type { NodeSessionSeedTree } from "./vfs/default-mounts-node";
import type { InputEvent } from "./input/input-source";

export type { HttpRequest, HttpResponse };
export type { HostDiagnostic } from "./host-diagnostic";

// ── Main Thread → Kernel Worker ──

export interface InitMessage {
  type: "init";
  /** Optional process-image scalar observation, selected before any spawn. */
  observeProcessGenerations?: boolean;
  /** Native port ownership passes to this kernel worker during init. */
  remoteNetwork?: RemoteSegmentInit;
  kernelWasmBytes: ArrayBuffer;
  /**
   * The kernel Worker's end of its channel to the Worker supervisor, which
   * owns every process and pthread Worker (host/src/worker-supervisor.ts).
   */
  supervisorPort: import("node:worker_threads").MessagePort;
  config: {
    /** The machine's memory-group budget. The kernel creates every group. */
    memoryGroups?: MemoryGroupMachineOptions;
    /** See `NodeKernelHostOptions.kgpuWebGL2Factory`. */
    kgpuWebGL2Factory?: string;
    /** `NodeKernelHostOptions.displayPort` (transferred), if any: where
     * the display's frames go (Task 8b). */
    displayPort?: MessagePort;
    maxWorkers: number;
    maxPages?: number;
    kernelMaxPages?: number;
    rootfsMetadataBytes?: number;
    maxVfsFileReadBytes?: number;
    /**
     * Sampled live-allocation admission budget. Unmediated memory.grow can
     * cross it until the next allocation observes current byte lengths.
     */
    maxProcessMemoryBytes: number;
    /** Fork address-space copy mode; the allocator defaults to `"sparse"`. */
    forkCopy?: ForkAddressSpaceCopy;
    /** Forwarded to KernelConfig.directSyscalls. */
    directSyscalls?: boolean;
    /** Host default pthread slots for process-wasm declarations of -1. */
    defaultThreadSlots?: number;
    dataBufferSize?: number;
    useSharedMemory?: boolean;
    /** See `NodeKernelHostOptions.imageBuildDeterminism`. */
    imageBuildDeterminism?: ImageBuildDeterminism;
    /** See `NodeKernelHostOptions.cpuCount`. */
    cpuCount?: number;
    /**
     * See `NodeKernelHostOptions.machineUsage`: `"host"` for the kernel
     * worker's own `node:os` figures, fixed figures, or none.
     */
    machineUsage?: "host" | MachineUsage;
    /** Bytes Kandelo exchange's `work/` and `outbox/` may hold. */
    exchangeByteLimit?: number;
    exchangeActivation?: "on-demand" | "off";
  };
  /**
   * Decoded image bytes forwarded to the worker. Either this or
   * `rootfsImageFile` selects the kernel-owned rootfs and its mount spec.
   * With neither source, the worker falls back to `NodePlatformIO`.
   */
  rootfsImage?: ArrayBuffer;
  rootfsImageFile?: string;
  experimentalKifsV3Identity?: string;
  rootfsImageIntegrity?: import("./vfs/opfs-image-reader").OpfsImageIntegrity;
  rootfsPersistentImageBinding?: import("./vfs/image-integrity").PersistentImageReadBinding;
  experimentalFixedPersistencePath?: string;
  experimentalResizablePersistencePath?: string;
  kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
  journalEnabled?: boolean;
  requireExistingRootfsPersistence?: boolean;
  /** Exact image/scratch mount contract. Absent preserves the host default. */
  rootfsMountSpec?: MountSpec[];
  /** Base used to resolve relative lazy URLs embedded in rootfsImage. */
  rootfsLazyUrlBase?: string;
  /** Where package members are served; image-owned addresses resolve under it. */
  rootfsLazyAssetDirectory?: string;
  /** Exhaustive exact-byte lazy transport for this rootfs; no network fallback. */
  rootfsLazyAssets?: ClosedLazyAsset[];
  /** Exhaustive verified sources fetched only on first use of their exact URL. */
  rootfsLazyAssetSources?: ClosedLazyAssetSource[];
  extraMounts?: Array<{
    mountPoint: string;
    hostPath: string;
    readonly?: boolean;
    exclusiveNativeWriters?: boolean;
    nativePermissions?: boolean;
    uid?: number;
    gid?: number;
  }>;
  /**
   * Quiescent host trees copied beneath existing worker-owned scratch mounts
   * before ready. Guest mutations never write back to the source.
   */
  sessionSeedTrees?: NodeSessionSeedTree[];
  /** Attach a real-TCP backend (TcpNetworkBackend) to the worker's PlatformIO
   *  so wasm programs can dial external hosts via Node `net.Socket`. */
  enableTcpNetwork?: boolean;
  /** Permit the worker to publish guest TCP listeners as native host ports. */
  publishTcpListeners?: boolean;
  /** Attach the egress link with nothing behind its gateway
   *  (OfflineEgressBackend). Exclusive with `enableTcpNetwork`. */
  offlineEgressLink?: boolean;
}

/** Read, cancel or release one worker-owned command family. */
export interface OwnedJobMessage {
  type: "read_owned_job" | "cancel_owned_job" | "release_owned_job";
  requestId: number;
  jobId: string;
  offset?: number;
  limit?: number;
}

export interface SpawnMessage {
  /** A host-launched root's memory-group request, relayed to the kernel. */
  memoryGroup?: MemoryGroupLaunch;
  type: "spawn";
  requestId: number;
  /** Own this process and its descendants as one cancellable command family. */
  ownedJob?: { id: string; timeoutMs: number };
  /**
   * Supply exactly one program source. `programPath` resolves inside the
   * worker-owned VFS and is the Node peer of BrowserKernel.spawnFromVfs().
   */
  programBytes?: ArrayBuffer;
  programPath?: string;
  argv: string[];
  env?: string[];
  cwd?: string;
  /** Initial real/effective user ID for the process. Defaults to root. */
  uid?: number;
  /** Initial real/effective group ID for the process. Defaults to root. */
  gid?: number;
  pty?: boolean;
  /** Initial PTY winsize. When set with `pty: true`, the kernel applies
   *  the winsize before the wasm program starts so the first ioctl
   *  returns the correct cols/rows. */
  ptyCols?: number;
  ptyRows?: number;
  stdin?: Uint8Array;
  /** Limit heap growth to protect thread channel pages */
  maxAddr?: number;
}

/** Read one regular file through the worker-owned VFS. */
export interface ReadVfsFileMessage {
  type: "read_vfs_file";
  requestId: number;
  path: string;
}

/** List one directory through the worker-owned VFS. */
export interface ReadVfsDirMessage {
  type: "read_vfs_dir";
  requestId: number;
  path: string;
}

/** Describe one path (following symlinks) through the worker-owned VFS. */
export interface StatVfsPathMessage {
  type: "stat_vfs_path";
  requestId: number;
  path: string;
}

/** Report the display size (device pixels) of a CRTC's canvas element.
 *  Mirrors the Browser-side message. Feeds the virtual connector's
 *  PREFERRED mode and (with an OffscreenCanvas polyfill) the
 *  `webgl2-scanout` presenter's drawing-buffer size. */
export interface KmsSetDisplaySizeMessage {
  type: "kms_set_display_size";
  crtcId: number;
  width: number;
  height: number;
  /** The display's physical size in millimetres, when the embedder knows
   *  it; the kernel reports it on the DRM connector (mm_width/mm_height). */
  physicalMm?: { width: number; height: number };
  /** Present when the size is a reference grid rather than device pixels
   *  (`CentralizedKernelWorker.setKmsDisplaySize`). */
  grid?: { maximum?: { width: number; height: number } };
  /** Answered with the kernel's `KmsDisplayReportResult` (or undefined). */
  requestId: number;
}

/**
 * Main-thread → kernel-worker evdev injection. Mirrors the Browser-side
 * `InputEventInjectMessage`. Under Node there is no DOM, so production
 * traffic on this channel comes from tests / headless drivers. Routes to
 * `CentralizedKernelWorker.injectInputEvent`.
 */
export interface InputEventInjectMessage {
  type: "input_event_inject";
  device: 0 | 1;
  ev_type: number;
  code: number;
  value: number;
}

/**
 * Main-thread → kernel-worker batched evdev injection. Mirrors the
 * Browser-side `InputEventBatchInjectMessage`: one `SYN_REPORT` frame per
 * message, so the worker runs a single kernel entry and wake scan for the
 * whole frame. Routes to `CentralizedKernelWorker.injectInputEventBatch`.
 */
export interface InputEventBatchInjectMessage {
  type: "input_event_batch_inject";
  records: InputEvent[];
}

/** Events at the host's keyboard, as `input/host-input.ts` encodes them. */
export interface InputReportMessage {
  type: "input_report";
  records: Uint8Array;
}

/**
 * Main-thread → kernel-worker canvas-dims update. Mirrors the
 * Browser-side `SetInputCanvasDimsMessage`. Sets `ABS_X.maximum` /
 * `ABS_Y.maximum` reported by EVIOCGABS on `/dev/input/event1`.
 */
export interface SetInputCanvasDimsMessage {
  type: "set_input_canvas_dims";
  width: number;
  height: number;
}

/**
 * Offer host clipboard text to the guest's clipboard agent through
 * `/dev/kandelo/clipboard`. Answered with a `ClipboardOfferResult` once the
 * agent installs it, or with the reason it could not.
 */
export interface ClipboardOfferMessage {
  type: "clipboard_offer";
  requestId: number;
  /** UTF-8, line endings already normalized (`encodeClipboardText`). */
  text: Uint8Array;
  timeoutMs?: number;
}

/**
 * Copy-out: answer with the next desktop selection the guest's clipboard
 * agent reports (a `GuestClipboardResult`). Sent before the copy chord.
 */
export interface ClipboardGuestWaitMessage {
  type: "clipboard_guest_wait";
  requestId: number;
  timeoutMs?: number;
}

export interface ExportRootfsImageToFileMessage {
  type: "export_rootfs_image_to_file";
  requestId: number;
  path: string;
  portable?: true;
}

export type MainToKernelMessage =
  | InitMessage
  | ExchangeRequestMessage
  | ExchangeRangeMessage
  | AttachRemotePeerMessage
  | RemoteNetworkSnapshotMessage
  | RemoteNetworkHostMessage
  | RemoteNetworkJoinMessage
  | RemoteNetworkLeaveMessage
  | HostTcpServiceAddMessage
  | SpawnMessage
  | AppendStdinDataMessage
  | SetStdinDataMessage
  | PtyWriteMessage
  | PtyResizeMessage
  | InjectConnectionMessage
  | PipeReadMessage
  | PipeWriteMessage
  | PipeCloseReadMessage
  | PipeCloseWriteMessage
  | PipeIsWriteOpenMessage
  | WakeBlockedReadersMessage
  | WakeBlockedWritersMessage
  | PickListenerTargetMessage
  | TerminateProcessMessage
  | DestroyMessage
  | ExportRootfsImageMessage
  | ExportRootfsImageToFileMessage
  | ClipboardOfferMessage
  | ClipboardGuestWaitMessage
  | ReadVfsFileMessage
  | ReadVfsFileRangeMessage
  | ReadVfsDirMessage
  | StatVfsPathMessage
  | PrepareVfsDirectoryMessage
  | WriteVfsFileMessage
  | OwnedJobMessage
  | GetForkCountRequestMessage
  | GetKernelMemoryPagesRequestMessage
  | GetMemoryGroupUsageRequestMessage
  | GetStorageMetadataMemoryUsageRequestMessage
  | GetWasmModuleCacheStatsRequestMessage
  | RestartGpuRequestMessage
  | GetGpuStatusRequestMessage
  | GetDirectSyscallCountsRequestMessage
  | SignalProcessMessage
  | EnumProcsRequestMessage
  | ReadProcMapsRequestMessage
  | SetSyscallTraceMessage
  | DrainSyscallTraceMessage
  | WatchVfsChangesMessage
  | HttpRequestMessage
  | KmsAttachStatsMessage
  | KmsSetDisplaySizeMessage
  | InputEventInjectMessage
  | InputEventBatchInjectMessage
  | InputReportMessage
  | SetInputCanvasDimsMessage;

// ── Kernel Worker → Main Thread ──

export interface ReadyMessage {
  type: "ready";
}

export interface ExitMessage {
  type: "exit";
  pid: number;
  status: number;
}

/** Which teardown step `performDestroy` is in. */
export type DestroyPhase = "draining" | "terminating";

/**
 * Cumulative teardown progress. Counts processes, not bytes.
 *
 * `total` is a lower bound while `totalProvisional` is true: the drain phase
 * knows only the processes it woke, and the terminate phase adds stragglers it
 * discovers afterwards. `completed` never resets between phases.
 */
export interface DestroyProgressEvent {
  phase: DestroyPhase;
  completed: number;
  total: number;
  totalProvisional: boolean;
}

export interface DestroyProgressMessage {
  type: "destroy_progress";
  event: DestroyProgressEvent;
}

export type KernelToMainMessage =
  | ProcessGenerationEventMessage
  | ReadyMessage
  | ExchangeRangeRequestMessage
  | ExchangeNotificationsMessage
  | InitErrorMessage
  | KernelFatalMessage
  | ResponseMessage
  | ExitMessage
  | StdoutMessage
  | StderrMessage
  | HostDiagnosticMessage
  | GpuDeviceStateMessage
  | PtyOutputMessage
  | ProcEventMessage
  | LazyDownloadMessage
  | DestroyProgressMessage
  | VfsChangeMessage;

export interface WatchVfsChangesMessage {
  type: "watch_vfs_changes"; prefix: string; enabled: boolean;
}

export interface VfsChangeMessage { type: "vfs_change"; event: VfsChangeEvent; }
