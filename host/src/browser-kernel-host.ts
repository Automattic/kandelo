import { startLinuxWorkerService } from "./linux/worker-service";
import linuxWorkerUrl from "./linux/browser-worker.ts?worker&url";
export type { ProcessGenerationEvent } from "./process-generation-observation";
export type { SpawnOptions } from "./computer";
import type { PcmTransportSnapshot } from "./audio/pcm-transport";
import {
  checkNames, checkStart, Computer, COMPUTER_OPTIONS, splitOptions, type ComputerOptions, type Names,
} from "./computer";
import { internals, setMachine } from "./internals";
export { internals };
import { MachineHost, type InternalOptions } from "./machine-host";
import type { ImageSource, MachineLazyFiles, SavedComputer, StartOptions } from "./start-options";
import { referenceOpfsFile } from "./vfs/opfs-file-reference";
import { createOwnedJobLifetime } from "./owned-job-lifetime";
/**
 * BrowserKernel — a computer in this page. Its kernel runs in a Worker of its
 * own, and this is only the page's end: display, sound and requests.
 */

import { FramebufferRegistry } from "./framebuffer/registry";
import type { StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
import type {
  BrowserPlatform,
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
  ProcessLimits,
} from "./browser-kernel-protocol";
import type { HttpRequest, HttpResponse } from "./networking/in-kernel-http";
import { withBrowserMitmCaEnv } from "./networking/browser-mitm-ca-env";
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
  selectVfsFileReadBytes,
  type RuntimeMemoryProfile,
} from "./runtime-memory-profile";
import { copyClosedLazyAssets } from "./vfs/closed-lazy-assets";
import {
  acquireBrowserPersistenceComputerLease,
  claimBrowserPersistenceComputerLease,
  type BrowserPersistenceComputerLease,
} from "./browser-persistence-computer-lease";
import { acquireBrowserPersistenceJournalLease, type BrowserPersistenceJournalLease } from "./browser-persistence-journal-lease";
import { maybeDecompressImage } from "./vfs/vfs-image-transport";
import type { ImageIntegrity } from "./vfs/image-integrity";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import { BrowserPcmDriver } from "./audio/browser-pcm-driver";
import { formatErrorSummary, formatHostErrorDiagnostic } from "./host-diagnostic";
import type { PcmOutputState } from "./audio/pcm-driver";

// Allow the worker to drain exec retirement (5s), blocked guests (1.5s),
// framebuffer acknowledgements and PCM (2s each) before terminating its realm.
// Cutting cleanup short can strand Atomics.wait-blocked children on runtimes
// whose terminate() cannot reclaim them (older WebKit and Safari builds).
const DESTROY_REQUEST_TIMEOUT_MS = 15_000;
const MAX_EARLY_PTY_OUTPUT_BYTES = 64 * 1024;
const MAX_EARLY_PTY_OUTPUT_CHUNKS = 4_096;
const defaultPcmWorkletUrl = new URL(
  "./audio/pcm-audio-worklet.js",
  import.meta.url,
);

export interface BrowserKernelOptions extends ComputerOptions {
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
  /** Called when a process writes to stdout */
  onStdout?: (data: Uint8Array) => void;
  /** Called when a process writes to stderr */
  onStderr?: (data: Uint8Array) => void;
  /** Browser pages that are not controlled by Kandelo's service worker can
   *  use this to route guest HTTP(S) and external lazy VFS downloads through
   *  a CORS-capable proxy. Same-origin lazy assets remain direct. */
  corsProxy?: BrowserCorsProxyConfig;
}

/** The options that only our own code uses. */
export interface InternalBrowserOptions extends InternalOptions {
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
   * Override the detected runtime memory profile by id ("desktop" or
   * "constrained"). Intended for tests and deliberate product decisions; the
   * chosen id is reported through `onHostDiagnostic` when it is not the
   * default desktop budget.
   */
  memoryProfile?: string;
  /** The environment of a program that is started without its own. */
  env?: string[];
  /** PID-attributed stdout for protected runners and process-aware consumers. */
  onProcessStdout?: (pid: number, data: Uint8Array) => void;
  /** PID-attributed stderr for protected runners and process-aware consumers. */
  onProcessStderr?: (pid: number, data: Uint8Array) => void;
  /** Called when a port gets its first listening process. */
  onListenTcp?: (pid: number, port: number) => void;
  /** Debug: log every syscall to the kernel-worker console. Noisy. */
  enableSyscallLog?: boolean;
  /** Debug: only log syscalls for processes of the given pointer width
   *  (4=wasm32, 8=wasm64). Use 8 to focus on a single wasm64 process in a
   *  mixed-arch demo. */
  syscallLogPtrWidth?: 4 | 8;
  /** Names that stand for a web address (WebGatewayOptions.dnsAliases). */
  dnsAliases?: Record<string, string>;
  /** Override the packaged PCM AudioWorklet asset URL. */
  audioWorkletUrl?: string | URL;
}

export type BrowserMachineOptions = BrowserKernelOptions & InternalBrowserOptions;

export const BROWSER_OPTIONS: Names<BrowserKernelOptions> = {
  ...COMPUTER_OPTIONS, maxMemoryPages: true, onStdout: true, onStderr: true, corsProxy: true,
};

/** The arguments for `new BrowserKernel(...)` from all options in one object. */
export const browserOptions = (all: BrowserMachineOptions = {}) =>
  splitOptions<BrowserKernelOptions, InternalBrowserOptions>(all, BROWSER_OPTIONS);

export type BrowserImageSource =
  | ImageSource
  /** A file in the browser's storage. Its parts are checked with `integrity` as
   * they are read. */
  | { file: FileSystemFileHandle; integrity?: ImageIntegrity }
  /** The disk of `savedComputer`, which has all files. */
  | "disk";

export type BrowserStartOptions = StartOptions<BrowserImageSource>;

/** `BrowserImageSource`, with what only our own code uses. */
export type BrowserMachineImageSource =
  | BrowserImageSource
  /** The disk of `savedComputer`, but it is only an image that was downloaded to its place,
   * and has this SHA-256. This makes it the computer's own. */
  | { downloadedDisk: string };

export interface BrowserMachineSavedComputer extends SavedComputer {
  /**
   * What keeps other pages from using the computer meanwhile: its name if that
   * is not `name`, or a lease that the page has already.
   */
  lock?: string | BrowserPersistenceComputerLease;
}

/** `BrowserStartOptions`, with what only our own code uses. */
export interface BrowserMachineStartOptions extends StartOptions<BrowserMachineImageSource, BrowserMachineSavedComputer, MachineLazyFiles> {
  /** Take the buffer of `from` away from the caller instead of copying it. It
   * must be the whole buffer. */
  transferImage?: boolean;
  /**
   * What the computer itself asks for, if only its disk knows that. This runs
   * once, when files can be read, and `start` resolves after it.
   */
  limits?: () => Promise<Pick<BrowserKernelOptions, "maxWorkers" | "maxMemoryPages">>;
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
 * Fetch the image that comes with Kandelo, for `from: "default"`.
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
      `from: "default" could not fetch the canonical rootfs image ` +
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

function isWholeBuffer({ buffer, byteLength }: Uint8Array): boolean {
  return buffer instanceof ArrayBuffer && byteLength === buffer.byteLength;
}

async function readImageSource(
  from: ImageSource | { file: FileSystemFileHandle; integrity?: ImageIntegrity },
): Promise<BrowserPlatform["image"]> {
  if (typeof from === "object" && "file" in from) {
    return { file: await referenceOpfsFile(from.file), integrity: from.integrity };
  }
  const bytes = from === "default" ? await fetchDefaultRootfsVfsImage() : from;
  return { bytes: decodeVfsImage(bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)) };
}

/** A computer in this page. */
export class BrowserKernel extends Computer {
  constructor(options?: BrowserKernelOptions);
  /** @internal */
  constructor(options: BrowserKernelOptions | undefined, internal: InternalBrowserOptions);
  constructor(options: BrowserKernelOptions = {}, internal: InternalBrowserOptions = {}) {
    super();
    checkNames("BrowserKernel", options, BROWSER_OPTIONS);
    setMachine(this, new BrowserMachine({ ...options, ...internal }));
  }

  /**
   * Start the computer. Programs can run once this resolves (`spawn`).
   *
   * The kernel has the computer's files, and this page keeps none of them.
   */
  async start(options: BrowserStartOptions): Promise<void> {
    checkStart(options);
    await internals(this).start(options);
  }

  /** Hear what the program on the terminal of `pid` writes, also what it wrote
   * since it started. */
  onPtyOutput(pid: number, callback: (data: Uint8Array) => void): void { internals(this).onPtyOutput(pid, callback); }

  /** Let programs be heard. Browsers allow that only in the handler of a click
   * or a key. */
  resumeAudio(): Promise<void> { return internals(this).resumeAudio(); }

  /** Save the computer's files as an image, from which a computer can start
   * anywhere, in an empty file of the browser's storage. Programs may go on
   * meanwhile. */
  exportBootableImage(file: FileSystemFileHandle): Promise<{ length: number }> {
    return internals(this).exportBootableImage(file);
  }
}

/** The machine behind a `BrowserKernel`; see `internals()`. */
export class BrowserMachine extends MachineHost<MainToKernelMessage> {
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
    Pick<BrowserMachineOptions, "maxWorkers" | "env">
  > &
    BrowserMachineOptions;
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
   * happens when `spawn` is awaited (process is running) before
   * PtyTerminal calls onPtyOutput. Drained when a callback registers. */
  private earlyPtyOutput = new Map<number, { chunks: Uint8Array[]; bytes: number; overflowed: boolean }>();
  private pcmPort: MessagePort | null = null;
  private pcmDriver: BrowserPcmDriver | null = null;
  private audioActivity = false;
  private audioClosing = false;
  private audioMuted = false;
  private audioActivityListeners = new Set<(active: boolean) => void>();

  constructor(options: BrowserMachineOptions) {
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
    this.report(diagnostic);
  }

  private processLimits(): ProcessLimits {
    return {
      maxMemoryPages: this.maxPages,
      maxProcessMemoryBytes: this.options.maxProcessMemoryBytes
        ?? this.options.maxWorkers * this.maxPages * WASM_PAGE_SIZE,
    };
  }

  /** Set the limits that the computer asks for, before its first program. */
  private async setProcessLimits(requested: Pick<BrowserKernelOptions, "maxWorkers" | "maxMemoryPages">): Promise<void> {
    const clamped = clampProcessMaxPages(requested.maxMemoryPages, this.memoryProfile);
    this.maxPages = clamped.pages;
    this.clampedProcessMaxPagesFrom = clamped.clampedFrom;
    this.options.maxWorkers = requested.maxWorkers ?? DEFAULT_MAX_WORKERS;
    if (clamped.clampedFrom !== undefined) this.reportMemoryProfile();
    await this.ask({ type: "set_process_limits", limits: this.processLimits() });
  }

  /**
   * Start the computer. Programs can run once this resolves (`spawn`).
   *
   * The kernel has the computer's files, and this page keeps none of them.
   */
  async start(options: BrowserMachineStartOptions): Promise<void> {
    const { from, savedComputer, transferImage = false } = options;
    const downloadedDisk = typeof from === "object" && "downloadedDisk" in from ? from.downloadedDisk : undefined;
    if (downloadedDisk !== undefined && !/^[0-9a-f]{64}$/.test(downloadedDisk)) {
      throw new Error("Invalid SHA-256 of the saved computer's image");
    }
    const fromDisk = from === "disk" || downloadedDisk !== undefined;
    if (fromDisk && savedComputer === undefined) throw new Error("A computer starts from its disk only if it is saved");
    const [kernelWasm, image] = await Promise.all([
      options.kernel ?? fetchDefaultBrowserKernelArtifact("kernelWasm"),
      fromDisk ? null : readImageSource(from as Exclude<BrowserMachineImageSource, "disk" | { downloadedDisk: string }>),
    ]);
    if (this.workerStarted || this.workerStarting || this.persistentJournalQuiescenceUnproven) {
      throw new Error("browser kernel worker is already running");
    }
    if (transferImage && !(image !== null && "bytes" in image && isWholeBuffer(image.bytes))) {
      throw new Error("only an image that is one whole ordinary ArrayBuffer can be transferred");
    }
    const lazyFiles = { ...options.lazyFiles, urlBase: options.lazyFiles?.urlBase ?? import.meta.env.BASE_URL };
    if (lazyFiles.assetDirectory !== undefined) {
      // Reject a malformed directory here, as NodeKernelHost does, rather
      // than on the first lazy read inside the worker.
      resolveImageOwnedLazyAsset(lazyFiles.assetDirectory, "kandelo-lazy:programs/probe");
    }
    this.kernelFatalError = null;
    this.shuttingDown = false;
    const closedAssets = lazyFiles.closedAssets && copyClosedLazyAssets(lazyFiles.closedAssets);
    // Create the kernel worker
    if (this.processGenerationRealm === Number.MAX_SAFE_INTEGER) {
      throw new RangeError("process observation realm space exhausted");
    }
    const observationRealm = ++this.processGenerationRealm;
    let releaseJournalLease: BrowserPersistenceJournalLease | null = null;
    let releaseComputerLease: (() => Promise<void>) | null = null;
    this.workerStarting = true;
    try {
      if (savedComputer !== undefined) {
        const { name, lock = name } = savedComputer;
        if (typeof lock === "string") {
          releaseComputerLease = await acquireBrowserPersistenceComputerLease(lock);
        } else {
          const releaseClaim = claimBrowserPersistenceComputerLease(lock);
          releaseComputerLease = async () => { releaseClaim(); };
        }
        releaseJournalLease = await acquireBrowserPersistenceJournalLease(name);
      }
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
    this.persistentJournalQuiescenceUnproven = savedComputer !== undefined;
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
        this.endFailedWorkers();
        console.error(`[BrowserKernel] ${err.message}`);
      };
    }
    worker.onerror = (e: ErrorEvent) => {
      if (!this.workerStarted || this.kernelWorkerHandle !== worker) return;
      const err = new Error(`Kernel worker error: ${e.message}`);
      this.failKernelHost(err);
      this.endFailedWorkers();
      this.reportWorkerFailure(`kernel worker error: ${e.message}`);
    };
    worker.onmessageerror = () => {
      if (this.kernelWorkerHandle === worker) this.failStart(new Error("The kernel Worker sent an unreadable message"));
    };

    try {
      this.reportMemoryProfile();
      await this.startKernel(() => {
        // Slice so the caller's ArrayBuffer isn't detached (allows restart)
        const kernelWasmBytes = kernelWasm.slice(0);
        this.maxVfsFileReadBytes = selectVfsFileReadBytes(this.options.maxVfsFileReadBytes, this.memoryProfile.kernelMaxPages);
        const { options: machine, memoryProfile } = this;
        const initMsg: MainToKernelMessage = {
          ...this.startMessage(memoryProfile, this.processLimits()),
          kernelWasmBytes,
          supervisorPort: this.supervisorPort!,
          rootfsNosuid: options.nosuid,
          lazyFiles: { ...lazyFiles, urlMap: lazyFiles.urlMap && { ...lazyFiles.urlMap }, closedAssets },
          savedComputer: savedComputer && {
            name: savedComputer.name,
            mustExist: from === "disk" || savedComputer.mustExist,
            disk: fromDisk ? { installImageSha256: downloadedDisk } : undefined,
          },
          platform: {
            image,
            gpuExecutorUrl: machine.gpuExecutorUrl,
            gpuTestHooks: machine.gpuTestHooks && { ...machine.gpuTestHooks },
            displayPort: machine.displayPort,
            env: machine.env,
            enableSyscallLog: machine.enableSyscallLog,
            syscallLogPtrWidth: machine.syscallLogPtrWidth,
            dnsAliases: machine.dnsAliases,
            corsProxy: machine.corsProxy,
          },
        };
        const transfer: Transferable[] = [kernelWasmBytes, this.supervisorPort!];
        this.supervisorPort = null;
        // A copy of a whole image can be more than the page can have.
        if (transferImage) transfer.push((image as { bytes: Uint8Array<ArrayBuffer> }).bytes.buffer);
        // These are copies, so the caller keeps its own.
        for (const { bytes } of closedAssets ?? []) transfer.push(bytes.buffer as ArrayBuffer);
        if (this.options.remoteNetwork?.role === "joiner") {
          transfer.push(this.options.remoteNetwork.peer.port as MessagePort);
        }
        if (this.options.displayPort !== undefined) transfer.push(this.options.displayPort);
        worker.postMessage(initMsg, transfer);
      });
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
      if (options.limits !== undefined) await this.setProcessLimits(await options.limits());
    } catch (error) {
      // WHY: an init_error leaves no usable kernel, but the browser worker
      // remains alive unless the host explicitly releases it. Mirror Node:
      // failed initialization owns and tears down its half-created worker.
      await this.destroy();
      throw error;
    }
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
   * output that arrived before this call (e.g., when `spawn` returns the
   * process is already running). */
  onPtyOutput(pid: number, callback: (data: Uint8Array) => void): void {
    const early = this.earlyPtyOutput.get(pid);
    if (early?.overflowed) {
      throw new Error(`PTY output of process ${pid} exceeded ${MAX_EARLY_PTY_OUTPUT_BYTES} bytes or ${
        MAX_EARLY_PTY_OUTPUT_CHUNKS} chunks before anybody listened`);
    }
    this.ptyOutputCallbacks.set(pid, callback);
    this.earlyPtyOutput.delete(pid);
    for (const chunk of early?.chunks ?? []) callback(chunk);
  }

  /** Keep output for `onPtyOutput`. Of a terminal that nobody listens to for too
   * long, nothing is kept, and `onPtyOutput` says so. */
  private keepEarlyPtyOutput(pid: number, data: Uint8Array): void {
    let early = this.earlyPtyOutput.get(pid);
    if (early === undefined) this.earlyPtyOutput.set(pid, early = { chunks: [], bytes: 0, overflowed: false });
    if (early.overflowed || data.byteLength === 0) return;
    early.bytes += data.byteLength;
    early.chunks.push(data);
    if (early.bytes > MAX_EARLY_PTY_OUTPUT_BYTES || early.chunks.length > MAX_EARLY_PTY_OUTPUT_CHUNKS) {
      early.chunks = [];
      early.overflowed = true;
    }
  }

  /** Write a quiescent snapshot to an empty OPFS staging file without buffering it in JS. */
  async exportRootfsImageToFile(
    file: FileSystemFileHandle,
    onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<ImageIntegrity> {
    return this.exportTo(await referenceOpfsFile(file), onProgress);
  }

  /** Stage a portable VFS image of the live root filesystem in an empty OPFS file. */
  async exportBootableImage(
    file: FileSystemFileHandle,
    onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<{ length: number }> {
    return this.exportPortableTo(await referenceOpfsFile(file), onProgress);
  }

  /** Whether the kernel Worker may still write to the disk of a saved computer. */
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
    // One that could not open its disk may still have files of it.
    const holdsDisk = this.startRefused && this.releasePersistentJournalLease !== null;
    let gracefulDetachFailure: string | undefined;
    if ((this.initialized || holdsDisk) && this.kernelFatalError === null) {
      const { failure, answered } = await this.endGracefully(
        this.releasePersistentJournalLease !== null, DESTROY_REQUEST_TIMEOUT_MS);
      gracefulDetachFailure = failure;
      if (answered) this.persistentJournalQuiescenceUnproven = false;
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
    this.forgetListeners();
    // Release display storage even if callers retain the destroyed host.
    this.fbBindingGenerationByPid.clear();
    this.fbGenerationByPid.clear();
    this.framebuffers.clear();
    this.earlyPtyOutput.clear();
    this.reportDestroyFailure(gracefulDetachFailure, realmTerminationFailure, "terminated the kernel worker realm");
  }

  // ── Private helpers ──

  /** Without its own, a program has the environment of `InternalBrowserOptions`. */
  protected override environment(given: readonly string[] = this.options.env): string[] {
    return withBrowserMitmCaEnv(super.environment(given));
  }

  protected sendToWorker(msg: MainToKernelMessage, transfer?: Transferable[]): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.kernelWorkerHandle.postMessage(msg, transfer ?? []);
  }

  /**
   * End the kernel Worker and the Worker supervisor together; ending the
   * supervisor ends every process and pthread Worker it owns.
   */
  protected endFailedWorkers(): void {
    this.terminateKernelRealms();
    this.ownedJobLifetime.close();
  }

  private terminateKernelRealms(): void {
    this.kernelWorkerHandle.terminate();
    const supervisor = this.supervisorHandle;
    this.supervisorHandle = null;
    supervisor?.terminate();
  }

  private handleWorkerMessage(msg: KernelToMainMessage, observationRealm = this.processGenerationRealm): void {
    if (this.handleSharedMessage(msg, observationRealm)) return;
    switch (msg.type) {
      case "ready": {
        if (msg.pcmPort) {
          this.audioClosing = false;
          this.pcmPort = msg.pcmPort;
        }
        this.rootfsFormatVersion = msg.rootfsFormatVersion;
        this.rootfsJournalEnabled = msg.rootfsJournalEnabled === true;
        this.kernelStarted();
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
      case "exit": {
        // WHY: a crashing process may never run munmap/close and therefore
        // never emit fb_unbind. Drop its display storage
        // and cached pixel views at the authoritative process-exit boundary.
        this.releaseProcessFramebuffer(msg.pid, msg.generation);
        this.takeExit(msg.pid, msg.status);
        break;
      }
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
        if (cb) cb(msg.data);
        else this.keepEarlyPtyOutput(msg.pid, msg.data);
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
