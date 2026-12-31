import type {
  InitErrorMessage,
  KernelFatalMessage,
  PtyOutputMessage,
  SharedToOwner,
  SharedToWorker,
  StderrMessage,
  StdoutMessage,
} from "./kernel-protocol-shared";
import type { MemoryGroupLaunch } from './memory-group-launch';
import type { StartMessage } from "./start-computer";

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
import type { ClosedLazyAssetSource } from "./vfs/closed-lazy-assets";
import type { ImageIntegrity } from "./vfs/image-integrity";
import type { NodeSessionSeedTree } from "./vfs/session-seed";

export type { HostDiagnostic } from "./host-diagnostic";

// ── Main Thread → Kernel Worker ──

export type InitMessage = StartMessage<import("node:worker_threads").MessagePort, NodePlatform>;

/** What only Node.js knows of a computer that starts. */
export interface NodePlatform {
  /** The image with the computer's files, or the path of its file. With
   * neither, the computer uses the host's files. */
  image?: ArrayBuffer;
  imageFile?: string;
  imageFileIntegrity?: ImageIntegrity;
  /** Other addresses for lazy files; nothing else is fetched. */
  lazyAssetSources?: ClosedLazyAssetSource[];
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
  /** Let programs reach other computers over real TCP (TcpNetworkBackend). */
  enableTcpNetwork?: boolean;
  /** Let that backend also carry UDP beyond the machine. */
  enableUdpNetwork?: boolean;
  /** Attach the egress link with nothing behind its gateway
   *  (OfflineEgressBackend). Exclusive with `enableTcpNetwork`. */
  offlineEgressLink?: boolean;
  /** Permit the worker to publish guest TCP listeners as native host ports. */
  publishTcpListeners?: boolean;
  /** See `NodeKernelHostOptions.kgpuWebGL2Factory`. */
  kgpuWebGL2Factory?: string;
  /** `NodeKernelHostOptions.displayPort` (transferred), if any: where
   * the display's frames go (Task 8b). */
  displayPort?: MessagePort;
  dataBufferSize?: number;
  /** See `NodeKernelHostOptions.imageBuildDeterminism`. */
  imageBuildDeterminism?: ImageBuildDeterminism;
  /** See `NodeKernelHostOptions.cpuCount`. */
  cpuCount?: number;
  /**
   * See `NodeKernelHostOptions.machineUsage`: `"host"` for the kernel
   * worker's own `node:os` figures, fixed figures, or none.
   */
  machineUsage?: "host" | MachineUsage;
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
