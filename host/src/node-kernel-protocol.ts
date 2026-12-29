import type {
  InitErrorMessage,
  KernelFatalMessage,
  PtyOutputMessage,
  RestoreInit,
  SharedToOwner,
  SharedToWorker,
  StderrMessage,
  StdoutMessage,
} from "./kernel-protocol-shared";
import type { MemoryGroupLaunch, MemoryGroupMachineOptions } from './memory-group-launch';
import type { RemoteSegmentInit } from "./networking/remote-segment-port";
import type { ForkAddressSpaceCopy } from "./process-memory";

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
import type { ImageBuildDeterminism, MachineUsage } from "./types";
import type { ClosedLazyAsset, ClosedLazyAssetSource } from "./vfs/closed-lazy-assets";
import type { NodeSessionSeedTree } from "./vfs/session-seed";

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
    /** See `NodeKernelHostOptions.replication`. */
    replication?: "record";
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
  /** Run the machine this checkpoint holds. `rootfsImage` must be the image
   * of the frozen machine. */
  restore?: RestoreInit;
  rootfsImageFile?: string;
  rootfsImageIntegrity?: import("./vfs/image-integrity").ImageIntegrity;
  experimentalResizablePersistencePath?: string;
  requireExistingRootfsPersistence?: boolean;
  /** Exact image/scratch mount contract. Absent preserves the host default. */
  rootfsNosuid?: boolean;
  /** Base used to resolve relative lazy URLs embedded in rootfsImage. */
  rootfsLazyUrlBase?: string;
  /** Where package members are served; image-owned addresses resolve under it. */
  rootfsLazyAssetDirectory?: string;
  /** Exhaustive exact-byte lazy transport for this rootfs; no network fallback. */
  rootfsLazyAssets?: ClosedLazyAsset[];
  /** Other addresses for lazy files of this rootfs; nothing else is fetched. */
  rootfsLazyAssetSources?: ClosedLazyAssetSource[];
  /** The table of the machine's open host files (vfs/host-file-table.ts). */
  openHostFiles: SharedArrayBuffer;
  extraMounts?: Array<{
    mountPoint: string;
    hostPath: string;
    readonly?: boolean;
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
  /** Let that backend also carry UDP beyond the machine. */
  enableUdpNetwork?: boolean;
  /** Let the worker publish guest TCP listeners as native host ports. */
  publishTcpListeners?: boolean;
  /** Attach the egress link with nothing behind its gateway
   *  (OfflineEgressBackend). Exclusive with `enableTcpNetwork`. */
  offlineEgressLink?: boolean;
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

export interface ExportRootfsImageToFileMessage {
  type: "export_rootfs_image_to_file";
  requestId: number;
  path: string;
  portable?: true;
}

export type MainToKernelMessage =
  | SharedToWorker
  | InitMessage
  | SpawnMessage
  | ExportRootfsImageToFileMessage;

// ── Kernel Worker → Main Thread ──

export interface ReadyMessage {
  type: "ready";
}

export interface ExitMessage {
  type: "exit";
  pid: number;
  status: number;
}

export type KernelToMainMessage =
  | SharedToOwner
  | ReadyMessage
  | InitErrorMessage
  | KernelFatalMessage
  | ExitMessage
  | StdoutMessage
  | StderrMessage
  | PtyOutputMessage
  | CloseHostFileMessage;

/** The kernel closed a file that a program's Worker opened (`ProgramFiles.close`). */
export interface CloseHostFileMessage { type: "close_host_file"; handle: number; }
