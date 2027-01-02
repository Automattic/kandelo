/**
 * NodeComputer — a computer in this Node.js process. Its kernel runs in a
 * worker_thread of its own, and this is only the owner's end.
 *
 *   const host = new NodeComputer({ onStdout: (pid, data) => ... });
 *   await host.start({ from: "default" });
 *   const { exit } = await host.spawn("/bin/ls", ["ls", "/"]);
 *   const status = await exit;
 *   await host.destroy();
 */
import { formatErrorSummary } from "../../shared/host-diagnostic";
import { startLinuxWorkerService } from "../../linux/worker-service";
export type { ProcessGenerationEvent } from "../../shared/process-generation-observation";
export type { SpawnOptions } from "../computer";
import {
  checkDeviceAccess, checkNames, checkStart, Computer, COMPUTER_OPTIONS, splitOptions, type ComputerOptions, type Names,
} from "../computer";
import { internals, setInternals } from "../internals";
export { internals };
import { ComputerInternals, type InternalOptions } from "../computer-internals";
import { HostFileTable } from "../../vfs/host-file-table";
import type { ImageBuildDeterminism, ComputerUsage } from "../../shared/types";
import { isImageIntegrity, type ImageIntegrity } from "../../vfs/image-integrity";
import { closeSync, existsSync, readFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { isAbsolute } from "node:path";
import { pathToFileURL } from "node:url";
import { createRequire } from "node:module";
import {
  MessageChannel as NodeMessageChannel,
  Worker as NodeThreadWorker,
  type Transferable,
} from "node:worker_threads";
import { BinaryNotFoundError, resolveBinary } from "../../shared/binary-resolver";
import { resolveImageOwnedLazyAsset } from "../../vfs/vfs-asset-group-reference";
import type {
  MainToKernelMessage,
  KernelToMainMessage,
  NodePlatform,
} from "./messages";
import type { ImageSource, InternalLazyFiles, SavedComputer, StartOptions } from "../start-options";
import { createOwnedJobLifetime } from "../owned-job-lifetime";
import type { HttpRequest, HttpResponse } from "../../networking/in-kernel-http";
import { nodeWorkerCompiled, nodeWorkerSource, type NodeWorkerFile } from "../../shared/node/worker-files";
import { nodeCompiledWorkerExecArgv, SHARED_DESCRIPTORS } from "../../shared/worker-adapter";
import {
  copyClosedLazyAssets,
  type ClosedLazyAssetSource,
} from "../../vfs/closed-lazy-assets";
import {
  NODE_MAX_PAGES,
  DEFAULT_MAX_WORKERS,
  WASM_PAGE_SIZE,
} from "../../shared/constants";
import { projectGuestTree } from "../../vfs/guest-tree-projection";
import type { NodeSessionSeedTree } from "../../vfs/session-seed";
import { DESKTOP_MEMORY_PROFILE, programMemoryPages, selectKernelMaxPages, selectVfsFileReadBytes } from "../../shared/runtime-memory-profile";
import {
  SdkToolDelegationService,
  type SdkToolDelegationOptions,
} from "../sdk-tool-delegation";

export type { HttpRequest, HttpResponse };

// Worker teardown may spend 1.5s waking blocked guests and then give a
// suspended/slow PCM clock 2s to finish an orphaned close tail.
const DESTROY_REQUEST_TIMEOUT_MS = 5_000;
export interface NodeComputerOptions extends ComputerOptions {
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
   * Publish guest TCP listeners as ports of the host system, on all of its
   * network interfaces, when the configured backend does not own them. Off
   * unless set, so a computer's servers are reachable only within the computer.
   * This does not depend on `enableTcpNetwork`, which is about connections
   * that programs make.
   */
  publishTcpListeners?: boolean;
  /**
   * Run the listed guest SDK programs (compiler, linker, archiver, symbol
   * lister) as the build machine's native SDK tool when every path they use
   * is on a host-backed `extraMounts` entry. Off by default; Node only. A
   * delegated tool acts with this process's permissions on those mounts.
   * See docs/sdk-guide.md, "Running SDK tools natively".
   */
  sdkToolDelegation?: SdkToolDelegationOptions;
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
}

/** The options that only our own code uses. */
export interface InternalNodeOptions extends InternalOptions {
  /**
   * A module URL whose `createWebGL2Context()` returns `{ gl, canvas }`: the
   * WebGL 2 renderer of the kgpu GPU worker. Node has no WebGL 2 of its own,
   * so without one the computer has no renderer and kgpu context creation
   * answers ENODEV.
   */
  kgpuWebGL2Factory?: string;
  /**
   * Boot the computer with the internet egress link the browser host always
   * gives it (eth0 at 10.0.2.15/24 behind a NAT gateway), but with nothing
   * behind the gateway: connections beyond the computer fail with
   * EHOSTUNREACH and guest listeners are never published as host ports.
   * The host's network is never touched. For conformance
   * runs that must observe the browser's computer. Cannot be combined with
   * `enableTcpNetwork`.
   */
  offlineEgressLink?: boolean;
  /**
   * Boot the kernel in deterministic image-build mode: `CLOCK_REALTIME`
   * counts up from `epochSeconds` and every entropy read (`getrandom`,
   * `/dev/urandom`) draws from a stream seeded by `seed`. For image builders
   * only -- the kernels that run an installer inside an image being built --
   * so the image is a function of its inputs. Seeded entropy is public: an
   * image built this way must replace every secret on each computer's first
   * boot. See `crates/runtime-core/src/image_build_determinism.rs`.
   */
  imageBuildDeterminism?: ImageBuildDeterminism;
  /**
   * Processors the computer reports to its programs (`nproc`,
   * `sysconf(_SC_NPROCESSORS_ONLN)`, `sched_getaffinity`). Defaults to
   * `os.availableParallelism()`, the processors this Node process may run
   * worker threads on, so `make -j$(nproc)` runs one job per processor. An
   * image builder (`imageBuildDeterminism`) defaults to one: like its clock
   * and entropy, what it reports must not depend on the building machine.
   */
  cpuCount?: number;
  /**
   * Memory and load the computer reports through `sysinfo` (and so
   * `sysconf(_SC_PHYS_PAGES)`), in place of this host's current figures
   * from `os.totalmem()`, `os.freemem()` and `os.loadavg()`, which it
   * reports by default. An image builder (`imageBuildDeterminism`) leaves
   * them to the kernel (`KernelConfig.computerUsage`): what it reports must
   * not depend on the building machine.
   */
  computerUsage?: ComputerUsage;
  /**
   * Mount a private copy of each host directory. Changes in the guest are
   * never written back.
   */
  sessionSeedTrees?: readonly NodeSessionSeedTree[];
}

export type AllNodeOptions = NodeComputerOptions & InternalNodeOptions;

export const NODE_OPTIONS: Names<NodeComputerOptions> = {
  ...COMPUTER_OPTIONS, enableTcpNetwork: true, enableUdpNetwork: true, publishTcpListeners: true,
  sdkToolDelegation: true, extraMounts: true,
};

/** The arguments for `new NodeComputer(...)` from all options in one object. */
export const nodeOptions = (all: AllNodeOptions = {}) => splitOptions<NodeComputerOptions, InternalNodeOptions>(all, NODE_OPTIONS);

export type NodeImageSource =
  | ImageSource
  /** The absolute path of an image that is not compressed. It is read in pieces,
   * which are checked with `integrity`, and must not change meanwhile. */
  | { file: string; integrity?: ImageIntegrity }
  /** No image: programs see the files of the host system, as they are. */
  | "host";

export type NodeStartOptions = StartOptions<NodeImageSource>;

/** The same, with what only our own code uses. */
export interface InternalNodeStartOptions extends StartOptions<NodeImageSource, SavedComputer, InternalLazyFiles> {
  lazyFiles?: InternalLazyFiles & {
    /**
     * Fetch these files from other addresses than the image records, each when
     * a program first reads it. Nothing else is fetched. An address can be a
     * public blob of GitHub's container registry, such as a Homebrew bottle.
     */
    sources?: readonly ClosedLazyAssetSource[];
  };
}

/** What the kernel Worker gets of an image. */
function readImageSource(from: NodeImageSource): Partial<Pick<NodePlatform, "image" | "imageFile" | "imageFileIntegrity">> {
  if (from === "host") return {};
  if (from === "default" || from instanceof Uint8Array || from instanceof ArrayBuffer) {
    return { image: resolveRootfsImage(from) ?? undefined };
  }
  if (!isAbsolute(from.file)) throw new Error("the path of an image must be absolute");
  if (from.integrity !== undefined && !isImageIntegrity(from.integrity)) throw new Error("the image's integrity record is invalid");
  return { imageFile: from.file, imageFileIntegrity: from.integrity };
}

/** A computer in this process. The options of the constructor are about its
 * hardware, its network and the host directories that it mounts. */
export class NodeComputer extends Computer {
  constructor(options?: NodeComputerOptions);
  /** @internal */
  constructor(options: NodeComputerOptions | undefined, internal: InternalNodeOptions);
  constructor(options: NodeComputerOptions = {}, internal: InternalNodeOptions = {}) {
    super();
    checkNames("NodeComputer", options, NODE_OPTIONS);
    checkDeviceAccess(options.deviceAccess);
    setInternals(this, new NodeComputerInternals({ ...options, ...internal }));
  }

  /** Start the computer. Programs can run once this resolves (`spawn`). */
  async start(options: NodeStartOptions): Promise<void> {
    checkStart(options);
    await internals(this).start(options);
  }

  /** Save the computer's files as an image, from which a computer can start
   * anywhere, in a new file at `path`. Programs may go on meanwhile. */
  exportBootableImage(path: string): Promise<{ length: number }> { return internals(this).exportBootableImage(path); }
}

/** What is behind a `NodeComputer`; see `internals()`. */
export class NodeComputerInternals extends ComputerInternals<MainToKernelMessage> {
  protected readonly hostName = "NodeComputer";
  private worker!: NodeThreadWorker;
  private readonly openHostFiles = new HostFileTable();
  /**
   * The Worker supervisor, the kernel Worker's sibling: it owns every
   * process and pthread Worker, so it sees one die even while the kernel
   * Worker is blocked on the kernel lock (host/src/supervisor/supervisor.ts).
   * It lives exactly as long as the kernel Worker.
   */
  private supervisor: NodeThreadWorker | null = null;
  /** Monotonic within this host instance; distinct from per-realm image IDs. */
  private processGenerationRealm = 0;
  private sdkToolDelegation?: Promise<SdkToolDelegationService>;
  private kernelWorkerExitExpected = false;
  private workerTermination: Promise<number> | null = null;
  protected options: AllNodeOptions;
  /** The most memory of one program. */
  private readonly maxPages: number;
  /** Its disk may need longer at the end. */
  private saved = false;

  constructor(options: AllNodeOptions) {
    super();
    this.options = options;
    this.maxPages = programMemoryPages(options.maxProgramMemoryBytes) ?? NODE_MAX_PAGES;
  }

  /** Start the computer. Programs can run once this resolves (`spawn`). */
  start(options: InternalNodeStartOptions): Promise<void> {
    return this.starting((begin, canceled) => this.startFrom(options, begin, canceled));
  }

  private async startFrom(options: InternalNodeStartOptions, begin: () => void, canceled: AbortSignal): Promise<void> {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.ownedJobLifetime.token.closed) throw new Error("Previous kernel worker namespace is still active");
    const { from, savedComputer, lazyFiles = {}, nosuid } = options;
    const computer = this.options;
    if (computer.enableTcpNetwork && computer.offlineEgressLink) {
      throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a computer has one egress link");
    }
    if (computer.enableUdpNetwork && !computer.enableTcpNetwork) {
      throw new Error("enableUdpNetwork needs enableTcpNetwork, whose egress link carries it");
    }
    if (from === "host") {
      for (const [name, value] of Object.entries({
        lazyFiles: options.lazyFiles, nosuid, savedComputer, sessionSeedTrees: computer.sessionSeedTrees?.length || undefined,
      })) {
        if (value !== undefined) throw new Error(`${name} needs an image`);
      }
    }
    if (lazyFiles.closedAssets !== undefined && lazyFiles.sources !== undefined) {
      throw new Error("lazyFiles has either closedAssets or sources");
    }
    if (lazyFiles.urlBase === "") throw new Error("lazyFiles.urlBase must not be empty");
    if (lazyFiles.assetDirectory !== undefined) {
      // Validates an absolute directory URL, as the worker will use it.
      resolveImageOwnedLazyAsset(lazyFiles.assetDirectory, "kandelo-lazy:programs/probe");
    }
    const image = readImageSource(from);
    const wasmBytes = options.kernel ?? loadKernelWasm();
    const closedAssets = lazyFiles.closedAssets && copyClosedLazyAssets(lazyFiles.closedAssets);

    // What is left of a computer that failed goes first.
    await this.terminationOver();
    await this.seedMountsFromImage({ ...options, kernel: wasmBytes }, canceled);
    begin();
    this.saved = savedComputer !== undefined;

    if (this.processGenerationRealm === Number.MAX_SAFE_INTEGER) {
      throw new RangeError("process observation realm space exhausted");
    }
    const observationRealm = ++this.processGenerationRealm;
    this.worker = spawnHostWorkerThread("node-kernel-worker-entry");
    let supervisor: NodeThreadWorker;
    try {
      supervisor = spawnHostWorkerThread("node-worker-supervisor-entry", SHARED_DESCRIPTORS);
    } catch (error) {
      this.workerTermination = this.worker.terminate();
      await this.workerTermination;
      throw error;
    }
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
      this.failActiveComputer(error);
      this.reportWorkerFailure(`kernel worker error: ${error.message}`);
    });
    // The supervisor fails with the computer: without it no process Worker
    // can start or be watched.
    const supervisorFailed = (reason: string): void => {
      if (this.supervisor !== supervisor || this.kernelWorkerExitExpected || this.kernelFatalError !== null) return;
      const error = new Error(`Worker supervisor ${reason}`);
      this.failActiveComputer(error);
      this.endFailedWorkers();
      this.reportWorkerFailure(error.message, "worker supervisor");
    };
    supervisor.on("error", (err) => supervisorFailed(`error: ${err instanceof Error ? err.message : String(err)}`));
    supervisor.on("exit", (code) => supervisorFailed(`exited unexpectedly (code ${code})`));
    this.worker.on("exit", (code) => {
      jobLifetime.close();
      if (this.worker !== worker) return;
      // The supervisor's Workers belong to this computer: end them with it.
      void this.terminateWorker().catch(() => {});
      this.workerStarted = false;
      this.initialized = false;
      if (this.kernelWorkerExitExpected || this.kernelFatalError !== null) {
        return;
      }
      const error = new Error(
        `Kernel worker exited unexpectedly (code ${code})`,
      );
      this.failActiveComputer(error);
      this.reportWorkerFailure(error.message);
    });

    try {
      await this.startKernel(() => {
        const profile = computer.kernelMaxPages === undefined ? DESKTOP_MEMORY_PROFILE
          : { ...DESKTOP_MEMORY_PROFILE, kernelMaxPages: selectKernelMaxPages(computer.kernelMaxPages) };
        this.maxVfsFileReadBytes = selectVfsFileReadBytes(computer.maxVfsFileReadBytes, computer.kernelMaxPages);
        const building = computer.imageBuildDeterminism !== undefined;
        const initMsg: MainToKernelMessage = {
          ...this.startMessage(profile, {
            maxMemoryPages: this.maxPages,
            maxProcessMemoryBytes: computer.maxProcessMemoryBytes
              ?? (computer.maxWorkers ?? DEFAULT_MAX_WORKERS) * this.maxPages * WASM_PAGE_SIZE,
          }),
          kernelWasmBytes: wasmBytes,
          supervisorPort: supervisorChannel.port1,
          rootfsNosuid: nosuid,
          lazyFiles: {
            urlBase: lazyFiles.urlBase, urlMap: lazyFiles.urlMap, assetDirectory: lazyFiles.assetDirectory, closedAssets,
          },
          savedComputer: savedComputer && { name: savedComputer.name, mustExist: savedComputer.mustExist },
          platform: {
            ...image,
            lazyAssetSources: lazyFiles.sources?.slice(),
            openHostFiles: this.openHostFiles.memory,
            extraMounts: computer.extraMounts?.map(({ seedFromImage: _seed, ...mount }) => mount),
            sessionSeedTrees: computer.sessionSeedTrees?.map(({ sourcePath, destinationPath }) => ({ sourcePath, destinationPath })),
            enableTcpNetwork: computer.enableTcpNetwork,
            enableUdpNetwork: computer.enableUdpNetwork,
            offlineEgressLink: computer.offlineEgressLink,
            publishTcpListeners: computer.publishTcpListeners,
            kgpuWebGL2Factory: computer.kgpuWebGL2Factory,
            displayPort: computer.displayPort,
            imageBuildDeterminism: validImageBuildDeterminism(computer.imageBuildDeterminism),
            cpuCount: computer.cpuCount ?? (building ? 1 : availableParallelism()),
            computerUsage: computer.computerUsage ?? (building ? undefined : "host"),
          },
        };
        const transfer: Transferable[] = [
          supervisorChannel.port1,
          ...(this.options.remoteNetwork?.role === "joiner"
            ? [this.options.remoteNetwork.peer.port as import("node:worker_threads").MessagePort]
            : []),
          ...(closedAssets ?? []).map(
            (asset) => asset.bytes.buffer as ArrayBuffer,
          ),
        ];
        if (this.options.displayPort !== undefined) {
          transfer.push(this.options.displayPort as unknown as import("node:worker_threads").MessagePort);
        }
        this.worker.postMessage(initMsg, transfer);
      });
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
      // must not remain alive as a half-initialized hidden resource. Nor may
      // what started before the step that failed, such as the Linux Worker.
      await this.destroy();
      throw error;
    }
  }

  /**
   * Create each missing `seedFromImage` mount's host directory from the
   * image, read through a computer of its own that starts from the same image
   * with no mounts and is gone before this computer starts.
   */
  private async seedMountsFromImage(start: InternalNodeStartOptions, canceled: AbortSignal): Promise<void> {
    const missing = (this.options.extraMounts ?? []).filter(
      (mount) => mount.seedFromImage === true && !existsSync(mount.hostPath),
    );
    if (missing.length === 0) return;
    if (start.from === "host") throw new Error("seedFromImage needs an image");
    if (start.savedComputer !== undefined) {
      throw new Error("seedFromImage cannot read a saved computer: a second one would share its storage");
    }
    const { rootfsMetadataBytes, maxVfsFileReadBytes, kernelMaxPages } = this.options;
    const reader = new NodeComputerInternals({
      rootfsMetadataBytes, maxVfsFileReadBytes, kernelMaxPages, exchange: { activation: "off" },
    });
    try {
      await reader.start(start);
      for (const mount of missing) {
        canceled.throwIfAborted();
        await projectGuestTree(reader, mount.mountPoint, mount.hostPath, { uid: mount.uid ?? 0, gid: mount.gid ?? 0 });
      }
    } finally {
      await reader.destroy();
    }
  }

  /** Write a quiescent snapshot to a new staging path without buffering its bytes in JS. */
  exportRootfsImageToFile(path: string): Promise<ImageIntegrity> { return this.exportTo(path); }

  /** Save a portable VFS image of the live root filesystem to a new path. */
  exportBootableImage(path: string): Promise<{ length: number }> { return this.exportPortableTo(path); }

  /** Destroy the kernel and release all resources */
  async destroy(): Promise<void> {
    this.stopObserving();
    if (!this.workerStarted) {
      await this.cancelStart();
      // The kernel's Worker may have ended by itself.
      await this.terminationOver();
      return;
    }
    this.shuttingDown = true;
    await this.closeLinuxService();
    // Native tools still running for guests end with the computer.
    await this.sdkToolDelegation?.then((service) => service.close()).catch(() => {});
    this.sdkToolDelegation = undefined;
    let gracefulDetachFailure: string | undefined;
    this.kernelWorkerExitExpected = true;
    if (this.initialized && this.kernelFatalError === null) {
      ({ failure: gracefulDetachFailure } = await this.endGracefully(
        this.saved, DESTROY_REQUEST_TIMEOUT_MS));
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

  protected endFailedWorkers(): void {
    this.kernelWorkerExitExpected = true;
    void this.terminateWorker().catch(() => {});
  }

  /** Whether it went well was for who asked for it. */
  private async terminationOver(): Promise<void> {
    await this.workerTermination?.catch(() => {});
  }

  private terminateWorker(): Promise<number> {
    if (this.workerTermination !== null) return this.workerTermination;
    const worker = this.worker;
    const supervisor = this.supervisor;
    this.supervisor = null;
    // Both are over before anything goes on, also if one goes wrong.
    this.workerTermination = Promise.allSettled([worker.terminate(), supervisor?.terminate()]).then(([kernel, other]) => {
      if (kernel.status === "rejected") throw kernel.reason;
      if (other.status === "rejected") throw other.reason;
      return kernel.value;
    }).finally(() => {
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
        this.kernelStarted();
        break;
      case "exit": {
        this.takeExit(msg.pid, msg.status);
        break;
      }
      default: {
        // Keep this dispatch coupled to KernelToMainMessage as the protocol
        // grows. Runtime values still originate outside TypeScript, so make a
        // malformed/unknown worker message visible instead of dropping it.
        const exhaustive: never = msg;
        void exhaustive;
        console.error(
          `[NodeComputer] unknown kernel-worker message type: ${String((msg as { type?: unknown }).type)}`,
        );
        break;
      }
    }
  }
}

// ── Module-level helpers ──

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
  if (override instanceof ArrayBuffer) return override;
  const bytes = override === "default"
    ? new Uint8Array(readFileSync(resolveRootfsArtifact().selectedPath))
    : override;
  // Copy into a fresh ArrayBuffer — the source might live in a
  // SharedArrayBuffer, which the worker init protocol doesn't accept. The
  // Worker decompresses it, so that this thread goes on meanwhile.
  const out = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(out).set(bytes);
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
    `from: "default" needs the rootfs image, which is not there.\n` +
      `${failures.join("\n")}\n` +
      `Run scripts/build-rootfs.sh, fetch/build the rootfs package, or pass explicit bytes.`,
  );
}

function spawnHostWorkerThread(name: NodeWorkerFile, options: import("node:worker_threads").WorkerOptions = {}): NodeThreadWorker {
  // A compiled file starts much faster.
  const compiled = nodeWorkerCompiled(name);
  if (compiled !== null) {
    return new NodeThreadWorker(compiled, { ...options, execArgv: nodeCompiledWorkerExecArgv() });
  }

  // Fallback: tsx eval bootstrap
  const source = nodeWorkerSource(name);
  const tsxApiPath = createRequire(pathToFileURL(source).href).resolve("tsx/esm/api");
  const bootstrap = [
    `import { register } from '${pathToFileURL(tsxApiPath).href}';`,
    `register();`,
    `await import('${pathToFileURL(source).href}');`,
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
