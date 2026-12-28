/**
 * Message types shared verbatim by the Node and browser kernel protocols.
 *
 * `browser-kernel-protocol.ts` and `node-kernel-protocol.ts` declared these
 * **byte-identically**, twice. Structural declarations with no platform
 * content: the two hosts are peers, so a message either exists for both or is
 * genuinely one host's.
 *
 * # What is deliberately NOT here
 *
 * Types whose bodies differ between the hosts stay in their own files, because
 * the differences are real. `ExitMessage` is the clearest: the browser carries
 * a `generation` field that Node does not, and it is not an oversight —
 * `browser-kernel-host.ts` uses it for `releaseProcessFramebuffer` and
 * framebuffer generation comparison, and Node has no framebuffer. Merging
 * those would either invent a field for one host or drop one from the other.
 */
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import type { DiskStorage } from "./vfs/disk-files";
import type { LazyDownloadEvent } from "./vfs/lazy-download-event";
import type { GpuDeviceState } from "./kgpu/kgpu-host";
import type { RemoteSegmentPeer, SegmentPort } from "./networking/remote-segment-port";

import type {
  ExchangeNotificationsMessage, ExchangeRangeMessage, ExchangeRangeRequestMessage, ExchangeRequestMessage,
} from "./exchange-host";
import type { HostDiagnosticMessage } from "./host-diagnostic";
import type { MachineAnswerMessage, MachineRequestMessage } from "./machine-request";
import type { SharedPortMessage } from "./networking/host-tcp-service";
import type { VfsChangeEvent } from "./vfs/types";

export type { HttpRequest, HttpResponse };

/** Deliver `signum` to `pid`. Responds `true` when the process existed. */
export interface SignalProcessMessage {
  type: "signal_process";
  requestId: number;
  pid: number;
  signum: number;
}

/** Read kernel-side per-process fork counter. Mirrors the Node host's
 * `get_fork_count` request in node-kernel-protocol.ts. The kernel-worker
 * forwards to `kernel_get_fork_count` and posts a `response` whose
 * `result` is a `bigint`. Used by the spawn regression tests to assert
 * SYS_SPAWN didn't fall back to fork. */
export interface GetForkCountRequestMessage {
  type: "get_fork_count";
  requestId: number;
  pid: number;
}

/** Read the kernel Wasm instance's current 64 KiB linear-memory page count. */
export interface GetKernelMemoryPagesRequestMessage {
  type: "get_kernel_memory_pages";
  requestId: number;
}

/** Read scalar group accounting without creating a group or exposing memory. */
export interface GetMemoryGroupUsageRequestMessage {
  type: "get_memory_group_usage";
  requestId: number;
}

export interface GetStorageMetadataMemoryUsageRequestMessage {
  type: "get_storage_metadata_memory_usage";
  requestId: number;
}

/** Read the kernel worker's compiled-module cache counters. */
export interface GetWasmModuleCacheStatsRequestMessage {
  type: "get_wasm_module_cache_stats";
  requestId: number;
}

/** Start a new kgpu GPU worker after a device reset (`restartGpu`); the
 * response comes once it serves. */
export interface RestartGpuRequestMessage {
  type: "restart_gpu";
  requestId: number;
}

/** The kgpu device's state changed (Rust GPU slice 6 ruling H9): the
 * kernel worker relays what the kernel tells (`GpuDeviceState`) to the host's `onGpuDeviceState`. */
export interface GpuDeviceStateMessage {
  type: "gpu_device_state";
  state: GpuDeviceState;
}

/** Read the kernel worker's kgpu GPU host counters (`getGpuStatus`): its
 * state, workers started and device resets; `null` without a GPU host.
 * Inspection only. */
export interface GetGpuStatusRequestMessage {
  type: "get_gpu_status";
  requestId: number;
}

/** Read the in-thread kernel's per-syscall counters
 * (`getDirectSyscallCounts`): for each syscall with at least one offer, how
 * many calls ran directly and how many went back to the channel. `null`
 * without a direct-entry kernel. Inspection only. */
export interface GetDirectSyscallCountsRequestMessage {
  type: "get_direct_syscall_counts";
  requestId: number;
}

/** One syscall's in-thread kernel counters. */
export interface DirectSyscallCount {
  nr: number;
  direct: number;
  fallback: number;
}

/** Snapshot the kernel's process table. The kernel-worker forwards to
 * `CentralizedKernelWorker.enumProcs()`; the response carries `ProcessSnapshot[]`.
 * Used by Kandelo's Inspector → Procs tab. */
export interface EnumProcsRequestMessage {
  type: "enum_procs";
  requestId: number;
}

/** Read `/proc/[pid]/maps` for a foreign process via the host. The kernel-
 * worker forwards to `CentralizedKernelWorker.readProcMaps(pid)`; response
 * carries a string (Linux smaps-ish text) or `null` if the pid is gone. */
export interface ReadProcMapsRequestMessage {
  type: "read_proc_maps";
  requestId: number;
  pid: number;
}

/** Enable / disable the syscall trace ring buffer. Off by default — flip
 * on when a subscriber attaches, off when the last one detaches. */
export interface SetSyscallTraceMessage {
  type: "set_syscall_trace";
  enabled: boolean;
}

/** Drain pending syscall trace events. Response carries SyscallTraceEvent[]. */
export interface DrainSyscallTraceMessage {
  type: "drain_syscall_trace";
  requestId: number;
}

/** Register a stats SAB for a CRTC (`CentralizedKernelWorker.attachKmsStats`
 *  gives the slot layout). */
export interface KmsAttachStatsMessage {
  type: "kms_attach_stats";
  crtcId: number;
  stats: SharedArrayBuffer;
}

export interface InitErrorMessage {
  type: "init_error";
  error: string;
  recovery?: "no-valid-overlay-generation" | "unfinished-disk" | "older-computer";
}

/** The dedicated kernel instance is poisoned and has stopped permanently. */
export interface KernelFatalMessage {
  type: "kernel_fatal";
  error: string;
}

export interface ResponseMessage {
  type: "response";
  requestId: number;
  result: unknown;
  error?: string;
  /** With `error`, if the kernel gave one. */
  errno?: number;
}

export interface StdoutMessage {
  type: "stdout";
  pid: number;
  data: Uint8Array;
}

export interface StderrMessage {
  type: "stderr";
  pid: number;
  data: Uint8Array;
}

export interface PtyOutputMessage {
  type: "pty_output";
  pid: number;
  data: Uint8Array;
}

export interface LazyDownloadMessage {
  type: "lazy_download";
  event: LazyDownloadEvent;
}

export interface DiskStorageMessage {
  type: "disk_storage";
  left: DiskStorage;
}

export interface AppendStdinDataMessage {
  type: "append_stdin_data";
  pid: number;
  data: Uint8Array;
}

export interface DestroyMessage {
  type: "destroy";
  requestId: number;
}

/**
 * Serialize the quiescent worker-owned root filesystem.
 *
 * This deliberately captures only the `/` image backend. Scratch and device
 * mounts are boot-scoped and are recreated by the host on the next boot.
 */
export interface ExportRootfsImageMessage {
  type: "export_rootfs_image";
  requestId: number;
}

export interface PtyResizeMessage {
  type: "pty_resize";
  pid: number;
  rows: number;
  cols: number;
}

export interface PtyWriteMessage {
  type: "pty_write";
  pid: number;
  data: Uint8Array;
}

export interface SetStdinDataMessage {
  type: "set_stdin_data";
  pid: number;
  data: Uint8Array;
}

export interface TerminateProcessMessage {
  type: "terminate_process";
  requestId: number;
  pid: number;
  status: number;
}

/** Send an HTTP request to a server running in the kernel and wait for the
 *  response. Reply arrives as a `response` message whose `result` is an
 *  {@link HttpResponse}, or with `error` set if no listener was found. */
export interface HttpRequestMessage {
  type: "http_request";
  requestId: number;
  /** Omit hostname for a local injected listener; otherwise use the Kandelo session network. */
  hostname?: string;
  /** Port the server is listening on. */
  port: number;
  request: HttpRequest;
  /** Optional timeout in ms (default 60_000). */
  timeoutMs?: number;
  /** Optional raw response byte ceiling. */
  maxResponseBytes?: number;
}

/** Create or replace one regular file through the worker-owned VFS. */
export interface WriteVfsFileMessage {
  type: "write_vfs_file";
  requestId: number;
  /** Normalized absolute guest path whose parent already exists. */
  path: string;
  data: Uint8Array;
  mode: number;
}

/** Give a directory an owner and a mode, making it if it is missing. */
export interface PrepareVfsDirectoryMessage {
  type: "prepare_vfs_directory";
  requestId: number;
  path: string;
  mode: number;
  uid: number;
  gid: number;
}

/**
 * Posted whenever the kernel forks, execs, or spawns. The main thread
 * uses this to refresh Inspector-style views without polling. `kind ===
 * "exit"` is delivered via the existing ExitMessage instead; we don't
 * duplicate it here. Spawn events always carry the authoritative parent pid;
 * exec events preserve process identity and do not.
 */
export type ProcEventMessage =
  | { type: "proc_event"; kind: "spawn"; pid: number; ppid: number }
  | { type: "proc_event"; kind: "exec"; pid: number };

/** Transfer a connected peer's byte bridge to the forwarding kernel worker.
 *  Responds with the peer's assigned segment address. */
export interface AttachRemotePeerMessage {
  type: "remote_network_attach";
  requestId: number;
  peer: RemoteSegmentPeer;
}

/** Inspect the worker-owned remote segment's membership and UDP bindings. */
export interface RemoteNetworkSnapshotMessage {
  type: "remote_network_snapshot";
  requestId: number;
}

/** Start a network session with this machine as the forwarding host.
 *  Responds with the machine's session address. */
export interface RemoteNetworkHostMessage {
  type: "remote_network_host";
  requestId: number;
}

/** Join a session over a connected peer's byte bridge to its host. Responds
 *  with the address the host assigned. */
export interface RemoteNetworkJoinMessage {
  type: "remote_network_join";
  requestId: number;
  peer: RemoteSegmentPeer;
}

/** Leave the session; a host leaving ends it for every member. */
export interface RemoteNetworkLeaveMessage {
  type: "remote_network_leave";
  requestId: number;
}

/** Connect to the server on `port` of the machine, over `stream`
 *  (networking/host-tcp-service.ts). Responds once the kernel has queued the
 *  connection, or with an error if no program listens. */
export interface GuestTcpConnectMessage {
  type: "guest_tcp_connect";
  requestId: number;
  port: number;
  /** The connection's `SharedPorts` port. */
  stream: number;
}

/** Responds once a program listens on `port`. */
export interface WhenListeningMessage {
  type: "when_listening";
  requestId: number;
  port: number;
}

/** Route guest TCP connects to `address`:`port` to an embedder service on
 *  `servicePort` (networking/host-tcp-service.ts). Responds with its id. */
export interface HostTcpServiceAddMessage {
  type: "host_tcp_service_add";
  requestId: number;
  address: number[];
  port: number;
  servicePort: SegmentPort;
}

/** Hand out the network gateway the kernel carries, for the Linux worker's own
 *  web access (linux/http-egress.ts). Responds with the compiled module. */
export interface NetGatewayModuleMessage {
  type: "net_gateway_module";
  requestId: number;
}

/** Copied lifecycle correlation; never carries process memory or authority. */
export interface ProcessGenerationEventMessage {
  type: "process_generation_event";
  event: import("./process-generation-observation").ProcessGenerationEventData;
}

/** Read, cancel or release one worker-owned command family. */
export interface OwnedJobMessage {
  type: "read_owned_job" | "cancel_owned_job" | "release_owned_job";
  requestId: number;
  jobId: string;
  offset?: number;
  limit?: number;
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

/** Events at the host's keyboard and pointer, as `input/host-input.ts` encodes them. */
export interface InputReportMessage {
  type: "input_report";
  records: Uint8Array;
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

export interface WatchVfsChangesMessage {
  type: "watch_vfs_changes"; prefix: string; enabled: boolean;
}

/** A path under a watched prefix changed in the worker-owned VFS. */
export interface VfsChangeMessage {
  type: "vfs_change";
  event: VfsChangeEvent;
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

export interface UnlinkVfsFileMessage {
  type: "unlink_vfs_file";
  requestId: number;
  path: string;
}

/** What a page or an embedder can ask of a machine on either host. */
export type SharedToWorker =
  | ExchangeRequestMessage
  | MachineRequestMessage
  | ExchangeRangeMessage
  | AttachRemotePeerMessage
  | RemoteNetworkSnapshotMessage
  | RemoteNetworkHostMessage
  | RemoteNetworkJoinMessage
  | RemoteNetworkLeaveMessage
  | GuestTcpConnectMessage
  | HostTcpServiceAddMessage
  | WhenListeningMessage
  | SharedPortMessage
  | NetGatewayModuleMessage
  | OwnedJobMessage
  | TerminateProcessMessage
  | PrepareVfsDirectoryMessage
  | WriteVfsFileMessage
  | UnlinkVfsFileMessage
  | ExportRootfsImageMessage
  | ClipboardOfferMessage
  | ClipboardGuestWaitMessage
  | AppendStdinDataMessage
  | SetStdinDataMessage
  | PtyWriteMessage
  | PtyResizeMessage
  | SignalProcessMessage
  | DestroyMessage
  | GetForkCountRequestMessage
  | GetKernelMemoryPagesRequestMessage
  | GetMemoryGroupUsageRequestMessage
  | GetStorageMetadataMemoryUsageRequestMessage
  | GetWasmModuleCacheStatsRequestMessage
  | RestartGpuRequestMessage
  | GetGpuStatusRequestMessage
  | GetDirectSyscallCountsRequestMessage
  | InputReportMessage
  | EnumProcsRequestMessage
  | ReadProcMapsRequestMessage
  | SetSyscallTraceMessage
  | DrainSyscallTraceMessage
  | WatchVfsChangesMessage
  | HttpRequestMessage
  | KmsAttachStatsMessage
  | KmsSetDisplaySizeMessage;

/** What both hosts do the same with: `MachineHost.handleSharedMessage`. */
export type SharedToOwner =
  | SharedPortMessage
  | ExchangeRangeRequestMessage
  | ExchangeNotificationsMessage
  | ResponseMessage
  | MachineAnswerMessage
  | ProcessGenerationEventMessage
  | ProcEventMessage
  | HostDiagnosticMessage
  | GpuDeviceStateMessage
  | LazyDownloadMessage
  | DiskStorageMessage
  | DestroyProgressMessage
  | VfsChangeMessage;
