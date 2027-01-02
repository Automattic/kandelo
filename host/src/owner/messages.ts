/**
 * Message types shared verbatim by the Node and browser kernel protocols.
 *
 * `owner/browser/messages.ts` and `owner/node/messages.ts` declared these
 * **byte-identically**, twice. Structural declarations with no platform
 * content: the two hosts are peers, so a message either exists for both or is
 * genuinely one host's.
 *
 * # What is deliberately NOT here
 *
 * Types whose bodies differ between the hosts stay in their own files, because
 * the differences are real. `ExitMessage` is the clearest: the browser carries
 * a `generation` field that Node does not, and it is not an oversight —
 * `owner/browser/computer.ts` uses it for `releaseProcessFramebuffer` and
 * framebuffer generation comparison, and Node has no framebuffer. Merging
 * those would either invent a field for one host or drop one from the other.
 */
import type { OpfsFileReference } from "../vfs/opfs-file-reference";
import type { StagedRootfsImageProgress } from "../vfs/staged-rootfs-image";
import type { HttpRequest, HttpResponse } from "../networking/in-kernel-http";
import type { DiskStorage } from "../vfs/disk-files";
import type { LazyDownloadEvent } from "../vfs/lazy-download-event";
import type { ClipboardState } from "./clipboard";
import type { GpuDeviceState } from "../kgpu/kgpu-host";
import type { RemoteSegmentPeer, SegmentPort } from "../networking/remote-segment-port";

import type {
  ExchangeRangeMessage, ExchangeRangeRequestMessage,
} from "../shared/exchange-host";
import type { HostDiagnosticMessage } from "../shared/host-diagnostic";
import type { ComputerAnswerMessage, ComputerRequestEndMessage, ComputerRequestMessage } from "../shared/request-record";
import type { SharedPortMessage } from "../networking/host-tcp-service";

export type { HttpRequest, HttpResponse };

/** Read scalar group accounting without creating a group or exposing memory. */
export interface GetMemoryGroupUsageRequestMessage {
  type: "get_memory_group_usage";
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

/** What can be copied from or pasted into the desktop changed (`onClipboardState`). */
export interface ClipboardStateMessage {
  type: "clipboard_state";
  state: ClipboardState;
}

/** Read the kernel worker's kgpu GPU host counters (`getGpuStatus`): its
 * state, workers started and device resets; `null` without a GPU host.
 * Inspection only. */
export interface GetGpuStatusRequestMessage {
  type: "get_gpu_status";
  requestId: number;
}

/** Register a stats SAB for a CRTC (`KernelDriver.attachKmsStats`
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

/** Write the root filesystem to a file that is new: an absolute path on Node.js,
 * or one of the browser's own files. */
export interface ExportRootfsImageToFileMessage {
  type: "export_rootfs_image_to_file";
  requestId: number;
  file: string | OpfsFileReference;
  /** One that starts anywhere. Programs may go on meanwhile. */
  portable?: true;
  reportProgress?: boolean;
}

export interface RootfsImageExportProgressMessage {
  type: "rootfs_image_export_progress";
  requestId: number;
  progress: StagedRootfsImageProgress;
}

export interface TerminateProcessMessage {
  type: "terminate_process";
  requestId: number;
  pid: number;
  status: number;
}

/** Run a program for the computer's owner. The answer is the number of its
 * process, once it is about to run. */
export interface RunProgramMessage {
  type: "run_program";
  requestId: number;
  /** A file of the computer, or the program itself. */
  program: string | ArrayBuffer;
  /** How to run it, for the kernel (`encodeOwnerProgram`). */
  order: Uint8Array;
  /** Report the output of its terminal from the start (`HearTerminalMessage`). */
  hear: boolean;
  /** All of its input, which is there before it runs. */
  stdin?: Uint8Array;
  /** Own this process and its descendants as one cancellable command family. */
  ownedJob?: { id: string; timeoutMs: number };
}

/** Report what is written to the terminal that `pid` was started with. The
 * answer comes after what is there already. */
export interface HearTerminalMessage {
  type: "hear_terminal";
  requestId: number;
  pid: number;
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

/** Start a network session with this computer as the forwarding host.
 *  Responds with the computer's session address. */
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

/** Connect to the server on `port` of the computer, over `stream`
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
  event: import("../shared/process-generation-observation").ProcessGenerationEventData;
}

/** Read, cancel or release one worker-owned command family. */
export interface OwnedJobMessage {
  type: "read_owned_job" | "cancel_owned_job" | "release_owned_job";
  requestId: number;
  jobId: string;
  offset?: number;
  limit?: number;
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

/** What a page or an embedder can ask of a computer on either host. */
export type SharedToWorker =
  | ComputerRequestMessage
  | ComputerRequestEndMessage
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
  | RunProgramMessage
  | HearTerminalMessage
  | TerminateProcessMessage
  | ExportRootfsImageMessage
  | ExportRootfsImageToFileMessage
  | DestroyMessage
  | GetMemoryGroupUsageRequestMessage
  | GetWasmModuleCacheStatsRequestMessage
  | RestartGpuRequestMessage
  | GetGpuStatusRequestMessage
  | HttpRequestMessage
  | KmsAttachStatsMessage;

/** What both hosts do the same with: `Computer.handleSharedMessage`. */
export type SharedToOwner =
  | StdoutMessage
  | StderrMessage
  | PtyOutputMessage
  | InitErrorMessage
  | KernelFatalMessage
  | RootfsImageExportProgressMessage
  | SharedPortMessage
  | ExchangeRangeRequestMessage
  | ResponseMessage
  | ComputerAnswerMessage
  | ProcessGenerationEventMessage
  | ProcEventMessage
  | HostDiagnosticMessage
  | GpuDeviceStateMessage
  | ClipboardStateMessage
  | LazyDownloadMessage
  | DiskStorageMessage
  | DestroyProgressMessage;
