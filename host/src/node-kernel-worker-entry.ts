import { endComputer } from "./end-computer";
import type { ExportRootfsImageToFileMessage } from "./kernel-protocol-shared";
import { PcmTransportMode } from "./audio/pcm-transport";
import { Session as InspectorSession } from "node:inspector";
import { type StagedRootfsImageStorage } from "./vfs/staged-rootfs-image";
import { getHeapStatistics } from "node:v8";
import type { ServiceNetwork } from "./networking/service-network";
import { readSyscallCounts } from "./process-answers";
import { MACHINE_REQUEST, readTexts } from "./machine-request";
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
 *   Main → Worker: init, run_program, machine_request, terminate_process, destroy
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
import type { CentralizedKernelWorker } from "./kernel-worker";
import { HostDirectories, NodePlatformIO, type ProgramFiles } from "./vfs/host-directories";
import { HostFileTable } from "./vfs/host-file-table";
import { nodeDiskDirectory } from "./vfs/node-overlay-storage";
import { NoValidOverlayGenerationError, OlderComputerError, UnconfirmedDiskError } from "./vfs/saved-computer";
import {
  NodeTimeProvider,
} from "./vfs";
import type { LazyFetch } from "./vfs/lazy-download-event";
import { imageReadFromContainer } from "./vfs/deferred-fetch";
import { NodeImageReader } from "./vfs/node-image-reader";
import { copySessionSeedTrees } from "./vfs/session-seed";
import { createClosedLazyAssetFetcher, createClosedLazyAssetSourceFetcher } from "./vfs/closed-lazy-assets";
import { TcpNetworkBackend } from "./networking/tcp-backend";
import { OfflineEgressBackend } from "./networking/offline-egress-backend";
import { NodeLazyAssetResolver } from "./node-lazy-asset-resolver";
import type { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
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
  NodePlatform,
} from "./node-kernel-protocol";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { closeKernelRealmStorage } from "./kernel-realm-destroy";
import { StorageCloseLedger } from "./storage-close-ledger";
import { ProgramRuntime } from "./program-runtime";
import { startComputer } from "./start-computer";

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
let resolvedStore: ResolvedStore | undefined;
let initReady = false;
let kernelFatalReported = false;
/** Per-boot scratch directory; cleaned up on `destroy`. Only set when the
 *  worker mounts host directories from the default mount spec. */
let sessionDir: string | null = null;
let nodeImageReader: NodeImageReader | null = null;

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
  creators: processMemoryCreators, jobs: ownedJobs,
} = runtime;
const { reportHostDiagnostic } = runtime.lifecycle;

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

function programFiles(platform: NodePlatform): ProgramFiles {
  return {
    table: new HostFileTable(platform.openHostFiles),
    close: (handle) => post({ type: "close_host_file", handle }),
  };
}

/** The host directories of a machine whose kernel serves `/`. */
async function mountHostDirectories(platform: NodePlatform): Promise<HostDirectories> {
  sessionDir = mkdtempSync(join(tmpdir(), "wasm-posix-session-"));
  try {
    const seeds = copySessionSeedTrees(platform.sessionSeedTrees ?? [], sessionDir);
    return new HostDirectories([...seeds, ...(platform.extraMounts ?? [])], new NodeTimeProvider(), programFiles(platform));
  } catch (error) {
    await cleanupSessionDir();
    throw error;
  }
}

let repoLazyAssetResolver: NodeLazyAssetResolver | undefined;

let sessionCleanup: Promise<void> | undefined;
const storageCloseLedger = new StorageCloseLedger();

function cleanupSessionDir(): Promise<void> {
  sessionCleanup ??= closeKernelRealmStorage([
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
  setting: NodePlatform["machineUsage"],
): (() => MachineUsage) | undefined {
  if (setting === undefined) return undefined;
  if (setting !== "host") return () => setting;
  return () => {
    const [load1, load5, load15] = loadavg();
    return { totalRam: totalmem(), freeRam: freemem(), loads: [load1, load5, load15] };
  };
}

async function handleInit(msg: InitMessage) {
  const { config, lazyFiles, platform, savedComputer, supervisorPort } = msg;
  initReady = false;
  if (platform.imageFile !== undefined) {
    if (platform.image !== undefined) throw new Error("rootfs image cannot have both file and in-memory sources");
    nodeImageReader = NodeImageReader.open(platform.imageFile);
  } else if (platform.imageFileIntegrity !== undefined) {
    throw new Error("rootfs image file integrity requires a file source");
  }
  const reader = nodeImageReader;
  const image = reader !== null
    ? { read: (at: number, into: Uint8Array) => reader.readAt(at, into), length: reader.length, integrity: platform.imageFileIntegrity }
    : platform.image && { read: imageReadFromContainer(new Uint8Array(platform.image)), length: platform.image.byteLength };
  if (image === undefined && (platform.sessionSeedTrees?.length ?? 0) > 0) throw new Error("sessionSeedTrees requires rootfsImage");
  if (platform.enableTcpNetwork && platform.offlineEgressLink) {
    throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a machine has one egress link");
  }
  const io: PlatformIO = image === undefined ? new NodePlatformIO(programFiles(platform)) : await mountHostDirectories(platform);
  if (platform.enableTcpNetwork) io.network = new TcpNetworkBackend({ udp: platform.enableUdpNetwork });
  else if (platform.offlineEgressLink) io.network = new OfflineEgressBackend();
  const fromRepository = image !== undefined && lazyFiles.closedAssets === undefined && platform.lazyAssetSources === undefined;
  if (image !== undefined && savedComputer !== undefined) resolvedStore = openNodeDeferredByteStorage(sessionDir!);

  await startComputer(msg, runtime, {
    supervisor: {
      postMessage: (message, transfer) =>
        supervisorPort.postMessage(message, (transfer ?? []) as unknown as import("node:worker_threads").Transferable[]),
      onMessage: (handler) => supervisorPort.on("message", handler),
    },
    io,
    config: {
      enableSyscallLog: !!process.env.KERNEL_SYSCALL_LOG,
      publishTcpListeners: platform.publishTcpListeners,
      imageBuildDeterminism: platform.imageBuildDeterminism,
      cpuCount: platform.cpuCount,
      machineUsage: nodeMachineUsage(platform.machineUsage),
      // The kgpu GPU worker: renderer "null" unless the embedder supplied a
      // WebGL 2 factory (kgpu-node.ts).
      kgpu: nodeKgpuConfig(platform.kgpuWebGL2Factory, platform.displayPort),
      forkResumeServiceWorker: createNodeForkResumeServiceWorker,
      sound: PcmTransportMode.Silent,
    },
    image,
    fetchLazyFile: image === undefined ? undefined
      : lazyFiles.closedAssets !== undefined ? createClosedLazyAssetFetcher(lazyFiles.closedAssets)
      : platform.lazyAssetSources !== undefined ? createClosedLazyAssetSourceFetcher(platform.lazyAssetSources)
      : createRepoLazyAssetFetcher(),
    prepareLazyFile: fromRepository ? prepareRepoLazyAsset : undefined,
    resolvedStore,
    memories: { pressCollector: processMemoryRetirementPressureHook },
    made: ({ kernel, workers, services: network }) => {
      kernelWorker = kernel;
      workerAdapter = workers;
      services = network;
    },
    openedMemories: (memories) => {
      processMemories = memories;
      hasMemoryGroups = config.memoryGroups !== undefined;
    },
    disk: async () => {
      persistentOverlayLock = await acquireRootfsStorageLock(savedComputer!.name);
      return nodeDiskDirectory(savedComputer!.name, storageCloseLedger);
    },
    filesReady: async (kernel) => {
      kernel.pcmTransport();
      if (!fromRepository) return;
      // Freshness checking still starts only on the first lazy read, off-thread.
      // A volume's own names are resolved one by one, as they are read.
      const names = savedComputer !== undefined ? []
        : readTexts(await kernel.requests.ask(MACHINE_REQUEST.listDownloads, ""));
      repoLazyAssetResolver = new NodeLazyAssetResolver(names.filter((url) => !/^[a-z][a-z0-9+.-]*:/i.test(url)));
    },
    fatal: terminatePoisonedKernelWorker,
    post,
  });
  initReady = true;
  post({ type: "ready" });
}

// --- Spawn ---

// --- Process lifecycle callbacks ---

// --- Terminate ---

// --- Destroy ---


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

/** For memory measurements: the kernel's memory never shrinks, so its size at the
 * end is the most of the whole run. */
async function reportMemory(): Promise<void> {
  if (process.env.KANDELO_MEMORY_REPORT !== "1" || !kernelWorker) return;
  console.error(`[memory] kernel-linear-bytes=${kernelWorker.kernelMemoryBytes} kernel-worker-heap-peak-bytes=${kernelWorkerHeapPeak}`);
  const direct = kernelWorker.directStats();
  const counts = readSyscallCounts(await kernelWorker.requests.ask(MACHINE_REQUEST.syscallCounts, ""));
  for (const { nr, direct: served, fallback } of counts) {
    console.error(`[direct] syscall=${nr} direct=${served} fallback=${fallback}`);
  }
  if (direct) console.error(`[memory] direct-max-stack-bytes=${direct.maxStackBytes} direct-shared-stack-bytes=${direct.sharedStackBytes} direct-live-threads=${direct.liveThreads}`);
}

// --- PTY ---

// --- External HTTP request bridge ---

/** A portable image gets its name when it is complete. */
async function writeNewFile<Result>(
  { file: target, portable }: ExportRootfsImageToFileMessage, write: (storage: StagedRootfsImageStorage) => Promise<Result>,
): Promise<Result> {
  if (typeof target !== "string") throw new Error("Node.js writes only to files of its own");
  const directory = portable ? mkdtempSync(join(dirname(target), ".kandelo-export-")) : undefined;
  const path = directory ? join(directory, "image.vfs") : target;
  let file: number | undefined;
  try {
    const fd = file = openSync(path, "wx+", 0o600);
    /** Go through `bytes` with calls that may do less than they were asked. */
    const whole = (bytes: Uint8Array, offset: number, what: string, step: (done: number, position: number) => number) => {
      for (let done = 0; done < bytes.byteLength;) {
        const count = step(done, offset + done);
        if (count <= 0 || count > bytes.byteLength - done) throw new Error(`rootfs export file ${what} made no progress`);
        done += count;
      }
    };
    const result = await write({
      writeAllAt: (offset, bytes) => whole(bytes, offset, "write",
        (done, position) => writeSync(fd, bytes, done, bytes.byteLength - done, position)),
      readExactAt: (offset, bytes) => whole(bytes, offset, "read",
        (done, position) => readSync(fd, bytes, done, bytes.byteLength - done, position)),
      setSize: (length) => ftruncateSync(fd, length),
      flush: () => fsyncSync(fd),
      getSize: () => fstatSync(fd).size,
    });
    closeSync(fd);
    file = undefined;
    if (directory) linkSync(path, target);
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
  writeFile: (message, write) => storageCloseLedger.run(() => writeNewFile(message, write)),
  async end() {
    await reportMemory();
    await writeHeapProfile();
    return endComputer(runtime, {
      kernel: () => kernelWorker, workers: () => workerAdapter,
      stop() { initReady = false; closeNetwork(); },
      // A program that is starting may wait for its file.
      cancel: () => repoLazyAssetResolver?.close(),
      async close() {
        kernelWorker?.shutdownPcmTransport();
        await kernelWorker?.shutdownKgpu();
        await cleanupSessionDir();
      },
    });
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
    default:
      if (!serve(msg satisfies ServedRequest)) {
        reportWorkerProtocolError(`unknown main-thread message type: ${String((msg as { type?: unknown }).type)}`);
      }
  }
});
