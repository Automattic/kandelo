import { startLinuxWorkerService } from "./linux/worker-service";
import linuxWorkerUrl from "./linux/browser-worker.ts?worker&url";
import type { MemoryGroupLaunch } from './memory-group-launch';
export type { ProcessGenerationEvent } from "./process-generation-observation";
import { exchangeByteLimit } from "./exchange-controller";
import type { PcmTransportSnapshot } from "./audio/pcm-transport";
import { MachineHost, type MachineHostOptions } from "./machine-host";
import type { RestoreInit } from "./kernel-protocol-shared";
import type { SavedDiskSource } from "./vfs/saved-computer";
import { referenceOpfsFile, type OpfsFileReference } from "./vfs/opfs-file-reference";
import { createOwnedJobLifetime } from "./owned-job-lifetime";
/**
 * BrowserKernel — Thin proxy that communicates with a dedicated kernel
 * web worker via MessagePort. The kernel worker owns the Wasm instance
 * and all process lifecycle (fork/exec/clone/exit).
 *
 * The main thread handles only UI, filesystem setup, and application-level
 * clients (MySQL, Redis) via async pipe operations.
 */

import { FramebufferRegistry } from "./framebuffer/registry";
import type { StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
import type {
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
  ReadyMessage,
  ProcessLimits,
} from "./browser-kernel-protocol";
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import type { BrowserCorsProxyConfig } from "./networking/web-gateway";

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
  copyClosedLazyAssets,
  type ClosedLazyAsset,
} from "./vfs/closed-lazy-assets";
import { awaitGracefulKernelRealmDestroyOutcome, PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS } from "./kernel-realm-destroy";
import {
  acquireBrowserPersistenceComputerLease,
  claimBrowserPersistenceComputerLease,
  type BrowserPersistenceComputerLease,
} from "./browser-persistence-computer-lease";
import { acquireBrowserPersistenceJournalLease, type BrowserPersistenceJournalLease } from "./browser-persistence-journal-lease";
import { maybeDecompressImage } from "./vfs/vfs-image-transport";
import { isImageIntegrity, type ImageIntegrity } from "./vfs/image-integrity";
import { NoValidOverlayGenerationError, OlderComputerError, UnfinishedDiskError } from "./vfs/saved-computer";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import { BrowserPcmDriver } from "./audio/browser-pcm-driver";
import { formatErrorSummary, formatHostErrorDiagnostic } from "./host-diagnostic";
import type { PcmOutputState } from "./audio/pcm-driver";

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

export interface BrowserKernelOptions extends MachineHostOptions {
  /**
   * Run the machine a `checkpoint()` of another host holds, in place of a
   * new one. The init call resolves once every restored thread has parked,
   * or rejects after `timeoutMs`; the machine then stays frozen until
   * `thaw`. Mirrors `NodeKernelHostOptions.restore`.
   */
  restore?: RestoreInit;
  /**
   * Record the machine's replication log: the clock readings and random
   * bytes its tasks receive, for a copy of the machine to receive again
   * (`drainReplicationLog`, `restore.replicationLog`). Mirrors
   * `NodeKernelHostOptions.replication`.
   */
  replication?: "record";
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
  /** Workers that the page made earlier for this kernel's first start. */
  preparedWorkers?: PreparedKernelWorkers;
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
  /** Called when a port gets its first listening process. */
  onListenTcp?: (pid: number, port: number) => void;
  /** Called when the service-worker HTTP bridge gains or completes preview requests. */
  onHttpBridgePendingRequests?: (count: number) => void;
  /** Pre-compiled thread module for clone(). Avoids recompiling large wasm for each thread. */
  threadModule?: WebAssembly.Module;
  /** Debug: log every syscall to the kernel-worker console. Noisy. */
  enableSyscallLog?: boolean;
  /** Debug: only log syscalls for processes of the given pointer width
   *  (4=wasm32, 8=wasm64). Use 8 to focus on a single wasm64 process in a
   *  mixed-arch demo. */
  syscallLogPtrWidth?: 4 | 8;
  /** Names that stand for a web address (WebGatewayOptions.dnsAliases). */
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
  /** Keep `/` on a disk of its own, with this name in the browser's storage. */
  experimentalResizablePersistenceName?: string;
  persistentComputerName?: string;
  persistenceComputerLease?: BrowserPersistenceComputerLease;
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
  /** Ignore set-user-ID and set-group-ID mode bits on `/`. */
  rootfsNosuid?: boolean;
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
  experimentalResizablePersistenceName?: string;
  persistentComputerName?: string;
  persistenceComputerLease?: BrowserPersistenceComputerLease;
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
  /** Ignore set-user-ID and set-group-ID mode bits on `/`. */
  rootfsNosuid?: boolean;
}

export interface BrowserKernelOpfsImageInitOptions extends Omit<
  BrowserKernelOwnedImageInitOptions,
  "vfsImage"
> {
  vfsImageFile: FileSystemFileHandle;
  integrity?: ImageIntegrity;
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

export class BrowserKernel extends MachineHost<MainToKernelMessage> {
  protected readonly hostName = "BrowserKernel";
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
  /** Monotonic within this host instance; distinct from per-realm image IDs. */
  private processGenerationRealm = 0;
  private workerStarting = false;
  private rejectedPersistentInitializationWorker: Worker | null = null;
  private persistentJournalQuiescenceUnproven = false;
  private releasePersistentJournalLease: BrowserPersistenceJournalLease | null = null;
  private releasePersistentComputerLease: (() => Promise<void>) | null = null;
  private rootfsFormatVersion: number | undefined;
  private rootfsJournalEnabled = false;
  private maxPages: number;
  private readonly memoryProfile: RuntimeMemoryProfile;
  /** Set when a caller asked for more per-process pages than the budget allows. */
  private clampedProcessMaxPagesFrom: number | undefined;
  protected options: Required<
    Pick<BrowserKernelOptions, "maxWorkers" | "env">
  > &
    BrowserKernelOptions;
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
  private rootfsExportProgress = new Map<number, (progress: StagedRootfsImageProgress) => void>();
  private pcmPort: MessagePort | null = null;
  private pcmDriver: BrowserPcmDriver | null = null;
  private audioActivity = false;
  private audioClosing = false;
  private audioMuted = false;
  private audioActivityListeners = new Set<(active: boolean) => void>();

  constructor(options: BrowserKernelOptions = {}) {
    super();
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
      corsProxy: structuredClone(options.corsProxy),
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
    experimentalResizablePersistenceName?: string;
    persistentComputerName?: string;
    persistenceComputerLease?: BrowserPersistenceComputerLease;
    requireExistingRootfsPersistence?: boolean;
    kernelWasm?: ArrayBuffer;
    vfsImage: Uint8Array | "default";
    lazyUrlBase?: string;
    /** See `lazyUrlMap` on the init message: the image is never rewritten. */
    lazyUrlMap?: Readonly<Record<string, string>>;
    /** See `lazyAssetDirectory` on the init message. */
    lazyAssetDirectory?: string;
    closedLazyAssets?: readonly ClosedLazyAsset[];
    rootfsNosuid?: boolean;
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
      rootfsNosuid: options.rootfsNosuid,
      experimentalResizablePersistenceName: options.experimentalResizablePersistenceName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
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
      rootfsNosuid: options.rootfsNosuid,
      experimentalResizablePersistenceName: options.experimentalResizablePersistenceName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
      requireExistingRootfsPersistence: options.requireExistingRootfsPersistence,
      takeVfsImageOwnership: true,
    });
  }

  async initFromOpfsImage(options: BrowserKernelOpfsImageInitOptions): Promise<void> {
    const wasmBytes = options.kernelWasm
      ? options.kernelWasm
      : await fetchDefaultBrowserKernelArtifact("kernelWasm");
    await this.bootWorker({
      kernelWasmBytes: wasmBytes,
      vfsImage: new Uint8Array(),
      opfsImage: await referenceOpfsFile(options.vfsImageFile),
      opfsImageIntegrity: options.integrity,
      lazyUrlBase: options.lazyUrlBase ?? import.meta.env.BASE_URL,
      lazyUrlMap: options.lazyUrlMap,
      lazyAssetDirectory: options.lazyAssetDirectory,
      closedLazyAssets: options.closedLazyAssets,
      rootfsNosuid: options.rootfsNosuid,
      experimentalResizablePersistenceName: options.experimentalResizablePersistenceName,
      persistentComputerName: options.persistentComputerName,
      persistenceComputerLease: options.persistenceComputerLease,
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
    await this.ask({ type: "set_process_limits", limits: this.processLimits() });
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
    experimentalResizablePersistenceName?: string;
    persistentComputerName?: string;
    persistenceComputerLease?: BrowserPersistenceComputerLease;
    requireExistingRootfsPersistence?: boolean;
    kernelWasmBytes: ArrayBuffer;
    vfsImage: Uint8Array;
    opfsImage?: OpfsFileReference;
    opfsImageIntegrity?: ImageIntegrity;
    savedDisk?: SavedDiskSource;
    lazyUrlBase?: string;
    lazyUrlMap?: Readonly<Record<string, string>>;
    lazyAssetDirectory?: string;
    closedLazyAssets?: readonly ClosedLazyAsset[];
    rootfsNosuid?: boolean;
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
    const closedLazyAssets = opts.closedLazyAssets && copyClosedLazyAssets(opts.closedLazyAssets);
    // Create the kernel worker
    if (this.processGenerationRealm === Number.MAX_SAFE_INTEGER) {
      throw new RangeError("process observation realm space exhausted");
    }
    const observationRealm = ++this.processGenerationRealm;
    const journalName = opts.experimentalResizablePersistenceName;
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
              : e.data.recovery === "older-computer" ? new OlderComputerError()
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
        this.maxVfsFileReadBytes = selectVfsFileReadBytes(this.options.maxVfsFileReadBytes, this.memoryProfile.kernelMaxPages);
        if (this.options.restore) this.countRequestsAbove(this.options.restore.checkpoint);
        const initMsg: MainToKernelMessage = {
          type: "init",
          observeProcessGenerations: typeof this.options.onProcessGenerationEvent === "function",
          remoteNetwork: this.options.remoteNetwork,
          kernelWasmBytes: transferBuf,
          vfsImage: opts.vfsImage,
          opfsImage: opts.opfsImage,
          opfsImageIntegrity: opts.opfsImageIntegrity,
          savedDisk: opts.savedDisk,
          restore: this.options.restore,
          lazyUrlBase: opts.lazyUrlBase,
          lazyUrlMap: opts.lazyUrlMap === undefined
            ? undefined
            : { ...opts.lazyUrlMap },
          lazyAssetDirectory: opts.lazyAssetDirectory,
          closedLazyAssets,
          rootfsNosuid: opts.rootfsNosuid,
          experimentalResizablePersistenceName: opts.experimentalResizablePersistenceName,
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
            exchangeByteLimit: exchangeByteLimit(this.memoryProfile.kernelMaxPages),
            exchangeActivation: this.options.exchange?.activation ?? "on-demand",
            memoryProfileId: this.memoryProfile.id,
            forkCopy: this.options.forkCopy,
            ...(this.options.directSyscalls === undefined ? {} : { directSyscalls: this.options.directSyscalls }),
            replication: this.options.replication,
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
          // These are copies, so the caller keeps its own.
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
        const worker = new Worker(linuxWorkerUrl, { type: "module" });
        this.linuxService = startLinuxWorkerService({
          initialize: (data, ports) => worker.postMessage(data, ports),
          onFailure: fail => {
            worker.onerror = event => fail(new Error(event.message));
            worker.onmessageerror = () => fail(new Error("The Linux worker sent an unreadable message"));
          },
          terminate: () => worker.terminate(),
        }, linux === true ? {} : linux, (address, port, socket) => this.registerHostTcpService(address, port, socket), {
          gateway: await this.netGatewayModule(),
          corsProxy: this.options.corsProxy,
          dnsAliases: this.options.dnsAliases,
        });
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
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const stdin = options.stdin ?? (!options.pty ? new Uint8Array() : undefined);

    const pid = await this.ask({
      type: "spawn",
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

    const exit = this.exitOf(pid, spawnStartedBeforeExitSequence);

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
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const stdin =
      options?.stdin ??
      (!options?.pty && !options?.onStarted ? new Uint8Array() : undefined);

    // Clone programBytes since it gets transferred (detached)
    const bytesToSend = programBytes.slice(0);

    const pid = await this.ask({
      type: "spawn",
      ...(options?.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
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

    const exitPromise = this.exitOf(pid, spawnStartedBeforeExitSequence);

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
    const spawnStartedBeforeExitSequence = this.exitSequence;
    const pid = await this.ask({
      type: "spawn",
      ownedJob: options?.ownedJob,
      ...(options?.memoryGroup === undefined ? {} : { memoryGroup: options.memoryGroup }),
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

    const exit = this.exitOf(pid, spawnStartedBeforeExitSequence);

    return { pid, exit };
  }

  /** The on-disk KIFS version reported at successful rootfs boot. */
  getRootfsFormatVersion(): number | undefined {
    return this.rootfsFormatVersion;
  }

  getRootfsJournalEnabled(): boolean {
    return this.rootfsJournalEnabled;
  }

  /** Inspect audio cursors without lending the kernel's shared memory. */
  async getAudioTransportSnapshot(): Promise<PcmTransportSnapshot> {
    return this.ask({ type: "audio_snapshot" });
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
        if (this.workerStarted) this.sendToWorker({ type: "pcm_output_failed" });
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

  /** Write a quiescent snapshot to an empty OPFS staging file without buffering it in JS. */
  async exportRootfsImageToFile(
    file: FileSystemFileHandle,
    onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<ImageIntegrity> {
    const result = await this.#exportRootfsFile(file, onProgress);
    if (!isImageIntegrity(result)) {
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

  /** Join a session over a connected peer's byte bridge to its host;
   *  resolves with the address the host assigned. */
  hasUnconfirmedKernelQuiescence(): boolean {
    return this.workerStarted || this.persistentJournalQuiescenceUnproven;
  }

  /** Destroy the kernel and release all resources. */
  async destroy(): Promise<void> {
    this.audioClosing = true;
    this.stopObserving();
    if (!this.workerStarted) return;
    this.shuttingDown = true;
    await this.closeLinuxService();
    const rejectedPersistentInitialization =
      this.rejectedPersistentInitializationWorker === this.kernelWorkerHandle;
    this.rejectedPersistentInitializationWorker = null;
    let gracefulDetachFailure: string | undefined;
    if ((this.initialized || rejectedPersistentInitialization) && this.kernelFatalError === null) {
      const outcome = await awaitGracefulKernelRealmDestroyOutcome(
        () => this.ask({ type: "destroy" }),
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
    this.forgetRequests(new Error("kernel host destroyed"));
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
    this.ptyOutputCallbacks.clear();
    this.options.onHttpBridgePendingRequests?.(0);
    this.rootfsExportProgress.clear();
    this.forgetListeners();
    // Release display storage even if callers retain the destroyed host.
    this.fbBindingGenerationByPid.clear();
    this.fbGenerationByPid.clear();
    this.framebuffers.clear();
    this.pendingPtyOutput.clear();
    this.pendingPtyOutputBytes = 0;
    this.pendingPtyOutputChunks = 0;
    this.pendingPtyOutputFailure = undefined;
    this.reportDestroyFailure(gracefulDetachFailure, realmTerminationFailure, "terminated the kernel worker realm");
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

  protected sendToWorker(msg: MainToKernelMessage, transfer?: Transferable[]): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.kernelWorkerHandle.postMessage(msg, transfer ?? []);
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

  protected override failKernelHost(error: Error): void {
    super.failKernelHost(error);
    this.rootfsExportProgress.clear();
  }

  private handleWorkerMessage(msg: KernelToMainMessage, observationRealm = this.processGenerationRealm): void {
    if (this.handleSharedMessage(msg, observationRealm)) return;
    switch (msg.type) {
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
      case "exit": {
        // WHY: a crashing process may never run munmap/close and therefore
        // never emit fb_unbind. Drop its display storage
        // and cached pixel views at the authoritative process-exit boundary.
        this.releaseProcessFramebuffer(msg.pid, msg.generation);
        this.takeExit(msg.pid, msg.status);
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
        this.options.onListenTcp?.(msg.pid, msg.port);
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
        this.sendToWorker({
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
      case "rootfs_image_export_progress":
        try { this.rootfsExportProgress.get(msg.requestId)?.(msg.progress); } catch {}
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
