/**
 * The kernel Worker (`kernel/computer-worker.ts`) on Node.js: a worker_thread, so that
 * the kernel does not share an event loop with the owner. Sharing one made it
 * three to four times slower. The messages are in owner/node/messages.ts.
 */
import { ComputerWorker, type ComputerParts } from "../computer-worker";
import type { ExportRootfsImageToFileMessage } from "../../owner/messages";
import { PcmTransportMode } from "../../audio/pcm-transport";
import { Session as InspectorSession } from "node:inspector";
import { type StagedRootfsImageStorage, type TemporaryImageStorage } from "../../vfs/staged-rootfs-image";
import { getHeapStatistics } from "node:v8";
import { readSyscallCounts } from "../../owner/process-answers";
import { COMPUTER_REQUEST, readTexts } from "../../shared/request-record";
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
  rmdirSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
  writeSync,
} from "node:fs";
import { Readable } from "node:stream";
import { freemem, loadavg, tmpdir, totalmem } from "node:os";
import type { ResolvedStore } from "../../vfs/resolved-store";
import { openNodeDeferredByteStorage } from "../../vfs/node-deferred-byte-storage";
import { basename, dirname, isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";
import { HostDirectories, NodePlatformIO, type ProgramFiles } from "../../vfs/host-directories";
import { HostFileTable } from "../../vfs/host-file-table";
import { nodeDiskDirectory } from "../../vfs/node-overlay-storage";
import { NodeTimeProvider } from "../../vfs/time";
import type { LazyFetch } from "../../vfs/lazy-download-event";
import { imageReadFromContainer } from "../../vfs/deferred-fetch";
import { maybeDecompressImage } from "../../vfs/vfs-image-transport";
import { NodeImageReader } from "../../vfs/node-image-reader";
import { copySessionSeedTrees } from "../../vfs/session-seed";
import { createClosedLazyAssetFetcher, createClosedLazyAssetSourceFetcher } from "../../vfs/closed-lazy-assets";
import { TcpNetworkBackend } from "../../networking/tcp-backend";
import { OfflineEgressBackend } from "../../networking/offline-egress-backend";
import { NodeLazyAssetResolver } from "../../vfs/node/lazy-asset-resolver";
import { nodeKgpuConfig } from "../../kgpu/node/start";
import { createNodeForkResumeServiceWorker } from "./fork-resume-service";
import { createProcessMemoryRetirementPressureHook } from "../../program/process-memory";
import { v8Collector } from "../v8-collector";
import type { ComputerUsage, PlatformIO } from "../../shared/types";
import type {
  MainToKernelMessage,
  KernelToMainMessage,
  InitMessage,
  NodePlatform,
} from "../../owner/node/messages";
import { closeKernelRealmStorage } from "../../shared/kernel-realm-destroy";
import { StorageCloseLedger } from "../storage-close-ledger";
import type { LaunchedImage } from "../program-launcher";

if (!parentPort) {
  throw new Error("node-kernel-worker-entry must run in a worker_thread");
}

const port = parentPort;

// --- State ---

let persistentOverlayLock: import("node:sqlite").DatabaseSync | null = null;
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
/** Per-boot scratch directory; cleaned up on `destroy`. Only set when the
 *  worker mounts host directories from the default mount spec. */
let sessionDir: string | null = null;
let nodeImageReader: NodeImageReader | null = null;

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
    close: (handle) => computer.post({ type: "close_host_file", handle }),
  };
}

/** The file has no name once it is open, so the system removes it whatever ends this process. */
function openTemporaryStorage(): TemporaryImageStorage {
  const directory = mkdtempSync(join(tmpdir(), "wasm-posix-session-"));
  try {
    return openNodeDeferredByteStorage(directory);
  } finally {
    rmdirSync(directory);
  }
}

/** The host directories of a computer whose kernel serves `/`. */
function mountHostDirectories(platform: NodePlatform): HostDirectories {
  const trees = platform.sessionSeedTrees ?? [];
  // Only for these: a process that is killed cannot remove it.
  if (trees.length > 0) sessionDir = mkdtempSync(join(tmpdir(), "wasm-posix-session-"));
  const seeds = sessionDir === null ? [] : copySessionSeedTrees(trees, sessionDir);
  return new HostDirectories([...seeds, ...(platform.extraMounts ?? [])], new NodeTimeProvider(), programFiles(platform));
}

let repoLazyAssetResolver: NodeLazyAssetResolver | undefined;

let sessionCleanup: Promise<void> | undefined;
const storageCloseLedger = new StorageCloseLedger();

function cleanupSessionDir(): Promise<void> {
  sessionCleanup ??= closeKernelRealmStorage([
    () => computer.kernel?.root.stopFetching(),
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
 * The `KernelConfig.computerUsage` source for an init message's
 * `computerUsage`: this host's current figures for `"host"`, fixed figures,
 * or none.
 */
function nodeComputerUsage(
  setting: NodePlatform["computerUsage"],
): (() => ComputerUsage) | undefined {
  if (setting === undefined) return undefined;
  if (setting !== "host") return () => setting;
  return () => {
    const [load1, load5, load15] = loadavg();
    return { totalRam: totalmem(), freeRam: freemem(), loads: [load1, load5, load15] };
  };
}

async function prepare({ lazyFiles, platform, savedComputer, supervisorPort }: InitMessage): Promise<ComputerParts> {
  if (platform.imageFile !== undefined) {
    if (platform.image !== undefined) throw new Error("rootfs image cannot have both file and in-memory sources");
    nodeImageReader = NodeImageReader.open(platform.imageFile);
  } else if (platform.imageFileIntegrity !== undefined) {
    throw new Error("rootfs image file integrity requires a file source");
  }
  const reader = nodeImageReader;
  const bytes = platform.image && maybeDecompressImage(new Uint8Array(platform.image));
  const image = reader !== null
    ? { read: (at: number, into: Uint8Array) => reader.readAt(at, into), length: reader.length, integrity: platform.imageFileIntegrity }
    : bytes && { read: imageReadFromContainer(bytes), length: bytes.byteLength };
  if (image === undefined && (platform.sessionSeedTrees?.length ?? 0) > 0) throw new Error("sessionSeedTrees needs an image");
  if (platform.enableTcpNetwork && platform.offlineEgressLink) {
    throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a computer has one egress link");
  }
  const io: PlatformIO = image === undefined ? new NodePlatformIO(programFiles(platform)) : mountHostDirectories(platform);
  if (platform.enableTcpNetwork) io.network = new TcpNetworkBackend({ udp: platform.enableUdpNetwork });
  else if (platform.offlineEgressLink) io.network = new OfflineEgressBackend();
  const fromRepository = image !== undefined && lazyFiles.closedAssets === undefined && platform.lazyAssetSources === undefined;
  if (image !== undefined && savedComputer !== undefined) resolvedStore = openTemporaryStorage();

  return {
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
      computerUsage: nodeComputerUsage(platform.computerUsage),
      // The kgpu GPU worker: renderer "null" unless the embedder supplied a
      // WebGL 2 factory (kgpu/node/start.ts).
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
    disk: async () => {
      persistentOverlayLock = await acquireRootfsStorageLock(savedComputer!.name);
      return nodeDiskDirectory(savedComputer!.name, storageCloseLedger);
    },
    filesReady: async (kernel) => {
      if (!fromRepository) return;
      // Freshness checking still starts only on the first lazy read, off-thread.
      // A volume's own names are resolved one by one, as they are read.
      const names = savedComputer !== undefined ? []
        : readTexts(await kernel.requests.ask(COMPUTER_REQUEST.listDownloads, ""));
      repoLazyAssetResolver = new NodeLazyAssetResolver(names.filter((url) => !/^[a-z][a-z0-9+.-]*:/i.test(url)));
    },
  };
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

/** For memory measurements: the kernel's memory never shrinks, so its size at the
 * end is the most of the whole run. */
async function reportMemory(): Promise<void> {
  const { kernel } = computer;
  if (process.env.KANDELO_MEMORY_REPORT !== "1" || !kernel) return;
  console.error(`[memory] kernel-linear-bytes=${kernel.kernelMemoryBytes} kernel-worker-heap-peak-bytes=${kernelWorkerHeapPeak}`);
  const direct = kernel.directStats();
  const counts = readSyscallCounts(await kernel.requests.ask(COMPUTER_REQUEST.syscallCounts, ""));
  for (const { nr, direct: served, fallback } of counts) {
    console.error(`[direct] syscall=${nr} direct=${served} fallback=${fallback}`);
  }
  if (direct) console.error(`[memory] direct-max-stack-bytes=${direct.maxStackBytes} direct-shared-stack-bytes=${direct.sharedStackBytes} direct-live-threads=${direct.liveThreads}`);
}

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

const computer: ComputerWorker<LaunchedImage, InitMessage, KernelToMainMessage> = new ComputerWorker({
  send: (message, transfer) => port.postMessage(message, transfer as unknown as import("node:worker_threads").Transferable[]),
  storage: storageCloseLedger,
  programs: {
    publishExit: (pid, _image, status) => computer.post({ type: "exit", pid, status }),
    imageFields: () => ({}),
    terminationProvesQuiescence: true,
    tracing: () => Boolean(process.env.KERNEL_SYSCALL_LOG),
    wantsTestFault: (variable) => process.env[variable] === "once",
  },
  prepare,
  started: () => computer.post({ type: "ready" }),
  startFailed: cleanupSessionDir,
  openTemporary: openTemporaryStorage,
  writeFile: writeNewFile,
  async ending() {
    await reportMemory();
    await writeHeapProfile();
  },
  // A program that is starting may wait for its file.
  cancel: () => repoLazyAssetResolver?.close(),
  async close() {
    await computer.kernel?.shutdownKgpu();
    await cleanupSessionDir();
  },
  die() {
    void cleanupSessionDir().catch((error: unknown) => {
      console.warn("[node-kernel-worker] fatal storage cleanup failed", error);
    });
    queueMicrotask(() => process.exit(1));
  },
});

port.on("message", (message: MainToKernelMessage) => computer.receive(message));
