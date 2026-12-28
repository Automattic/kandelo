import { Session as InspectorSession } from "node:inspector";
import { releaseBytes } from "./program-bytes";
import type { MachineCheckpoint } from "./migration/checkpoint";
import { type StagedRootfsImageStorage } from "./vfs/staged-rootfs-image";
import { getHeapStatistics } from "node:v8";
import { ServiceNetwork } from "./networking/service-network";
import { readSyscallCounts } from "./process-answers";
import { MACHINE_REQUEST } from "./machine-request";
import { machineRequests, type ServedRequest } from "./machine-requests";
/**
 * Node.js kernel worker entry point — general-purpose, message-based.
 *
 * Runs CentralizedKernelWorker in a dedicated worker_thread so the kernel's
 * Atomics.waitAsync event loop runs independently of the main thread's libuv
 * loop. This eliminates the 3-4x throughput penalty observed when the kernel
 * shares the main thread.
 *
 * Protocol (see node-kernel-protocol.ts):
 *   Main → Worker: init, spawn, machine_request, terminate_process, destroy
 *   Worker → Main: ready, response, exit, stdout, stderr, host_diagnostic,
 *                  pty_output, lazy_download, disk_storage
 */
import { parentPort } from "node:worker_threads";
import {
  closeSync,
  createReadStream,
  existsSync,
  ftruncateSync,
  fstatSync,
  fsyncSync,
  linkSync,
  lstatSync,
  mkdtempSync,
  openSync,
  readSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
  writeSync,
} from "node:fs";
import { Readable } from "node:stream";
import { freemem, loadavg, tmpdir, totalmem } from "node:os";
import type { ResolvedStore } from "./vfs/resolved-store";
import { openNodeDeferredByteStorage } from "./vfs/node-deferred-byte-storage";
import { basename, dirname, isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";
import { CentralizedKernelWorker } from "./kernel-worker";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import { HostDirectories, NodePlatformIO, type ProgramFiles } from "./vfs/host-directories";
import { HostFileTable } from "./vfs/host-file-table";
import { nodeDiskDirectory } from "./vfs/node-overlay-storage";
import { NoValidOverlayGenerationError, OlderComputerError, UnconfirmedDiskError } from "./vfs/saved-computer";
import {
  NodeTimeProvider,
} from "./vfs";
import type { LazyFetch } from "./vfs/lazy-download-event";
import type { LazyPrepare } from "./vfs/deferred-fetch";
import { imageReadFromContainer } from "./vfs/deferred-fetch";
import { NodeImageReader } from "./vfs/node-image-reader";
import { copySessionSeedTrees } from "./vfs/session-seed";
import { createClosedLazyAssetFetcher, createClosedLazyAssetSourceFetcher } from "./vfs/closed-lazy-assets";
import { TcpNetworkBackend } from "./networking/tcp-backend";
import { OfflineEgressBackend } from "./networking/offline-egress-backend";
import { NodeLazyAssetResolver } from "./node-lazy-asset-resolver";
import { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import { nodeKgpuConfig } from "./kgpu-node";
import { createNodeForkResumeServiceWorker } from "./fork-resume-service-node";
import { createProcessMemoryRetirementPressureHook } from "./process-memory";
import { v8Collector } from "./v8-collector";
import type { ProcessMemories } from "./process-memories";
import type { MachineUsage, PlatformIO } from "./types";
import type {
  MainToKernelMessage,
  KernelToMainMessage,
  InitMessage,
} from "./node-kernel-protocol";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { closeKernelRealmStorageAsync, kernelRealmDestroyResult } from "./kernel-realm-destroy";
import { StorageCloseLedger } from "./storage-close-ledger";
import {
  configureRootfsOverlayFromImage,
} from "./process-lifecycle";
import { ProgramRuntime } from "./program-runtime";

if (!parentPort) {
  throw new Error("node-kernel-worker-entry must run in a worker_thread");
}

const port = parentPort;

// --- State ---

let kernelWorker: CentralizedKernelWorker;
let hasMemoryGroups = false;
let persistentOverlayLock: import("node:sqlite").DatabaseSync | null = null;
let workerAdapter: SupervisedWorkerAdapter;
let processMemories: ProcessMemories;
const reclamationMeasurementPressure = (() => {
  const configured = process.env.KANDELO_RECLAIM_PRESSURE_BYTES;
  if (configured === undefined) return undefined;
  if (process.env.KANDELO_RECLAIM_MEASUREMENT !== "1") {
    throw new Error(
      "KANDELO_RECLAIM_PRESSURE_BYTES is restricted to the reclamation " +
      "measurement harness",
    );
  }
  const bytes = Number(configured);
  if (!Number.isSafeInteger(bytes) || bytes < 0) {
    throw new Error(
      `invalid KANDELO_RECLAIM_PRESSURE_BYTES: ${configured}`,
    );
  }
  return bytes;
})();
// WHY: 4 MiB is the measured default. Repeated zero-byte controls on current
// Node engines sometimes retained history-proportional RSS and sometimes
// collected it in a later large step; enabled runs reclaimed consistently in
// the same harness. Keep this internal: it is an engine nudge, not a
// user-facing memory ownership or collection guarantee. See
// docs/measurements/2026-07-28-process-memory-retirement-rss.md.
const processMemoryRetirementPressureHook =
  createProcessMemoryRetirementPressureHook(
    reclamationMeasurementPressure,
    v8Collector(),
  );
/** The transport this boot resolves the `/` image's deferred addresses
 *  through: a closed-asset bundle, a closed-asset source, or the dev fallback
 *  in `mountHostDirectories`. Handed to the kernel's rootfs in `handleInit`
 *  as the fetcher behind `host_resolve_resource`. */
let rootfsLazyFetcher: LazyFetch | undefined;
let rootfsLazyPrepare: LazyPrepare | undefined;
let resolvedStore: ResolvedStore | undefined;
let initReady = false;
let kernelFatalReported = false;
/** Per-boot scratch directory; cleaned up on `destroy`. Only set when the
 *  worker mounts host directories from the default mount spec. */
let sessionDir: string | null = null;
let nodeImageReader: NodeImageReader | null = null;
const PCM_DESTROY_DRAIN_TIMEOUT_MS = 2000;

const vforkMechanismTraceEnabled = Boolean(process.env.KERNEL_SYSCALL_LOG);

/** The programs of this machine; see program-runtime.ts. */
const runtime = new ProgramRuntime({
  kernel: () => kernelWorker,
  memories: () => processMemories,
  hasMemoryGroups: () => hasMemoryGroups,
  createWorker: (init) => workerAdapter.createWorker(init),
  post: (message) => post(message),
  publishExit: (pid, _image, status) => post({ type: "exit", pid, status }),
  imageFields: () => ({}),
  terminationProvesQuiescence: true,
  tracing: () => vforkMechanismTraceEnabled,
  wantsTestFault: (variable) => process.env[variable] === "once",
  fatal: (error) => terminatePoisonedKernelWorker(error),
});
const {
  programs, creators: processMemoryCreators,
  snapshotGate: rootfsSnapshotGate, jobs: ownedJobs,
} = runtime;
const { reportHostDiagnostic, respond, respondError } = runtime.lifecycle;

function post(msg: KernelToMainMessage, transfer?: ArrayBuffer[]) {
  if ((msg.type === "stdout" || msg.type === "stderr") && ownedJobs.output(msg.pid, msg.type, msg.data)) return;
  if (msg.type === "exit") ownedJobs.exited(msg.pid, msg.status);
  port.postMessage(msg, transfer ?? []);
}

function terminatePoisonedKernelWorker(error: Error): void {
  closeNetwork();
  if (kernelFatalReported) return;
  kernelFatalReported = true;
  const detail = formatHostErrorDiagnostic(error);
  try {
    try {
      reportHostDiagnostic({
        pid: 0,
        source: "kernel fatal",
        message: `[node-kernel-worker] fatal kernel instance failure: ${detail}`,
      });
    } catch (reportError) {
      console.error(
        "[node-kernel-worker] could not report fatal diagnostic:",
        reportError,
      );
    }
    try {
      post({ type: "kernel_fatal", error: detail });
    } catch (postError) {
      console.error(
        "[node-kernel-worker] could not post fatal state:",
        postError,
      );
    }
  } finally {
    // WHY: a trapped kernel export can strand Rust's global transfer
    // reservation in Executing state. Do not call back into that generation;
    // terminate its process workers directly and stop this worker thread.
    runtime.terminateAll();
    void cleanupSessionDir().catch(error => {
      console.warn("[node-kernel-worker] fatal storage cleanup failed", error);
    });
    queueMicrotask(() => process.exit(1));
  }
}

function reportWorkerProtocolError(message: string): void {
  reportHostDiagnostic({
    pid: 0,
    source: "worker protocol",
    message: `[node-kernel-worker] ${message}`,
  });
}

// --- Init ---

/**
 * Resolve a repository-served address before the transport fetches it. Every
 * image URL is resolved in one checkpoint started on the first lazy read in a
 * separate worker, which can take longer than the transfer idle timeout on a
 * large image. Running it as the transport's preparation step keeps that local
 * work out of the transfer's deadline; see `LazyPrepare`.
 * A failed URL rethrows only when fetched, so latent bad assets do not abort boot.
 */
async function prepareRepoLazyAsset(url: string): Promise<void> {
  if (/^https?:\/\//.test(url) || url.startsWith("file://")) return;
  await repoLazyAssetResolver!.resolve(url);
}

/**
 * Serve the image's lazy assets from repository trees. Programs that never
 * read these assets need no resolver preparation; a lazy read awaits its
 * pinned path (already settled by `prepareRepoLazyAsset`) before reading bytes.
 */
function createRepoLazyAssetFetcher(): LazyFetch {
  return async (url, init) => {
    if (/^https?:\/\//.test(url)) return globalThis.fetch(url, init);
    const path = url.startsWith("file://")
      ? fileURLToPath(url)
      : await repoLazyAssetResolver!.resolve(url);
    if (!existsSync(path)) return new Response(null, { status: 404 });
    const size = statSync(path).size;
    const body = Readable.toWeb(createReadStream(path, { signal: init?.signal ?? undefined }));
    return new Response(body as ReadableStream<Uint8Array>, {
      status: 200,
      headers: { "content-length": String(size) },
    });
  };
}

function programFiles(msg: InitMessage): ProgramFiles {
  return {
    table: new HostFileTable(msg.openHostFiles),
    close: (handle) => post({ type: "close_host_file", handle }),
  };
}

/** The host directories of a machine whose kernel serves `/`. */
async function mountHostDirectories(msg: InitMessage): Promise<HostDirectories> {
  sessionDir = mkdtempSync(join(tmpdir(), "wasm-posix-session-"));
  try {
    const seeds = copySessionSeedTrees(msg.sessionSeedTrees ?? [], sessionDir);
    return new HostDirectories([...seeds, ...(msg.extraMounts ?? [])], new NodeTimeProvider(), programFiles(msg));
  } catch (error) {
    await cleanupSessionDir();
    throw error;
  }
}

let repoLazyAssetResolver: NodeLazyAssetResolver | undefined;

let sessionCleanup: Promise<void> | undefined;
const storageCloseLedger = new StorageCloseLedger();

function cleanupSessionDir(): Promise<void> {
  sessionCleanup ??= closeKernelRealmStorageAsync([
    () => kernelWorker?.disposeRootfsDeferredTransport(),
    async () => { await resolvedStore?.close(); resolvedStore = undefined; },
    async () => { await repoLazyAssetResolver?.close(); repoLazyAssetResolver = undefined; },
    () => { nodeImageReader?.close(); nodeImageReader = null; },
    async () => { await storageCloseLedger.beginRetirement(); storageCloseLedger.closeAll(); },
  ]).then(() => {
    persistentOverlayLock?.close();
    persistentOverlayLock = null;
    if (sessionDir) {
      try {
        rmSync(sessionDir, { recursive: true, force: true });
      } catch {
        // WHY: a graceful/fatal worker path must attempt cleanup, but native
        // handles can transiently retain files and abrupt process termination
        // cannot run this hook. Never treat this best-effort cleanup as the
        // ownership proof; private inode creation before ready is that proof.
      }
    }
    sessionDir = null;
    rootfsLazyFetcher = undefined;
    rootfsLazyPrepare = undefined;
  });
  return sessionCleanup;
}

let services: ServiceNetwork | undefined;

function closeNetwork(): void {
  kernelWorker?.sessionLinks.dispose();
  services?.dispose();
}

async function acquireRootfsStorageLock(path: string): Promise<import("node:sqlite").DatabaseSync> {
  if (!isAbsolute(path) || basename(path) === "." || basename(path) === "..") {
    throw new Error("rootfs persistence path must be an absolute file path");
  }
  const lockPath = `${path}.lock`;
  const lockStat = lstatSync(lockPath, { throwIfNoEntry: false });
  if (lockStat !== undefined && (!lockStat.isFile() || lockStat.nlink !== 1)) {
    throw new Error(`rootfs persistence has a legacy or invalid lock at ${lockPath}; verify its owner has stopped before removing it`);
  }
  const sqliteModuleName = "node:sqlite";
  const { DatabaseSync }: typeof import("node:sqlite") = await import(sqliteModuleName);
  const lock = new DatabaseSync(lockPath, { timeout: 0 });
  try {
    lock.exec("BEGIN EXCLUSIVE");
    return lock;
  } catch (error) {
    lock.close();
    throw error;
  }
}

/**
 * The `KernelConfig.machineUsage` source for an init message's
 * `machineUsage`: this host's current figures for `"host"`, fixed figures,
 * or none.
 */
function nodeMachineUsage(
  setting: InitMessage["config"]["machineUsage"],
): (() => MachineUsage) | undefined {
  if (setting === undefined) return undefined;
  if (setting !== "host") return () => setting;
  return () => {
    const [load1, load5, load15] = loadavg();
    return { totalRam: totalmem(), freeRam: freemem(), loads: [load1, load5, load15] };
  };
}

async function handleInit(msg: InitMessage) {
  if (msg.observeProcessGenerations === true) runtime.observe();
  processMemoryCreators.assertOpen("kernel initialization");
  initReady = false;
  if (msg.rootfsImageFile !== undefined) {
    if (msg.rootfsImage !== undefined) {
      throw new Error("rootfs image cannot have both file and in-memory sources");
    }
    nodeImageReader = NodeImageReader.open(msg.rootfsImageFile);
  } else if (msg.rootfsImageIntegrity !== undefined) {
    throw new Error("rootfs image file integrity requires a file source");
  }
  const hasRootfsImage = msg.rootfsImage !== undefined || nodeImageReader !== null;
  // Process and pthread Workers belong to the Worker supervisor, the
  // kernel Worker's sibling (host/src/worker-supervisor.ts).
  const supervisorPort = msg.supervisorPort;
  workerAdapter = new SupervisedWorkerAdapter({
    postMessage: (message, transfer) =>
      supervisorPort.postMessage(message, (transfer ?? []) as unknown as import("node:worker_threads").Transferable[]),
    onMessage: (handler) => supervisorPort.on("message", handler),
  });
  // Read at each spare's start, once the kernel below exists.
  workerAdapter.setSparePreparation(() => kernelWorker?.directPreparation());
  if (!hasRootfsImage && (msg.sessionSeedTrees?.length ?? 0) > 0) {
    throw new Error("sessionSeedTrees requires rootfsImage");
  }

  const io: PlatformIO = hasRootfsImage
    ? await mountHostDirectories(msg)
    : new NodePlatformIO(programFiles(msg));
  if (hasRootfsImage) {
    rootfsLazyFetcher = msg.rootfsLazyAssets !== undefined
      ? createClosedLazyAssetFetcher(msg.rootfsLazyAssets)
      : msg.rootfsLazyAssetSources !== undefined
      ? createClosedLazyAssetSourceFetcher(msg.rootfsLazyAssetSources)
      : createRepoLazyAssetFetcher();
    const fromRepository = msg.rootfsLazyAssets === undefined && msg.rootfsLazyAssetSources === undefined;
    rootfsLazyPrepare = fromRepository ? prepareRepoLazyAsset : undefined;
  }
  if (msg.enableTcpNetwork && msg.offlineEgressLink) {
    throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a machine has one egress link");
  }
  if (msg.enableTcpNetwork) {
    io.network = new TcpNetworkBackend({ udp: msg.enableUdpNetwork });
  } else if (msg.offlineEgressLink) {
    io.network = new OfflineEgressBackend();
  }
  io.network = services = new ServiceNetwork(io.network);

  kernelWorker = new CentralizedKernelWorker(
    {
      maxWorkers: msg.config.maxWorkers,
      dataBufferSize: msg.config.dataBufferSize ?? 65536,
      useSharedMemory: msg.config.useSharedMemory ?? true,
      kernelMaxPages: msg.config.kernelMaxPages,
      rootfsMetadataBytes: msg.config.rootfsMetadataBytes,
      maxProcessPages: msg.config.maxPages,
      defaultThreadSlots: msg.config.defaultThreadSlots,
      enableSyscallLog: !!process.env.KERNEL_SYSCALL_LOG,
      directSyscalls: msg.config.directSyscalls,
      publishTcpListeners: msg.publishTcpListeners,
      // Node has no WebGL renderer (D-6), so the audit has no context to
      // instrument here; the option is still parsed for host parity.
      imageBuildDeterminism: msg.config.imageBuildDeterminism,
      cpuCount: msg.config.cpuCount,
      machineUsage: nodeMachineUsage(msg.config.machineUsage),
      // The kgpu GPU worker: renderer "null" unless the embedder supplied a
      // WebGL 2 factory (kgpu-node.ts).
      kgpu: nodeKgpuConfig(msg.config.kgpuWebGL2Factory, msg.config.displayPort),
      forkResumeServiceWorker: createNodeForkResumeServiceWorker,
    },
    io,
    {
      onProcessMemoryTarget: (memory, target) => {
        processMemories?.observe(memory, target);
      },
      onKernelFatal: terminatePoisonedKernelWorker,
      onHostDiagnostic: (diagnostic) => {
        console.error(diagnostic.message);
        post({ type: "host_diagnostic", ...diagnostic });
      },
      onGpuDeviceState: (state) => post({ type: "gpu_device_state", state }),
      ...runtime.callbacks(),
    },
  );

  kernelWorker.setProcessOutputCallbacks({
    onStdout: (pid, data) => {
      post({
        type: "stdout",
        pid,
        data: new Uint8Array(data),
      });
    },
    onStderr: (pid, data) => {
      post({
        type: "stderr",
        pid,
        data: new Uint8Array(data),
      });
    },
  });

  // The kernel owns `/`: hand it the boot image and the byte pipe for what the
  // image does not carry before `init` loads them.
  if (hasRootfsImage) {
    const reader = nodeImageReader;
    const rootfsContainer = msg.rootfsImage === undefined
      ? null
      : new Uint8Array(msg.rootfsImage);
    if (msg.experimentalResizablePersistencePath !== undefined) {
      if (sessionDir === null) throw new Error("Persistent rootfs byte storage requires a session directory");
      resolvedStore = openNodeDeferredByteStorage(sessionDir!);
    }
    configureRootfsOverlayFromImage(kernelWorker, {
      imageRead: reader === null
        ? imageReadFromContainer(rootfsContainer!)
        : (at, destination) => reader.readAt(at, destination),
      imageLength: reader?.length ?? rootfsContainer!.byteLength,
      integrity: msg.rootfsImageIntegrity,
      onLazyProgress: (event) => post({ type: "lazy_download", event }),
      nosuid: msg.rootfsNosuid === true,
      lazyFetcher: rootfsLazyFetcher,
      lazyPrepare: rootfsLazyPrepare,
      resolvedStore,
      lazyUrlBase: msg.rootfsLazyUrlBase,
      lazyAssetDirectory: msg.rootfsLazyAssetDirectory,
    });
  }

  // Kandelo exchange: the main thread has the bytes of the files it offered.
  kernelWorker.setExchangeRangeRequester((source, offset, length) => {
    post({ type: "exchange_range_request", source, offset, length });
  });
  if (msg.config.exchangeActivation !== undefined) {
    kernelWorker.setExchangeActivation(msg.config.exchangeActivation);
  }
  if (msg.config.exchangeByteLimit !== undefined) {
    kernelWorker.setExchangeByteLimit(msg.config.exchangeByteLimit);
  }
  await kernelWorker.init(msg.kernelWasmBytes,
    msg.experimentalResizablePersistencePath !== undefined, msg.restore?.checkpoint);
  // The kernel forgets the host that froze the machine before this host
  // reports anything of its own.
  const everyThreadParked = msg.restore && kernelWorker.holdRestoredFreeze(msg.restore.timeoutMs);
  void everyThreadParked?.catch(() => {});
  // The start message, which outlives this, would keep the compiled file.
  releaseBytes(msg.kernelWasmBytes);
  processMemories = programs.openMemories({
    maxTotalBytes: msg.config.maxProcessMemoryBytes,
    pressCollector: processMemoryRetirementPressureHook,
    forkCopy: msg.config.forkCopy,
  });
  // The embedder provisions one machine budget; the kernel creates every
  // group and charges it against that total. Node grows a backing on demand,
  // so it reports no platform fact.
  if (msg.config.memoryGroups !== undefined) {
    const { totalBytes, maximumGroups } = msg.config.memoryGroups;
    // A restored kernel holds the budget of the machine that was frozen.
    const configured = msg.restore ? 0 : await retryKernelEntryResult(() =>
      kernelWorker.configureMemoryGroupMachine(totalBytes, maximumGroups));
    if (configured < 0) throw new Error(`Invalid memory-group machine budget: errno ${-configured}`);
    hasMemoryGroups = true;
  }
  /** A volume's own names are resolved one by one, as they are read. */
  const findRepositoryFiles = (volume: boolean) => {
    if (rootfsLazyPrepare === undefined) return;
    // Read metadata after native validation, outside a Wasm import callback.
    // Freshness checking still starts only on the first lazy read, off-thread.
    const names = volume ? undefined : kernelWorker.rootfsLazyResourceLimits();
    repoLazyAssetResolver = new NodeLazyAssetResolver(
      [...(names?.keys() ?? [])].filter((url) => !/^[a-z][a-z0-9+.-]*:/i.test(url)),
    );
    names?.dispose();
  };
  if (msg.experimentalResizablePersistencePath === undefined) {
    findRepositoryFiles(false);
  }

  kernelWorker.claimPcmTransport(false);

  const path = msg.experimentalResizablePersistencePath;
  if (msg.requireExistingRootfsPersistence && path === undefined) {
    throw new Error("requireExistingRootfsPersistence requires a path");
  }
  if (path !== undefined) {
    const lock = await acquireRootfsStorageLock(path);
    try {
      persistentOverlayLock = lock;
      await kernelWorker.openSavedComputer(nodeDiskDirectory(path, storageCloseLedger), {
        requireExisting: msg.requireExistingRootfsPersistence,
        report: (message) => post({ type: "host_diagnostic", pid: 0, source: "Persistent rootfs", message }),
        onStorage: (left) => post({ type: "disk_storage", left }),
      });
      findRepositoryFiles(true);
    } catch (error) {
      if (persistentOverlayLock !== lock) lock.close();
      throw error;
    }
  }

  await kernelWorker.sessionLinks.start(msg.remoteNetwork);

  if (msg.restore) {
    await runtime.restore(msg.restore.checkpoint);
    await everyThreadParked;
  }

  processMemoryCreators.assertOpen("kernel readiness");
  initReady = true;
  kernelWorker.startRootfsWriteback();
  post({ type: "ready" });
}

// --- Spawn ---

// --- Process lifecycle callbacks ---

// --- Terminate ---

// --- Destroy ---

async function performDestroy() {
  kernelWorker?.stopRootfsWriteback();
  await kernelWorker?.stopSavedDisk();
  // Destroy can run before init constructs the adapter. Spares hold no
  // process state; wait until each has ended so none outlives destroy.
  await workerAdapter?.dispose();
  await repoLazyAssetResolver?.close();
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK] The kernel wakes
  // every blocked Worker and lets it leave before it ends any by force:
  // where the defect is present (Bun), `Worker.terminate()` frees neither the
  // thread nor the memory of one parked in Atomics.wait. See
  // docs/jsc-terminate-atomics-wait-workaround.md.
  // Only exact-generation transactions may remove map entries. The enclosing
  // creator gate proves no later spawn/exec/fork/clone continuation can install
  // another Worker alias after this check.
  let gracefulDetachComplete = await runtime.shutdown();
  kernelWorker.wasmModules.clear();
  kernelWorker.sharedLibraries.clear();
  if (!(await kernelWorker.waitForPcmDrain(PCM_DESTROY_DRAIN_TIMEOUT_MS))) {
    post({
      type: "host_diagnostic",
      pid: 0,
      source: "Node PCM output",
      message:
        "Audio clock did not consume the queued close tail before machine teardown; the remaining tail was discarded.",
    });
  }
  closeNetwork();
  kernelWorker.shutdownPcmTransport();
  await kernelWorker.shutdownKgpu();
  let persistenceSyncFailure: string | undefined;
  if (kernelWorker.hasSavedDisk) {
    try {
      kernelWorker.syncRootfsPersistence();
    } catch (error) {
      persistenceSyncFailure = `rootfs persistence shutdown sync failed: ${error}`;
      console.error(persistenceSyncFailure);
    }
  }
  if (gracefulDetachComplete) {
    try {
      programs.closeMemories();
    } catch (error) {
      gracefulDetachComplete = false;
      console.warn(
        "[node-kernel-worker] process memories retained an unsafe " +
        `lease during destroy: ${error}`,
      );
    }
  }
  if (!gracefulDetachComplete) {
    console.warn(
      "[node-kernel-worker] destroy retained exact process-generation " +
      "ownership; terminating this kernel Worker realm is the final release " +
      "fallback",
    );
  }
  await cleanupSessionDir();
  return kernelRealmDestroyResult(gracefulDetachComplete, persistenceSyncFailure);
}

// Diagnostics for memory measurements: this Worker's peak JavaScript heap,
// sampled while the host runs.
let kernelWorkerHeapPeak = 0;
if (process.env.KANDELO_MEMORY_REPORT === "1") {
  setInterval(() => {
    kernelWorkerHeapPeak = Math.max(kernelWorkerHeapPeak, getHeapStatistics().total_heap_size);
  }, 50).unref();
}

// Diagnostics: KANDELO_HEAP_PROFILE=<file> writes a sampled allocation
// profile of this Worker at shutdown (V8's sampling heap profiler, counting
// objects already collected too, so it shows per-request garbage). Chrome
// DevTools opens the file in its Memory panel.
let heapProfileSession: InspectorSession | undefined;
if (process.env.KANDELO_HEAP_PROFILE) {
  heapProfileSession = new InspectorSession();
  heapProfileSession.connect();
  heapProfileSession.post("HeapProfiler.enable");
  heapProfileSession.post("HeapProfiler.startSampling", {
    samplingInterval: 16384,
    includeObjectsCollectedByMajorGC: true,
    includeObjectsCollectedByMinorGC: true,
  });
}

async function writeHeapProfile(): Promise<void> {
  const session = heapProfileSession;
  if (!session) return;
  heapProfileSession = undefined;
  const profile = await new Promise<unknown>((resolve) =>
    session.post("HeapProfiler.stopSampling", (error, result) =>
      resolve(error ? null : result.profile)));
  if (profile) writeFileSync(process.env.KANDELO_HEAP_PROFILE!, JSON.stringify(profile));
}

async function handleDestroy(msg: { requestId: number }) {
  // Diagnostics for memory measurements: kernel linear memory never shrinks,
  // so its size at shutdown is the run's high-water mark.
  if (process.env.KANDELO_MEMORY_REPORT === "1" && kernelWorker) {
    console.error(`[memory] kernel-linear-bytes=${kernelWorker.kernelMemoryBytes} kernel-worker-heap-peak-bytes=${kernelWorkerHeapPeak}`);
    const direct = kernelWorker.directStats();
    const counts = readSyscallCounts(await kernelWorker.askMachine(MACHINE_REQUEST.syscallCounts, ""));
    for (const { nr, direct: served, fallback } of counts) {
      console.error(`[direct] syscall=${nr} direct=${served} fallback=${fallback}`);
    }
    if (direct) console.error(`[memory] direct-max-stack-bytes=${direct.maxStackBytes} direct-shared-stack-bytes=${direct.sharedStackBytes} direct-live-threads=${direct.liveThreads}`);
  }
  await writeHeapProfile();
  try {
    initReady = false;
    closeNetwork();
    // WHY: message and syscall callbacks overlap across awaits. The shared gate
    // closes admission synchronously, drains every creator that entered first,
    // and runs this terminal sweep only once. The outer worker-realm termination
    // remains the bounded fallback if an admitted creator does not finish.
    const groupedShutdown = runtime.closeMemoryGroups();
    void groupedShutdown.catch(() => {});
    const destroy = processMemoryCreators.closeAndRunAfterDrain(async () => {
      await groupedShutdown;
      return performDestroy();
    });
    kernelWorker?.disposeRootfsDeferredTransport();
    // Pending lazy exec reads may hold a creator token. Cancel their resolver
    // after closing admission, before waiting for that token to drain.
    const resolverClosed = repoLazyAssetResolver?.close();
    const result = await destroy;
    await resolverClosed;
    respond(msg.requestId, result);
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  }
}

// --- PTY ---

// --- External HTTP request bridge ---

async function handleExportRootfsImageToFile(
  msg: Extract<MainToKernelMessage, { type: "export_rootfs_image_to_file" }>,
) {
  if (!kernelWorker?.hasRootfs()) {
    respondError(msg.requestId, "rootfs export requires a VFS-backed kernel");
    return;
  }
  if (!initReady) {
    respondError(msg.requestId, "rootfs export requires an initialized kernel");
    return;
  }
  const save = () => storageCloseLedger.run(async () => {
    const directory = msg.portable ? mkdtempSync(join(dirname(msg.path), ".kandelo-export-")) : undefined;
    const path = directory ? join(directory, "image.vfs") : msg.path;
    let file: number | undefined;
    try {
      const fd = file = openSync(path, "wx+", 0o600);
      const storage: StagedRootfsImageStorage = {
        writeAllAt(offset, bytes) {
          let written = 0;
          while (written < bytes.byteLength) {
            const count = writeSync(fd, bytes, written, bytes.byteLength - written, offset + written);
            if (count <= 0 || count > bytes.byteLength - written) {
              throw new Error("rootfs export file write made no progress");
            }
            written += count;
          }
        },
        readExactAt(offset, bytes) {
          let read = 0;
          while (read < bytes.byteLength) {
            const count = readSync(fd, bytes, read, bytes.byteLength - read, offset + read);
            if (count <= 0 || count > bytes.byteLength - read) {
              throw new Error("rootfs export file read made no progress");
            }
            read += count;
          }
        },
        setSize: (length) => ftruncateSync(fd, length),
        flush: () => fsyncSync(fd),
        getSize: () => fstatSync(fd).size,
      };
      const result = msg.portable
        ? { length: await rootfsSnapshotGate.runSnapshot(() =>
            retryKernelEntryResult(() => kernelWorker.stageBootableRootfsImage(storage))) }
        : kernelWorker.writeRootfsImageTo(storage);
      closeSync(fd);
      file = undefined;
      if (directory) linkSync(path, msg.path);
      return result;
    } catch (error) {
      if (file !== undefined) {
        try { closeSync(file); } catch {}
        try { unlinkSync(path); } catch {}
      }
      throw error;
    } finally {
      if (directory) rmSync(directory, { recursive: true, force: true });
    }
  });
  try {
    const result = msg.portable ? await save() : await rootfsSnapshotGate.runSnapshot(async () => {
      runtime.assertIdle();
      return save();
    });
    respond(msg.requestId, result);
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  }
}

// --- Message dispatch ---

const serve = machineRequests({
  kernel: () => kernelWorker,
  services: () => services!,
  ready: () => initReady,
  runtime,
  post,
  openTemporary: () => {
    if (sessionDir === null) throw new Error("Rootfs snapshot requires a session directory");
    return openNodeDeferredByteStorage(sessionDir);
  },
});

port.on("message", (msg: MainToKernelMessage) => {
  switch (msg.type) {
    case "init":
      void processMemoryCreators.run("kernel initialization", async () => {
        try {
          await handleInit(msg);
        } catch (error) {
          if (error instanceof UnconfirmedDiskError) kernelWorker.failPersistenceWriter(error);
          try {
            await cleanupSessionDir();
          } catch (cleanupError) {
            throw new AggregateError([error, cleanupError], `kernel initialization cleanup failed: ${cleanupError}`);
          }
          throw error;
        }
      }).catch((error) => {
        closeNetwork();
        initReady = false;
        post({
          type: "init_error",
          error: formatHostErrorDiagnostic(error),
          ...(error instanceof NoValidOverlayGenerationError
            ? { recovery: "no-valid-overlay-generation" as const }
            : error instanceof OlderComputerError ? { recovery: "older-computer" as const } : {}),
        });
      });
      break;
    case "spawn":
      void runtime.spawn(msg, msg.env ?? []);
      break;
    case "destroy":
      void handleDestroy(msg);
      break;
    case "export_rootfs_image_to_file":
      void handleExportRootfsImageToFile(msg);
      break;
    case "checkpoint":
      void kernelWorker.checkpointKernelMemory().then((kernelMemory) => {
        const checkpoint: MachineCheckpoint = {
          kernelMemory, hostInput: kernelWorker.checkpointHostInput(), processes: runtime.checkpoint(),
          groupMemories: kernelWorker.checkpointGroupMemories(),
        };
        post({ type: "response", requestId: msg.requestId, result: checkpoint },
          [kernelMemory, ...[...checkpoint.processes, ...checkpoint.groupMemories].flatMap(({ memory }) => memory ?? [])]
            .map((bytes) => bytes.buffer as ArrayBuffer));
      }).catch((err: unknown) => post({ type: "response", requestId: msg.requestId, result: undefined,
        error: (err as Error)?.message ?? String(err) }));
      break;
    default:
      if (!serve(msg satisfies ServedRequest)) {
        reportWorkerProtocolError(`unknown main-thread message type: ${String((msg as { type?: unknown }).type)}`);
      }
  }
});
