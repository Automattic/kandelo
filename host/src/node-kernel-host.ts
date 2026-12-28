import { formatErrorSummary } from "./host-diagnostic";
import { startLinuxWorkerService } from "./linux/worker-service";
import type { MemoryGroupLaunch } from './memory-group-launch';
export type { ProcessGenerationEvent } from "./process-generation-observation";
import { DEFAULT_KERNEL_MAX_PAGES } from "./constants";
import { exchangeByteLimit } from "./exchange-controller";
import { MachineHost, type MachineHostOptions } from "./machine-host";
import type { RestoreInit } from "./kernel-protocol-shared";
import type { MachineCheckpoint } from "./migration/checkpoint";
import { HostFileTable } from "./vfs/host-file-table";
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
import { isImageIntegrity, type ImageIntegrity } from "./vfs/image-integrity";
import { closeSync, existsSync, readFileSync } from "node:fs";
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
import { NoValidOverlayGenerationError, OlderComputerError } from "./vfs/saved-computer";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import type {
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
} from "./node-kernel-protocol";
import { createOwnedJobLifetime } from "./owned-job-lifetime";
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import { compiledWorkerEntryIsCurrent } from "./compiled-worker-entry";
import { nodeCompiledWorkerExecArgv, SHARED_DESCRIPTORS } from "./worker-adapter";
import {
  copyClosedLazyAssets,
  type ClosedLazyAsset,
  type ClosedLazyAssetSource,
} from "./vfs/closed-lazy-assets";
import {
  NODE_MAX_PAGES,
  DEFAULT_MAX_WORKERS,
  WASM_PAGE_SIZE,
} from "./constants";
import { projectGuestTree } from "./vfs/guest-tree-projection";
import { awaitGracefulKernelRealmDestroyOutcome, PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS } from "./kernel-realm-destroy";
import type { NodeSessionSeedTree } from "./vfs/session-seed";
import { DESKTOP_MEMORY_PROFILE, selectKernelMaxPages, selectRootfsMetadataBytes, selectVfsFileReadBytes } from "./runtime-memory-profile";
import {
  SdkToolDelegationService,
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

export interface NodeKernelHostOptions extends MachineHostOptions {
  /**
   * A module URL whose `createWebGL2Context()` returns `{ gl, canvas }`: the
   * WebGL 2 renderer of the kgpu GPU worker. Node has no WebGL 2 of its own,
   * so without one the machine has no renderer and kgpu context creation
   * answers ENODEV.
   */
  kgpuWebGL2Factory?: string;
  /** Keep `/` on a disk of its own, in files whose names begin with this absolute path. */
  experimentalResizablePersistencePath?: string;
  requireExistingRootfsPersistence?: boolean;
  /** The most wasm memory pages a process may have (default: 65535, just
   *  under 4 GiB). A process gets what its program declares, 1 GiB by the
   *  SDK's default, up to this cap. Memory starts smaller and grows on
   *  demand. */
  maxPages?: number;
  /** Size of the data buffer for syscall data transfer (default: 65536).
   *  Increase for programs that do large pwrite() calls (e.g. InnoDB). */
  dataBufferSize?: number;
  /** Attach a real-TCP backend in the worker so wasm programs can dial
   *  external hosts via Node `net.Socket`. */
  enableTcpNetwork?: boolean;
  /**
   * Also let wasm programs send UDP to external hosts, and receive the
   * answers, through host UDP sockets. Off unless set: `enableTcpNetwork`
   * alone does not allow it. Needs `enableTcpNetwork`, whose egress link
   * carries it.
   */
  enableUdpNetwork?: boolean;
  /**
   * Publish guest TCP listeners as ports of this computer, on all of its
   * network interfaces, when the configured backend does not own them. Off
   * unless set, so a machine's servers are reachable only within the machine.
   * This does not depend on `enableTcpNetwork`, which is about connections
   * that programs make.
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
   * reports by default. An image builder (`imageBuildDeterminism`) leaves
   * them to the kernel (`KernelConfig.machineUsage`): what it reports must
   * not depend on the building machine.
   */
  machineUsage?: MachineUsage;
  /** Called when a process writes to stdout */
  onStdout?: (pid: number, data: Uint8Array) => void;
  /** Called when a process writes to stderr */
  onStderr?: (pid: number, data: Uint8Array) => void;
  /** Called when a process writes PTY output */
  onPtyOutput?: (pid: number, data: Uint8Array) => void;
  /**
   * Opt in to mount-based VFS for this kernel boot.
   *
   *   - `"default"` — load `<repoRoot>/host/wasm/rootfs.kandelo-disk`, falling back
   *     to the resolver-managed `programs/rootfs.kandelo-disk` artifact, and apply
   *     the default mounts. The kernel parses the
   *     image and serves `/` and the scratch mounts (`/tmp` etc.) itself;
   *     the worker's `HostDirectories` holds only the host directories
   *     mounted beneath `/`, if any.
   *   - `ArrayBuffer | Uint8Array` — use the supplied image bytes
   *     instead of reading from disk.
   *   - `undefined` (default) — use raw `NodePlatformIO` (every host
   *     path reachable). Preserves the behaviour from before mount-based
   *     VFS for the direct-host-fs callers (demos, scripts) that haven't migrated
   *     to a VFS-only world yet.
   */
  rootfsImage?: "default" | ArrayBuffer | Uint8Array;
  /**
   * Run the machine a `checkpoint()` of another host holds, in place of a
   * new one. `init` resolves once every restored thread has parked, or
   * rejects after `timeoutMs`; the machine then stays frozen until `thaw`.
   */
  restore?: RestoreInit;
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
  /** Optional chunk hashes from a verified staged image. */
  rootfsImageIntegrity?: ImageIntegrity;
  /** Ignore set-user-ID and set-group-ID mode bits on `/`. Requires an image. */
  rootfsNosuid?: boolean;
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
  /**
   * Fetch these files from other addresses than the image records, each when a
   * program first reads it. Nothing else is fetched. An address can be a public
   * blob of GitHub's container registry, such as a Homebrew bottle.
   */
  rootfsLazyAssetSources?: readonly ClosedLazyAssetSource[];
  extraMounts?: Array<{
    mountPoint: string;
    hostPath: string;
    readonly?: boolean;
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
   * Mount a private copy of each host directory. Changes in the guest are
   * never written back.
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

export class NodeKernelHost extends MachineHost<MainToKernelMessage> {
  protected readonly hostName = "NodeKernelHost";
  private worker!: NodeThreadWorker;
  private readonly openHostFiles = new HostFileTable();
  /**
   * The Worker supervisor, the kernel Worker's sibling: it owns every
   * process and pthread Worker, so it sees one die even while the kernel
   * Worker is blocked on the kernel lock (host/src/worker-supervisor.ts).
   * It lives exactly as long as the kernel Worker.
   */
  private supervisor: NodeThreadWorker | null = null;
  /** Monotonic within this host instance; distinct from per-realm image IDs. */
  private processGenerationRealm = 0;
  private sdkToolDelegation?: Promise<SdkToolDelegationService>;
  private kernelWorkerExitExpected = false;
  private workerTermination: Promise<number> | null = null;
  protected options: NodeKernelHostOptions;

  constructor(options?: NodeKernelHostOptions) {
    super();
    this.options = options ?? {};
  }

  /** Initialize the kernel by spawning a dedicated worker_thread */
  async init(kernelWasmBytes?: ArrayBuffer): Promise<void> {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.ownedJobLifetime.token.closed) throw new Error("Previous kernel worker namespace is still active");
    if (this.options.rootfsImageFile !== undefined && this.options.rootfsImage !== undefined) {
      throw new Error("rootfs image cannot have both file and in-memory sources");
    }
    if (this.options.rootfsImageFile !== undefined && !isAbsolute(this.options.rootfsImageFile)) {
      throw new Error("rootfs image file path must be absolute");
    }
    if (this.options.rootfsImageIntegrity !== undefined
      && (this.options.rootfsImageFile === undefined
        || !isImageIntegrity(this.options.rootfsImageIntegrity))) {
      throw new Error("rootfs image file integrity metadata is invalid");
    }
    const wasmBytes = kernelWasmBytes ?? loadKernelWasm();
    const rootfsImage = resolveRootfsImage(this.options.rootfsImage);
    if (this.options.enableTcpNetwork && this.options.offlineEgressLink) {
      throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a machine has one egress link");
    }
    if (this.options.enableUdpNetwork && !this.options.enableTcpNetwork) {
      throw new Error("enableUdpNetwork needs enableTcpNetwork, whose egress link carries it");
    }
    const hasRootfsImage = rootfsImage !== null || this.options.rootfsImageFile !== undefined;
    if (this.options.rootfsLazyAssets !== undefined && !hasRootfsImage) {
      throw new Error("rootfsLazyAssets requires rootfsImage");
    }
    if (this.options.rootfsLazyAssetSources !== undefined && !hasRootfsImage) {
      throw new Error("rootfsLazyAssetSources requires rootfsImage");
    }
    if (this.options.rootfsLazyAssets !== undefined && this.options.rootfsLazyAssetSources !== undefined) {
      throw new Error("rootfsLazyAssets and rootfsLazyAssetSources are mutually exclusive");
    }
    if (this.options.rootfsLazyUrlBase !== undefined && !hasRootfsImage) {
      throw new Error("rootfsLazyUrlBase requires rootfsImage");
    }
    if (this.options.rootfsNosuid !== undefined && !hasRootfsImage) {
      throw new Error("rootfsNosuid requires rootfsImage");
    }
    if (this.options.experimentalResizablePersistencePath !== undefined && !hasRootfsImage) {
      throw new Error("experimentalResizablePersistencePath requires rootfsImage");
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
    const rootfsLazyAssets = this.options.rootfsLazyAssets && copyClosedLazyAssets(this.options.rootfsLazyAssets);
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
    const supervisor = spawnHostWorkerThread("node-worker-supervisor-entry", SHARED_DESCRIPTORS);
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
                : msg.recovery === "older-computer" ? new OlderComputerError()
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
        const maxPages = this.options.maxPages ?? NODE_MAX_PAGES;
        const maxProcessMemoryBytes =
          this.options.maxProcessMemoryBytes
          ?? maxWorkers * maxPages * WASM_PAGE_SIZE;
        this.maxVfsFileReadBytes = selectVfsFileReadBytes(this.options.maxVfsFileReadBytes, this.options.kernelMaxPages);
        if (this.options.restore) this.countRequestsAbove(this.options.restore.checkpoint);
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
          restore: this.options.restore,
          rootfsImageFile: this.options.rootfsImageFile,
          rootfsImageIntegrity: this.options.rootfsImageIntegrity,
          rootfsNosuid: this.options.rootfsNosuid,
          experimentalResizablePersistencePath: this.options.experimentalResizablePersistencePath,
          requireExistingRootfsPersistence: this.options.requireExistingRootfsPersistence,
          rootfsLazyUrlBase: this.options.rootfsLazyUrlBase,
          rootfsLazyAssetDirectory: this.options.rootfsLazyAssetDirectory,
          rootfsLazyAssets,
          rootfsLazyAssetSources: this.options.rootfsLazyAssetSources?.slice(),
          openHostFiles: this.openHostFiles.memory,
          extraMounts: this.options.extraMounts?.map(({ seedFromImage: _seed, ...mount }) => mount),
          sessionSeedTrees,
          enableTcpNetwork: this.options.enableTcpNetwork,
          enableUdpNetwork: this.options.enableUdpNetwork,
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
        const worker = spawnHostWorkerThread("node-linux-worker-entry");
        this.linuxService = startLinuxWorkerService({
          initialize: (data, ports) => worker.postMessage(data, ports as unknown as Transferable[]),
          onFailure: fail => {
            worker.once("error", fail);
            worker.once("exit", code => fail(new Error(`The Linux worker exited with status ${code}`)));
          },
          terminate: async () => { await worker.terminate(); },
        }, linux === true ? {} : linux, (address, port, socket) => this.registerHostTcpService(
          address, port, socket,
        ), this.options.offlineEgressLink ? undefined : { gateway: await this.netGatewayModule() });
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
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const stdin =
      options?.stdin ??
      (!options?.pty && !options?.onStarted ? new Uint8Array() : undefined);

    const pid = await this.ask({
      type: "spawn",
      ownedJob: options?.ownedJob,
      ...(options?.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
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

    const exit = this.exitOf(pid, spawnStartedBeforeExitSequence);

    this.options.onProcessEvent?.({ kind: "spawn", pid });

    // Process is now running
    if (options?.onStarted) {
      await options.onStarted(pid);
    }

    return { pid, exit };
  }

  /**
   * Copy the state of the frozen machine: its kernel memory and the memory
   * of each process and of each memory group. `restore` in the options of
   * another host runs it again. Rejects when the machine is not frozen.
   */
  checkpoint(): Promise<MachineCheckpoint> {
    return this.ask({ type: "checkpoint" });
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
    if (options.experimentalResizablePersistencePath !== undefined) {
      throw new Error("seedFromImage cannot read a saved computer: a second machine would share its storage");
    }
    const reader = new NodeKernelHost({
      rootfsImage: options.rootfsImage,
      rootfsImageFile: options.rootfsImageFile,
      rootfsImageIntegrity: options.rootfsImageIntegrity,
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

  /** Write a quiescent snapshot to a new staging path without buffering its bytes in JS. */
  async exportRootfsImageToFile(path: string): Promise<ImageIntegrity> {
    const result = await this.#exportRootfsFile(path);
    if (!isImageIntegrity(result)) {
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
    return await this.ask({
      type: "export_rootfs_image_to_file",
      path,
      ...(portable ? { portable } : {}),
    });
  }

  /** Destroy the kernel and release all resources */
  async destroy(): Promise<void> {
    this.stopObserving();
    if (!this.workerStarted) return;
    this.shuttingDown = true;
    await this.closeLinuxService();
    // Native tools still running for guests end with the machine.
    await this.sdkToolDelegation?.then((service) => service.close()).catch(() => {});
    this.sdkToolDelegation = undefined;
    let gracefulDetachFailure: string | undefined;
    this.kernelWorkerExitExpected = true;
    if (this.initialized && this.kernelFatalError === null) {
      const outcome = await awaitGracefulKernelRealmDestroyOutcome(
        () => this.ask({ type: "destroy" }),
        this.options.experimentalResizablePersistencePath !== undefined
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
    this.forgetRequests(new Error("kernel host destroyed"));
    this.forgetListeners();
    this.reportDestroyFailure(gracefulDetachFailure, realmTerminationFailure, "terminated the worker realm as the final release fallback");
  }

  // ── Private ──

  protected sendToWorker(
    msg: MainToKernelMessage,
    transfer?: readonly Transferable[],
  ): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.worker.postMessage(msg, transfer);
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
      // Node closes what the kernel Worker opened, but not these.
      for (const fd of this.openHostFiles.ofPrograms()) closeSync(fd);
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
    if (this.handleSharedMessage(msg, observationRealm)) return;
    switch (msg.type) {
      case "close_host_file": {
        const fd = this.openHostFiles.close(msg.handle);
        if (fd !== undefined) closeSync(fd);
        break;
      }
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
      case "exit": {
        this.takeExit(msg.pid, msg.status);
        break;
      }
      case "stdout":
        this.options.onStdout?.(msg.pid, msg.data);
        break;
      case "stderr":
        this.options.onStderr?.(msg.pid, msg.data);
        break;
      case "pty_output":
        this.options.onPtyOutput?.(msg.pid, msg.data);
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

function spawnHostWorkerThread(entry = "node-kernel-worker-entry", options: import("node:worker_threads").WorkerOptions = {}): NodeThreadWorker {
  const entryTs = join(MODULE_DIR, entry + ".ts");
  const entryJs = join(MODULE_DIR, entry + ".js");
  const distJs = entryTs.replace(/\/src\/([^/]+)\.ts$/, "/dist/$1.js");

  // Check for compiled .js version first (much faster startup)
  if (compiledWorkerEntryIsCurrent(entryTs, distJs)) {
    return new NodeThreadWorker(distJs, {
      ...options,
      execArgv: nodeCompiledWorkerExecArgv(),
    });
  }
  if (compiledWorkerEntryIsCurrent(entryTs, entryJs)) {
    return new NodeThreadWorker(entryJs, {
      ...options,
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
  return new NodeThreadWorker(bootstrap, { ...options, eval: true });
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
