import { startLinuxService, type LinuxService } from "./linux/broker";
import type { LinuxOptions } from "./linux/engine";
import { browserLinuxEngine } from "./linux/browser-engine";
import { startLinuxWorkerService } from "./linux/worker-service";
import linuxWorkerUrl from "./linux/browser-worker.ts?worker&url";
import { validateMemoryGroupUsageList, type MemoryGroupUsage } from './memory-group-usage';
import type { MemoryGroupLaunch, MemoryGroupMachineOptions } from './memory-group-launch';
import { deliverProcessGenerationEvent, type ProcessGenerationEvent } from "./process-generation-observation";
export type { ProcessGenerationEvent } from "./process-generation-observation";
import { ExchangeController, exchangeByteLimit } from "./exchange-controller";
import type { PcmTransportSnapshot } from "./audio/pcm-transport";
import {
  HostTcpServiceEndpoint,
  parseHostTcpServiceAddress,
  validHostTcpServicePort,
  type HostTcpConnection,
  type HostTcpService,
} from "./networking/host-tcp-service";
import type { RemoteSegmentInit, RemoteSegmentPeer } from "./networking/remote-segment-port";
import type { RemoteSessionSnapshot } from "./networking/remote-segment-runtime";
import { assertVfsWatchPrefix, MAX_VFS_WATCH_PREFIXES, vfsPathIsWithin } from "./vfs/vfs";
import { assertVfsFileRange } from "./vfs/file-range";
import { validateStorageMemoryUsage, type StorageMemoryUsage } from "./vfs/storage-memory-budget";
import type { VfsChangeEvent } from "./vfs/types";
import type { SavedDiskSource } from "./vfs/overlay-generation-selection";
import { isStagedRootfsImageIntegrity } from "./vfs/staged-rootfs-image";
import { referenceOpfsFile, type OpfsFileReference } from "./vfs/opfs-file-reference";
import type { OwnedJobRead } from "./owned-jobs";
import { createOwnedJobLifetime } from "./owned-job-lifetime";
/**
 * BrowserKernel — Thin proxy that communicates with a dedicated kernel
 * web worker via MessagePort. The kernel worker owns the Wasm instance
 * and all process lifecycle (fork/exec/clone/exit).
 *
 * The main thread handles only UI, filesystem setup, and application-level
 * clients (MySQL, Redis) via async pipe operations.
 */

import type { LazyDownloadEvent } from "./vfs/lazy-download-event";
import type { WasmModuleCacheStats } from "./wasm-module-cache";
import type { GpuDeviceState, KgpuHostStatus } from "./kgpu/kgpu-host";
import type { DirectSyscallCount } from "./kernel-protocol-shared";
import type { KmsDisplayGrid, KmsDisplayReportResult } from "./kernel";
import { FramebufferRegistry } from "./framebuffer/registry";
import { createDestroyProgressFanout } from "./destroy-progress-fanout";
import type { StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
import type { ProcessSnapshot, SyscallTraceEvent } from "./kernel-worker";
import type {
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
  ReadyMessage,
  VfsFileSnapshot,
  DestroyProgressEvent,
  ProcessLimits,
} from "./browser-kernel-protocol";
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import {
  type BrowserCorsProxyConfig,
  validateBrowserCorsProxyConfig,
} from "./networking/browser-cors-proxy";
import type { InputEvent, InputSource, MouseInputPacket } from "./input/input-source";
import { batchBySynReport } from "./input/input-batch";

export type { HttpRequest, HttpResponse };
import workerEntryUrl from "./worker-entry-browser.ts?worker&url";
import kernelWorkerEntryUrl from "./browser-kernel-worker-entry.ts?worker&url";
import {
  DEFAULT_MAX_WORKERS,
  WASM_PAGE_SIZE,
} from "./constants";
import {
  clampProcessMaxPages,
  DESKTOP_MEMORY_PROFILE,
  detectRuntimeMemoryProfile,
  selectKernelMaxPages,
  selectRootfsMetadataBytes,
  selectVfsFileReadBytes,
  type RuntimeMemoryProfile,
} from "./runtime-memory-profile";
import {
  snapshotClosedLazyAssets,
  type ClosedLazyAsset,
} from "./vfs/closed-lazy-assets";
import { awaitGracefulKernelRealmDestroyOutcome, PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS } from "./kernel-realm-destroy";
import {
  acquireBrowserPersistenceComputerLease,
  claimBrowserPersistenceComputerLease,
  type BrowserPersistenceComputerLease,
} from "./browser-persistence-computer-lease";
import { acquireBrowserPersistenceJournalLease, type BrowserPersistenceJournalLease } from "./browser-persistence-journal-lease";
import type { MountSpec } from "./vfs/default-mounts";
import type { VfsDirEntrySnapshot, VfsPathStat } from "./vfs/vfs";
import { FILE_MODES } from "./generated/abi";
import { maybeDecompressImage } from "./vfs/vfs-image-transport";
import type { OpfsImageIntegrity } from "./vfs/opfs-image-reader";
import { snapshotPersistentImageReadBinding, type PersistentImageReadBinding } from "./vfs/image-integrity";
import { NoValidOverlayGenerationError, UnfinishedDiskError } from "./vfs/overlay-generation-selection";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import {
  encodeClipboardText,
  type ClipboardOfferResult,
  type GuestClipboardResult,
} from "./clipboard";
import { BrowserPcmDriver } from "./audio/browser-pcm-driver";
import { formatErrorSummary, formatHostErrorDiagnostic } from "./host-diagnostic";
import type { PcmOutputState } from "./audio/pcm-driver";
import type { ForkAddressSpaceCopy } from "./process-memory";

// Allow the worker to drain exec retirement (5s), blocked guests (1.5s),
// framebuffer acknowledgements and PCM (2s each) before terminating its realm.
// Cutting cleanup short can strand Atomics.wait-blocked children on runtimes
// whose terminate() cannot reclaim them (older WebKit and Safari builds).
const DESTROY_REQUEST_TIMEOUT_MS = 15_000;
const MAX_PENDING_PTY_OUTPUT_BYTES = 64 * 1024;
const MAX_PENDING_PTY_OUTPUT_CHUNKS = 4_096;
const defaultPcmWorkletUrl = new URL(
  "./audio/pcm-audio-worklet.js",
  import.meta.url,
);

export interface BrowserKernelOptions {
  /**
   * The machine's memory-group budget: how many bytes all groups together
   * may reserve, and how many groups may exist. The kernel creates groups,
   * sizes them and decides who is a member; the embedder only provisions
   * this total, the way a virtual machine is given its RAM size. Defaults
   * to the selected memory profile's budget.
   */
  memoryGroups?: MemoryGroupMachineOptions;
  /**
   * Where the deployment serves `kandelo_gpu_executor32.wasm`, the kgpu GPU
   * worker's executor. Without it the machine has no renderer and kgpu
   * context creation answers ENODEV.
   */
  gpuExecutorUrl?: string;
  /**
   * Browser specs only: hooks the kgpu GPU worker runs
   * (`GpuWorkerInit.testHooks`), such as losing its WebGL context after a
   * number of records, in every worker with `everyWorker`, or capturing
   * what the executor consumes for a regression replay to the
   * BroadcastChannel `capture` names (`kgpu/replay-capture.ts`). Not for
   * embedders.
   */
  gpuTestHooks?: { loseContextAfter?: number; everyWorker?: boolean; capture?: string };
  /**
   * Every machine is a kgpu display machine (the Rust GPU switch): KMS
   * presents through the GPU worker's presenter, whose frames go to this
   * port's display sink (`attachKgpuDisplaySink`). Without
   * `gpuExecutorUrl` the machine has no GPU worker: its device goes down
   * at the first kick, KMS flips still complete on the kernel worker's
   * timer vblanks, and GL answers ENODEV.
   */
  displayPort?: MessagePort;
  /** Workers that the page made earlier for this kernel's first start. */
  preparedWorkers?: PreparedKernelWorkers;
  /**
   * Kandelo exchange: whether the platform may start the image's agent
   * (`/usr/libexec/kandelo/exchange-agent`) when a batch needs a consumer.
   * `"on-demand"` (the default) or `"off"`, fixed for the machine's
   * lifetime. Embedder code only: never derived from a boot descriptor,
   * shared URL, or image file.
   */
  exchange?: { activation?: "on-demand" | "off" };
  /** Enable the guest-local linux-run service. No Linux instance starts until use. */
  linux?: boolean | LinuxOptions;
  /** Worker-owned remote UDP segment; a joiner transfers its native peer port. */
  remoteNetwork?: RemoteSegmentInit;
  /** Maximum concurrent workers (default: 4) */
  maxWorkers?: number;
  /**
   * Maximum wasm memory pages per process. This caps guest brk/mmap growth;
   * initial process memory is computed separately.
   *
   * Defaults to this host's runtime memory profile (1 GiB on engines that
   * reserve address space lazily, 256 MiB on WebKit, which charges declared
   * ceilings against a reservation pool). A request above the profile's
   * budget is clamped to it and reported through `onHostDiagnostic`, because
   * silently handing a guest less address space than a demo asked for would
   * hide the real platform boundary.
   */
  maxMemoryPages?: number;
  /**
   * Override the detected runtime memory profile by id ("desktop" or
   * "constrained"). Intended for tests and deliberate product decisions; the
   * chosen id is reported through `onHostDiagnostic` when it is not the
   * default desktop budget.
   */
  memoryProfile?: string;
  kernelMaxPages?: number;
  rootfsMetadataBytes?: number;
  maxVfsFileReadBytes?: number;
  /**
   * Allocation-admission budget sampled from simultaneously live process
   * address spaces before each new allocation.
   *
   * A running guest can grow its own memory without a JavaScript callback, so
   * aggregate growth may cross this value until the next allocation observes
   * it. `maxMemoryPages` remains the hard per-process growth cap.
   *
   * Retired generations are never reused and pass through a separate short,
   * admission-threshold window before new churn proceeds.
   */
  maxProcessMemoryBytes?: number;
  /**
   * How fork copies a parent's address space (default `"sparse"`).
   * `"sparse"` skips pages that are all zero in the parent, so a large,
   * mostly empty child commits much less memory; fork is somewhat slower.
   * `"dense"` writes every byte: faster fork, more committed memory. Both
   * give the child identical bytes. See `ForkAddressSpaceCopy`.
   */
  forkCopy?: ForkAddressSpaceCopy;
  /**
   * Run eligible syscalls in each process and pthread Worker's own kernel
   * instance (docs/in-thread-kernel.md). Default true; false sends every
   * syscall through the kernel Worker.
   */
  directSyscalls?: boolean;
  /** Host default pthread slots when a wasm binary declares -1 (default: 16). */
  defaultThreadSlots?: number;
  /** Additional VFS mount points */
  extraMounts?: Array<{ mountPoint: string; backend: { open: Function } }>;
  /** Environment variables for spawned processes */
  env?: string[];
  /** Called when a process writes to stdout */
  onStdout?: (data: Uint8Array) => void;
  /** Called when a process writes to stderr */
  onStderr?: (data: Uint8Array) => void;
  /** PID-attributed stdout for protected runners and process-aware consumers. */
  onProcessStdout?: (pid: number, data: Uint8Array) => void;
  /** PID-attributed stderr for protected runners and process-aware consumers. */
  onProcessStderr?: (pid: number, data: Uint8Array) => void;
  /** Called for host-runtime diagnostics that are not guest stderr. */
  onHostDiagnostic?: (diagnostic: HostDiagnostic) => void;
  /**
   * The kgpu device's state after a reset (Rust GPU slice 6 ruling H9):
   * `restarting` with the delay the kernel chose, `down` when the kernel's
   * restart limit keeps it down until `restartGpu()`, and `up` once a
   * restarted GPU worker serves. The kernel decides; this only reports.
   * Mirrors `NodeKernelHostOptions.onGpuDeviceState`.
   */
  onGpuDeviceState?: (state: GpuDeviceState) => void;
  /** Called when a process requests a TCP listener (for service worker bridging) */
  onListenTcp?: (pid: number, fd: number, port: number) => void;
  /** Called when the service-worker HTTP bridge gains or completes preview requests. */
  onHttpBridgePendingRequests?: (count: number) => void;
  /** Called as lazy VFS files or archives are fetched on demand. */
  onLazyDownload?: (event: LazyDownloadEvent) => void;
  /** Called when a process is spawned, execs a new program, or exits.
   *  Used by Inspector-style UIs to refresh their process table without
   *  polling. Source feeds:
   *    - main-thread BrowserKernel.spawn / .boot → "spawn"
   *    - worker-side fork / posix_spawn → "spawn" with `ppid` (via proc_event message)
   *    - worker-side execve → "exec"
   *    - worker-side exit → "exit" (via existing exit message)
   *  Main-thread root spawns do not carry `ppid`.
   */
  onProcessEvent?: (event: { kind: "spawn" | "exec" | "exit"; pid: number; ppid?: number; exitStatus?: number }) => void;
  /** Selected at normal init; install before boot/spawn. Scalar retirement
   * observation only, not native Worker closure or GC. */
  onProcessGenerationEvent?: (event: ProcessGenerationEvent) => void;
  /** Pre-compiled thread module for clone(). Avoids recompiling large wasm for each thread. */
  threadModule?: WebAssembly.Module;
  /** Debug: log every syscall to the kernel-worker console. Noisy. */
  enableSyscallLog?: boolean;
  /** Debug: only log syscalls for processes of the given pointer width
   *  (4=wasm32, 8=wasm64). Use 8 to focus on a single wasm64 process in a
   *  mixed-arch demo. */
  syscallLogPtrWidth?: 4 | 8;
  /** Forwarded to TlsNetworkBackendOptions.dnsAliases. */
  dnsAliases?: Record<string, string>;
  /** Browser pages that are not controlled by Kandelo's service worker can
   *  use this to route guest HTTP(S) and external lazy VFS downloads through
   *  a CORS-capable proxy. Same-origin lazy assets remain direct. */
  corsProxy?: BrowserCorsProxyConfig;
  /** Override the packaged PCM AudioWorklet asset URL. */
  audioWorkletUrl?: string | URL;
}

/** Options for {@link BrowserKernel.boot}. */
export interface BrowserKernelBootOptions {
  /** Opt-in fixed-size image-file overwrites in a named OPFS journal. */
  experimentalFixedPersistenceName?: string;
  /** Opt-in resizable image-file persistence in a named OPFS journal. */
  experimentalResizablePersistenceName?: string;
  persistentComputerName?: string;
  persistenceComputerLease?: BrowserPersistenceComputerLease;
  kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
  journalEnabled?: boolean;
  requireExistingRootfsPersistence?: boolean;
  /** Kernel wasm bytes; if omitted, fetched from the bundled URL. */
  kernelWasm?: ArrayBuffer;
  /**
   * Pre-built VFS image bytes from `KandeloImageFs.saveImage()`, OR
   * the literal `"default"` to fetch the canonical `host/wasm/rootfs.kandelo-disk`
   * shipped with the worker entry. The worker takes ownership; the main
   * thread no longer has FS access.
   */
  vfsImage: Uint8Array | "default";
  /** Base URL used to resolve relative lazy file/archive URLs in `vfsImage`. */
  lazyUrlBase?: string;
  lazyAssetDirectory?: string;
  /**
   * Exhaustive exact URL-to-byte transport for lazy entries in `vfsImage`.
   * When set, an unbound URL fails instead of using ambient browser fetch.
   */
  closedLazyAssets?: readonly ClosedLazyAsset[];
  /** Exact image/scratch mount contract for this boot. */
  rootfsMountSpec?: readonly MountSpec[];
  /** Argv for the first (and currently only "init") process. argv[0] should
   *  be a path inside the VFS image. */
  argv: string[];
  /** Override the kernel's default environment for the first process. */
  env?: string[];
  /** Working directory for the first process. */
  cwd?: string;
  /** Initial real/effective user ID for the first process. */
  uid?: number;
  /** Initial real/effective group ID for the first process. */
  gid?: number;
  /** Allocate a PTY for the first process. */
  pty?: boolean;
  /** Initial stdin bytes (with implicit EOF). */
  stdin?: Uint8Array;
}

export type BrowserKernelOwnedImageBootOptions = Omit<
  BrowserKernelBootOptions,
  "vfsImage"
> & {
  /**
   * One whole ordinary ArrayBuffer whose ownership is transferred to the
   * kernel worker. The caller must finish hashing or otherwise inspecting the
   * bytes before this call because the buffer is detached during boot.
   */
  vfsImage: ArrayBuffer;
};

export interface BrowserKernelOwnedImageInitOptions {
  /** Opt-in fixed-size image-file overwrites in a named OPFS journal. */
  experimentalFixedPersistenceName?: string;
  experimentalResizablePersistenceName?: string;
  persistentComputerName?: string;
  persistenceComputerLease?: BrowserPersistenceComputerLease;
  kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
  journalEnabled?: boolean;
  requireExistingRootfsPersistence?: boolean;
  kernelWasm?: ArrayBuffer;
  /**
   * One whole ordinary ArrayBuffer whose ownership is transferred to the
   * kernel worker and detached from the caller.
   */
  vfsImage: ArrayBuffer;
  lazyUrlBase?: string;
  lazyAssetDirectory?: string;
  closedLazyAssets?: readonly ClosedLazyAsset[];
  /** Exact image/scratch mount contract for this boot. */
  rootfsMountSpec?: readonly MountSpec[];
}

export interface BrowserKernelOpfsImageInitOptions extends Omit<
  BrowserKernelOwnedImageInitOptions,
  "vfsImage"
> {
  vfsImageFile: FileSystemFileHandle;
  /** Identity of an explicitly selected disposable KIFS v3 volume at vfsImageFile. */
  experimentalKifsV3Identity?: string;
  integrity?: OpfsImageIntegrity;
  persistentImageBinding?: PersistentImageReadBinding;
  lazyUrlMap?: Readonly<Record<string, string>>;
}

export interface BrowserKernelSavedDiskInitOptions extends Pick<
  BrowserKernelOwnedImageInitOptions,
  "persistentComputerName" | "persistenceComputerLease" | "kernelWasm" | "lazyUrlBase" | "lazyAssetDirectory"
  | "closedLazyAssets"
> {
  /** The name that the disk's files have in this browser's storage. */
  diskName: string;
  /**
   * Make the disk: its first volume file holds the bytes of the image with this
   * SHA-256, and nothing else exists. Without it, open the disk. One that no
   * install finished is refused with `UnfinishedDiskError`.
   */
  installImageSha256?: string;
}

/**
 * The two workers that every kernel starts with. They load their code when they
 * are made, so a page that makes them while it downloads an image does not wait
 * for that code afterwards. They hold no kernel until one takes them.
 */
export class PreparedKernelWorkers {
  private state: "waiting" | "taken" | "disposed" = "waiting";
  private failure: string | null = null;
  private readonly kernel = new Worker(kernelWorkerEntryUrl, { type: "module" });
  private readonly supervisor: Worker;
  private readonly supervisorPort: MessagePort;

  constructor() {
    try { this.supervisor = new Worker(workerEntryUrl, { type: "module" }); }
    catch (error) { this.kernel.terminate(); throw error; }
    const channel = new MessageChannel();
    this.supervisor.postMessage(
      { type: "kandelo_worker_supervisor", workerEntryUrl, port: channel.port2 }, [channel.port2]);
    this.supervisorPort = channel.port1;
    // Nobody else listens yet, and a worker reports a failed load only once.
    for (const worker of [this.kernel, this.supervisor]) {
      worker.onerror = event => { this.failure ??= event.message || "its code did not load"; };
    }
  }

  /** Hand the workers to the one kernel that uses them. */
  take(): { kernel: Worker; supervisor: Worker; supervisorPort: MessagePort } {
    if (this.state !== "waiting") throw new Error("These kernel workers were already used");
    if (this.failure !== null) {
      this.dispose();
      throw new Error(`Kernel worker error: ${this.failure}`);
    }
    this.state = "taken";
    this.kernel.onerror = null;
    this.supervisor.onerror = null;
    return { kernel: this.kernel, supervisor: this.supervisor, supervisorPort: this.supervisorPort };
  }

  /** Stop the workers, unless a kernel has them. */
  dispose(): void {
    if (this.state !== "waiting") return;
    this.state = "disposed";
    this.kernel.terminate();
    this.supervisor.terminate();
    this.supervisorPort.close();
  }
}

async function fetchDefaultBrowserKernelArtifact(
  kind: "kernelWasm",
): Promise<ArrayBuffer> {
  // WHY: explicit-byte consumers, including trust-boundary tests and embedded
  // hosts, must not require the demo build's default kernel/rootfs artifacts.
  // Keep their Vite URL imports behind the branch that actually requests a
  // default while preserving the normal product-build path.
  const { browserKernelDefaultArtifactUrls } = await import(
    "./browser-kernel-default-artifacts"
  );
  return fetch(browserKernelDefaultArtifactUrls[kind]).then((response) =>
    response.arrayBuffer()
  );
}

/**
 * Fetch the canonical rootfs image for `vfsImage: "default"`.
 *
 * Resolved through {@link browserDefaultRootfsVfsUrl} so the rootfs stays an
 * on-demand chunk: it is a supporting artifact (empty-filesystem `/etc`
 * seeding, the network demo's machine, explicit `"default"` callers), not
 * something every boot should transfer.
 */
async function fetchDefaultRootfsVfsImage(): Promise<ArrayBuffer> {
  const { browserDefaultRootfsVfsUrl } = await import(
    "./browser-kernel-default-artifacts"
  );
  const url = await browserDefaultRootfsVfsUrl();
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(
      `vfsImage:"default" could not fetch the canonical rootfs image ` +
        `(${response.status} ${response.statusText})`,
    );
  }
  return response.arrayBuffer();
}

/**
 * Decode a zstd-compressed VFS image (`rootfs.kandelo-disk`, `*.kandelo-disk`) into one
 * whole ordinary ArrayBuffer view; return any other image unchanged.
 *
 * The kernel's image reader takes decoded bytes — zstd is a host-side
 * transport codec — so the host decodes before the worker sees the image,
 * whichever entry point the caller used.
 */
function decodeVfsImage(image: Uint8Array): Uint8Array {
  const decoded = maybeDecompressImage(image);
  if (decoded === image) return image;
  if (
    decoded.buffer instanceof ArrayBuffer &&
    decoded.byteOffset === 0 &&
    decoded.byteLength === decoded.buffer.byteLength
  ) {
    return decoded;
  }
  const whole = new Uint8Array(new ArrayBuffer(decoded.byteLength));
  whole.set(decoded);
  return whole;
}

export class BrowserKernel {
  private kernelWorkerHandle!: Worker;
  /**
   * The Worker supervisor, the kernel Worker's sibling: it owns every
   * process and pthread Worker, so it sees one die even while the kernel
   * Worker is blocked on the kernel lock (host/src/worker-supervisor.ts).
   * It runs from the process Worker entry and lives exactly as long as the
   * kernel Worker.
   */
  private supervisorHandle: Worker | null = null;
  private supervisorPort: MessagePort | null = null;
  private workerStarted = false;
  /** Monotonic within this host instance; distinct from per-realm image IDs. */
  private processGenerationRealm = 0;
  private ownedJobLifetime = createOwnedJobLifetime(true);
  private shuttingDown = false;
  private workerStarting = false;
  private rejectedPersistentInitializationWorker: Worker | null = null;
  private persistentJournalQuiescenceUnproven = false;
  private persistenceShutdownFailure: string | null = null;
  private releasePersistentJournalLease: BrowserPersistenceJournalLease | null = null;
  private releasePersistentComputerLease: (() => Promise<void>) | null = null;
  private initialized = false;
  private linuxService?: Promise<LinuxService>;
  private rootfsFormatVersion: number | undefined;
  private rootfsJournalEnabled = false;
  private maxPages: number;
  private readonly memoryProfile: RuntimeMemoryProfile;
  /** Set when a caller asked for more per-process pages than the budget allows. */
  private clampedProcessMaxPagesFrom: number | undefined;
  private options: Required<
    Pick<BrowserKernelOptions, "maxWorkers" | "env">
  > &
    BrowserKernelOptions;
  private exitResolvers = new Map<number, {
    resolve: (status: number) => void;
    reject: (error: Error) => void;
  }>();
  private kernelFatalError: Error | null = null;
  private unclaimedExitStatuses = new Map<number, { status: number; sequence: number }>();
  private exitSequence = 0;
  private pendingRequests = new Map<number, { resolve: (val: any) => void; reject: (err: Error) => void }>();
  private nextRequestId = 1;
  /**
   * Kandelo exchange: offer files to the guest and receive what it
   * publishes. The same interface on Node.js and in the browser.
   */
  readonly exchange: ExchangeController = new ExchangeController({
    request: (request) => {
      const requestId = this.nextRequestId++;
      return this.request(requestId, { type: "exchange_request", requestId, request });
    },
    sendRange: (message, transfer) => this.sendToKernel(message, transfer),
  });
  private ptyOutputCallbacks = new Map<number, (data: Uint8Array) => void>();
  /**
   * Mirror of the kernel-worker's FramebufferRegistry, populated by
   * forwarded fb_bind / fb_unbind messages. The renderer
   * (host/src/framebuffer/canvas-renderer.ts) reads from here.
   */
  readonly framebuffers = new FramebufferRegistry();
  private fbBindingGenerationByPid = new Map<number, number>();
  /**
   * Highest framebuffer execution generation observed for each PID.
   * `released` is a short-lived tombstone that rejects a same-generation bind
   * until the ACK-ordered fb_forget_generation marker arrives.
   */
  private fbGenerationByPid = new Map<
    number,
    { generation: number; released: boolean }
  >();
  /** PTY output that arrived before the main thread registered a callback —
   * happens when `boot()` is awaited (process is running) before
   * PtyTerminal calls onPtyOutput. Drained when a callback registers. */
  private pendingPtyOutput = new Map<number, Uint8Array[]>();
  private pendingPtyOutputBytes = 0;
  private pendingPtyOutputChunks = 0;
  private pendingPtyOutputFailure: Error | undefined;
  private lazyDownloadListeners = new Set<(event: LazyDownloadEvent) => void>();
  private destroyProgress = createDestroyProgressFanout();
  private rootfsExportProgress = new Map<number, (progress: StagedRootfsImageProgress) => void>();
  private vfsChangeListeners = new Map<string, Set<(event: VfsChangeEvent) => void>>();
  private pcmPort: MessagePort | null = null;
  private pcmDriver: BrowserPcmDriver | null = null;
  private audioActivity = false;
  private audioClosing = false;
  private audioMuted = false;
  private audioActivityListeners = new Set<(active: boolean) => void>();

  constructor(options: BrowserKernelOptions = {}) {
    if (options.displayPort !== undefined && typeof MessagePort === "function"
        && !(options.displayPort instanceof MessagePort)) {
      throw new Error("displayPort must be a MessagePort");
    }
    // Resolve the reservation budget before anything sizes an address space.
    // On WebKit a declared ceiling is charged whether or not it is used, so
    // this is a real allocation decision, not presentation.
    const profile = detectRuntimeMemoryProfile(
      typeof navigator === "undefined"
        ? {}
        : {
          userAgent: navigator.userAgent,
          maxTouchPoints: navigator.maxTouchPoints,
        },
      options.memoryProfile,
    );
    this.memoryProfile = options.kernelMaxPages === undefined ? profile : {
      ...profile,
      kernelMaxPages: selectKernelMaxPages(options.kernelMaxPages, profile.kernelMaxPages),
    };
    const clampedPages = clampProcessMaxPages(
      options.maxMemoryPages,
      this.memoryProfile,
    );
    this.maxPages = clampedPages.pages;
    this.clampedProcessMaxPagesFrom = clampedPages.clampedFrom;
    const corsProxy = validateBrowserCorsProxyConfig(options.corsProxy);
    this.options = {
      maxWorkers: DEFAULT_MAX_WORKERS,
      env: [
        "HOME=/root",
        "TMPDIR=/tmp",
        "TERM=xterm-256color",
        "LANG=en_US.UTF-8",
        "USER=root",
        "LOGNAME=root",
        "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
        "SSL_CERT_DIR=/etc/ssl/certs",
      ],
      ...options,
      corsProxy,
    };

    // The kernel worker owns the machine's filesystem, POSIX shared memory
    // included (the in-kernel tmpfs serves `/dev/shm`). The main thread holds
    // no filesystem buffer at all, so nothing accumulates on it across image
    // switches.
  }

  /**
   * Surface a non-default memory budget, and any address space a caller asked
   * for but did not get.
   *
   * A clamp is a real capability reduction — a guest that would have been able
   * to grow to 1 GiB now cannot — so it must be visible rather than silently
   * applied. The default desktop budget changes nothing and stays quiet.
   */
  private reportMemoryProfile(): void {
    const notes: string[] = [];
    if (this.memoryProfile.id !== DESKTOP_MEMORY_PROFILE.id) {
      notes.push(
        `memory profile "${this.memoryProfile.id}": ` +
          `${this.memoryProfile.processMaxPages} pages per process, ` +
          `${this.memoryProfile.kernelMaxPages} kernel pages (kernel heap and filesystem)`,
      );
    }
    if (this.clampedProcessMaxPagesFrom !== undefined) {
      notes.push(
        `requested ${this.clampedProcessMaxPagesFrom} pages per process, ` +
          `capped at ${this.maxPages} by this host's memory budget`,
      );
    }
    if (notes.length === 0) return;
    const diagnostic: HostDiagnostic = {
      pid: 0,
      source: "kernel host",
      message: `[BrowserKernel] ${notes.join("; ")}`,
    };
    try {
      this.options.onHostDiagnostic?.(diagnostic);
    } catch (callbackError) {
      console.error("[BrowserKernel] onHostDiagnostic callback failed:", callbackError);
    }
  }

  /**
   * Boot the kernel from a pre-built VFS image and spawn the first process.
   * The worker takes ownership of the FS; the main thread no longer has FS
   * access. Returns the first process's exit code.
   *
   * Demos build the VFS image with `KandeloImageFs` (the Rust image writer)
   * and the helpers in `images/vfs/lib/image-helpers`, call `saveImage()` for
   * bytes, then pass them here; `apps/browser-demos/lib/kernel-owned-boot.ts`
   * does this in a disposable worker.
   */
  async boot(options: BrowserKernelBootOptions): Promise<{ pid: number; exit: Promise<number> }> {
    await this.initFromImage(options);

    // The Rust ProcessTable allocates the first PID; the worker transports it
    // in the response and does not maintain an allocation authority of its own.
    return this.spawnFirstProcess(options);
  }

  /**
   * Ownership-taking peer of {@link boot}. This avoids structured-cloning a
   * large VFS image when the caller will never reuse its bytes.
   */
  async bootFromOwnedImage(
    options: BrowserKernelOwnedImageBootOptions,
  ): Promise<{ pid: number; exit: Promise<number> }> {
    await this.initFromOwnedImage(options);
    return this.spawnFirstProcess(options);
  }

  /**
   * Load a pre-built VFS image into the kernel worker WITHOUT spawning a
   * first process. The kernel parses the image and owns the filesystem; the
   * main thread keeps no filesystem state, so the whole VFS is reclaimed when
   * the kernel worker is terminated (no dependence on main-thread GC — the
   * fix for the Safari image-switch OOM). Spawn processes afterward with
   * {@link spawnFromVfs}, or call {@link boot} to load + spawn a first process
   * in one step.
   */
  async initFromImage(options: {
    experimentalFixedPersistenceName?: string;
    experimentalResizablePersistenceName?: string;
    persistentComputerName?: string;
    persistenceComputerLease?: BrowserPersistenceComputerLease;
    kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
    journalEnabled?: boolean;
    requireExistingRootfsPersistence?: boolean;
    kernelWasm?: ArrayBuffer;
    vfsImage: Uint8Array | "default";
    lazyUrlBase?: string;
    /** See `lazyUrlMap` on the init message: the image is never rewritten. */
    lazyUrlMap?: Readonly<Record<string, string>>;
    /** See `lazyAssetDirectory` on the init message. */
    lazyAssetDirectory?: string;
    closedLazyAssets?: readonly ClosedLazyAsset[];
    rootfsMountSpec?: readonly MountSpec[];
  }): Promise<void> {
    const [wasmBytes, vfsImage] = await Promise.all([
      options.kernelWasm
        ? Promise.resolve(options.kernelWasm)
        : fetchDefaultBrowserKernelArtifact("kernelWasm"),
      options.vfsImage === "default"
        ? fetchDefaultRootfsVfsImage().then((b) => decodeVfsImage(new Uint8Array(b)))
        : Promise.resolve(decodeVfsImage(options.vfsImage)),
    ]);

    await this.bootWorker({
      kernelWasmBytes: wasmBytes,
      vfsImage,
      lazyUrlBase: options.lazyUrlBase ?? import.meta.env.BASE_URL,
      lazyUrlMap: options.lazyUrlMap,
      lazyAssetDirectory: options.lazyAssetDirectory,
      closedLazyAssets: options.closedLazyAssets,
      rootfsMountSpec: options.rootfsMountSpec,
      experimentalFixedPersistenceName: options.experimentalFixedPersistenceName,
      experimentalResizablePersistenceName: options.experimentalResizablePersistenceName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
      kifsUpgradeProfile: options.kifsUpgradeProfile,
      journalEnabled: options.journalEnabled,
      requireExistingRootfsPersistence: options.requireExistingRootfsPersistence,
      takeVfsImageOwnership: false,
    });
  }

  /**
   * Load an image by transferring its one whole ordinary ArrayBuffer to the
   * VFS-owning worker. Unlike {@link initFromImage}, this deliberately
   * detaches the caller's buffer. Keeping the two entry points explicit
   * preserves restart-friendly copy semantics for existing callers while
   * allowing reboot pipelines to avoid an aggregate-sized structured clone.
   */
  async initFromOwnedImage(
    options: BrowserKernelOwnedImageInitOptions,
  ): Promise<void> {
    if (!(options.vfsImage instanceof ArrayBuffer)) {
      throw new Error(
        "owned VFS image must be one whole ordinary ArrayBuffer",
      );
    }
    const wasmBytes = options.kernelWasm
      ? options.kernelWasm
      : await fetchDefaultBrowserKernelArtifact("kernelWasm");
    await this.bootWorker({
      kernelWasmBytes: wasmBytes,
      // A compressed image decodes into a fresh whole buffer this kernel owns,
      // so the ownership contract holds either way.
      vfsImage: decodeVfsImage(new Uint8Array(options.vfsImage)),
      lazyUrlBase: options.lazyUrlBase ?? import.meta.env.BASE_URL,
      lazyAssetDirectory: options.lazyAssetDirectory,
      closedLazyAssets: options.closedLazyAssets,
      rootfsMountSpec: options.rootfsMountSpec,
      experimentalFixedPersistenceName: options.experimentalFixedPersistenceName,
      experimentalResizablePersistenceName: options.experimentalResizablePersistenceName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
      kifsUpgradeProfile: options.kifsUpgradeProfile,
      journalEnabled: options.journalEnabled,
      requireExistingRootfsPersistence: options.requireExistingRootfsPersistence,
      takeVfsImageOwnership: true,
    });
  }

  async initFromOpfsImage(options: BrowserKernelOpfsImageInitOptions): Promise<void> {
    const persistentImageBinding = options.persistentImageBinding === undefined
      ? undefined : snapshotPersistentImageReadBinding(options.persistentImageBinding);
    if (persistentImageBinding !== undefined && options.integrity !== undefined) {
      throw new Error("persistent image binding cannot be combined with whole-image integrity metadata");
    }
    const wasmBytes = options.kernelWasm
      ? options.kernelWasm
      : await fetchDefaultBrowserKernelArtifact("kernelWasm");
    await this.bootWorker({
      kernelWasmBytes: wasmBytes,
      vfsImage: new Uint8Array(),
      opfsImage: await referenceOpfsFile(options.vfsImageFile),
      experimentalKifsV3Identity: options.experimentalKifsV3Identity,
      opfsImageIntegrity: options.integrity,
      rootfsPersistentImageBinding: persistentImageBinding,
      lazyUrlBase: options.lazyUrlBase ?? import.meta.env.BASE_URL,
      lazyUrlMap: options.lazyUrlMap,
      lazyAssetDirectory: options.lazyAssetDirectory,
      closedLazyAssets: options.closedLazyAssets,
      rootfsMountSpec: options.rootfsMountSpec,
      experimentalFixedPersistenceName: options.experimentalFixedPersistenceName,
      experimentalResizablePersistenceName: options.experimentalResizablePersistenceName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
      kifsUpgradeProfile: options.kifsUpgradeProfile,
      journalEnabled: options.journalEnabled,
      requireExistingRootfsPersistence: options.requireExistingRootfsPersistence,
      takeVfsImageOwnership: false,
    });
  }

  /**
   * Boot a saved computer from its own disk, a KIFS v3 volume. With
   * `installImageSha256`, the disk is still a downloaded image, and this makes
   * it the computer's own.
   */
  async initFromSavedDisk(options: BrowserKernelSavedDiskInitOptions): Promise<void> {
    const { installImageSha256 } = options;
    if (installImageSha256 !== undefined && !/^[0-9a-f]{64}$/.test(installImageSha256)) {
      throw new Error("Invalid SHA-256 of the saved computer's image");
    }
    await this.bootWorker({
      kernelWasmBytes: options.kernelWasm ?? await fetchDefaultBrowserKernelArtifact("kernelWasm"),
      vfsImage: new Uint8Array(),
      savedDisk: { installImageSha256 },
      lazyUrlBase: options.lazyUrlBase ?? import.meta.env.BASE_URL,
      lazyAssetDirectory: options.lazyAssetDirectory,
      closedLazyAssets: options.closedLazyAssets,
      experimentalResizablePersistenceName: options.diskName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
      requireExistingRootfsPersistence: installImageSha256 === undefined,
      takeVfsImageOwnership: false,
    });
  }

  /**
   * Set the limits that the machine's image asks for, before its first process.
   * `initFromSavedDisk` starts without them: they are on the disk.
   */
  async setProcessLimits(requested: Pick<BrowserKernelOptions, "maxWorkers" | "maxMemoryPages">): Promise<void> {
    const clamped = clampProcessMaxPages(requested.maxMemoryPages, this.memoryProfile);
    this.maxPages = clamped.pages;
    this.clampedProcessMaxPagesFrom = clamped.clampedFrom;
    this.options.maxWorkers = requested.maxWorkers ?? DEFAULT_MAX_WORKERS;
    if (clamped.clampedFrom !== undefined) this.reportMemoryProfile();
    const requestId = this.nextRequestId++;
    await this.request(requestId, { type: "set_process_limits", requestId, limits: this.processLimits() });
  }

  private processLimits(): ProcessLimits {
    return {
      maxWorkers: this.options.maxWorkers,
      maxMemoryPages: this.maxPages,
      maxProcessMemoryBytes: this.options.maxProcessMemoryBytes
        ?? this.options.maxWorkers * this.maxPages * WASM_PAGE_SIZE,
    };
  }

  /**
   * Internal: set up the kernel worker, attach handlers, send the init
   * message (with the demo's `vfsImage`), and await ready.
   */
  private async bootWorker(opts: {
    experimentalFixedPersistenceName?: string;
    experimentalResizablePersistenceName?: string;
    persistentComputerName?: string;
    persistenceComputerLease?: BrowserPersistenceComputerLease;
    kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
    journalEnabled?: boolean;
    requireExistingRootfsPersistence?: boolean;
    kernelWasmBytes: ArrayBuffer;
    vfsImage: Uint8Array;
    opfsImage?: OpfsFileReference;
    experimentalKifsV3Identity?: string;
    opfsImageIntegrity?: OpfsImageIntegrity;
    savedDisk?: SavedDiskSource;
    rootfsPersistentImageBinding?: PersistentImageReadBinding;
    lazyUrlBase?: string;
    lazyUrlMap?: Readonly<Record<string, string>>;
    lazyAssetDirectory?: string;
    closedLazyAssets?: readonly ClosedLazyAsset[];
    rootfsMountSpec?: readonly MountSpec[];
    takeVfsImageOwnership: boolean;
  }): Promise<void> {
    if (this.workerStarted || this.workerStarting || this.persistentJournalQuiescenceUnproven) {
      throw new Error("browser kernel worker is already running");
    }
    if (
      opts.takeVfsImageOwnership &&
      (
        !(opts.vfsImage.buffer instanceof ArrayBuffer) ||
        opts.vfsImage.byteOffset !== 0 ||
        opts.vfsImage.byteLength !== opts.vfsImage.buffer.byteLength
      )
    ) {
      throw new Error(
        "owned VFS image must be one whole ordinary ArrayBuffer",
      );
    }
    if (opts.lazyAssetDirectory !== undefined) {
      // Reject a malformed directory here, as NodeKernelHost does, rather
      // than on the first lazy read inside the worker.
      resolveImageOwnedLazyAsset(opts.lazyAssetDirectory, "kandelo-lazy:programs/probe");
    }
    this.kernelFatalError = null;
    this.shuttingDown = false;
    const closedLazyAssets = opts.closedLazyAssets === undefined
      ? undefined
      : snapshotClosedLazyAssets(opts.closedLazyAssets);
    // Create the kernel worker
    if (this.processGenerationRealm === Number.MAX_SAFE_INTEGER) {
      throw new RangeError("process observation realm space exhausted");
    }
    const observationRealm = ++this.processGenerationRealm;
    if (opts.experimentalFixedPersistenceName !== undefined &&
      opts.experimentalResizablePersistenceName !== undefined) {
      throw new Error("browser rootfs persistence modes are mutually exclusive");
    }
    const journalName = opts.experimentalFixedPersistenceName ?? opts.experimentalResizablePersistenceName;
    let releaseJournalLease: BrowserPersistenceJournalLease | null = null;
    let releaseComputerLease: (() => Promise<void>) | null = null;
    this.workerStarting = true;
    try {
      if (journalName === undefined && (opts.persistentComputerName !== undefined || opts.persistenceComputerLease !== undefined)) {
        throw new Error("persistent computer lease requires a journal");
      }
      if (journalName !== undefined && opts.persistentComputerName === undefined && opts.persistenceComputerLease === undefined) {
        throw new Error("browser rootfs persistence requires a computer name or lease");
      }
      if (opts.persistenceComputerLease !== undefined) {
        if (opts.persistentComputerName !== undefined && opts.persistentComputerName !== opts.persistenceComputerLease.computerName) {
          throw new Error("persistent computer lease names do not match");
        }
        const releaseClaim = claimBrowserPersistenceComputerLease(opts.persistenceComputerLease);
        releaseComputerLease = async () => { releaseClaim(); };
      } else if (opts.persistentComputerName !== undefined) {
        releaseComputerLease = await acquireBrowserPersistenceComputerLease(opts.persistentComputerName);
      }
      releaseJournalLease = journalName === undefined
        ? null
        : await acquireBrowserPersistenceJournalLease(journalName);
      const workers = (this.options.preparedWorkers ?? new PreparedKernelWorkers()).take();
      this.options.preparedWorkers = undefined;
      this.kernelWorkerHandle = workers.kernel;
      this.supervisorHandle = workers.supervisor;
      this.supervisorPort = workers.supervisorPort;
    } catch (error) {
      this.workerStarting = false;
      try {
        await releaseJournalLease?.();
      } finally {
        await releaseComputerLease?.();
      }
      throw error;
    }
    this.workerStarting = false;
    this.releasePersistentJournalLease = releaseJournalLease;
    this.releasePersistentComputerLease = releaseComputerLease;
    this.persistenceShutdownFailure = null;
    this.workerStarted = true;
    this.ownedJobLifetime = createOwnedJobLifetime();
    const jobLifetime = this.ownedJobLifetime;
    this.persistentJournalQuiescenceUnproven = journalName !== undefined;
    this.rejectedPersistentInitializationWorker = null;
    const worker = this.kernelWorkerHandle;

    worker.onmessage = (e: MessageEvent) => {
      if (!this.workerStarted || this.kernelWorkerHandle !== worker) return;
      this.handleWorkerMessage(e.data as KernelToMainMessage, observationRealm);
    };
    const supervisor = this.supervisorHandle;
    if (supervisor !== null) {
      // The supervisor fails with the machine: without it no process Worker
      // can start or be watched.
      supervisor.onerror = (e: ErrorEvent) => {
        if (!this.workerStarted || this.supervisorHandle !== supervisor) return;
        const err = new Error(`Worker supervisor error: ${e.message}`);
        this.failKernelHost(err);
        this.terminateKernelRealms();
        jobLifetime.close();
        console.error(`[BrowserKernel] ${err.message}`);
      };
    }
    worker.onerror = (e: ErrorEvent) => {
      if (!this.workerStarted || this.kernelWorkerHandle !== worker) return;
      const err = new Error(`Kernel worker error: ${e.message}`);
      this.failKernelHost(err);
      this.terminateKernelRealms();
      jobLifetime.close();
      this.options.onHttpBridgePendingRequests?.(0);
      const diagnostic: HostDiagnostic = {
        pid: 0,
        source: "kernel worker",
        message: `[BrowserKernel] kernel worker error: ${e.message}`,
      };
      // A worker-level error cannot send a typed message itself. Preserve the
      // same callback contract and a visible default without treating the
      // failure as guest stderr.
      console.error(diagnostic.message);
      try {
        this.options.onHostDiagnostic?.(diagnostic);
      } catch (callbackError) {
        console.error("[BrowserKernel] onHostDiagnostic callback failed:", callbackError);
      }
    };

    try {
      this.reportMemoryProfile();
      await new Promise<void>((resolve, reject) => {
        let settled = false;
        const cleanup = () => {
          worker.removeEventListener("message", readyHandler);
          worker.removeEventListener("error", errorHandler);
          worker.removeEventListener("messageerror", messageErrorHandler);
        };
        const settleResolve = () => {
          if (settled) return;
          settled = true;
          cleanup();
          resolve();
        };
        const settleReject = (err: Error) => {
          if (settled) return;
          settled = true;
          cleanup();
          reject(err);
        };
        const readyHandler = (e: MessageEvent) => {
          if (settled) return;
          if (!this.workerStarted || this.kernelWorkerHandle !== worker) {
            settleReject(new Error("Kernel initialization lost its worker"));
            return;
          }
          if (e.data?.type === "ready") {
            this.rootfsFormatVersion = (e.data as ReadyMessage).rootfsFormatVersion;
            this.rootfsJournalEnabled = (e.data as ReadyMessage).rootfsJournalEnabled === true;
            settleResolve();
          } else if (e.data?.type === "init_error") {
            if (this.releasePersistentJournalLease !== null) {
              this.rejectedPersistentInitializationWorker = worker;
            }
            settleReject(e.data.recovery === "no-valid-overlay-generation"
              ? new NoValidOverlayGenerationError()
              : e.data.recovery === "unfinished-disk" ? new UnfinishedDiskError()
              : new Error(`Kernel worker init failed: ${e.data.error}`));
          } else if (e.data?.type === "kernel_fatal") {
            settleReject(new Error(`Kernel worker failed: ${e.data.error}`));
          }
        };
        const errorHandler = (e: ErrorEvent) => {
          settleReject(new Error(`Kernel worker error during init: ${e.message}`));
        };
        const messageErrorHandler = () => {
          settleReject(new Error("Kernel worker failed to deserialize an init message"));
        };
        worker.addEventListener("message", readyHandler);
        worker.addEventListener("error", errorHandler);
        worker.addEventListener("messageerror", messageErrorHandler);

        // Slice so the caller's ArrayBuffer isn't detached (allows restart)
        const transferBuf = opts.kernelWasmBytes.slice(0);
        const initMsg: MainToKernelMessage = {
          type: "init",
          observeProcessGenerations: typeof this.options.onProcessGenerationEvent === "function",
          remoteNetwork: this.options.remoteNetwork,
          kernelWasmBytes: transferBuf,
          vfsImage: opts.vfsImage,
          opfsImage: opts.opfsImage,
          experimentalKifsV3Identity: opts.experimentalKifsV3Identity,
          opfsImageIntegrity: opts.opfsImageIntegrity,
          savedDisk: opts.savedDisk,
          rootfsPersistentImageBinding: opts.rootfsPersistentImageBinding,
          lazyUrlBase: opts.lazyUrlBase,
          lazyUrlMap: opts.lazyUrlMap === undefined
            ? undefined
            : { ...opts.lazyUrlMap },
          lazyAssetDirectory: opts.lazyAssetDirectory,
          closedLazyAssets,
          rootfsMountSpec: opts.rootfsMountSpec === undefined
            ? undefined
            : opts.rootfsMountSpec.map((mount) => ({ ...mount })),
          experimentalFixedPersistenceName: opts.experimentalFixedPersistenceName,
          experimentalResizablePersistenceName: opts.experimentalResizablePersistenceName,
          kifsUpgradeProfile: opts.kifsUpgradeProfile,
          journalEnabled: opts.journalEnabled,
          requireExistingRootfsPersistence: opts.requireExistingRootfsPersistence,
          supervisorPort: this.supervisorPort!,
          config: {
            memoryGroups: {
              totalBytes: this.options.memoryGroups?.totalBytes ?? this.memoryProfile.memoryGroupTotalBytes,
              maximumGroups: this.options.memoryGroups?.maximumGroups ?? this.memoryProfile.memoryGroupMaximumGroups,
            },
            gpuExecutorUrl: this.options.gpuExecutorUrl,
            ...(this.options.gpuTestHooks === undefined ? {} : { gpuTestHooks: { ...this.options.gpuTestHooks } }),
            ...(this.options.displayPort === undefined ? {} : { displayPort: this.options.displayPort }),
            ...this.processLimits(),
            kernelMaxPages: this.memoryProfile.kernelMaxPages,
            rootfsMetadataBytes: selectRootfsMetadataBytes(this.options.rootfsMetadataBytes, this.memoryProfile.kernelMaxPages),
            maxVfsFileReadBytes: selectVfsFileReadBytes(this.options.maxVfsFileReadBytes, this.memoryProfile.kernelMaxPages),
            exchangeByteLimit: exchangeByteLimit(this.memoryProfile.kernelMaxPages),
            exchangeActivation: this.options.exchange?.activation ?? "on-demand",
            memoryProfileId: this.memoryProfile.id,
            forkCopy: this.options.forkCopy,
            ...(this.options.directSyscalls === undefined ? {} : { directSyscalls: this.options.directSyscalls }),
            defaultThreadSlots: this.options.defaultThreadSlots,
            env: this.options.env,
            enableSyscallLog: this.options.enableSyscallLog,
            syscallLogPtrWidth: this.options.syscallLogPtrWidth,
            dnsAliases: this.options.dnsAliases,
            corsProxy: this.options.corsProxy,
          },
        };
        const transfer: Transferable[] = [transferBuf, this.supervisorPort!];
        this.supervisorPort = null;
        if (opts.takeVfsImageOwnership) {
          // WHY: this API is used at durable reboot boundaries where the main
          // thread has already hashed the image and will not reuse it. Transfer
          // prevents a second 512 MiB structured-clone allocation while the
          // worker hands the image to its kernel.
          transfer.push(opts.vfsImage.buffer as ArrayBuffer);
        }
        for (const asset of closedLazyAssets ?? []) {
          // snapshotClosedLazyAssets always allocates one ordinary ArrayBuffer
          // per binding, so transferring it cannot detach caller-owned bytes.
          transfer.push(asset.bytes.buffer as ArrayBuffer);
        }
        if (this.options.remoteNetwork?.role === "joiner") {
          transfer.push(this.options.remoteNetwork.peer.port as MessagePort);
        }
        if (this.options.displayPort !== undefined) transfer.push(this.options.displayPort);
        worker.postMessage(initMsg, transfer);
      });
      this.initialized = true;
      const linux = this.options.linux;
      if (linux && (typeof linux !== "object" || !linux.requireGuestPackage ||
        Boolean(await this.statVfsPath("/usr/bin/linux-run")))) {
        const settings = linux === true ? {} : linux;
        if (settings.engine) {
          this.linuxService = startLinuxService(settings, browserLinuxEngine(settings.webSdkUrl),
            (address, port, accept) => this.serveHostTcp(address, port, accept));
        } else {
          const worker = new Worker(linuxWorkerUrl, { type: "module" });
          this.linuxService = startLinuxWorkerService({
            initialize: (data, ports) => worker.postMessage(data, ports),
            onFailure: fail => {
              worker.onerror = event => fail(new Error(event.message));
              worker.onmessageerror = () => fail(new Error("The Linux worker sent an unreadable message"));
            },
            terminate: () => worker.terminate(),
          }, settings, (address, port, socket) => this.registerHostTcpService(address, port, socket), {
            corsProxy: this.options.corsProxy,
            dnsAliases: this.options.dnsAliases,
          });
        }
        await this.linuxService;
      }
    } catch (error) {
      // WHY: an init_error leaves no usable kernel, but the browser worker
      // remains alive unless the host explicitly releases it. Mirror Node:
      // failed initialization owns and tears down its half-created worker.
      await this.destroy();
      throw error;
    }
  }

  /**
   * Internal: send a spawn message for the first user process. The
   * Rust kernel allocates the pid; the worker returns it in the response.
   * The exit promise is wired up after the pid is known.
   */
  private async spawnFirstProcess(
    options: BrowserKernelBootOptions | BrowserKernelOwnedImageBootOptions,
  ): Promise<{ pid: number; exit: Promise<number> }> {
    const requestId = this.nextRequestId++;
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const stdin = options.stdin ?? (!options.pty ? new Uint8Array() : undefined);

    const pid = await this.request(requestId, {
      type: "spawn",
      requestId,
      // No pid — the Rust kernel allocates it and the worker returns it.
      programPath: options.argv[0],
      argv: options.argv,
      env: this.mergeEnv(options.env ?? this.options.env),
      cwd: options.cwd,
      uid: options.uid,
      gid: options.gid,
      pty: options.pty,
      stdin,
      maxPages: this.maxPages,
    }) as number;

    const exit = this.claimExitStatus(pid, spawnStartedBeforeExitSequence);

    this.options.onProcessEvent?.({ kind: "spawn", pid });
    return { pid, exit };
  }

  /**
   * Send the HTTP bridge host port to the kernel worker for connection pump handling.
   * Call after init() but before spawning processes that listen on ports.
   * The port should come from HttpBridgeHost.detachHostPort().
   * @param httpPort The specific TCP port to route HTTP bridge requests to (e.g. 8080 for nginx).
   */
  sendBridgePort(hostPort: MessagePort, httpPort?: number): void {
    this.kernelWorkerHandle.postMessage(
      { type: "set_bridge_port", bridgePort: hostPort, httpPort },
      [hostPort],
    );
  }

  /**
   * Spawn a new process and return a promise that resolves with the exit code.
   *
   * `onStarted(pid)` fires once the kernel has registered the process and the
   * spawn request is acknowledged — but BEFORE awaiting the exit promise. Use
   * this to capture the pid for follow-up calls like `getForkCount(pid)` (the
   * spawn-regression-guardrail pattern; see
   * `apps/browser-demos/pages/benchmark/main.ts`).
   * Mirrors `NodeKernelHost.spawn`'s `onStarted` option.
   */
  async spawn(
    programBytes: ArrayBuffer,
    argv: string[],
    options?: {
      /** Start this root in a memory group; see `MemoryGroupLaunch`. */
      memoryGroup?: MemoryGroupLaunch;
      env?: string[];
      cwd?: string;
      stdin?: Uint8Array;
      pty?: boolean;
      uid?: number;
      gid?: number;
      onStarted?: (pid: number) => void | Promise<void>;
      ptyCols?: number;
      ptyRows?: number;
    },
  ): Promise<number> {
    const requestId = this.nextRequestId++;
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const stdin =
      options?.stdin ??
      (!options?.pty && !options?.onStarted ? new Uint8Array() : undefined);

    // Clone programBytes since it gets transferred (detached)
    const bytesToSend = programBytes.slice(0);

    const pid = await this.request(requestId, {
      type: "spawn",
      ...(options?.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
      requestId,
      programBytes: bytesToSend,
      argv,
      env: this.mergeEnv(options?.env ?? this.options.env),
      cwd: options?.cwd,
      uid: options?.uid,
      gid: options?.gid,
      pty: options?.pty,
      ptyCols: options?.ptyCols,
      ptyRows: options?.ptyRows,
      stdin,
      maxPages: this.maxPages,
    }, [bytesToSend]) as number;

    const exitPromise = this.claimExitStatus(pid, spawnStartedBeforeExitSequence);

    this.options.onProcessEvent?.({ kind: "spawn", pid });

    if (options?.onStarted) {
      await options.onStarted(pid);
    }

    return exitPromise;
  }

  /**
   * Spawn a process whose binary already lives in the kernel-owned VFS.
   * Returns the kernel-allocated pid + an exit promise.
   *
   * This does not transfer any `programBytes` across the worker boundary —
   * the kernel reads the binary out of its own filesystem at `programPath`. Use
   * this whenever the binary is already in the VFS, to avoid re-shipping
   * multi-megabyte binaries the kernel already has.
   *
   * Like every top-level spawn path, the Rust kernel allocates the pid and
   * the worker returns it.
   */
  async spawnFromVfs(
    programPath: string,
    argv: string[],
    options?: {
      /** Start this root in a memory group; see `MemoryGroupLaunch`. */
      memoryGroup?: MemoryGroupLaunch;
      ownedJob?: { id: string; timeoutMs: number };
      env?: string[];
      cwd?: string;
      uid?: number;
      gid?: number;
      pty?: boolean;
      stdin?: Uint8Array;
      ptyCols?: number;
      ptyRows?: number;
    },
  ): Promise<{ pid: number; exit: Promise<number> }> {
    const requestId = this.nextRequestId++;
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const pid = await this.request(requestId, {
      type: "spawn",
      ownedJob: options?.ownedJob,
      ...(options?.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
      requestId,
      programPath,
      argv,
      env: this.mergeEnv(options?.env ?? this.options.env),
      cwd: options?.cwd,
      uid: options?.uid,
      gid: options?.gid,
      pty: options?.pty,
      ptyCols: options?.ptyCols,
      ptyRows: options?.ptyRows,
      stdin: options?.stdin,
      maxPages: this.maxPages,
    }) as number;

    const exit = this.claimExitStatus(pid, spawnStartedBeforeExitSequence);

    return { pid, exit };
  }

  /**
   * Read the kernel's per-process fork counter. Used by the spawn
   * regression tests to assert a `SYS_SPAWN` call didn't fall back to
   * fork — `getForkCount(parentPid)` should return the same value
   * before and after a `posix_spawn`.
   *
   * Returns `u64::MAX` (as `bigint`) if the pid does not exist; callers
   * should compare against an explicit before-value rather than treating
   * "no process" as "0 forks". Mirrors `NodeKernelHost.getForkCount`.
   */
  async getForkCount(pid: number): Promise<bigint> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "get_fork_count",
      requestId,
      pid,
    });
    return typeof result === "bigint" ? result : BigInt(result as number);
  }

  /** The on-disk KIFS version reported at successful rootfs boot. */
  getRootfsFormatVersion(): number | undefined {
    return this.rootfsFormatVersion;
  }

  getRootfsJournalEnabled(): boolean {
    return this.rootfsJournalEnabled;
  }

  /**
   * Return the kernel Wasm instance's current size in 64 KiB pages.
   * This is kernel allocator telemetry, not guest process memory. Mirrors
   * `NodeKernelHost.getKernelMemoryPages`.
   */
  async getKernelMemoryPages(): Promise<number> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "get_kernel_memory_pages",
      requestId,
    });
    if (!Number.isSafeInteger(result) || result < 0) {
      throw new Error(`kernel worker returned an invalid memory-page count: ${String(result)}`);
    }
    return result;
  }

  /** Configured memory of active and starting Linux instances, in bytes. */
  async getLinuxMemoryUsage(): Promise<{ instances: number; configuredBytes: number } | null> {
    const service = await this.linuxService;
    return service?.memoryUsage() ?? null;
  }

  /** Read independent admission/backing counters for this machine's opted-in
   * group. Null means no group has been created; this never reserves memory.
   * Physical extent is capacity, not resident memory or per-process usage.
   * Rejects with EAGAIN if the guest allocator is busy; callers may retry. */
  /** One copied record per live memory group, in the kernel's id order, or
   * an empty list. A read creates nothing. */
  async getMemoryGroupUsage(): Promise<readonly MemoryGroupUsage[]> {
    const requestId = this.nextRequestId++;
    return validateMemoryGroupUsageList(await this.request(requestId, {
      type: "get_memory_group_usage", requestId,
    }));
  }

  /**
   * Start a new kgpu GPU worker after a device reset, and set the renderer
   * again once it is ready. The kernel restarts the device by itself after
   * a reset unless its restart limit (three resets in 60 s) was reached;
   * this is the manual restart after that. Nothing without a renderer.
   * Mirrors `NodeKernelHost.restartGpu`.
   */
  async restartGpu(): Promise<void> {
    const requestId = this.nextRequestId++;
    await this.request(requestId, { type: "restart_gpu", requestId });
  }

  /**
   * The kernel worker's kgpu GPU host counters: its state, how many GPU
   * workers it started and how many device resets it made; `null` on a
   * machine without one. Inspection only. Mirrors
   * `NodeKernelHost.getGpuStatus`.
   */
  async getGpuStatus(): Promise<KgpuHostStatus | null> {
    const requestId = this.nextRequestId++;
    return await this.request(requestId, { type: "get_gpu_status", requestId }) as KgpuHostStatus | null;
  }

  /**
   * The in-thread kernel's per-syscall counters: for each syscall offered to
   * it, calls served directly and calls sent back to the channel. `null`
   * without a direct-entry kernel, or while the kernel is busy. Inspection
   * only. Mirrors `NodeKernelHost.getDirectSyscallCounts`.
   */
  async getDirectSyscallCounts(): Promise<DirectSyscallCount[] | null> {
    const requestId = this.nextRequestId++;
    return await this.request(requestId, { type: "get_direct_syscall_counts", requestId }) as DirectSyscallCount[] | null;
  }

  async getStorageMetadataMemoryUsage(): Promise<StorageMemoryUsage> {
    const requestId = this.nextRequestId++;
    return validateStorageMemoryUsage(await this.request(requestId, {
      type: "get_storage_metadata_memory_usage", requestId,
    }));
  }

  /**
   * Counters of the kernel worker's content-addressed compiled-module cache:
   * compilations, reuse, digest cost, and what the retention window holds.
   * Diagnostics only. Mirrors `NodeKernelHost.getWasmModuleCacheStats`.
   */
  async getWasmModuleCacheStats(): Promise<WasmModuleCacheStats> {
    const requestId = this.nextRequestId++;
    return await this.request(requestId, {
      type: "get_wasm_module_cache_stats",
      requestId,
    }) as WasmModuleCacheStats;
  }

  /**
   * Snapshot the kernel's process table — one row per live process. Used
   * by Kandelo's Inspector → Procs tab. Mirrors `NodeKernelHost.enumProcs`.
   */
  async enumProcs(): Promise<ProcessSnapshot[]> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "enum_procs",
      requestId,
    });
    return (result as ProcessSnapshot[]) ?? [];
  }

  /**
   * Read `/proc/[pid]/maps` for a foreign process. Returns the raw Linux-
   * style text, `""` if the process has no mappings, or `null` if the pid
   * has been reaped and is no longer a process. Mirrors
   * `NodeKernelHost.readProcMaps`.
   */
  async readProcMaps(pid: number): Promise<string | null> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_proc_maps",
      requestId,
      pid,
    });
    return (result as string | null) ?? null;
  }

  /**
   * Subscribe to the kernel-worker's syscall trace. Returns an
   * unsubscribe function. Trace is enabled when the first subscriber
   * attaches and disabled after the last one detaches — zero cost on
   * the kernel hot path when nobody's watching.
   *
   * Delivery: the main thread polls the worker every 250ms and fans
   * out batched events to subscribers in the order the kernel saw them.
   * Higher resolution would require a push-style worker message; the
   * poll buys low overhead at the cost of up to one polling-interval
   * of latency.
   */
  subscribeSyscalls(cb: (event: SyscallTraceEvent) => void): () => void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.workerStarted || this.shuttingDown) {
      throw new Error("kernel host is not accepting requests");
    }
    this.syscallListeners.add(cb);
    if (this.syscallListeners.size === 1) {
      this.sendToKernel({ type: "set_syscall_trace", enabled: true });
      this.startSyscallPoll();
    }
    return () => {
      if (!this.syscallListeners.delete(cb) || this.syscallListeners.size > 0) return;
      this.stopSyscallPoll();
      this.sendToKernel({ type: "set_syscall_trace", enabled: false });
    };
  }

  /** Subscribe to lazy VFS file/archive download progress. */
  subscribeLazyDownloads(cb: (event: LazyDownloadEvent) => void): () => void {
    this.lazyDownloadListeners.add(cb);
    return () => {
      this.lazyDownloadListeners.delete(cb);
    };
  }

  /** Subscribe to teardown progress while `destroy()` reaps processes. */
  subscribeDestroyProgress(
    cb: (event: DestroyProgressEvent) => void,
  ): () => void {
    return this.destroyProgress.subscribe(cb);
  }

  /**
   * Subscribe to changes of paths under `prefix` in the worker-owned VFS. The
   * worker forwards events only while a prefix is watched, so nothing crosses
   * the worker boundary when nobody's listening.
   */
  subscribeVfsChanges(prefix: string, cb: (event: VfsChangeEvent) => void): () => void {
    assertVfsWatchPrefix(prefix);
    let listeners = this.vfsChangeListeners.get(prefix);
    if (!listeners) {
      if (this.vfsChangeListeners.size >= MAX_VFS_WATCH_PREFIXES) throw new Error("Filesystem watch capacity reached (16 prefixes)");
      listeners = new Set();
      this.vfsChangeListeners.set(prefix, listeners);
      this.sendToKernel({ type: "watch_vfs_changes", prefix, enabled: true });
    }
    listeners.add(cb);
    return () => {
      const current = this.vfsChangeListeners.get(prefix);
      if (!current?.delete(cb) || current.size > 0) return;
      this.vfsChangeListeners.delete(prefix);
      this.sendToKernel({ type: "watch_vfs_changes", prefix, enabled: false });
    };
  }

  private syscallListeners = new Set<(event: SyscallTraceEvent) => void>();
  private syscallPollTimer: ReturnType<typeof setInterval> | null = null;

  private startSyscallPoll(): void {
    if (this.syscallPollTimer !== null) return;
    this.syscallPollTimer = setInterval(() => {
      void this.drainAndFan();
    }, 250);
  }

  private stopSyscallPoll(): void {
    if (this.syscallPollTimer === null) return;
    clearInterval(this.syscallPollTimer);
    this.syscallPollTimer = null;
  }

  private async drainAndFan(): Promise<void> {
    if (this.syscallListeners.size === 0) return;
    const requestId = this.nextRequestId++;
    let events: SyscallTraceEvent[] = [];
    try {
      const result = await this.request(requestId, {
        type: "drain_syscall_trace",
        requestId,
      });
      events = (result as SyscallTraceEvent[]) ?? [];
    } catch {
      return;
    }
    for (const event of events) {
      for (const cb of this.syscallListeners) {
        try { cb(event); } catch { /* listener errors don't break the loop */ }
      }
    }
  }

  /**
   * Inject an external TCP connection into the kernel's listening socket.
   * Returns the recv pipe index, or -1 on failure.
   */
  async injectConnection(
    pid: number,
    listenerFd: number,
    peerAddr: [number, number, number, number] = [127, 0, 0, 1],
    peerPort: number = 0,
  ): Promise<number> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "inject_connection",
      requestId,
      pid,
      fd: listenerFd,
      peerAddr,
      peerPort,
    }) as Promise<number>;
  }

  /** Write data to a kernel pipe. */
  async pipeWrite(pid: number, pipeIdx: number, data: Uint8Array): Promise<number> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "pipe_write",
      requestId,
      pid,
      pipeIdx,
      data,
    }) as Promise<number>;
  }

  /** Read data from a kernel pipe. */
  async pipeRead(pid: number, pipeIdx: number): Promise<Uint8Array | null> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "pipe_read",
      requestId,
      pid,
      pipeIdx,
    }) as Promise<Uint8Array | null>;
  }

  /** Close the write end of a pipe. */
  pipeCloseWrite(pid: number, pipeIdx: number): void {
    this.sendToKernel({ type: "pipe_close_write", pid, pipeIdx });
  }

  /** Close the read end of a pipe. */
  pipeCloseRead(pid: number, pipeIdx: number): void {
    this.sendToKernel({ type: "pipe_close_read", pid, pipeIdx });
  }

  /** Check if a pipe's write end is still open. */
  async pipeIsWriteOpen(pid: number, pipeIdx: number): Promise<boolean> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "pipe_is_write_open",
      requestId,
      pid,
      pipeIdx,
    }) as Promise<boolean>;
  }

  /** Wake any process blocked on reading the given pipe. */
  wakeBlockedReaders(pipeIdx: number): void {
    this.sendToKernel({ type: "wake_blocked_readers", pipeIdx });
  }

  /** Wake any process blocked on writing to the given pipe. */
  wakeBlockedWriters(pipeIdx: number): void {
    this.sendToKernel({ type: "wake_blocked_writers", pipeIdx });
  }

  /**
   * Send an HTTP request to a server running inside the kernel and return
   * the parsed response. Bypasses real TCP — uses the kernel's
   * `kernel_inject_connection` path directly. Prototype API.
   *
   * With `options.hostname`, use this machine's Kandelo session TCP network
   * instead. External physical-host destinations are not accepted by that path.
   *
   * The in-kernel server must already be listening on `port`. Each call
   * opens a fresh injected connection (no pipelining).
   */
  async fetchInKernel(
    port: number,
    request: HttpRequest,
    options?: { timeoutMs?: number; maxResponseBytes?: number; hostname?: string },
  ): Promise<HttpResponse> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "http_request",
      requestId,
      port,
      request,
      timeoutMs: options?.timeoutMs,
      maxResponseBytes: options?.maxResponseBytes,
      hostname: options?.hostname,
    }) as Promise<HttpResponse>;
  }

  /** Pick a listener target for the given port. */
  async pickListenerTarget(port: number): Promise<{ pid: number; fd: number } | null> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "pick_listener_target",
      requestId,
      port,
    }) as Promise<{ pid: number; fd: number } | null>;
  }

  /** Append data to a process's stdin buffer. */
  appendStdinData(pid: number, data: Uint8Array): void {
    this.sendToKernel({ type: "append_stdin_data", pid, data });
  }

  /** Set a process's stdin data (complete buffer with implicit EOF). */
  setStdinData(pid: number, data: Uint8Array): void {
    this.sendToKernel({ type: "set_stdin_data", pid, data });
  }

  /** Check if a process's stdin buffer has been fully consumed. */
  async isStdinConsumed(pid: number): Promise<boolean> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "is_stdin_consumed",
      requestId,
      pid,
    }) as Promise<boolean>;
  }

  /**
   * Deliver a POSIX signal to `pid`. Resolves false when the process is gone
   * (ESRCH). Unlike {@link terminateProcess}, which tears down the wasm worker
   * from the host, this runs the kernel's signal path, so the target's
   * disposition and the kernel's exit cleanup both apply.
   */
  async signalProcess(pid: number, signum: number): Promise<boolean> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "signal_process",
      requestId,
      pid,
      signum,
    }) as Promise<boolean>;
  }

  /**
   * Push a mouse event into the kernel's `/dev/input/mice` queue. Pass
   * deltas in PS/2 sign convention (positive-right, positive-up — invert
   * the browser's deltaY before calling) and a button bitmask
   * (bit0=left, bit1=right, bit2=middle).
   */
  injectMouseEvent(dx: number, dy: number, buttons: number): void {
    this.sendToKernel({ type: "mouse_inject", dx, dy, buttons });
  }

  injectMouseEventBatch(packets: readonly MouseInputPacket[]): void {
    if (packets.length === 0) return;
    this.sendToKernel({ type: "mouse_inject", packets });
  }

  /**
   * Push one evdev record into the kernel's `/dev/input/event{0,1}`
   * ring. `device` is 0 for the keyboard, 1 for the pointer; the
   * other three fields mirror Linux `struct input_event`. Apps
   * normally route through `attachInputSource` and never call this
   * directly — exposed for tests + niche injection paths.
   */
  injectInputEvent(
    device: 0 | 1,
    ev_type: number,
    code: number,
    value: number,
  ): void {
    this.sendToKernel({
      type: "input_event_inject",
      device,
      ev_type,
      code,
      value,
    });
  }

  /**
   * Push a whole `SYN_REPORT` frame of evdev records to the worker in one
   * message. `attachInputSource` uses this so a pointer move (REL_X,
   * REL_Y, SYN_REPORT) crosses the worker boundary once instead of three
   * times. Mirrors `NodeKernelHost.injectInputEventBatch`.
   */
  injectInputEventBatch(records: InputEvent[]): void {
    if (records.length === 0) return;
    this.sendToKernel({ type: "input_event_batch_inject", records });
  }

  /** Pass events at the host's keyboard to the kernel (`input/host-input.ts`). */
  reportInput(records: Uint8Array): void {
    this.sendToKernel({ type: "input_report", records });
  }

  /**
   * Set the absolute input producer's coordinate extent so EVIOCGABS
   * on `/dev/input/event1` reports `ABS_X.maximum = width - 1` and
   * `ABS_Y.maximum = height - 1`. Consumers cache these bounds when
   * opening the device. The default extent is 65536×65536; display setup,
   * pane resizing, and guest modesets never overwrite producer bounds.
   */
  setInputCanvasDims(width: number, height: number): void {
    this.sendToKernel({ type: "set_input_canvas_dims", width, height });
  }

  /**
   * Wire an `InputSource` into the kernel: sets canvas dims, then
   * starts the source with a dispatch callback that funnels each
   * emitted record through `injectInputEvent`. Mirrors
   * `NodeKernelHost.attachInputSource` — dual-host parity per
   * CLAUDE.md §"Two hosts".
   */
  private attachedInputSource: InputSource | null = null;

  attachInputSource(
    source: InputSource,
    dims: { width: number; height: number },
  ): void {
    // Stop and replace any previously attached source so re-attach (demo
    // reboot / image switch) does not leak its DOM listeners and keep
    // injecting into a torn-down worker.
    this.attachedInputSource?.stop();
    this.attachedInputSource = source;
    this.setInputCanvasDims(dims.width, dims.height);
    source.start(
      batchBySynReport((records) => this.injectInputEventBatch(records)),
      (records) => this.reportInput(records),
    );
  }


  /**
   * Report the display a CRTC is shown on: device pixels, or with `grid` a
   * reference grid and the image's maximum mode. The kernel derives the
   * connector's PREFERRED mode from it; the vblank pump's `webgl2-scanout`
   * presenter and a kgpu display's presenter draw at the resolved
   * `display` size. Feed from a ResizeObserver on the placeholder canvas
   * element. See `CentralizedKernelWorker.setKmsDisplaySize`.
   */
  kmsSetDisplaySize(
    crtcId: number,
    width: number,
    height: number,
    physicalMm?: { width: number; height: number },
    grid?: KmsDisplayGrid,
  ): Promise<KmsDisplayReportResult | undefined> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "kms_set_display_size", crtcId, width, height, physicalMm, grid, requestId,
    });
  }

  /**
   * Register a stats SAB for KMS CRTC `crtcId` without binding a
   * scanout canvas. The worker still writes `commit_count` and
   * `last_frame_us` into slots 5/6 each vblank tick. Used by demos
   * that render through WebGL rather than the 2D blit path.
   */
  kmsAttachStats(crtcId: number, stats: SharedArrayBuffer): void {
    this.sendToKernel({ type: "kms_attach_stats", crtcId, stats });
  }

  /**
   * Drain up to `maxBytes` of PCM audio buffered in the kernel's
   * `/dev/dsp` ring. Returns the bytes plus the configured sample
   * rate / channel count so the caller can build a correctly-sized
   * `AudioBuffer`. Empty `Uint8Array` if the ring is empty.
   *
   * @deprecated BrowserKernel now claims the shared-clock PCM transport for
   * its machine-level AudioWorklet. This compatibility method returns an
   * empty buffer while that transport is active.
   */
  async drainAudio(maxBytes: number): Promise<{
    bytes: Uint8Array;
    sampleRate: number;
    channels: number;
  }> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, {
      type: "audio_drain",
      requestId,
      maxBytes,
    }) as Promise<{ bytes: Uint8Array; sampleRate: number; channels: number }>;
  }

  /** Inspect audio cursors without lending the kernel's shared memory. */
  async getAudioTransportSnapshot(): Promise<PcmTransportSnapshot> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, { type: "audio_snapshot", requestId });
  }

  /** Preload the machine-level PCM sink without attempting user activation. */
  async prepareAudio(): Promise<void> {
    if (this.audioClosing) throw new Error("PCM output is closed");
    const port = this.pcmPort;
    if (!port) throw new Error("PCM transport is not available");
    const driver = this.pcmDriver ??= this.createPcmDriver();
    await driver.prepareRemote(port);
  }

  /** Resume audible PCM output. Call directly from a trusted user gesture. */
  resumeAudio(): Promise<void> {
    try {
      if (this.audioClosing) throw new Error("PCM output is closed");
      const port = this.pcmPort;
      if (!port) throw new Error("PCM transport is not available");
      const driver = this.pcmDriver ??= this.createPcmDriver();
      driver.prepareContext();
      if (!this.getAudioActivity()) return driver.resume();
      const preparation = driver.prepareRemote(port);
      const resumed = driver.resume();
      return Promise.all([preparation, resumed]).then(() => {});
    } catch (error) { return Promise.reject(error); }
  }

  /** Suspend the browser audio clock without discarding queued PCM. */
  async suspendAudio(): Promise<void> {
    await this.pcmDriver?.suspend();
  }

  setAudioMuted(muted: boolean): void {
    this.audioMuted = muted;
    this.pcmDriver?.setMuted(muted);
  }

  private createPcmDriver(): BrowserPcmDriver {
    const driver = new BrowserPcmDriver({
      workletUrl: this.options.audioWorkletUrl ?? defaultPcmWorkletUrl,
      onFatalError: () => {
        if (this.workerStarted) this.sendToKernel({ type: "pcm_output_failed" });
      },
    });
    driver.setMuted(this.audioMuted);
    return driver;
  }

  getAudioState(): PcmOutputState {
    return this.pcmDriver?.getState() ??
      (this.pcmPort ? "unprepared" : "unavailable");
  }

  onAudioStateChange(listener: (state: PcmOutputState) => void): () => void {
    if (!this.pcmDriver && this.pcmPort && !this.audioClosing) {
      this.pcmDriver = this.createPcmDriver();
    }
    if (!this.pcmDriver) {
      listener("unavailable");
      return () => {};
    }
    return this.pcmDriver.subscribe(listener);
  }

  /**
   * Has a guest in this machine opened the audio device?
   *
   * Orthogonal to `getAudioState()`, which describes the host sink. This
   * describes whether anything in the machine ever asked for one, and is what
   * lets a UI tell an idle sink from a broken one instead of warning every
   * machine about a device it never used.
   */
  getAudioActivity(): boolean {
    return this.audioActivity;
  }

  onAudioActivityChange(listener: (active: boolean) => void): () => void {
    this.audioActivityListeners.add(listener);
    listener(this.getAudioActivity());
    return () => {
      this.audioActivityListeners.delete(listener);
    };
  }

  private emitAudioActivity(): void {
    const active = this.getAudioActivity();
    for (const cb of this.audioActivityListeners) {
      try { cb(active); } catch { /* listener errors don't break the loop */ }
    }
  }

  // ── PTY methods ──

  /** Write data to the PTY master for a process. */
  ptyWrite(pid: number, data: Uint8Array): void {
    this.sendToKernel({ type: "pty_write", pid, data });
  }

  /** Resize the PTY for a process. */
  ptyResize(pid: number, rows: number, cols: number): void {
    this.sendToKernel({ type: "pty_resize", pid, rows, cols });
  }

  /** Register a callback for PTY output data from a process. Drains any
   * output that arrived before this call (e.g., when boot() returns the
   * process is already running). */
  onPtyOutput(pid: number, callback: (data: Uint8Array) => void): void {
    if (this.pendingPtyOutputFailure) {
      throw this.pendingPtyOutputFailure;
    }
    this.ptyOutputCallbacks.set(pid, callback);
    const pending = this.pendingPtyOutput.get(pid);
    if (pending) {
      this.pendingPtyOutput.delete(pid);
      this.pendingPtyOutputChunks -= pending.length;
      this.pendingPtyOutputBytes -= pending.reduce(
        (total, chunk) => total + chunk.byteLength,
        0,
      );
      for (const chunk of pending) callback(chunk);
    }
  }

  /** Remove any registered or buffered PTY output for a process. */
  clearPtyOutput(pid: number): void {
    this.ptyOutputCallbacks.delete(pid);
    const pending = this.pendingPtyOutput.get(pid);
    if (pending) {
      this.pendingPtyOutput.delete(pid);
      this.pendingPtyOutputChunks -= pending.length;
      this.pendingPtyOutputBytes -= pending.reduce(
        (total, chunk) => total + chunk.byteLength,
        0,
      );
    }
  }

  /** Terminate a specific process. */
  async terminateProcess(pid: number, status = -1): Promise<void> {
    const requestId = this.nextRequestId++;
    await this.request(requestId, {
      type: "terminate_process",
      requestId,
      pid,
      status,
    });
    // Resolve exit promise
    const resolver = this.exitResolvers.get(pid);
    this.exitResolvers.delete(pid);
    if (resolver) resolver.resolve(status);
  }

  /** Read bounded output and observed termination of a worker-owned command family. */
  async readOwnedJob(jobId: string, offset?: number, limit?: number, cancel = false): Promise<OwnedJobRead> {
    const requestId = this.nextRequestId++;
    return await this.request(requestId, { type: cancel ? "cancel_owned_job" : "read_owned_job", requestId, jobId, offset, limit }) as OwnedJobRead;
  }

  /** Forget a finished job's record and free its slot. Rejects while the family is live. */
  async releaseOwnedJob(jobId: string): Promise<void> {
    const requestId = this.nextRequestId++;
    await this.request(requestId, { type: "release_owned_job", requestId, jobId });
  }

  getOwnedJobLifetime() {
    return this.ownedJobLifetime.token;
  }


  /**
   * Read a file out of the kernel-owned VFS from the main thread. Returns the
   * bytes, or `null` if the path does not exist / is not readable. This is the
   * readback path for collecting artifacts a process wrote; the main thread
   * never receives the live VFS SharedArrayBuffer.
   */
  async readFileFromVfs(path: string): Promise<Uint8Array | null> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_vfs_file",
      requestId,
      path,
    });
    return (result as Uint8Array | null) ?? null;
  }

  async readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null> {
    assertVfsFileRange(offset, length);
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_vfs_file_range",
      requestId,
      path,
      offset,
      length,
    });
    if (result === null) return null;
    if (!(result instanceof Uint8Array) || result.byteLength > length) {
      throw new Error("kernel worker returned invalid VFS file range");
    }
    return result;
  }

  /**
   * List a directory in the kernel-owned VFS. Returns `null` when the path
   * does not exist. Entries are described without following a final symlink.
   */
  async readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_vfs_dir",
      requestId,
      path,
    });
    return (result as VfsDirEntrySnapshot[] | null) ?? null;
  }

  /**
   * Describe a path in the kernel-owned VFS, following symlinks. Returns
   * `null` when the path does not exist.
   */
  async statVfsPath(path: string): Promise<VfsPathStat | null> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "stat_vfs_path",
      requestId,
      path,
    });
    return (result as VfsPathStat | null) ?? null;
  }

  /**
   * Read a file and its permission bits from the worker-owned VFS. This is
   * useful for callers that temporarily replace a path between process spawns
   * and must restore the exact prior state afterward.
   */
  async readFileSnapshotFromVfs(path: string): Promise<VfsFileSnapshot | null> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_vfs_file",
      requestId,
      path,
      includeMode: true,
    });
    return (result as VfsFileSnapshot | null) ?? null;
  }

  /**
   * Create or replace a regular file in the worker-owned VFS. The mutation is
   * performed by the kernel worker, preserving exclusive VFS ownership. The
   * parent directory must already exist, and callers must coordinate access
   * with guest processes that may use the same path.
   */
  async writeFileToVfs(
    path: string,
    data: Uint8Array,
    mode = 0o644,
  ): Promise<void> {
    const requestId = this.nextRequestId++;
    const owned = data.slice();
    await this.request(requestId, {
      type: "write_vfs_file",
      requestId,
      path,
      data: owned,
      mode: mode & FILE_MODES.S_MODE_BITS,
    }, [owned.buffer]);
  }

  /**
   * Give a directory in the worker-owned VFS an owner and a mode, making it and
   * the directories above it if they are missing. Those above belong to root.
   */
  async prepareVfsDirectory(path: string, mode: number, uid = 0, gid = 0): Promise<void> {
    const requestId = this.nextRequestId++;
    await this.request(requestId, {
      type: "prepare_vfs_directory", requestId, path, mode: mode & FILE_MODES.S_MODE_BITS, uid, gid,
    });
  }

  /**
   * Remove a path from the worker-owned VFS between process spawns. Returns
   * false when the path did not exist.
   */
  async unlinkFileFromVfs(path: string): Promise<boolean> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "unlink_vfs_file",
      requestId,
      path,
    });
    return result === true;
  }

  /**
   * Offer `text` as the host clipboard to the guest's clipboard agent
   * (`/dev/kandelo/clipboard`, read by kclipd on the Omarchy desktop).
   * Resolves once the agent has installed it as the desktop's selection, or
   * with the reason it could not — no agent running, over the 1 MiB cap,
   * an agent error, or no answer within the timeout. CRLF line endings
   * become LF; the text is never truncated.
   */
  async offerClipboardText(
    text: string,
    options: { timeoutMs?: number } = {},
  ): Promise<ClipboardOfferResult> {
    const bytes = encodeClipboardText(text);
    if (bytes === null) return { ok: false, reason: "too-large" };
    const requestId = this.nextRequestId++;
    const result = await this.request(
      requestId,
      {
        type: "clipboard_offer",
        requestId,
        text: bytes,
        timeoutMs: options.timeoutMs,
      },
      [bytes.buffer as ArrayBuffer],
    );
    return result as ClipboardOfferResult;
  }

  /**
   * Copy-out: resolve with the next selection the guest desktop reports
   * (through its clipboard agent), or `timeout`. Call it before delivering
   * the copy chord, so the guest's copy is the change it waits for.
   */
  async waitForGuestClipboardText(
    options: { timeoutMs?: number } = {},
  ): Promise<GuestClipboardResult> {
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "clipboard_guest_wait",
      requestId,
      timeoutMs: options.timeoutMs,
    });
    return result as GuestClipboardResult;
  }

  /**
   * Serialize the quiescent worker-owned root filesystem for a later boot.
   * The root image is durable; boot-scoped scratch and device mounts are not.
   * Callers must wait for every guest process to exit before invoking this.
   */
  async exportRootfsImage(): Promise<Uint8Array> {
    if (!this.initialized) {
      throw new Error("rootfs export requires an initialized kernel");
    }
    const requestId = this.nextRequestId++;
    const result = await this.request(requestId, {
      type: "export_rootfs_image",
      requestId,
    });
    if (!(result instanceof Uint8Array)) {
      throw new Error("kernel worker returned an invalid rootfs image");
    }
    return result;
  }

  /** Write a quiescent snapshot to an empty OPFS staging file without buffering it in JS. */
  async exportRootfsImageToFile(
    file: FileSystemFileHandle,
    onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<OpfsImageIntegrity> {
    const result = await this.#exportRootfsFile(file, onProgress);
    if (!isStagedRootfsImageIntegrity(result)) {
      throw new Error("kernel worker returned invalid rootfs image integrity");
    }
    return result;
  }

  /** Stage a portable VFS image of the live root filesystem in an empty OPFS file. */
  async exportBootableImage(
    file: FileSystemFileHandle,
    onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<{ length: number }> {
    return await this.#exportRootfsFile(file, onProgress, true) as { length: number };
  }

  async #exportRootfsFile(
    file: FileSystemFileHandle,
    onProgress?: (progress: StagedRootfsImageProgress) => void,
    portable?: true,
  ): Promise<unknown> {
    if (!this.initialized) {
      throw new Error("rootfs export requires an initialized kernel");
    }
    const requestId = this.nextRequestId++;
    if (onProgress) this.rootfsExportProgress.set(requestId, onProgress);
    try {
      return await this.request(requestId, {
        type: "export_rootfs_image_to_file",
        requestId,
        file: await referenceOpfsFile(file),
        reportProgress: onProgress !== undefined,
        ...(portable ? { portable } : {}),
      });
    } finally {
      this.rootfsExportProgress.delete(requestId);
    }
  }

  /** Transfer a connected peer's byte bridge to the forwarding kernel worker. */
  async attachRemotePeer(peer: RemoteSegmentPeer): Promise<number> {
    const requestId = this.nextRequestId++;
    try {
      return await this.request(requestId, { type: "remote_network_attach", requestId, peer }, [peer.port as MessagePort]);
    } catch (error) {
      this.pendingRequests.delete(requestId);
      throw error;
    }
  }

  /** Inspect the worker-owned session: state, membership and endpoints. */
  remoteNetworkSnapshot(): Promise<RemoteSessionSnapshot> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, { type: "remote_network_snapshot", requestId });
  }

  /** Start a network session hosted by this running machine; resolves with
   *  its session address. */
  hostRemoteNetwork(): Promise<string> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, { type: "remote_network_host", requestId });
  }

  /** Join a session over a connected peer's byte bridge to its host;
   *  resolves with the address the host assigned. */
  async joinRemoteNetwork(peer: RemoteSegmentPeer): Promise<string> {
    const requestId = this.nextRequestId++;
    try {
      return await this.request(requestId, { type: "remote_network_join", requestId, peer }, [peer.port as MessagePort]);
    } catch (error) {
      this.pendingRequests.delete(requestId);
      throw error;
    }
  }

  /**
   * Answer this machine's guest TCP connects to `address`:`port` in this
   * thread, like QEMU's `guestfwd` (networking/host-tcp-service.ts). Each
   * connection reaches `onConnection` as Web streams. Only this machine's
   * guests can reach the service, never a network session's members.
   */
  async serveHostTcp(
    address: string,
    port: number,
    onConnection: (connection: HostTcpConnection) => void,
  ): Promise<HostTcpService> {
    const addr = parseHostTcpServiceAddress(address);
    if (!validHostTcpServicePort(port)) throw new Error(`invalid host TCP service port: ${port}`);
    const { port1, port2 } = new MessageChannel();
    const service = new HostTcpServiceEndpoint(addr, port, port1, onConnection);
    try {
      await this.registerHostTcpService(address, port, port2);
    } catch (error) {
      service.close();
      throw error;
    }
    return service;
  }

  private async registerHostTcpService(address: string, port: number, servicePort: MessagePort): Promise<void> {
    const addr = parseHostTcpServiceAddress(address);
    if (!validHostTcpServicePort(port)) throw new Error(`invalid host TCP service port: ${port}`);
    const requestId = this.nextRequestId++;
    try {
      await this.request(requestId, {
        type: "host_tcp_service_add", requestId, address: Array.from(addr), port, servicePort,
      }, [servicePort]);
    } catch (error) {
      this.pendingRequests.delete(requestId);
      throw error;
    }
  }

  /** Leave the session. Its address disappears and its streams reset. */
  async leaveRemoteNetwork(): Promise<void> {
    const requestId = this.nextRequestId++;
    await this.request(requestId, { type: "remote_network_leave", requestId });
  }

  hasUnconfirmedKernelQuiescence(): boolean {
    return this.workerStarted || this.persistentJournalQuiescenceUnproven;
  }

  getPersistenceShutdownFailure(): string | null {
    return this.persistenceShutdownFailure;
  }

  /** Destroy the kernel and release all resources. */
  async destroy(): Promise<void> {
    this.audioClosing = true;
    // Remove input-source DOM listeners regardless of worker state.
    this.attachedInputSource?.stop();
    this.attachedInputSource = null;
    this.stopSyscallPoll();
    this.syscallListeners.clear();
    if (!this.workerStarted) return;
    this.shuttingDown = true;
    await this.linuxService?.then((service) => service.close()).catch((error: unknown) => {
      console.warn("Linux service shutdown failed", error);
    });
    this.linuxService = undefined;
    const rejectedPersistentInitialization =
      this.rejectedPersistentInitializationWorker === this.kernelWorkerHandle;
    this.rejectedPersistentInitializationWorker = null;
    let gracefulDetachFailure: string | undefined;
    if ((this.initialized || rejectedPersistentInitialization) && this.kernelFatalError === null) {
      const requestId = this.nextRequestId++;
      const outcome = await awaitGracefulKernelRealmDestroyOutcome(
        () =>
          this.request(requestId, {
            type: "destroy",
            requestId,
          }),
        this.releasePersistentJournalLease !== null
          ? PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS : DESTROY_REQUEST_TIMEOUT_MS,
      );
      gracefulDetachFailure = outcome.failure;
      if (outcome.result !== null) {
        this.persistentJournalQuiescenceUnproven = false;
        this.persistenceShutdownFailure = outcome.result.persistenceSyncFailure ?? null;
      }
    }
    this.initialized = false;
    this.rootfsFormatVersion = undefined;
    this.rootfsJournalEnabled = false;
    await this.pcmDriver?.close().catch(error => {
      const audioFailure = `PCM output shutdown failed: ${formatHostErrorDiagnostic(error)}`;
      gracefulDetachFailure = gracefulDetachFailure === undefined
        ? audioFailure : `${gracefulDetachFailure}; ${audioFailure}`;
    });
    this.pcmDriver = null;
    this.pcmPort?.close();
    this.pcmPort = null;
    this.audioActivity = false;
    this.audioActivityListeners.clear();
    // WHY: process/pthread Workers are owned beneath the Worker supervisor,
    // the kernel worker's sibling. After the kernel worker's bounded graceful
    // attempt, terminating both realms is the final release fence for
    // aliases that could not be detached exactly.
    let realmTerminationFailure: string | undefined;
    try {
      this.terminateKernelRealms();
      this.ownedJobLifetime.close();
    } catch (error) {
      realmTerminationFailure =
        "kernel-worker realm termination failed: " + formatErrorSummary(error);
    }
    this.workerStarted = realmTerminationFailure !== undefined;
    const destroyedError = new Error("kernel host destroyed");
    for (const { reject } of this.pendingRequests.values()) reject(destroyedError);
    this.pendingRequests.clear();
    if (!this.workerStarted && !this.persistentJournalQuiescenceUnproven) {
      const releaseJournalLease = this.releasePersistentJournalLease;
      const releaseComputerLease = this.releasePersistentComputerLease;
      this.releasePersistentJournalLease = null;
      this.releasePersistentComputerLease = null;
      try {
        await releaseJournalLease?.();
      } finally {
        await releaseComputerLease?.();
      }
    }
    this.exitResolvers.clear();
    this.unclaimedExitStatuses.clear();
    this.ptyOutputCallbacks.clear();
    this.options.onHttpBridgePendingRequests?.(0);
    this.lazyDownloadListeners.clear();
    this.destroyProgress.clear();
    this.rootfsExportProgress.clear();
    this.vfsChangeListeners.clear();
    // Release display storage even if callers retain the destroyed host.
    this.fbBindingGenerationByPid.clear();
    this.fbGenerationByPid.clear();
    this.framebuffers.clear();
    this.pendingPtyOutput.clear();
    this.pendingPtyOutputBytes = 0;
    this.pendingPtyOutputChunks = 0;
    this.pendingPtyOutputFailure = undefined;
    if (gracefulDetachFailure || realmTerminationFailure) {
      const diagnostic: HostDiagnostic = {
        pid: 0,
        source: "kernel worker destroy",
        message:
          `[BrowserKernel] ${
            [gracefulDetachFailure, realmTerminationFailure]
              .filter((failure): failure is string => Boolean(failure))
              .join("; ")
          }` +
          (realmTerminationFailure
            ? ""
            : "; terminated the kernel worker realm"),
      };
      console.warn(diagnostic.message);
      try {
        this.options.onHostDiagnostic?.(diagnostic);
      } catch (error) {
        console.error(
          "[BrowserKernel] onHostDiagnostic callback failed:",
          error,
        );
      }
    }
  }

  // ── Private helpers ──

  /** Ensure SSL cert env vars select the image-owned platform trust bundle.
   *  OpenSSL's configured directory is `/etc/ssl`; browser sessions replace
   *  only this CA-bundle path with their ephemeral MITM root. */
  private mergeEnv(env: string[]): string[] {
    const sslVars = [
      "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
      "SSL_CERT_DIR=/etc/ssl/certs",
    ];
    const result = [...env];
    for (const v of sslVars) {
      const key = v.split("=")[0];
      if (!result.some(e => e.startsWith(key + "="))) {
        result.push(v);
      }
    }
    return result;
  }

  /** Diagnostic: turn on per-(pid, syscall_nr) timing aggregation in the
   *  kernel worker. Call sysprofDump() afterward to print and reset. */
  sysprofStart(): void {
    this.kernelWorkerHandle.postMessage({ type: "sysprof_start" } as unknown as MainToKernelMessage, []);
  }
  sysprofDump(): void {
    this.kernelWorkerHandle.postMessage({ type: "sysprof_dump" } as unknown as MainToKernelMessage, []);
  }
  pidMapDump(): void {
    this.kernelWorkerHandle.postMessage({ type: "pid_map_dump" } as unknown as MainToKernelMessage, []);
  }

  private sendToKernel(msg: MainToKernelMessage, transfer?: Transferable[]): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.kernelWorkerHandle.postMessage(msg, transfer ?? []);
  }

  private claimExitStatus(pid: number, spawnStartedBeforeExitSequence: number): Promise<number> {
    const unclaimed = this.unclaimedExitStatuses.get(pid);
    this.unclaimedExitStatuses.delete(pid);
    if (unclaimed !== undefined && unclaimed.sequence > spawnStartedBeforeExitSequence) {
      return Promise.resolve(unclaimed.status);
    }
    return new Promise<number>((resolve, reject) => {
      if (this.kernelFatalError !== null) {
        reject(this.kernelFatalError);
        return;
      }
      this.exitResolvers.set(pid, { resolve, reject });
    });
  }

  private request(requestId: number, msg: MainToKernelMessage, transfer?: Transferable[]): Promise<any> {
    return new Promise((resolve, reject) => {
      if (this.kernelFatalError !== null) {
        reject(this.kernelFatalError);
        return;
      }
      if (!this.workerStarted || (this.shuttingDown && msg.type !== "destroy")) {
        reject(new Error("kernel host is not accepting requests"));
        return;
      }
      this.pendingRequests.set(requestId, { resolve, reject });
      this.sendToKernel(msg, transfer);
    });
  }

  /**
   * End the kernel Worker and the Worker supervisor together; ending the
   * supervisor ends every process and pthread Worker it owns.
   */
  private terminateKernelRealms(): void {
    this.kernelWorkerHandle.terminate();
    const supervisor = this.supervisorHandle;
    this.supervisorHandle = null;
    supervisor?.terminate();
  }

  private failKernelHost(error: Error): void {
    if (this.kernelFatalError !== null) return;
    this.kernelFatalError = error;
    this.stopSyscallPoll();
    this.syscallListeners.clear();
    void this.linuxService?.then((service) => service.close()).catch(() => {});
    for (const { reject } of this.pendingRequests.values()) reject(error);
    this.pendingRequests.clear();
    for (const { reject } of this.exitResolvers.values()) reject(error);
    this.rootfsExportProgress.clear();
    this.exitResolvers.clear();
  }

  private emitLazyDownload(event: LazyDownloadEvent): void {
    try { this.options.onLazyDownload?.(event); } catch { /* host callbacks should not break delivery */ }
    for (const cb of this.lazyDownloadListeners) {
      try { cb(event); } catch { /* listener errors don't break the loop */ }
    }
  }

  private emitVfsChange(event: VfsChangeEvent): void {
    for (const [prefix, listeners] of this.vfsChangeListeners) {
      if (!vfsPathIsWithin(prefix, event.path)) continue;
      for (const cb of listeners) {
        try { cb(event); } catch { /* listener errors don't break the loop */ }
      }
    }
  }

  private handleWorkerMessage(msg: KernelToMainMessage, observationRealm = this.processGenerationRealm): void {
    switch (msg.type) {
      case "exchange_range_request":
        this.exchange.handleRangeRequest(msg.source, msg.offset, msg.length);
        break;
      case "exchange_notifications":
        this.exchange.handleNotifications(msg.notifications);
        break;
      case "ready": {
        if (msg.pcmPort) {
          this.audioClosing = false;
          this.pcmPort = msg.pcmPort;
        }
        break;
      }
      case "audio_activity":
        this.audioActivity = true;
        this.emitAudioActivity();
        if (!this.audioClosing && (typeof globalThis.AudioContext === "function" || "webkitAudioContext" in globalThis)) {
          void this.prepareAudio().catch(error => {
            this.options.onHostDiagnostic?.({ pid: 0, source: "browser PCM output",
              message: formatHostErrorDiagnostic(error) });
          });
        }
        break;
      case "init_error":
        // The temporary boot listener resolves or rejects initialization. The
        // permanent listener also receives this message, so account for it.
        break;
      case "kernel_fatal": {
        const error = new Error(`Kernel worker failed: ${msg.error}`);
        this.failKernelHost(error);
        this.options.onHttpBridgePendingRequests?.(0);
        this.terminateKernelRealms();
        this.ownedJobLifetime.close();
        break;
      }
      case "response": {
        const pending = this.pendingRequests.get(msg.requestId);
        if (pending) {
          this.pendingRequests.delete(msg.requestId);
          if (msg.error) {
            pending.reject(new Error(msg.error));
          } else {
            pending.resolve(msg.result);
          }
        }
        break;
      }
      case "process_generation_event": {
        if (observationRealm <= 0) break;
        deliverProcessGenerationEvent({ ...msg.event, realmId: observationRealm }, this.options.onProcessGenerationEvent);
        break;
      }
      case "exit": {
        // WHY: a crashing process may never run munmap/close and therefore
        // never emit fb_unbind. Drop its display storage
        // and cached pixel views at the authoritative process-exit boundary.
        this.releaseProcessFramebuffer(msg.pid, msg.generation);
        const resolver = this.exitResolvers.get(msg.pid);
        if (resolver) {
          this.exitResolvers.delete(msg.pid);
          resolver.resolve(msg.status);
        } else {
          this.unclaimedExitStatuses.set(msg.pid, {
            status: msg.status,
            sequence: ++this.exitSequence,
          });
          while (this.unclaimedExitStatuses.size > 256) {
            const oldest = this.unclaimedExitStatuses.keys().next().value;
            if (oldest === undefined) break;
            this.unclaimedExitStatuses.delete(oldest);
          }
        }
        this.options.onProcessEvent?.({ kind: "exit", pid: msg.pid, exitStatus: msg.status });
        break;
      }
      case "proc_event": {
        // fork / exec / posix_spawn happened inside the kernel — these
        // don't come through BrowserKernel.spawn(), so the worker posts
        // them directly. Exit is delivered separately via the existing
        // "exit" message above.
        const event = msg.kind === "spawn"
          ? { kind: msg.kind, pid: msg.pid, ppid: msg.ppid }
          : { kind: msg.kind, pid: msg.pid };
        this.options.onProcessEvent?.(event);
        break;
      }
      case "http_bridge_pending":
        this.options.onHttpBridgePendingRequests?.(msg.count);
        break;
      case "stdout":
        this.options.onStdout?.(msg.data);
        this.options.onProcessStdout?.(msg.pid, msg.data);
        break;
      case "stderr":
        this.options.onStderr?.(msg.data);
        this.options.onProcessStderr?.(msg.pid, msg.data);
        break;
      case "gpu_device_state":
        try {
          this.options.onGpuDeviceState?.({ ...msg.state });
        } catch (callbackError) {
          console.error("[BrowserKernel] onGpuDeviceState callback failed:", callbackError);
        }
        break;
      case "host_diagnostic": {
        this.options.onHostDiagnostic?.({
          pid: msg.pid,
          source: msg.source,
          message: msg.message,
          ...(msg.status === undefined ? {} : { status: msg.status }),
        });
        break;
      }
      case "pty_output": {
        const cb = this.ptyOutputCallbacks.get(msg.pid);
        if (cb) {
          cb(msg.data);
        } else if (!this.pendingPtyOutputFailure) {
          // Buffer until onPtyOutput registers a callback (race window
          // between worker starting the process and main thread wiring
          // the handler in boot()).
          if (
            !Number.isSafeInteger(msg.pid) ||
            msg.pid < 0 ||
            !(msg.data instanceof Uint8Array)
          ) {
            this.pendingPtyOutput.clear();
            this.pendingPtyOutputBytes = 0;
            this.pendingPtyOutputChunks = 0;
            this.pendingPtyOutputFailure = new Error(
              "kernel worker emitted malformed pre-listener PTY output",
            );
            break;
          }
          if (msg.data.byteLength === 0) break;
          if (
            this.pendingPtyOutputBytes + msg.data.byteLength >
              MAX_PENDING_PTY_OUTPUT_BYTES ||
            this.pendingPtyOutputChunks + 1 > MAX_PENDING_PTY_OUTPUT_CHUNKS
          ) {
            const limit =
              this.pendingPtyOutputBytes + msg.data.byteLength >
              MAX_PENDING_PTY_OUTPUT_BYTES
                ? `${MAX_PENDING_PTY_OUTPUT_BYTES}-byte`
                : `${MAX_PENDING_PTY_OUTPUT_CHUNKS}-chunk`;
            this.pendingPtyOutput.clear();
            this.pendingPtyOutputBytes = 0;
            this.pendingPtyOutputChunks = 0;
            this.pendingPtyOutputFailure = new Error(
              `PTY output exceeded the ${limit} pre-listener limit`,
            );
            break;
          }
          let buf = this.pendingPtyOutput.get(msg.pid);
          if (!buf) {
            buf = [];
            this.pendingPtyOutput.set(msg.pid, buf);
          }
          buf.push(msg.data);
          this.pendingPtyOutputBytes += msg.data.byteLength;
          this.pendingPtyOutputChunks += 1;
        }
        break;
      }
      case "listen_tcp":
        this.options.onListenTcp?.(msg.pid, msg.fd, msg.port);
        break;
      case "fb_bind":
        {
          const observed = this.fbGenerationByPid.get(msg.pid);
          if (
            observed
            && (
              observed.generation > msg.generation
              || (
                observed.generation === msg.generation
                && observed.released
              )
            )
          ) {
            break;
          }
        }
        this.fbGenerationByPid.set(msg.pid, {
          generation: msg.generation,
          released: false,
        });
        this.fbBindingGenerationByPid.set(msg.pid, msg.generation);
        this.framebuffers.bind({
          pid: msg.pid,
          addr: msg.addr,
          len: msg.len,
          w: msg.w,
          h: msg.h,
          stride: msg.stride,
          fmt: msg.fmt,
          pixels: msg.pixels,
        });
        break;
      case "fb_unbind":
        this.unbindProcessFramebuffer(msg.pid, msg.generation);
        break;
      case "fb_write":
        if (
          this.fbBindingGenerationByPid.get(msg.pid) !== msg.generation
        ) {
          break;
        }
        this.framebuffers.fbWrite(msg.pid, msg.offset, msg.bytes);
        break;
      case "fb_release_generation":
        // WHY: the worker's process/threads can be quiescent while this realm
        // still displays its pixel mirror. Delete only the exact
        // generation, then acknowledge that browser-main ownership is gone.
        // See docs/measurements/2026-07-28-process-memory-retirement-rss.md.
        this.releaseProcessFramebuffer(msg.pid, msg.generation);
        this.sendToKernel({
          type: "fb_release_generation_ack",
          requestId: msg.requestId,
        });
        break;
      case "fb_forget_generation":
        this.forgetReleasedFramebufferGeneration(
          msg.pid,
          msg.generation,
        );
        break;
      case "lazy_download":
        this.emitLazyDownload(msg.event);
        break;
      case "destroy_progress":
        this.destroyProgress.emit(msg.event);
        break;
      case "rootfs_image_export_progress":
        try { this.rootfsExportProgress.get(msg.requestId)?.(msg.progress); } catch {}
        break;
      case "vfs_change":
        this.emitVfsChange(msg.event);
        break;
      default: {
        // Keep this dispatch coupled to KernelToMainMessage as the protocol
        // grows. Runtime values still originate outside TypeScript, so make a
        // malformed/unknown worker message visible instead of dropping it.
        const exhaustive: never = msg;
        void exhaustive;
        console.error(
          `[BrowserKernel] unknown kernel-worker message type: ${String((msg as { type?: unknown }).type)}`,
        );
        break;
      }
    }
  }

  private unbindProcessFramebuffer(pid: number, generation: number): void {
    const binding = this.fbBindingGenerationByPid.get(pid);
    if (binding !== undefined && binding !== generation) return;
    this.fbBindingGenerationByPid.delete(pid);
    this.framebuffers.unbind(pid);
  }

  private releaseProcessFramebuffer(pid: number, generation: number): void {
    const observed = this.fbGenerationByPid.get(pid);
    if (!observed || observed.generation <= generation) {
      this.fbGenerationByPid.set(pid, {
        generation,
        released: true,
      });
    }
    this.unbindProcessFramebuffer(pid, generation);
  }

  private forgetReleasedFramebufferGeneration(
    pid: number,
    generation: number,
  ): void {
    const observed = this.fbGenerationByPid.get(pid);
    if (
      observed?.generation === generation
      && observed.released
      && this.fbBindingGenerationByPid.get(pid) !== generation
    ) {
      this.fbGenerationByPid.delete(pid);
    }
  }
}
