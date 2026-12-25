import { formatErrorSummary } from "./host-diagnostic";
import { startLinuxService, type LinuxService } from "./linux/broker";
import type { LinuxOptions } from "./linux/engine";
import { nodeLinuxEngine } from "./linux/node-engine";
import { startLinuxWorkerService } from "./linux/worker-service";
import { validateMemoryGroupUsageList, type MemoryGroupUsage } from './memory-group-usage';
import type { MemoryGroupLaunch, MemoryGroupMachineOptions } from './memory-group-launch';
import { deliverProcessGenerationEvent, type ProcessGenerationEvent } from "./process-generation-observation";
export type { ProcessGenerationEvent } from "./process-generation-observation";
import { DEFAULT_KERNEL_MAX_PAGES } from "./constants";
import { ExchangeController, exchangeByteLimit } from "./exchange-controller";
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
import { isStagedRootfsImageIntegrity } from "./vfs/staged-rootfs-image";
import type { OpfsImageIntegrity } from "./vfs/opfs-image-reader";
/**
 * NodeKernelHost — Main-thread proxy that communicates with a dedicated
 * kernel worker_thread via messages. The kernel worker owns the Wasm
 * instance and all process lifecycle (fork/exec/clone/exit).
 *
 * Analogous to BrowserKernel but for Node.js: no SharedArrayBuffer VFS,
 * no worker entry URLs, TCP bridging handled natively by NodePlatformIO.
 *
 * Usage:
 *   const host = new NodeKernelHost({ onStdout: (pid, data) => ... });
 *   await host.init();
 *   const exitCode = await host.spawn(programBytes, ["hello"], { env: [...] });
 *   await host.destroy();
 */
import type { ImageBuildDeterminism, MachineUsage } from "./types";
import { snapshotPersistentImageReadBinding, type PersistentImageReadBinding } from "./vfs/image-integrity";
import type { WasmModuleCacheStats } from "./wasm-module-cache";
import type { GpuDeviceState, KgpuHostStatus } from "./kgpu/kgpu-host";
import type { DirectSyscallCount } from "./kernel-protocol-shared";
import type { KmsDisplayGrid, KmsDisplayReportResult } from "./kernel";
import { existsSync, readFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { join, dirname, isAbsolute } from "node:path";
import { fileURLToPath } from "node:url";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import {
  MessageChannel as NodeMessageChannel,
  Worker as NodeThreadWorker,
  type Transferable,
} from "node:worker_threads";
import { BinaryNotFoundError, resolveBinary } from "./binary-resolver";
import { maybeDecompressImage } from "./vfs/vfs-image-transport";
import { NoValidOverlayGenerationError } from "./vfs/overlay-generation-selection";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import type {
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
  DestroyProgressEvent,
} from "./node-kernel-protocol";
import type { OwnedJobRead } from "./owned-jobs";
import { createOwnedJobLifetime } from "./owned-job-lifetime";
import type { ProcessSnapshot, SyscallTraceEvent } from "./kernel-worker";
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import type { LazyDownloadEvent } from "./vfs/lazy-download-event";
import { compiledWorkerEntryIsCurrent } from "./compiled-worker-entry";
import { nodeCompiledWorkerExecArgv } from "./worker-adapter";
import { createDestroyProgressFanout } from "./destroy-progress-fanout";
import {
  snapshotClosedLazyAssets,
  snapshotClosedLazyAssetSources,
  type ClosedLazyAsset,
  type ClosedLazyAssetSource,
} from "./vfs/closed-lazy-assets";
import {
  DEFAULT_MAX_PAGES,
  DEFAULT_MAX_WORKERS,
  WASM_PAGE_SIZE,
} from "./constants";
import type { MountSpec } from "./vfs/default-mounts";
import type { VfsDirEntrySnapshot, VfsPathStat } from "./vfs/vfs";
import { projectGuestTree } from "./vfs/guest-tree-projection";
import { awaitGracefulKernelRealmDestroyOutcome, PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS } from "./kernel-realm-destroy";
import { FILE_MODES } from "./generated/abi";
import {
  encodeClipboardText,
  type ClipboardOfferResult,
  type GuestClipboardResult,
} from "./clipboard";
import type { NodeSessionSeedTree } from "./vfs/default-mounts-node";
import type { InputEvent, InputSource } from "./input/input-source";
import { batchBySynReport } from "./input/input-batch";
import { DESKTOP_MEMORY_PROFILE, selectKernelMaxPages, selectRootfsMetadataBytes, selectVfsFileReadBytes } from "./runtime-memory-profile";
import type { ForkAddressSpaceCopy } from "./process-memory";
import {
  SdkToolDelegationService,
  validateSdkToolDelegationOptions,
  type SdkToolDelegationOptions,
} from "./sdk-tool-delegation";

export type { HttpRequest, HttpResponse };

function currentModuleDir(): string {
  if (typeof __dirname !== "undefined") return __dirname;
  return dirname(fileURLToPath(import.meta.url));
}

const MODULE_DIR = currentModuleDir();
// Worker teardown may spend 1.5s waking blocked guests and then give a
// suspended/slow PCM clock 2s to finish an orphaned close tail.
const DESTROY_REQUEST_TIMEOUT_MS = 5_000;
const DEFAULT_SSL_ENV = [
  "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
  "SSL_CERT_DIR=/etc/ssl/certs",
] as const;

export interface NodeKernelHostOptions {
  /**
   * The machine's memory-group budget: how many bytes all groups together
   * may reserve, and how many groups may exist. The kernel creates groups,
   * sizes them and decides who is a member; the embedder only provisions
   * this total, the way a virtual machine is given its RAM size. Defaults
   * to the desktop memory profile's budget.
   */
  memoryGroups?: MemoryGroupMachineOptions;
  /**
   * A module URL whose `createWebGL2Context()` returns `{ gl, canvas }`: the
   * WebGL 2 renderer of the kgpu GPU worker. Node has no WebGL 2 of its own,
   * so without one the machine has no renderer and kgpu context creation
   * answers ENODEV.
   */
  kgpuWebGL2Factory?: string;
  /**
   * Every machine is a kgpu display machine (the Rust GPU switch): KMS
   * presents through the GPU worker's presenter. This port, if given,
   * receives the presenter's frames (Task 8b) for an
   * `attachKgpuDisplaySink`; without it each frame is acknowledged as soon
   * as it is drawn.
   */
  displayPort?: MessagePort;
  /** Worker-owned remote UDP segment; a joiner transfers its native peer port. */
  remoteNetwork?: RemoteSegmentInit;
  /** Opt-in fixed-size image-file overwrites journaled at this absolute path. */
  experimentalFixedPersistencePath?: string;
  /** Opt-in resizable image-file persistence at this absolute journal path. */
  experimentalResizablePersistencePath?: string;
  kifsUpgradeProfile?: import("./vfs/overlay-generation-selection").SavedKifsProfile;
  journalEnabled?: boolean;
  requireExistingRootfsPersistence?: boolean;
  /** Maximum concurrent workers (default: 4) */
  maxWorkers?: number;
  /** Maximum wasm memory pages per process (default: 16384 = 1GB). Initial
   *  memory is smaller and grows on demand up to this cap. */
  maxPages?: number;
  kernelMaxPages?: number;
  rootfsMetadataBytes?: number;
  maxVfsFileReadBytes?: number;
  /**
   * Allocation-admission budget sampled from simultaneously live process
   * address spaces before each new allocation.
   *
   * A running guest can grow its own memory without a JavaScript callback, so
   * aggregate growth may cross this value until the next allocation observes
   * it. `maxPages` remains the hard per-process growth cap.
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
   * syscall through the kernel Worker. `KANDELO_DIRECT_SYSCALLS=0` also
   * turns it off.
   */
  directSyscalls?: boolean;
  /** Host default pthread slots when a wasm binary declares -1 (default: 16). */
  defaultThreadSlots?: number;
  /** Size of the data buffer for syscall data transfer (default: 65536).
   *  Increase for programs that do large pwrite() calls (e.g. InnoDB). */
  dataBufferSize?: number;
  /** Attach a real-TCP backend in the worker so wasm programs can dial
   *  external hosts via Node `net.Socket`. */
  enableTcpNetwork?: boolean;
  /**
   * Publish guest TCP listeners as native host ports when the configured
   * backend does not own them. Defaults to true. Set false to preserve
   * guest TCP and outbound networking in an isolated machine.
   */
  publishTcpListeners?: boolean;
  /**
   * Boot the machine with the internet egress link the browser host always
   * gives it (eth0 at 10.0.2.15/24 behind a NAT gateway), but with nothing
   * behind the gateway: connections beyond the machine fail with
   * EHOSTUNREACH and guest listeners are never published as host ports.
   * The host's network is never touched. For conformance
   * runs that must observe the browser's machine. Cannot be combined with
   * `enableTcpNetwork`.
   */
  offlineEgressLink?: boolean;
  /**
   * Boot the kernel in deterministic image-build mode: `CLOCK_REALTIME`
   * counts up from `epochSeconds` and every entropy read (`getrandom`,
   * `/dev/urandom`) draws from a stream seeded by `seed`. For image builders
   * only -- the kernels that run an installer inside an image being built --
   * so the image is a function of its inputs. Seeded entropy is public: an
   * image built this way must replace every secret on each machine's first
   * boot. See `crates/runtime-core/src/image_build_determinism.rs`.
   */
  imageBuildDeterminism?: ImageBuildDeterminism;
  /**
   * Processors the machine reports to its programs (`nproc`,
   * `sysconf(_SC_NPROCESSORS_ONLN)`, `sched_getaffinity`). Defaults to
   * `os.availableParallelism()`, the processors this Node process may run
   * worker threads on, so `make -j$(nproc)` runs one job per processor. An
   * image builder (`imageBuildDeterminism`) defaults to one: like its clock
   * and entropy, what it reports must not depend on the building machine.
   */
  cpuCount?: number;
  /**
   * Memory and load the machine reports through `sysinfo` (and so
   * `sysconf(_SC_PHYS_PAGES)`), in place of this host's current figures
   * from `os.totalmem()`, `os.freemem()` and `os.loadavg()`, which it
   * reports by default. An image builder (`imageBuildDeterminism`) reports
   * none, so its `sysinfo` fails with ENOSYS: what it reports must not
   * depend on the building machine.
   */
  machineUsage?: MachineUsage;
  /** Called when a process writes to stdout */
  onStdout?: (pid: number, data: Uint8Array) => void;
  /** Called when a process writes to stderr */
  onStderr?: (pid: number, data: Uint8Array) => void;
  /** Called for host-runtime diagnostics that are not guest stderr. */
  onHostDiagnostic?: (diagnostic: HostDiagnostic) => void;
  /**
   * The kgpu device's state after a reset (Rust GPU slice 6 ruling H9).
   * Mirrors `BrowserKernelOptions.onGpuDeviceState`.
   */
  onGpuDeviceState?: (state: GpuDeviceState) => void;
  /** Called as lazy VFS files or trees are fetched on demand. */
  onLazyDownload?: (event: LazyDownloadEvent) => void;
  /** Called when a process writes PTY output */
  onPtyOutput?: (pid: number, data: Uint8Array) => void;
  /** Called when a process is spawned, execs a new program, or exits.
   *  Used by Inspector-style UIs to refresh their process table without
   *  polling. Kernel-internal fork and posix_spawn events carry `ppid`;
   *  the synthetic root spawn does not. */
  onProcessEvent?: (event: { kind: "spawn" | "exec" | "exit"; pid: number; ppid?: number; exitStatus?: number }) => void;
  /** Selected at normal init; install before boot/spawn. Scalar retirement
   * observation only, not native Worker closure or GC. */
  onProcessGenerationEvent?: (event: ProcessGenerationEvent) => void;
  /**
   * Opt in to mount-based VFS for this kernel boot.
   *
   *   - `"default"` — load `<repoRoot>/host/wasm/rootfs.kandelo-disk`, falling back
   *     to the resolver-managed `programs/rootfs.kandelo-disk` artifact, and apply
   *     `DEFAULT_MOUNT_SPEC` via `resolveForNode`. The kernel parses the
   *     image and serves `/` and the scratch mounts (`/tmp` etc.) itself;
   *     the worker's `VirtualPlatformIO` holds only host-backed mounts
   *     beneath `/`, if any.
   *   - `ArrayBuffer | Uint8Array` — use the supplied image bytes
   *     instead of reading from disk. Same mount spec applied.
   *   - `undefined` (default) — use raw `NodePlatformIO` (every host
   *     path reachable). Preserves the behaviour from before mount-based
   *     VFS for the direct-host-fs callers (demos, scripts) that haven't migrated
   *     to a VFS-only world yet.
   */
  rootfsImage?: "default" | ArrayBuffer | Uint8Array;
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
  /**
   * Run the listed guest SDK programs (compiler, linker, archiver, symbol
   * lister) as the build machine's native SDK tool when every path they use
   * is on a host-backed `extraMounts` entry. Off by default; Node only. A
   * delegated tool acts with this process's permissions on those mounts.
   * See docs/sdk-guide.md, "Running SDK tools natively".
   */
  sdkToolDelegation?: SdkToolDelegationOptions;
  /** Absolute path to a decoded, quiescent image read in bounded pages. */
  rootfsImageFile?: string;
  /** Identity of an explicitly selected disposable KIFS v3 volume at rootfsImageFile. */
  experimentalKifsV3Identity?: string;
  /** Optional chunk hashes from a verified staged image. */
  rootfsImageIntegrity?: OpfsImageIntegrity;
  rootfsPersistentImageBinding?: PersistentImageReadBinding;
  /** Exact image/scratch mount contract. Requires an image byte or file source. */
  rootfsMountSpec?: readonly MountSpec[];
  /**
   * Resolve relative lazy URLs embedded in rootfsImage before transport.
   * This is the Node peer of BrowserKernel's lazyUrlBase contract.
   */
  rootfsLazyUrlBase?: string;
  /**
   * Resolve every image-owned lazy address (`binaries/programs/...`,
   * `kandelo-lazy:programs/...`) to its package member under this absolute
   * directory URL before transport. The Node peer of BrowserKernel's
   * lazyAssetDirectory contract; useful with `rootfsLazyAssets`, whose
   * entries are keyed by canonical HTTPS URLs.
   */
  rootfsLazyAssetDirectory?: string;
  /**
   * Exhaustive exact URL-to-byte transport for lazy entries in rootfsImage.
   * Intended for offline and pre-publication acceptance: when set, unbound
   * URLs fail instead of falling through to ambient network fetch.
   */
  rootfsLazyAssets?: readonly ClosedLazyAsset[];
  /** Closed source metadata fetched and verified only on first VFS use. */
  rootfsLazyAssetSources?: readonly ClosedLazyAssetSource[];
  extraMounts?: Array<{
    mountPoint: string;
    hostPath: string;
    readonly?: boolean;
    /** Caller guarantees that no external native writer can race this mount. */
    exclusiveNativeWriters?: boolean;
    /** Native files also keep the guest's permission bits. */
    nativePermissions?: boolean;
    /** Virtual owner for existing host-backed mount entries. Defaults to root. */
    uid?: number;
    /** Virtual group for existing host-backed mount entries. Defaults to root. */
    gid?: number;
    /**
     * When `hostPath` does not exist, create it before boot from the image's
     * directory at `mountPoint`, so the tree the image holds there is served
     * from the host instead (for example, so SDK tool delegation reaches it).
     * Every entry must be owned by `uid`/`gid`; set-ID bits, devices, FIFOs
     * and sockets are refused. The parent of `hostPath` must exist, and
     * must be case-sensitive if the tree has names that differ only in case.
     * An existing `hostPath` is mounted as it is. See docs/sdk-guide.md,
     * "Compiling against files in the image".
     */
    seedFromImage?: boolean;
  }>;
  /**
   * Seed an existing per-boot scratch mount from an absolute, quiescent host
   * directory.
   *
   * Initialization copies each tree before the worker publishes readiness and
   * never writes changes back. Destinations must be strict descendants of a
   * declared scratch mount. The source must remain quiescent until init()
   * resolves.
   */
  sessionSeedTrees?: readonly NodeSessionSeedTree[];
}

export interface SpawnOptions {
  /**
   * Start this root in a memory group: `{ create }` makes a new group for
   * it, `{ name }` joins a live one. The host relays the request with the
   * root's own credentials and the kernel decides. A guest does the same
   * for its own launches with `kandelo-memgroup`. Descendants with a grouped
   * build stay in the group.
   */
  memoryGroup?: MemoryGroupLaunch;
  /** Own this process and its descendants as one cancellable command family. */
  ownedJob?: { id: string; timeoutMs: number };
  env?: string[];
  cwd?: string;
  /** Initial real/effective user ID for the process. */
  uid?: number;
  /** Initial real/effective group ID for the process. */
  gid?: number;
  /** Finite stdin buffer. If omitted for a non-PTY spawn without onStarted,
   * stdin defaults to an immediate EOF. */
  stdin?: Uint8Array;
  /**
   * Accepted for compatibility and ignored: the kernel worker compiles every
   * program through its own content-addressed module cache.
   */
  programModule?: WebAssembly.Module;
  pty?: boolean;
  /** Initial PTY winsize. Applied before the wasm program starts so the
   *  first TIOCGWINSZ returns the correct cols/rows. */
  ptyCols?: number;
  ptyRows?: number;
  /** Limit heap growth to protect thread channel pages */
  maxAddr?: number;
  /** Called after the process has been created and started. When this is set
   * and no stdin buffer is supplied, stdin remains open for appendStdinData(). */
  onStarted?: (pid: number) => void | Promise<void>;
}

export class NodeKernelHost {
  private worker!: NodeThreadWorker;
  /**
   * The Worker supervisor, the kernel Worker's sibling: it owns every
   * process and pthread Worker, so it sees one die even while the kernel
   * Worker is blocked on the kernel lock (host/src/worker-supervisor.ts).
   * It lives exactly as long as the kernel Worker.
   */
  private supervisor: NodeThreadWorker | null = null;
  private workerStarted = false;
  /** Monotonic within this host instance; distinct from per-realm image IDs. */
  private processGenerationRealm = 0;
  private ownedJobLifetime = createOwnedJobLifetime(true);
  private shuttingDown = false;
  private persistenceShutdownFailure: string | null = null;
  private initialized = false;
  private linuxService?: Promise<LinuxService>;
  private sdkToolDelegation?: Promise<SdkToolDelegationService>;
  private pendingRequests = new Map<number, { resolve: (val: any) => void; reject: (err: Error) => void }>();
  private exitResolvers = new Map<number, {
    resolve: (status: number) => void;
    reject: (error: Error) => void;
  }>();
  private kernelFatalError: Error | null = null;
  private kernelWorkerExitExpected = false;
  private workerTermination: Promise<number> | null = null;
  private unclaimedExitStatuses = new Map<number, { status: number; sequence: number }>();
  private exitSequence = 0;
  private _nextRequestId = 1;
  /**
   * Kandelo exchange: offer files to the guest and receive what it
   * publishes. The same interface on Node.js and in the browser.
   */
  readonly exchange: ExchangeController = new ExchangeController({
    request: (request) => {
      const requestId = this._nextRequestId++;
      return this.request(requestId, { type: "exchange_request", requestId, request });
    },
    // ArrayBuffers are transferable under both the DOM and worker_threads types.
    sendRange: (message, transfer) => this.sendToWorker(message, transfer as unknown as Parameters<NodeKernelHost["sendToWorker"]>[1]),
  });
  private options: NodeKernelHostOptions;
  private lazyDownloadListeners = new Set<(event: LazyDownloadEvent) => void>();
  private destroyProgress = createDestroyProgressFanout();
  private vfsChangeListeners = new Map<string, Set<(event: VfsChangeEvent) => void>>();

  constructor(options?: NodeKernelHostOptions) {
    this.options = options ?? {};
  }

  /** Initialize the kernel by spawning a dedicated worker_thread */
  async init(kernelWasmBytes?: ArrayBuffer): Promise<void> {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.ownedJobLifetime.token.closed) throw new Error("Previous kernel worker namespace is still active");
    const persistentImageBinding = this.options.rootfsPersistentImageBinding === undefined
      ? undefined : snapshotPersistentImageReadBinding(this.options.rootfsPersistentImageBinding);
    if (persistentImageBinding !== undefined
      && (this.options.rootfsImageFile === undefined || this.options.rootfsImageIntegrity !== undefined)) {
      throw new Error("persistent image binding requires an uncached file source without whole-image integrity metadata");
    }
    if (this.options.rootfsImageFile !== undefined && this.options.rootfsImage !== undefined) {
      throw new Error("rootfs image cannot have both file and in-memory sources");
    }
    if (this.options.sdkToolDelegation !== undefined) {
      validateSdkToolDelegationOptions(this.options.sdkToolDelegation);
    }
    if (this.options.rootfsImageFile !== undefined && !isAbsolute(this.options.rootfsImageFile)) {
      throw new Error("rootfs image file path must be absolute");
    }
    if (this.options.rootfsImageIntegrity !== undefined
      && (this.options.rootfsImageFile === undefined
        || !isStagedRootfsImageIntegrity(this.options.rootfsImageIntegrity))) {
      throw new Error("rootfs image file integrity metadata is invalid");
    }
    const wasmBytes = kernelWasmBytes ?? loadKernelWasm();
    const rootfsImage = resolveRootfsImage(this.options.rootfsImage);
    if (this.options.enableTcpNetwork && this.options.offlineEgressLink) {
      throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a machine has one egress link");
    }
    const hasRootfsImage = rootfsImage !== null || this.options.rootfsImageFile !== undefined;
    if (this.options.rootfsLazyAssets !== undefined && !hasRootfsImage) {
      throw new Error("rootfsLazyAssets requires rootfsImage");
    }
    if (this.options.rootfsLazyAssetSources !== undefined && !hasRootfsImage) {
      throw new Error("rootfsLazyAssetSources requires rootfsImage");
    }
    if (
      this.options.rootfsLazyAssets !== undefined &&
      this.options.rootfsLazyAssetSources !== undefined
    ) {
      throw new Error("rootfs lazy bytes and on-demand sources are mutually exclusive");
    }
    if (this.options.rootfsLazyUrlBase !== undefined && !hasRootfsImage) {
      throw new Error("rootfsLazyUrlBase requires rootfsImage");
    }
    if (this.options.rootfsMountSpec !== undefined && !hasRootfsImage) {
      throw new Error("rootfsMountSpec requires rootfsImage");
    }
    if (this.options.experimentalFixedPersistencePath !== undefined && !hasRootfsImage) {
      throw new Error("experimentalFixedPersistencePath requires rootfsImage");
    }
    if (this.options.experimentalResizablePersistencePath !== undefined && !hasRootfsImage) {
      throw new Error("experimentalResizablePersistencePath requires rootfsImage");
    }
    if (this.options.experimentalFixedPersistencePath !== undefined
      && this.options.experimentalResizablePersistencePath !== undefined) {
      throw new Error("fixed and resizable persistence modes are mutually exclusive");
    }
    if (this.options.rootfsLazyUrlBase === "") {
      throw new Error("rootfsLazyUrlBase must not be empty");
    }
    if (this.options.rootfsLazyAssetDirectory !== undefined) {
      if (!hasRootfsImage) {
        throw new Error("rootfsLazyAssetDirectory requires rootfsImage");
      }
      // Validates an absolute directory URL, as the worker will use it.
      resolveImageOwnedLazyAsset(this.options.rootfsLazyAssetDirectory, "kandelo-lazy:programs/probe");
    }
    const rootfsLazyAssets = this.options.rootfsLazyAssets === undefined
      ? undefined
      : snapshotClosedLazyAssets(this.options.rootfsLazyAssets);
    const rootfsLazyAssetSources = this.options.rootfsLazyAssetSources === undefined
      ? undefined
      : snapshotClosedLazyAssetSources(this.options.rootfsLazyAssetSources);
    const sessionSeedTrees = this.options.sessionSeedTrees?.map(
      (seed) => ({
        sourcePath: seed.sourcePath,
        destinationPath: seed.destinationPath,
      }),
    );
    if (
      sessionSeedTrees !== undefined
      && sessionSeedTrees.length > 0
      && !hasRootfsImage
    ) {
      throw new Error("sessionSeedTrees requires rootfsImage");
    }

    await this.seedMountsFromImage(wasmBytes);

    if (this.processGenerationRealm === Number.MAX_SAFE_INTEGER) {
      throw new RangeError("process observation realm space exhausted");
    }
    const observationRealm = ++this.processGenerationRealm;
    this.worker = spawnHostWorkerThread();
    const supervisor = spawnHostWorkerThread("node-worker-supervisor-entry");
    this.supervisor = supervisor;
    const supervisorChannel = new NodeMessageChannel();
    supervisor.postMessage(
      { type: "kandelo_worker_supervisor", port: supervisorChannel.port2 },
      [supervisorChannel.port2],
    );
    this.ownedJobLifetime = createOwnedJobLifetime();
    const jobLifetime = this.ownedJobLifetime;
    const worker = this.worker;
    this.persistenceShutdownFailure = null;
    const observationWorker = worker;
    this.workerStarted = true;
    this.shuttingDown = false;
    this.kernelWorkerExitExpected = false;
    this.workerTermination = null;

    this.worker.on("message", (msg: KernelToMainMessage) => {
      if (msg.type === "process_generation_event"
          && (this.worker !== observationWorker || !this.workerStarted)) return;
      this.handleWorkerMessage(msg, observationRealm);
    });
    this.worker.on("error", (err) => {
      const error = err instanceof Error ? err : new Error(String(err));
      this.failKernelHost(error);
      const diagnostic: HostDiagnostic = {
        pid: 0,
        source: "kernel worker",
        message: `[NodeKernelHost] kernel worker error: ${error.message}`,
      };
      // A worker-level error cannot send a typed message itself. Preserve the
      // same callback contract and a visible default without treating the
      // failure as guest stderr.
      console.error(diagnostic.message);
      try {
        this.options.onHostDiagnostic?.(diagnostic);
      } catch (callbackError) {
        console.error("[NodeKernelHost] onHostDiagnostic callback failed:", callbackError);
      }
    });
    // The supervisor fails with the machine: without it no process Worker
    // can start or be watched.
    const supervisorFailed = (reason: string): void => {
      if (this.supervisor !== supervisor || this.kernelWorkerExitExpected || this.kernelFatalError !== null) return;
      const error = new Error(`Worker supervisor ${reason}`);
      this.failKernelHost(error);
      console.error(`[NodeKernelHost] ${error.message}`);
      this.kernelWorkerExitExpected = true;
      void this.terminateWorker().catch(() => {});
    };
    supervisor.on("error", (err) => supervisorFailed(`error: ${err instanceof Error ? err.message : String(err)}`));
    supervisor.on("exit", (code) => supervisorFailed(`exited unexpectedly (code ${code})`));
    this.worker.on("exit", (code) => {
      jobLifetime.close();
      // The supervisor's Workers belong to this machine: end them with it.
      if (this.supervisor === supervisor) {
        this.supervisor = null;
        void supervisor.terminate();
      }
      if (this.worker !== worker) return;
      this.workerStarted = false;
      this.initialized = false;
      if (this.kernelWorkerExitExpected || this.kernelFatalError !== null) {
        return;
      }
      const error = new Error(
        `Kernel worker exited unexpectedly (code ${code})`,
      );
      this.failKernelHost(error);
      const diagnostic: HostDiagnostic = {
        pid: 0,
        source: "kernel worker",
        message: `[NodeKernelHost] ${error.message}`,
      };
      console.error(diagnostic.message);
      try {
        this.options.onHostDiagnostic?.(diagnostic);
      } catch (callbackError) {
        console.error(
          "[NodeKernelHost] onHostDiagnostic callback failed:",
          callbackError,
        );
      }
    });

    // Send init and wait for ready. A typed init_error is required here
    // because an async handler rejection does not reliably terminate a worker.
    try {
      await new Promise<void>((resolve, reject) => {
        let settled = false;
        const cleanup = () => {
          this.worker.removeListener("message", readyHandler);
          this.worker.removeListener("error", errorHandler);
          this.worker.removeListener("exit", exitHandler);
        };
        const settle = (fn: () => void) => {
          if (settled) return;
          settled = true;
          cleanup();
          fn();
        };
        const readyHandler = (msg: KernelToMainMessage) => {
          if (msg.type === "ready") {
            if (this.kernelFatalError !== null) {
              settle(() => reject(this.kernelFatalError!));
            } else {
              settle(resolve);
            }
          } else if (msg.type === "init_error") {
            settle(() =>
              reject(msg.recovery === "no-valid-overlay-generation"
                ? new NoValidOverlayGenerationError()
                : new Error(`Kernel worker init failed: ${msg.error}`))
            );
          } else if (msg.type === "kernel_fatal") {
            settle(() =>
              reject(
                this.kernelFatalError
                  ?? new Error(`Kernel worker failed: ${msg.error}`),
              )
            );
          }
        };
        const errorHandler = (err: Error) => {
          settle(() => reject(err));
        };
        const exitHandler = (code: number) => {
          settle(() =>
            reject(
              this.kernelFatalError
                ?? new Error(`kernel worker exited before ready (code ${code})`),
            )
          );
        };
        this.worker.on("message", readyHandler);
        this.worker.once("error", errorHandler);
        this.worker.once("exit", exitHandler);

        const maxWorkers = this.options.maxWorkers ?? DEFAULT_MAX_WORKERS;
        const maxPages = this.options.maxPages ?? DEFAULT_MAX_PAGES;
        const maxProcessMemoryBytes =
          this.options.maxProcessMemoryBytes
          ?? maxWorkers * maxPages * WASM_PAGE_SIZE;
        const initMsg: MainToKernelMessage = {
          type: "init",
          observeProcessGenerations: typeof this.options.onProcessGenerationEvent === "function",
          remoteNetwork: this.options.remoteNetwork,
          kernelWasmBytes: wasmBytes,
          supervisorPort: supervisorChannel.port1,
          config: {
            memoryGroups: {
              totalBytes: this.options.memoryGroups?.totalBytes ?? DESKTOP_MEMORY_PROFILE.memoryGroupTotalBytes,
              maximumGroups: this.options.memoryGroups?.maximumGroups ?? DESKTOP_MEMORY_PROFILE.memoryGroupMaximumGroups,
            },
            kgpuWebGL2Factory: this.options.kgpuWebGL2Factory,
            ...(this.options.displayPort === undefined ? {} : { displayPort: this.options.displayPort }),
            maxWorkers,
            maxPages,
            rootfsMetadataBytes: selectRootfsMetadataBytes(this.options.rootfsMetadataBytes, this.options.kernelMaxPages),
            maxVfsFileReadBytes: selectVfsFileReadBytes(this.options.maxVfsFileReadBytes, this.options.kernelMaxPages),
            ...(this.options.kernelMaxPages === undefined ? {} : {
              kernelMaxPages: selectKernelMaxPages(this.options.kernelMaxPages),
            }),
            maxProcessMemoryBytes,
            forkCopy: this.options.forkCopy,
            ...(this.options.directSyscalls === undefined ? {} : { directSyscalls: this.options.directSyscalls }),
            defaultThreadSlots: this.options.defaultThreadSlots,
            dataBufferSize: this.options.dataBufferSize ?? 65536,
            useSharedMemory: true,
            imageBuildDeterminism: validImageBuildDeterminism(
              this.options.imageBuildDeterminism,
            ),
            cpuCount: this.options.cpuCount
              ?? (this.options.imageBuildDeterminism === undefined ? availableParallelism() : 1),
            machineUsage: this.options.machineUsage
              ?? (this.options.imageBuildDeterminism === undefined ? "host" : undefined),
            exchangeByteLimit: exchangeByteLimit(DEFAULT_KERNEL_MAX_PAGES),
            exchangeActivation: this.options.exchange?.activation ?? "on-demand",
          },
          rootfsImage: rootfsImage ?? undefined,
          rootfsImageFile: this.options.rootfsImageFile,
          experimentalKifsV3Identity: this.options.experimentalKifsV3Identity,
          rootfsImageIntegrity: this.options.rootfsImageIntegrity,
          rootfsPersistentImageBinding: persistentImageBinding,
          rootfsMountSpec: this.options.rootfsMountSpec === undefined
            ? undefined
            : this.options.rootfsMountSpec.map((mount) => ({ ...mount })),
          experimentalFixedPersistencePath: this.options.experimentalFixedPersistencePath,
          experimentalResizablePersistencePath: this.options.experimentalResizablePersistencePath,
          kifsUpgradeProfile: this.options.kifsUpgradeProfile,
          journalEnabled: this.options.journalEnabled,
          requireExistingRootfsPersistence: this.options.requireExistingRootfsPersistence,
          rootfsLazyUrlBase: this.options.rootfsLazyUrlBase,
          rootfsLazyAssetDirectory: this.options.rootfsLazyAssetDirectory,
          rootfsLazyAssets,
          rootfsLazyAssetSources,
          extraMounts: this.options.extraMounts?.map(({ seedFromImage: _seed, ...mount }) => mount),
          sessionSeedTrees,
          enableTcpNetwork: this.options.enableTcpNetwork,
          publishTcpListeners: this.options.publishTcpListeners,
          offlineEgressLink: this.options.offlineEgressLink,
        };
        const transfer: Transferable[] = [
          supervisorChannel.port1,
          ...(this.options.remoteNetwork?.role === "joiner"
            ? [this.options.remoteNetwork.peer.port as import("node:worker_threads").MessagePort]
            : []),
          ...(rootfsLazyAssets ?? []).map(
            (asset) => asset.bytes.buffer as ArrayBuffer,
          ),
        ];
        if (this.options.displayPort !== undefined) {
          transfer.push(this.options.displayPort as unknown as import("node:worker_threads").MessagePort);
        }
        this.worker.postMessage(initMsg, transfer);
      });
      this.initialized = true;
      const linux = this.options.linux;
      if (linux) {
        const settings = linux === true ? {} : linux;
        if (settings.engine) {
          this.linuxService = startLinuxService(settings, nodeLinuxEngine,
            (address, port, accept) => this.serveHostTcp(address, port, accept));
        } else {
          const worker = spawnHostWorkerThread("node-linux-worker-entry");
          this.linuxService = startLinuxWorkerService({
            initialize: (data, ports) => worker.postMessage(data, ports as unknown as Transferable[]),
            onFailure: fail => {
              worker.once("error", fail);
              worker.once("exit", code => fail(new Error(`The Linux worker exited with status ${code}`)));
            },
            terminate: async () => { await worker.terminate(); },
          }, settings, (address, port, socket) => this.registerHostTcpService(
            address, port, socket,
          ), this.options.offlineEgressLink ? undefined : {});
        }
        await this.linuxService;
      }
      const delegation = this.options.sdkToolDelegation;
      if (delegation) {
        this.sdkToolDelegation = SdkToolDelegationService.start(this, delegation, this.options.extraMounts ?? []);
        await this.sdkToolDelegation;
      }
    } catch (error) {
      // WHY: a worker that rejected initialization owns no usable kernel and
      // must not remain alive as a half-initialized hidden resource.
      this.linuxService = undefined;
      this.sdkToolDelegation = undefined;
      this.kernelWorkerExitExpected = true;
      await this.terminateWorker().catch(() => {});
      throw error;
    }
  }

  /**
   * Spawn a new process. Returns a promise that resolves with the exit code.
   */
  async spawn(
    programBytes: ArrayBuffer,
    argv: string[],
    options?: SpawnOptions,
  ): Promise<number> {
    const { exit } = await this.spawnProgram({ programBytes }, argv, options);
    return exit;
  }

  /**
   * Spawn a process whose executable already lives in the worker-owned VFS.
   * This mirrors BrowserKernel.spawnFromVfs(): no executable bytes cross the
   * main-thread/worker boundary, and a missing VFS path fails rather than
   * consulting an ambient host path.
   */
  async spawnFromVfs(
    programPath: string,
    argv: string[],
    options?: SpawnOptions,
  ): Promise<{ pid: number; exit: Promise<number> }> {
    return this.spawnProgram({ programPath }, argv, options);
  }

  private async spawnProgram(
    program: { programBytes: ArrayBuffer } | { programPath: string },
    argv: string[],
    options?: SpawnOptions,
  ): Promise<{ pid: number; exit: Promise<number> }> {
    const requestId = this._nextRequestId++;
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const stdin =
      options?.stdin ??
      (!options?.pty && !options?.onStarted ? new Uint8Array() : undefined);

    const pid = await this.request(requestId, {
      type: "spawn",
      ownedJob: options?.ownedJob,
      ...(options?.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
      requestId,
      ...program,
      // Avoid forwarding externally compiled WebAssembly.Module objects through
      // the main thread -> kernel worker -> process worker chain. Reusing that
      // two-hop clone with SpiderMonkey's shared-memory worker runtime can leave
      // later process workers stuck before exit. The option remains an API hint;
      // the dedicated kernel worker compiles every program through its own
      // content-addressed cache and passes modules across a single worker
      // boundary.
      argv,
      env: mergeEnv(options?.env ?? []),
      cwd: options?.cwd,
      uid: options?.uid,
      gid: options?.gid,
      pty: options?.pty,
      ptyCols: options?.ptyCols,
      ptyRows: options?.ptyRows,
      stdin,
      maxAddr: options?.maxAddr,
    }) as number;

    const unclaimedExitStatus = this.unclaimedExitStatuses.get(pid);
    if (
      unclaimedExitStatus !== undefined &&
      unclaimedExitStatus.sequence > spawnStartedBeforeExitSequence
    ) {
      this.unclaimedExitStatuses.delete(pid);
    } else if (unclaimedExitStatus !== undefined) {
      // Defensively discard a stale unclaimed exit for this numeric identity.
      // The current kernel never reuses task IDs, so a nonmatching sequence is
      // host bookkeeping from an obsolete generation, not this spawn's exit.
      this.unclaimedExitStatuses.delete(pid);
    }
    const exit = unclaimedExitStatus !== undefined &&
      unclaimedExitStatus.sequence > spawnStartedBeforeExitSequence
      ? Promise.resolve(unclaimedExitStatus.status)
      : new Promise<number>((resolve, reject) => {
          if (this.kernelFatalError !== null) {
            reject(this.kernelFatalError);
            return;
          }
          this.exitResolvers.set(pid, { resolve, reject });
        });

    this.options.onProcessEvent?.({ kind: "spawn", pid });

    // Process is now running
    if (options?.onStarted) {
      await options.onStarted(pid);
    }

    return { pid, exit };
  }

  /** Append data to a process's stdin buffer (process sees more data, no EOF) */
  appendStdinData(pid: number, data: Uint8Array): void {
    this.sendToWorker({ type: "append_stdin_data", pid, data });
  }

  /** Set a process's stdin data (complete buffer with implicit EOF) */
  setStdinData(pid: number, data: Uint8Array): void {
    this.sendToWorker({ type: "set_stdin_data", pid, data });
  }

  /** Write data to the PTY master for a process */
  ptyWrite(pid: number, data: Uint8Array): void {
    this.sendToWorker({ type: "pty_write", pid, data });
  }

  /** Resize the PTY for a process */
  ptyResize(pid: number, rows: number, cols: number): void {
    this.sendToWorker({ type: "pty_resize", pid, rows, cols });
  }

  /** Pick a currently live in-kernel listener for a protected protocol client. */
  async pickListenerTarget(
    port: number,
  ): Promise<{ pid: number; fd: number } | null> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, {
      type: "pick_listener_target",
      requestId,
      port,
    }) as Promise<{ pid: number; fd: number } | null>;
  }

  /** Inject a host-owned connection into an in-kernel listener. */
  async injectConnection(
    pid: number,
    listenerFd: number,
    peerAddr: [number, number, number, number] = [127, 0, 0, 1],
    peerPort = 0,
  ): Promise<number> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, {
      type: "inject_connection",
      requestId,
      pid,
      fd: listenerFd,
      peerAddr,
      peerPort,
    }) as Promise<number>;
  }

  /** Write exact bytes to a host-owned kernel pipe. */
  async pipeWrite(
    pid: number,
    pipeIdx: number,
    data: Uint8Array,
  ): Promise<number> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, {
      type: "pipe_write",
      requestId,
      pid,
      pipeIdx,
      data,
    }) as Promise<number>;
  }

  /** Read one bounded chunk from a host-owned kernel pipe. */
  async pipeRead(pid: number, pipeIdx: number): Promise<Uint8Array | null> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, {
      type: "pipe_read",
      requestId,
      pid,
      pipeIdx,
    }) as Promise<Uint8Array | null>;
  }

  pipeCloseWrite(pid: number, pipeIdx: number): void {
    this.sendToWorker({ type: "pipe_close_write", pid, pipeIdx });
  }

  pipeCloseRead(pid: number, pipeIdx: number): void {
    this.sendToWorker({ type: "pipe_close_read", pid, pipeIdx });
  }

  async pipeIsWriteOpen(pid: number, pipeIdx: number): Promise<boolean> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, {
      type: "pipe_is_write_open",
      requestId,
      pid,
      pipeIdx,
    }) as Promise<boolean>;
  }

  wakeBlockedReaders(pipeIdx: number): void {
    this.sendToWorker({ type: "wake_blocked_readers", pipeIdx });
  }

  wakeBlockedWriters(pipeIdx: number): void {
    this.sendToWorker({ type: "wake_blocked_writers", pipeIdx });
  }

  /**
   * Report the display a CRTC is shown on. Mirrors
   * `BrowserKernel.kmsSetDisplaySize`: the kernel derives the connector's
   * PREFERRED mode (so mode-picking clients see it) and, when an
   * OffscreenCanvas polyfill provides a real canvas, the `webgl2-scanout`
   * presenter draws at the resolved display size.
   */
  kmsSetDisplaySize(
    crtcId: number,
    width: number,
    height: number,
    physicalMm?: { width: number; height: number },
    grid?: KmsDisplayGrid,
  ): Promise<KmsDisplayReportResult | undefined> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, {
      type: "kms_set_display_size", crtcId, width, height, physicalMm, grid, requestId,
    });
  }

  /**
   * Register a stats SAB for KMS CRTC `crtcId` without binding a
   * scanout canvas. The worker still writes `commit_count` and
   * `last_frame_us` into slots 5/6 each vblank tick.
   */
  kmsAttachStats(crtcId: number, stats: SharedArrayBuffer): void {
    this.sendToWorker({ type: "kms_attach_stats", crtcId, stats });
  }

  /**
   * Push one evdev record into the kernel's `/dev/input/event{0,1}`
   * ring. Mirrors `BrowserKernel.injectInputEvent`. The Node host
   * doesn't have a DOM source; tests drive evdev traffic directly
   * via this entry point.
   */
  injectInputEvent(
    device: 0 | 1,
    ev_type: number,
    code: number,
    value: number,
  ): void {
    this.sendToWorker({
      type: "input_event_inject",
      device,
      ev_type,
      code,
      value,
    });
  }

  /**
   * Push a whole `SYN_REPORT` frame of evdev records to the worker in one
   * message, so the worker runs a single kernel entry and wake scan for
   * the frame. Mirrors `BrowserKernel.injectInputEventBatch`.
   */
  injectInputEventBatch(records: InputEvent[]): void {
    if (records.length === 0) return;
    this.sendToWorker({ type: "input_event_batch_inject", records });
  }

  /**
   * Set the absolute input producer's coordinate extent so EVIOCGABS
   * on `/dev/input/event1` reports the right `ABS_X.maximum` /
   * `ABS_Y.maximum`. The default extent is 65536×65536; display setup,
   * pane resizing, and guest modesets never overwrite producer bounds.
   * Mirrors `BrowserKernel.setInputCanvasDims`.
   */
  setInputCanvasDims(width: number, height: number): void {
    this.sendToWorker({ type: "set_input_canvas_dims", width, height });
  }

  /**
   * Wire an `InputSource` into the kernel: sets canvas dims, then
   * starts the source with a dispatch callback that funnels each
   * emitted record through `injectInputEvent`. Mirrors
   * `BrowserKernel.attachInputSource` — dual-host parity per
   * CLAUDE.md §"Two hosts".
   *
   * On the Node host the source is typically a `NodeInputSource`
   * (no-op) so the init path is symmetric with the browser; tests
   * call `injectInputEvent` directly afterwards.
   */
  private attachedInputSource: InputSource | null = null;

  attachInputSource(
    source: InputSource,
    dims: { width: number; height: number },
  ): void {
    // Stop and replace any previously attached source (dual-host parity with
    // BrowserKernel); NodeInputSource.stop() is a no-op today, but keeping
    // the lifecycle symmetric avoids a divergence when a real Node source
    // (e.g. a TTY capture) is added.
    this.attachedInputSource?.stop();
    this.attachedInputSource = source;
    this.setInputCanvasDims(dims.width, dims.height);
    source.start(
      batchBySynReport((records) => this.injectInputEventBatch(records)),
    );
  }

  /**
   * Send an HTTP request to a server running inside the kernel and return
   * the parsed response. Bypasses real TCP by using the kernel's injected
   * connection path directly. Prototype API.
   *
   * With `options.hostname`, use this machine's Kandelo session TCP network
   * instead. External physical-host destinations are not accepted by that path.
   *
   * The in-kernel server must already be listening on `port`. Each call
   * opens a fresh injected connection.
   */
  async fetchInKernel(
    port: number,
    request: HttpRequest,
    options?: { timeoutMs?: number; maxResponseBytes?: number; hostname?: string },
  ): Promise<HttpResponse> {
    const requestId = this._nextRequestId++;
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

  /**
   * Read the kernel's per-process fork counter. Used by the spawn
   * regression tests to assert a SYS_SPAWN call didn't fall back to
   * fork — `getForkCount(parent)` should return the same value before
   * and after a `posix_spawn`.
   *
   * Returns `u64::MAX` (as `bigint`) if the pid does not exist; callers
   * should compare against an explicit before-value.
   */
  async getForkCount(pid: number): Promise<bigint> {
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "get_fork_count",
      requestId,
      pid,
    });
    return typeof result === "bigint" ? result : BigInt(result as number);
  }

  /**
   * Return the kernel Wasm instance's current size in 64 KiB pages.
   * This is kernel allocator telemetry, not guest process memory.
   */
  async getKernelMemoryPages(): Promise<number> {
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "get_kernel_memory_pages",
      requestId,
    });
    if (!Number.isSafeInteger(result) || result < 0) {
      throw new Error(`kernel worker returned an invalid memory-page count: ${String(result)}`);
    }
    return result;
  }

  /** Read independent admission/backing counters for this machine's opted-in
   * group. Null means no group has been created; this never reserves memory.
   * Physical extent is capacity, not resident memory or per-process usage.
   * Rejects with EAGAIN if the guest allocator is busy; callers may retry. */
  /** One copied record per live memory group, in the kernel's id order, or
   * an empty list. A read creates nothing. */
  async getMemoryGroupUsage(): Promise<readonly MemoryGroupUsage[]> {
    const requestId = this._nextRequestId++;
    return validateMemoryGroupUsageList(await this.request(requestId, {
      type: "get_memory_group_usage", requestId,
    }));
  }

  async getStorageMetadataMemoryUsage(): Promise<StorageMemoryUsage> {
    const requestId = this._nextRequestId++;
    return validateStorageMemoryUsage(await this.request(requestId, {
      type: "get_storage_metadata_memory_usage", requestId,
    }));
  }

  /**
   * Counters of the kernel worker's content-addressed compiled-module cache:
   * compilations, reuse, digest cost, and what the retention window holds.
   * Diagnostics only. Mirrors `BrowserKernel.getWasmModuleCacheStats`.
   */
  async getWasmModuleCacheStats(): Promise<WasmModuleCacheStats> {
    const requestId = this._nextRequestId++;
    return await this.request(requestId, {
      type: "get_wasm_module_cache_stats",
      requestId,
    }) as WasmModuleCacheStats;
  }

  /**
   * Start a new kgpu GPU worker after a device reset, and set the renderer
   * again once it is ready. The kernel restarts the device by itself after
   * a reset unless its restart limit (three resets in 60 s) was reached;
   * this is the manual restart after that. Nothing without a renderer.
   * Mirrors `BrowserKernel.restartGpu`.
   */
  async restartGpu(): Promise<void> {
    const requestId = this._nextRequestId++;
    await this.request(requestId, { type: "restart_gpu", requestId });
  }

  /**
   * The kernel worker's kgpu GPU host counters: its state, how many GPU
   * workers it started and how many device resets it made; `null` on a
   * machine without one. Inspection only. Mirrors
   * `BrowserKernel.getGpuStatus`.
   */
  async getGpuStatus(): Promise<KgpuHostStatus | null> {
    const requestId = this._nextRequestId++;
    return await this.request(requestId, { type: "get_gpu_status", requestId }) as KgpuHostStatus | null;
  }

  /**
   * The in-thread kernel's per-syscall counters: for each syscall offered to
   * it, calls served directly and calls sent back to the channel. `null`
   * without a direct-entry kernel, or while the kernel is busy. Inspection
   * only. Mirrors `BrowserKernel.getDirectSyscallCounts`.
   */
  async getDirectSyscallCounts(): Promise<DirectSyscallCount[] | null> {
    const requestId = this._nextRequestId++;
    return await this.request(requestId, { type: "get_direct_syscall_counts", requestId }) as DirectSyscallCount[] | null;
  }

  /**
   * Deliver a POSIX signal to `pid`. Resolves false when the process is gone
   * (ESRCH). Mirrors `BrowserKernel.signalProcess`: unlike `terminateProcess`
   * this goes through the kernel's signal path, so disposition and exit
   * cleanup apply.
   */
  async signalProcess(pid: number, signum: number): Promise<boolean> {
    const requestId = this._nextRequestId++;
    return await this.request(requestId, {
      type: "signal_process",
      requestId,
      pid,
      signum,
    }) as boolean;
  }

  /**
   * Snapshot the kernel's process table — one row per live process. Used
   * by Kandelo's Inspector → Procs tab. Mirrors `BrowserKernel.enumProcs`.
   */
  async enumProcs(): Promise<ProcessSnapshot[]> {
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "enum_procs",
      requestId,
    });
    return (result as ProcessSnapshot[]) ?? [];
  }

  /**
   * Read `/proc/[pid]/maps` for a foreign process. Returns the raw text
   * (one line per mapping), `""` if the process has no mappings, or
   * `null` if the pid is gone.
   */
  async readProcMaps(pid: number): Promise<string | null> {
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_proc_maps",
      requestId,
      pid,
    });
    return (result as string | null) ?? null;
  }

  /**
   * Subscribe to the kernel-worker's syscall trace. Returns an
   * unsubscribe function. Mirrors `BrowserKernel.subscribeSyscalls`.
   */
  subscribeSyscalls(cb: (event: SyscallTraceEvent) => void): () => void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.workerStarted || this.shuttingDown) {
      throw new Error("kernel host is not accepting requests");
    }
    this.syscallListeners.add(cb);
    if (this.syscallListeners.size === 1) {
      this.sendToWorker({ type: "set_syscall_trace", enabled: true });
      this.startSyscallPoll();
    }
    return () => {
      if (!this.syscallListeners.delete(cb) || this.syscallListeners.size > 0) return;
      this.stopSyscallPoll();
      this.sendToWorker({ type: "set_syscall_trace", enabled: false });
    };
  }

  private syscallListeners = new Set<(event: SyscallTraceEvent) => void>();
  private syscallPollTimer: ReturnType<typeof setInterval> | null = null;

  private startSyscallPoll(): void {
    if (this.syscallPollTimer !== null) return;
    this.syscallPollTimer = setInterval(() => {
      void this.drainAndFanSyscalls();
    }, 250);
  }

  private stopSyscallPoll(): void {
    if (this.syscallPollTimer === null) return;
    clearInterval(this.syscallPollTimer);
    this.syscallPollTimer = null;
  }

  private async drainAndFanSyscalls(): Promise<void> {
    if (this.syscallListeners.size === 0) return;
    const requestId = this._nextRequestId++;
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

  /** Terminate a specific process */
  async terminateProcess(pid: number, status = -1): Promise<void> {
    const requestId = this._nextRequestId++;
    await this.request(requestId, {
      type: "terminate_process",
      requestId,
      pid,
      status,
    });
    const resolver = this.exitResolvers.get(pid);
    this.exitResolvers.delete(pid);
    resolver?.resolve(status);
  }

  /** Subscribe to worker-owned lazy VFS transport progress. */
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
      this.sendToWorker({ type: "watch_vfs_changes", prefix, enabled: true });
    }
    listeners.add(cb);
    return () => {
      const current = this.vfsChangeListeners.get(prefix);
      if (!current?.delete(cb) || current.size > 0) return;
      this.vfsChangeListeners.delete(prefix);
      this.sendToWorker({ type: "watch_vfs_changes", prefix, enabled: false });
    };
  }

  /**
   * Read a regular file from the existing worker-owned VFS. This is the Node
   * peer of BrowserKernel.readFileFromVfs(); it never falls back to an ambient
   * host path and may materialize a deferred VFS entry.
   */
  async readFileFromVfs(path: string): Promise<Uint8Array | null> {
    if (!this.initialized) {
      throw new Error("VFS read requires an initialized kernel");
    }
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_vfs_file",
      requestId,
      path,
    });
    if (result === null) return null;
    if (!(result instanceof Uint8Array)) {
      throw new Error("kernel worker returned invalid VFS file bytes");
    }
    return result;
  }

  /**
   * Create each missing `seedFromImage` mount's host directory from the
   * image, read through a machine of its own that boots the same image with
   * no mounts and is gone before this machine starts.
   */
  private async seedMountsFromImage(kernelWasmBytes: ArrayBuffer): Promise<void> {
    const missing = (this.options.extraMounts ?? []).filter(
      (mount) => mount.seedFromImage === true && !existsSync(mount.hostPath),
    );
    if (missing.length === 0) return;
    const options = this.options;
    if (options.rootfsImage === undefined && options.rootfsImageFile === undefined) {
      throw new Error("seedFromImage requires rootfsImage or rootfsImageFile");
    }
    if (options.rootfsPersistentImageBinding !== undefined
      || options.experimentalFixedPersistencePath !== undefined
      || options.experimentalResizablePersistencePath !== undefined) {
      throw new Error("seedFromImage cannot read a persistent image: a second machine would share its storage");
    }
    const reader = new NodeKernelHost({
      rootfsImage: options.rootfsImage,
      rootfsImageFile: options.rootfsImageFile,
      rootfsImageIntegrity: options.rootfsImageIntegrity,
      rootfsMountSpec: options.rootfsMountSpec,
      rootfsLazyUrlBase: options.rootfsLazyUrlBase,
      rootfsLazyAssetDirectory: options.rootfsLazyAssetDirectory,
      rootfsLazyAssets: options.rootfsLazyAssets,
      rootfsLazyAssetSources: options.rootfsLazyAssetSources,
      rootfsMetadataBytes: options.rootfsMetadataBytes,
      maxVfsFileReadBytes: options.maxVfsFileReadBytes,
      kernelMaxPages: options.kernelMaxPages,
      exchange: { activation: "off" },
    });
    try {
      await reader.init(kernelWasmBytes);
      for (const mount of missing) {
        await projectGuestTree(reader, mount.mountPoint, mount.hostPath, { uid: mount.uid ?? 0, gid: mount.gid ?? 0 });
      }
    } finally {
      await reader.destroy();
    }
  }

  async readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null> {
    assertVfsFileRange(offset, length);
    if (!this.initialized) throw new Error("VFS read requires an initialized kernel");
    const requestId = this._nextRequestId++;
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
   * List a directory in the worker-owned VFS. The Node peer of
   * BrowserKernel.readDirFromVfs(); `null` means the path does not exist.
   */
  async readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null> {
    if (!this.initialized) {
      throw new Error("VFS directory listing requires an initialized kernel");
    }
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "read_vfs_dir",
      requestId,
      path,
    });
    return (result as VfsDirEntrySnapshot[] | null) ?? null;
  }

  /** Configured memory of active and starting Linux instances, in bytes. */
  async getLinuxMemoryUsage(): Promise<{ instances: number; configuredBytes: number } | null> {
    const service = await this.linuxService;
    return service?.memoryUsage() ?? null;
  }

  /**
   * Describe a path in the worker-owned VFS, following symlinks. The Node
   * peer of BrowserKernel.statVfsPath(); `null` means the path does not exist.
   */
  async statVfsPath(path: string): Promise<VfsPathStat | null> {
    if (!this.initialized) {
      throw new Error("VFS stat requires an initialized kernel");
    }
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "stat_vfs_path",
      requestId,
      path,
    });
    return (result as VfsPathStat | null) ?? null;
  }

  /** Read bounded output and observed termination of a worker-owned command family. */
  async readOwnedJob(
    jobId: string,
    offset?: number,
    limit?: number,
    cancel = false,
  ): Promise<OwnedJobRead> {
    const requestId = this._nextRequestId++;
    return await this.request(requestId, {
      type: cancel ? "cancel_owned_job" : "read_owned_job",
      requestId,
      jobId,
      offset,
      limit,
    }) as OwnedJobRead;
  }

  getOwnedJobLifetime() {
    return this.ownedJobLifetime.token;
  }

  /** Forget a finished job's record and free its slot. Rejects while the family is live. */
  async releaseOwnedJob(jobId: string): Promise<void> {
    const requestId = this._nextRequestId++;
    await this.request(requestId, {
      type: "release_owned_job",
      requestId,
      jobId,
    });
  }

  /**
   * Create or replace a regular file in the worker-owned VFS. The parent
   * directory must already exist, matching the browser host's raw mutation
   * capability.
   */
  async writeFileToVfs(
    path: string,
    data: Uint8Array,
    mode = 0o644,
  ): Promise<void> {
    if (!this.initialized) {
      throw new Error("VFS write requires an initialized kernel");
    }
    const requestId = this._nextRequestId++;
    // Buffer.slice() can retain a view of a pooled, non-transferable buffer.
    const owned = new Uint8Array(data);
    await this.request(
      requestId,
      {
        type: "write_vfs_file",
        requestId,
        path,
        data: owned,
        mode: mode & FILE_MODES.S_MODE_BITS,
      },
      [owned.buffer],
    );
  }

  /**
   * Give a directory in the worker-owned VFS an owner and a mode, making it and
   * the directories above it if they are missing. Those above belong to root.
   */
  async prepareVfsDirectory(path: string, mode: number, uid = 0, gid = 0): Promise<void> {
    if (!this.initialized) throw new Error("VFS directory requires an initialized kernel");
    const requestId = this._nextRequestId++;
    await this.request(requestId, {
      type: "prepare_vfs_directory", requestId, path, mode: mode & FILE_MODES.S_MODE_BITS, uid, gid,
    });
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
    const requestId = this._nextRequestId++;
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
    const requestId = this._nextRequestId++;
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
    const requestId = this._nextRequestId++;
    const result = await this.request(requestId, {
      type: "export_rootfs_image",
      requestId,
    });
    if (!(result instanceof Uint8Array)) {
      throw new Error("kernel worker returned an invalid rootfs image");
    }
    return result;
  }

  /** Write a quiescent snapshot to a new staging path without buffering its bytes in JS. */
  async exportRootfsImageToFile(path: string): Promise<OpfsImageIntegrity> {
    const result = await this.#exportRootfsFile(path);
    if (!isStagedRootfsImageIntegrity(result)) {
      throw new Error("kernel worker returned invalid rootfs image integrity");
    }
    return result;
  }

  /** Save a portable VFS image of the live root filesystem to a new path. */
  async exportBootableImage(path: string): Promise<{ length: number }> {
    return await this.#exportRootfsFile(path, true) as { length: number };
  }

  async #exportRootfsFile(path: string, portable?: true): Promise<unknown> {
    if (!this.initialized) {
      throw new Error("rootfs export requires an initialized kernel");
    }
    const requestId = this._nextRequestId++;
    return await this.request(requestId, {
      type: "export_rootfs_image_to_file",
      requestId,
      path,
      ...(portable ? { portable } : {}),
    });
  }

  /** Transfer a connected peer's byte bridge to the forwarding kernel worker. */
  async attachRemotePeer(peer: RemoteSegmentPeer): Promise<number> {
    const requestId = this._nextRequestId++;
    try {
      return await this.request(requestId, { type: "remote_network_attach", requestId, peer }, [peer.port as import("node:worker_threads").MessagePort]);
    } catch (error) {
      this.pendingRequests.delete(requestId);
      throw error;
    }
  }

  /** Inspect the worker-owned session: state, membership and endpoints. */
  remoteNetworkSnapshot(): Promise<RemoteSessionSnapshot> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, { type: "remote_network_snapshot", requestId });
  }

  /** Start a network session hosted by this running machine; resolves with
   *  its session address. */
  hostRemoteNetwork(): Promise<string> {
    const requestId = this._nextRequestId++;
    return this.request(requestId, { type: "remote_network_host", requestId });
  }

  /** Join a session over a connected peer's byte bridge to its host;
   *  resolves with the address the host assigned. */
  async joinRemoteNetwork(peer: RemoteSegmentPeer): Promise<string> {
    const requestId = this._nextRequestId++;
    try {
      return await this.request(requestId, { type: "remote_network_join", requestId, peer }, [peer.port as import("node:worker_threads").MessagePort]);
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

  private async registerHostTcpService(
    address: string, port: number, servicePort: MessagePort,
  ): Promise<void> {
    const addr = parseHostTcpServiceAddress(address);
    if (!validHostTcpServicePort(port)) throw new Error(`invalid host TCP service port: ${port}`);
    const requestId = this._nextRequestId++;
    try {
      await this.request(requestId, {
        type: "host_tcp_service_add", requestId, address: Array.from(addr), port, servicePort,
      }, [servicePort as unknown as import("node:worker_threads").MessagePort]);
    } catch (error) {
      this.pendingRequests.delete(requestId);
      throw error;
    }
  }

  /** Leave the session. Its address disappears and its streams reset. */
  async leaveRemoteNetwork(): Promise<void> {
    const requestId = this._nextRequestId++;
    await this.request(requestId, { type: "remote_network_leave", requestId });
  }

  getPersistenceShutdownFailure(): string | null {
    return this.persistenceShutdownFailure;
  }

  /** Destroy the kernel and release all resources */
  async destroy(): Promise<void> {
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
    // Native tools still running for guests end with the machine.
    await this.sdkToolDelegation?.then((service) => service.close()).catch(() => {});
    this.sdkToolDelegation = undefined;
    let gracefulDetachFailure: string | undefined;
    this.kernelWorkerExitExpected = true;
    if (this.initialized && this.kernelFatalError === null) {
      const requestId = this._nextRequestId++;
      const outcome = await awaitGracefulKernelRealmDestroyOutcome(
        () => this.request(requestId, { type: "destroy", requestId }),
        this.options.experimentalFixedPersistencePath !== undefined || this.options.experimentalResizablePersistencePath !== undefined
          ? PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS : DESTROY_REQUEST_TIMEOUT_MS,
      );
      gracefulDetachFailure = outcome.failure;
      if (outcome.result !== null) {
        this.persistenceShutdownFailure = outcome.result.persistenceSyncFailure ?? null;
      }
    }
    // WHY: the Worker supervisor owns every process/pthread worker for the
    // kernel worker. Once those Workers have been terminated or contained,
    // terminating both realms is the final release fallback even when the
    // graceful exact-generation report was false, malformed, or timed out.
    let realmTerminationFailure: string | undefined;
    try {
      await this.terminateWorker();
    } catch (error) {
      realmTerminationFailure =
        "kernel-worker realm termination failed: " + formatErrorSummary(error);
    }
    this.exitResolvers.clear();
    this.unclaimedExitStatuses.clear();
    const destroyedError = new Error("kernel host destroyed");
    for (const { reject } of this.pendingRequests.values()) reject(destroyedError);
    this.pendingRequests.clear();
    this.lazyDownloadListeners.clear();
    this.destroyProgress.clear();
    this.vfsChangeListeners.clear();
    if (gracefulDetachFailure || realmTerminationFailure) {
      const diagnostic: HostDiagnostic = {
        pid: 0,
        source: "kernel worker destroy",
        message:
          `[NodeKernelHost] ${
            [gracefulDetachFailure, realmTerminationFailure]
              .filter((failure): failure is string => Boolean(failure))
              .join("; ")
          }` +
          (realmTerminationFailure
            ? ""
            : "; terminated the worker realm as the final release fallback"),
      };
      console.warn(diagnostic.message);
      try {
        this.options.onHostDiagnostic?.(diagnostic);
      } catch (error) {
        console.error(
          "[NodeKernelHost] onHostDiagnostic callback failed:",
          error,
        );
      }
    }
  }

  // ── Private ──

  private sendToWorker(
    msg: MainToKernelMessage,
    transfer?: readonly Transferable[],
  ): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.worker.postMessage(msg, transfer);
  }

  private request(
    requestId: number,
    msg: MainToKernelMessage,
    transfer?: readonly Transferable[],
  ): Promise<any> {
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
      this.sendToWorker(msg, transfer);
    });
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
    this.exitResolvers.clear();
    this.unclaimedExitStatuses.clear();
  }

  private terminateWorker(): Promise<number> {
    if (this.workerTermination !== null) return this.workerTermination;
    const worker = this.worker;
    const supervisor = this.supervisor;
    this.supervisor = null;
    this.workerTermination = Promise.all([
      worker.terminate(),
      supervisor?.terminate(),
    ]).then(([code]) => code).finally(() => {
      if (this.worker === worker) {
        this.workerStarted = false;
        this.initialized = false;
      }
    });
    return this.workerTermination;
  }

  private handleWorkerMessage(msg: KernelToMainMessage, observationRealm = this.processGenerationRealm): void {
    // WHY: under `node --watch`, the worker inherits WATCH_REPORT_DEPENDENCIES
    // and posts `{ "watch:import" | "watch:require": [...] }` for each module
    // it loads. Node's Worker already forwards them to the watch parent.
    if ("watch:import" in msg || "watch:require" in msg) return;
    switch (msg.type) {
      case "exchange_range_request":
        this.exchange.handleRangeRequest(msg.source, msg.offset, msg.length);
        break;
      case "exchange_notifications":
        this.exchange.handleNotifications(msg.notifications);
        break;
      case "ready":
      case "init_error":
        // The temporary init listener resolves readiness. The permanent
        // listener also receives init terminal messages, so account for them
        // explicitly rather than relying on implicit fall-through.
        break;
      case "kernel_fatal": {
        const error = new Error(`Kernel worker failed: ${msg.error}`);
        this.failKernelHost(error);
        // WHY: after a trapped kernel export, Rust may retain an active global
        // transfer borrow. No later request or process completion is safe to
        // observe, so stop the poisoned worker after rejecting every waiter.
        this.kernelWorkerExitExpected = true;
        void this.terminateWorker().catch(() => {});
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
        // Kernel-internal fork / exec / posix_spawn. The host doesn't
        // see these via NodeKernelHost.spawn (forks happen inside the
        // wasm kernel without going through the request/response loop).
        const event = msg.kind === "spawn"
          ? { kind: msg.kind, pid: msg.pid, ppid: msg.ppid }
          : { kind: msg.kind, pid: msg.pid };
        this.options.onProcessEvent?.(event);
        break;
      }
      case "stdout":
        this.options.onStdout?.(msg.pid, msg.data);
        break;
      case "stderr":
        this.options.onStderr?.(msg.pid, msg.data);
        break;
      case "gpu_device_state":
        try {
          this.options.onGpuDeviceState?.({ ...msg.state });
        } catch (callbackError) {
          console.error("[NodeKernelHost] onGpuDeviceState callback failed:", callbackError);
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
      case "pty_output":
        this.options.onPtyOutput?.(msg.pid, msg.data);
        break;
      case "lazy_download":
        this.emitLazyDownload(msg.event);
        break;
      case "destroy_progress":
        this.destroyProgress.emit(msg.event);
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
          `[NodeKernelHost] unknown kernel-worker message type: ${String((msg as { type?: unknown }).type)}`,
        );
        break;
      }
    }
  }

  private emitLazyDownload(event: LazyDownloadEvent): void {
    try {
      this.options.onLazyDownload?.(event);
    } catch {
      // Host callbacks must not break worker message delivery.
    }
    for (const listener of this.lazyDownloadListeners) {
      try {
        listener(event);
      } catch {
        // One observer must not starve the remaining listeners.
      }
    }
  }

  private emitVfsChange(event: VfsChangeEvent): void {
    for (const [prefix, listeners] of this.vfsChangeListeners) {
      if (!vfsPathIsWithin(prefix, event.path)) continue;
      for (const listener of listeners) {
        try {
          listener(event);
        } catch {
          // One observer must not starve the remaining listeners.
        }
      }
    }
  }
}

// ── Module-level helpers ──

function mergeEnv(env: string[]): string[] {
  const result = [...env];
  for (const entry of DEFAULT_SSL_ENV) {
    const key = entry.split("=", 1)[0];
    if (!result.some((existing) => existing.startsWith(`${key}=`))) {
      result.push(entry);
    }
  }
  return result;
}

function loadKernelWasm(): ArrayBuffer {
  const buf = readFileSync(resolveBinary("kernel.wasm"));
  return buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength);
}

/**
 * Materialise the rootfs image bytes the worker will mount at `/`.
 * Returns `null` when the caller hasn't opted in; the worker then
 * falls back to raw `NodePlatformIO` (legacy host-fs passthrough).
 */
function resolveRootfsImage(
  override: "default" | ArrayBuffer | Uint8Array | undefined,
): ArrayBuffer | null {
  if (override === undefined) return null;
  // Shipped images are zstd-compressed (`rootfs.kandelo-disk`, `*.kandelo-disk`), and
  // the kernel's image reader takes decoded bytes: zstd is a host-side
  // transport codec. Decode here, once, for every way a caller can hand an
  // image over, so no caller has to know which encoding it read.
  const bytes = override === "default"
    ? new Uint8Array(readFileSync(resolveRootfsArtifact().selectedPath))
    : override instanceof Uint8Array
      ? override
      : new Uint8Array(override);
  const decoded = maybeDecompressImage(bytes);
  if (decoded === bytes && override instanceof ArrayBuffer) return override;
  // Copy into a fresh ArrayBuffer — the source might live in a
  // SharedArrayBuffer, which the worker init protocol doesn't accept.
  const out = new ArrayBuffer(decoded.byteLength);
  new Uint8Array(out).set(decoded);
  return out;
}

export interface ResolvedRootfsArtifact {
  resolverRequest: "rootfs.kandelo-disk" | "programs/rootfs.kandelo-disk";
  selectedPath: string;
}

export const ROOTFS_ARTIFACT_REQUESTS = ["programs/rootfs.kandelo-disk", "rootfs.kandelo-disk"] as const;

export function resolveRootfsArtifact(
  resolver: (request: string) => string = resolveBinary,
): ResolvedRootfsArtifact {
  const failures: string[] = [];
  for (const resolverRequest of ROOTFS_ARTIFACT_REQUESTS) {
    try {
      return { resolverRequest, selectedPath: resolver(resolverRequest) };
    } catch (error) {
      if (!(error instanceof BinaryNotFoundError)) throw error;
      failures.push(`Tried ${resolverRequest}:\n${error.message}`);
    }
  }
  throw new Error(
    `rootfsImage:"default" requested but no rootfs image was available.\n` +
      `${failures.join("\n")}\n` +
      `Run scripts/build-rootfs.sh, fetch/build the rootfs package, or pass explicit bytes.`,
  );
}

function spawnHostWorkerThread(entry = "node-kernel-worker-entry"): NodeThreadWorker {
  const entryTs = join(MODULE_DIR, entry + ".ts");
  const entryJs = join(MODULE_DIR, entry + ".js");
  const distJs = entryTs.replace(/\/src\/([^/]+)\.ts$/, "/dist/$1.js");

  // Check for compiled .js version first (much faster startup)
  if (compiledWorkerEntryIsCurrent(entryTs, distJs)) {
    return new NodeThreadWorker(distJs, {
      execArgv: nodeCompiledWorkerExecArgv(),
    });
  }
  if (compiledWorkerEntryIsCurrent(entryTs, entryJs)) {
    return new NodeThreadWorker(entryJs, {
      execArgv: nodeCompiledWorkerExecArgv(),
    });
  }

  // Fallback: tsx eval bootstrap
  const require = createRequire(pathToFileURL(join(MODULE_DIR, "node-kernel-host.js")).href);
  const tsxApiPath = require.resolve("tsx/esm/api");
  const tsxApiUrl = pathToFileURL(tsxApiPath).href;
  const entryUrl = pathToFileURL(entryTs).href;
  const bootstrap = [
    `import { register } from '${tsxApiUrl}';`,
    `register();`,
    `await import('${entryUrl}');`,
  ].join("\n");
  return new NodeThreadWorker(bootstrap, { eval: true });
}

/** Copy the option, refusing values the kernel's 64-bit words cannot carry. */
function validImageBuildDeterminism(
  determinism: ImageBuildDeterminism | undefined,
): ImageBuildDeterminism | undefined {
  if (determinism === undefined) return undefined;
  const { seed, epochSeconds } = determinism;
  if (!Number.isSafeInteger(seed) || seed < 0) {
    throw new Error(`imageBuildDeterminism.seed must be a non-negative safe integer, got ${seed}`);
  }
  if (!Number.isSafeInteger(epochSeconds) || epochSeconds < 0) {
    throw new Error(`imageBuildDeterminism.epochSeconds must be a non-negative safe integer, got ${epochSeconds}`);
  }
  return { seed, epochSeconds };
}
