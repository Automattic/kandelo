import type { MouseInputPacket } from "./input/input-source.js";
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
import type { OpfsImageIntegrity } from "./vfs/opfs-image-reader";
import type { OpfsFileReference } from "./vfs/opfs-file-reference";
import type { StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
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
 * Message protocol for main thread ↔ kernel worker communication.
 *
 * The kernel worker hosts the CentralizedKernelWorker and all process
 * lifecycle. The main thread is a thin UI proxy that sends messages here.
 */
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import type { HostDiagnostic, HostDiagnosticMessage } from "./host-diagnostic";
import type { ClosedLazyAsset } from "./vfs/closed-lazy-assets";
import type { MountSpec } from "./vfs/default-mounts";
import type { InputEvent } from "./input/input-source";
import {
  type BrowserCorsProxyConfig,
  validateBrowserCorsProxyConfig,
} from "./networking/browser-cors-proxy";

export type { HttpRequest, HttpResponse };
export type { HostDiagnostic } from "./host-diagnostic";

export function initializeBrowserCorsProxyForWorker<TLazyFetcher, TTlsBackend>(
  value: BrowserCorsProxyConfig | undefined,
  consumers: {
    useLazyFetcher: boolean;
    createLazyFetcher: (config: BrowserCorsProxyConfig) => TLazyFetcher;
    createTlsBackend: (options: {
      corsProxy?: BrowserCorsProxyConfig;
      onCorsProxyDiagnostic: (message: string) => void;
    }) => TTlsBackend;
    reportHostDiagnostic: (diagnostic: HostDiagnostic, level: "warn") => void;
  },
): {
  corsProxy: BrowserCorsProxyConfig | undefined;
  lazyFetcher: TLazyFetcher | undefined;
  tlsBackend: TTlsBackend;
} {
  const corsProxy = validateBrowserCorsProxyConfig(value);
  const lazyFetcher =
    corsProxy !== undefined && consumers.useLazyFetcher
      ? consumers.createLazyFetcher(corsProxy)
      : undefined;
  const tlsBackend = consumers.createTlsBackend({
    corsProxy,
    onCorsProxyDiagnostic: (message) => {
      consumers.reportHostDiagnostic(
        {
          pid: 0,
          source: "browser CORS proxy",
          message,
        },
        "warn",
      );
    },
  });
  return { corsProxy, lazyFetcher, tlsBackend };
}

// ── Main Thread → Kernel Worker ──

export interface InitMessage {
  type: "init";
  /** Optional process-image scalar observation, selected before any spawn. */
  observeProcessGenerations?: boolean;
  /** Native port ownership passes to this kernel worker during init. */
  remoteNetwork?: RemoteSegmentInit;
  kernelWasmBytes: ArrayBuffer;
  /**
   * Decoded VFS image bytes (a `KandeloImageFs.saveImage()` result, or a
   * zstd-decoded `.kandelo-disk`). The kernel worker hands them to the kernel,
   * which parses the image and owns `/`; an imported image's seal is checked
   * by the verified image-mount resolver first. No VFS buffer is shared with
   * the main thread. Demos that need `/etc/{passwd,group,hosts,services}` bake
   * them into the image.
   */
  vfsImage: Uint8Array;
  /** Positioned OPFS source in place of `vfsImage`; opened by the kernel worker. */
  opfsImage?: OpfsFileReference;
  opfsImageIntegrity?: OpfsImageIntegrity;
  /** A saved computer that needs no image: its own disk has everything. */
  savedDisk?: import("./vfs/overlay-generation-selection").SavedDiskSource;
  rootfsPersistentImageBinding?: import("./vfs/image-integrity").PersistentImageReadBinding;
  experimentalKifsV3Identity?: string;
  experimentalFixedPersistenceName?: string;
  experimentalResizablePersistenceName?: string;
  kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
  journalEnabled?: boolean;
  requireExistingRootfsPersistence?: boolean;
  /** Exact image/scratch mount contract. Absent preserves the host default. */
  rootfsMountSpec?: MountSpec[];
  /** Base URL for relative lazy file/archive URLs stored in vfsImage. */
  lazyUrlBase?: string;
  /**
   * Where this deployment serves addresses the image records, for a
   * deployment that serves those bytes somewhere other than where the image
   * names them (hashed production asset names, or an image-owned scheme such
   * as the shell image's `kandelo-lazy:`). Consulted before `lazyUrlBase`.
   *
   * The image's address is canonical and nothing rewrites it; this is
   * transport policy, so it travels as data. A table rather than a resolver,
   * because the deployment knows every asset it serves without asking the
   * image what it contains. An address the table does not carry is resolved
   * through `lazyAssetDirectory`, then against `lazyUrlBase`, or fetched as
   * written.
   */
  lazyUrlMap?: Readonly<Record<string, string>>;
  /**
   * Where this deployment serves package members (an absolute URL ending in
   * `/`): an asset group's directory, or the dev server's lazy-asset route.
   * Every address in the image-owned grammar (`binaries/programs/...` or
   * `kandelo-lazy:programs/...`, each naming its package-mirror path)
   * resolves to its member path under it, so the deployment needs no table listing what the
   * image carries. The image itself records each body's size and SHA-256.
   */
  lazyAssetDirectory?: string;
  /** Exhaustive exact-byte lazy transport for this image; no network fallback. */
  closedLazyAssets?: ClosedLazyAsset[];
  /**
   * The kernel Worker's end of its channel to the Worker supervisor, which
   * owns every process and pthread Worker (host/src/worker-supervisor.ts).
   */
  supervisorPort: MessagePort;
  bridgePort?: MessagePort;
  config: {
    /** The machine's memory-group budget. The kernel creates every group. */
    memoryGroups?: MemoryGroupMachineOptions;
    /** Where the deployment serves `kandelo_gpu_executor32.wasm`, the kgpu
     * GPU worker's executor. Absent, the machine has no renderer and kgpu
     * context creation answers ENODEV. */
    gpuExecutorUrl?: string;
    /** Specs only: `BrowserKernelOptions.gpuTestHooks`. */
    gpuTestHooks?: { loseContextAfter?: number; everyWorker?: boolean; capture?: string };
    /** `BrowserKernelOptions.displayPort` (transferred), if any: where the
     * presenter's frames go (Task 8b). */
    displayPort?: MessagePort;
    maxWorkers: number;
    maxMemoryPages: number;
    /** Ceiling for the kernel's own wasm address space, in 64 KiB pages. */
    kernelMaxPages: number;
    rootfsMetadataBytes?: number;
    maxVfsFileReadBytes?: number;
    /** Identifier of the runtime memory profile these budgets came from. */
    memoryProfileId: string;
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
    /** Bytes Kandelo exchange's `work/` and `outbox/` may hold. */
    exchangeByteLimit?: number;
    exchangeActivation?: "on-demand" | "off";
    env: string[];
    /** Forwarded to KernelConfig.enableSyscallLog — log every syscall. */
    enableSyscallLog?: boolean;
    /** Forwarded to KernelConfig.syscallLogPtrWidth — only log for processes
     *  of the given pointer width. */
    syscallLogPtrWidth?: 4 | 8;
    /** Forwarded to TlsNetworkBackendOptions.dnsAliases. */
    dnsAliases?: Record<string, string>;
    /** Routes guest HTTP(S) and external lazy VFS downloads through a browser
     *  proxy when the page is not controlled by Kandelo's service worker. */
    corsProxy?: BrowserCorsProxyConfig;
  };
}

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
  ownedJob?: { id: string; timeoutMs: number };
  type: "spawn";
  requestId: number;
  programPath?: string;
  programBytes?: ArrayBuffer;
  argv: string[];
  env: string[];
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
  maxPages?: number;
}

export interface VfsFileSnapshot {
  data: Uint8Array;
  mode: number;
}

export interface ReadVfsFileMessage {
  type: "read_vfs_file";
  requestId: number;
  path: string;
  /** Return the file's permission bits with its bytes for lossless restore. */
  includeMode?: boolean;
}

/** List one directory through the worker-owned VFS. */
export interface ReadVfsDirMessage {
  type: "read_vfs_dir";
  requestId: number;
  path: string;
}


/**
 * Set the limits that the machine's image asks for, before the first process.
 * They are in `init` when the page has read the image. A saved computer's page
 * learns them from the disk, which the kernel worker mounts first.
 */
export interface SetProcessLimitsMessage {
  type: "set_process_limits";
  requestId: number;
  limits: ProcessLimits;
}

export interface ProcessLimits {
  maxWorkers: number;
  maxMemoryPages: number;
  /** See `InitMessage.config.maxProcessMemoryBytes`. */
  maxProcessMemoryBytes: number;
}

/** Describe one path (following symlinks) through the worker-owned VFS. */
export interface StatVfsPathMessage {
  type: "stat_vfs_path";
  requestId: number;
  path: string;
}

export interface UnlinkVfsFileMessage {
  type: "unlink_vfs_file";
  requestId: number;
  path: string;
}

export interface IsStdinConsumedMessage {
  type: "is_stdin_consumed";
  requestId: number;
  pid: number;
}

/** Single packet or ordered motion packets for `/dev/input/mice`. */
export type MouseInjectMessage = { type: "mouse_inject" } & (
  MouseInputPacket | { packets: readonly MouseInputPacket[] }
);

/**
 * Main-thread → kernel-worker evdev injection. The main thread's
 * `BrowserInputSource` translates pointer events to evdev records and
 * forwards them here; the worker calls
 * `CentralizedKernelWorker.injectInputEvent` which routes the record
 * through the kernel's fan-out (`kernel_input_event` → `push_event`)
 * to `/dev/input/event{0,1}` and wakes any blocked reader.
 */
export interface InputEventInjectMessage {
  type: "input_event_inject";
  device: 0 | 1;
  ev_type: number;
  code: number;
  value: number;
}

/**
 * Main-thread → kernel-worker batched evdev injection. One `SYN_REPORT`
 * frame's worth of records crosses in a single message so the worker runs
 * one kernel entry and one pending-reader wake scan for the whole frame
 * instead of one per record. `attachInputSource` produces these via
 * `batchBySynReport`; `injectInputEvent` remains for single-record paths.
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
 * Main-thread → kernel-worker canvas-dims update. Tells the kernel
 * the current host canvas dimensions so EVIOCGABS on
 * `/dev/input/event1` reports the right `ABS_X.maximum` /
 * `ABS_Y.maximum`. Sent at boot once the canvas exists; resend on
 * canvas resize.
 */
export interface SetInputCanvasDimsMessage {
  type: "set_input_canvas_dims";
  width: number;
  height: number;
}

/**
 * Main-thread → kernel-worker audio drain request. The main thread's
 * AudioContext scheduler ticks every ~50 ms, asks the kernel ring for
 * up to `maxBytes` of PCM samples, and feeds them to a chained
 * `AudioBufferSourceNode`. The worker responds with the bytes plus the
 * configured (rate, channels) so the main thread can size its
 * AudioBuffer correctly.
 */
export interface AudioDrainMessage {
  type: "audio_drain";
  requestId: number;
  maxBytes: number;
}

/**
 * Confirms that BrowserKernel dropped its own generation-specific pixel buffer
 * and framebuffer-registry views for one exact execution generation. Callers
 * can retain a display buffer, so this is not a
 * JavaScript-realm-wide garbage-collection claim.
 */
export interface FbReleaseGenerationAckMessage {
  type: "fb_release_generation_ack";
  requestId: number;
}

/** Report the display size (device pixels) of a CRTC's canvas element.
 *  Consumed by the vblank pump's `webgl2-scanout` presenter, which sizes
 *  the drawing buffer to match and GPU-scales the scanout texture into
 *  it. Typically fed from a main-thread ResizeObserver. */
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
  file: OpfsFileReference;
  reportProgress?: boolean;
  portable?: true;
}

export interface RootfsImageExportProgressMessage {
  type: "rootfs_image_export_progress";
  requestId: number;
  progress: StagedRootfsImageProgress;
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
  | OwnedJobMessage
  | SpawnMessage
  | TerminateProcessMessage
  | ReadVfsFileMessage
  | ReadVfsFileRangeMessage
  | ReadVfsDirMessage
  | SetProcessLimitsMessage
  | StatVfsPathMessage
  | PrepareVfsDirectoryMessage
  | WriteVfsFileMessage
  | UnlinkVfsFileMessage
  | ExportRootfsImageMessage
  | ExportRootfsImageToFileMessage
  | ClipboardOfferMessage
  | ClipboardGuestWaitMessage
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
  | IsStdinConsumedMessage
  | SignalProcessMessage
  | PickListenerTargetMessage
  | DestroyMessage
  | GetForkCountRequestMessage
  | GetKernelMemoryPagesRequestMessage
  | GetMemoryGroupUsageRequestMessage
  | GetStorageMetadataMemoryUsageRequestMessage
  | GetWasmModuleCacheStatsRequestMessage
  | RestartGpuRequestMessage
  | GetGpuStatusRequestMessage
  | GetDirectSyscallCountsRequestMessage
  | MouseInjectMessage
  | InputEventInjectMessage
  | InputEventBatchInjectMessage
  | InputReportMessage
  | SetInputCanvasDimsMessage
  | AudioDrainMessage
  | { type: "pcm_output_failed" }
  | { type: "audio_snapshot"; requestId: number }
  | EnumProcsRequestMessage
  | ReadProcMapsRequestMessage
  | SetSyscallTraceMessage
  | DrainSyscallTraceMessage
  | WatchVfsChangesMessage
  | HttpRequestMessage
  | KmsAttachStatsMessage
  | FbReleaseGenerationAckMessage
  | KmsSetDisplaySizeMessage;

// ── Kernel Worker → Main Thread ──

export interface ReadyMessage {
  type: "ready";
  rootfsFormatVersion?: number;
  rootfsJournalEnabled?: boolean;
  /** Forward directly to the AudioWorklet; never decode kernel memory here. */
  pcmPort?: MessagePort;
}

export interface ExitMessage {
  type: "exit";
  pid: number;
  /** Host-only execution identity. PIDs persist across exec. */
  generation: number;
  status: number;
}

export interface ListenTcpMessage {
  type: "listen_tcp";
  pid: number;
  fd: number;
  port: number;
}

/** Display pixels only; guest address spaces stay in disposable Workers. */
export interface FbBindMessage {
  type: "fb_bind";
  pid: number;
  /** Host-only execution identity. PIDs persist across exec. */
  generation: number;
  addr: number;
  len: number;
  w: number;
  h: number;
  stride: number;
  fmt: "BGRA32";
  pixels?: SharedArrayBuffer;
}

export interface FbUnbindMessage {
  type: "fb_unbind";
  pid: number;
  /** The exact execution generation whose binding was removed. */
  generation: number;
}

/**
 * Forwarded write-based pixel push. Used by software (e.g. fbDOOM)
 * that does `write(fd_fb, …)` rather than mmap. Bytes are copied out
 * of kernel scratch in the worker — `bytes` here is a transferable
 * Uint8Array (non-shared); the main thread copies it into the
 * registry's per-pid hostBuffer.
 */
export interface FbWriteMessage {
  type: "fb_write";
  pid: number;
  /** The exact execution generation that produced these pixels. */
  generation: number;
  offset: number;
  bytes: Uint8Array;
}

/**
 * A process-generation teardown fence. The main thread first drops its
 * generation-specific pixel buffer and cached display views, then replies
 * with FbReleaseGenerationAckMessage. The kernel worker does not classify a
 * framebuffer-exposed generation as exactly retired before this round trip.
 */
export interface FbReleaseGenerationMessage {
  type: "fb_release_generation";
  requestId: number;
  pid: number;
  generation: number;
}

/**
 * Clears the short-lived terminal-generation tombstone after the kernel worker
 * receives the release ACK. Exact-generation quiescence plus message ordering
 * guarantee that no bind from this or an older generation can still arrive
 * after this marker.
 */
export interface FbForgetGenerationMessage {
  type: "fb_forget_generation";
  pid: number;
  generation: number;
}

/**
 * Number of service-worker preview requests currently being served through
 * the transferred HTTP bridge.
 */
export interface HttpBridgePendingMessage {
  type: "http_bridge_pending";
  count: number;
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

/** A path under a watched prefix changed in the worker-owned VFS. */
export interface VfsChangeMessage {
  type: "vfs_change";
  event: VfsChangeEvent;
}

export type KernelToMainMessage =
  | ProcessGenerationEventMessage
  | ReadyMessage
  | ExchangeRangeRequestMessage
  | ExchangeNotificationsMessage
  | { type: "audio_activity" }
  | InitErrorMessage
  | KernelFatalMessage
  | ResponseMessage
  | ExitMessage
  | StdoutMessage
  | StderrMessage
  | HostDiagnosticMessage
  | GpuDeviceStateMessage
  | PtyOutputMessage
  | ListenTcpMessage
  | FbBindMessage
  | FbUnbindMessage
  | FbWriteMessage
  | FbReleaseGenerationMessage
  | FbForgetGenerationMessage
  | ProcEventMessage
  | HttpBridgePendingMessage
  | LazyDownloadMessage
  | DestroyProgressMessage
  | RootfsImageExportProgressMessage
  | VfsChangeMessage;

export interface WatchVfsChangesMessage {
  type: "watch_vfs_changes"; prefix: string; enabled: boolean;
}
