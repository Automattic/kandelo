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
import type { MachineCheckpoint } from "./migration/checkpoint";
import type { RemoteSegmentPeer, SegmentPort } from "./networking/remote-segment-port";

import type {
  ExchangeRangeMessage, ExchangeRangeRequestMessage,
} from "./exchange-host";
import type { HostDiagnosticMessage } from "./host-diagnostic";
import type { MachineAnswerMessage, MachineRequestEndMessage, MachineRequestMessage } from "./machine-request";
import type { SharedPortMessage } from "./networking/host-tcp-service";

export type { HttpRequest, HttpResponse };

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

/** Freeze the machine (`freeze`): every guest thread stores its call stack
 * in its own memory and parks. Answered once every thread has parked, or
 * with an error after `timeoutMs`. */
export interface FreezeRequestMessage {
  type: "freeze";
  requestId: number;
  timeoutMs: number;
}

/** End the freeze (`thaw`): every parked thread runs on. */
export interface ThawRequestMessage {
  type: "thaw";
  requestId: number;
}

/** Copy the state of a frozen machine (`checkpoint`). Answered with a
 * `MachineCheckpoint`, or with an error when the machine is not frozen. */
export interface CheckpointRequestMessage {
  type: "checkpoint";
  requestId: number;
}

/** Drain the replication log (`drainReplicationLog`). Answered with its
 * bytes, or with an error when the machine does not record. */
export interface DrainReplicationLogRequestMessage {
  type: "drain_replication_log";
  requestId: number;
}

/** Ask which task of a replay diverged first (`replicationDivergence`).
 * Answered with its pid and tid, or with null. */
export interface ReplicationDivergenceRequestMessage {
  type: "replication_divergence";
  requestId: number;
}

/** Stop following the recorded order of dispatches of a replay
 * (`abandonReplicationOrder`). */
export interface AbandonReplicationOrderRequestMessage {
  type: "abandon_replication_order";
  requestId: number;
}

/** Send the replication log to the owner while the machine runs
 * (`streamReplicationLog`), or stop. Each drain then comes as a
 * `ReplicationLogMessage`. */
export interface StreamReplicationLogRequestMessage {
  type: "stream_replication_log";
  requestId: number;
  on: boolean;
}

/** Give a copy that follows a log the next bytes of that log
 * (`feedReplicationLog`). */
export interface FeedReplicationLogRequestMessage {
  type: "feed_replication_log";
  requestId: number;
  log: Uint8Array;
}

/** The next bytes of a streamed replication log, or why the stream ended. */
export interface ReplicationLogMessage {
  type: "replication_log";
  log?: Uint8Array;
  error?: string;
}

/** End the replication log of a frozen machine with a seal
 * (`sealReplicationLog`). Answered with the last bytes of the log. */
export interface SealReplicationLogRequestMessage {
  type: "seal_replication_log";
  requestId: number;
}

/** Make a copy that reached the seal of its log the machine itself
 * (`takeOverReplication`). */
export interface TakeOverReplicationRequestMessage {
  type: "take_over_replication";
  requestId: number;
  timeoutMs: number;
  record: boolean;
}

/** Start a machine from a `MachineCheckpoint` in place of a new one. `init`
 * answers once every restored thread has parked, or fails after
 * `timeoutMs`; the machine then stays frozen until `thaw`.
 *
 * With `replicationLog`, the log the frozen machine recorded after the
 * checkpoint, each task receives the clock readings and random bytes of
 * that log in place of this host's. With `replicationFollows`, that log
 * still grows: the copy waits at the end of the bytes it has, and
 * `feedReplicationLog` gives the next. */
export interface RestoreInit {
  checkpoint: MachineCheckpoint;
  timeoutMs: number;
  replicationLog?: Uint8Array;
  replicationFollows?: true;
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

/** What a page or an embedder can ask of a machine on either host. */
export type SharedToWorker =
  | MachineRequestMessage
  | MachineRequestEndMessage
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
  | ExportRootfsImageMessage
  | DestroyMessage
  | GetMemoryGroupUsageRequestMessage
  | GetStorageMetadataMemoryUsageRequestMessage
  | GetWasmModuleCacheStatsRequestMessage
  | RestartGpuRequestMessage
  | GetGpuStatusRequestMessage
  | FreezeRequestMessage
  | ThawRequestMessage
  | CheckpointRequestMessage
  | DrainReplicationLogRequestMessage
  | ReplicationDivergenceRequestMessage
  | AbandonReplicationOrderRequestMessage
  | StreamReplicationLogRequestMessage
  | FeedReplicationLogRequestMessage
  | SealReplicationLogRequestMessage
  | TakeOverReplicationRequestMessage
  | HttpRequestMessage
  | KmsAttachStatsMessage;

/** What both hosts do the same with: `MachineHost.handleSharedMessage`. */
export type SharedToOwner =
  | SharedPortMessage
  | ExchangeRangeRequestMessage
  | ResponseMessage
  | MachineAnswerMessage
  | ProcessGenerationEventMessage
  | ProcEventMessage
  | HostDiagnosticMessage
  | GpuDeviceStateMessage
  | LazyDownloadMessage
  | DiskStorageMessage
  | ReplicationLogMessage
  | DestroyProgressMessage;
