import { Session as InspectorSession } from "node:inspector";
import { type StagedRootfsImageStorage } from "./vfs/staged-rootfs-image";
import { getHeapStatistics } from "node:v8";
import { ConnectedNamesFile } from "./networking/connected-names-file";
import { GroupedSessionRuntime } from './grouped-session-runtime';
import { RemoteSegmentRuntime, handleRemoteNetworkMessage } from "./networking/remote-segment-runtime";
/**
 * Node.js kernel worker entry point — general-purpose, message-based.
 *
 * Runs CentralizedKernelWorker in a dedicated worker_thread so the kernel's
 * Atomics.waitAsync event loop runs independently of the main thread's libuv
 * loop. This eliminates the 3-4x throughput penalty observed when the kernel
 * shares the main thread.
 *
 * Protocol (see node-kernel-protocol.ts):
 *   Main → Worker: init, spawn, append_stdin_data, set_stdin_data,
 *                  pty_write, pty_resize, terminate_process, destroy
 *   Worker → Main: ready, response, exit, stdout, stderr, host_diagnostic,
 *                  pty_output, lazy_download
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
  opendirSync,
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
import { NodePlatformIO } from "./platform/node";
import { openNodeOverlayStorage } from "./vfs/node-overlay-storage";
import { parseSealedGenerationSlot } from "./vfs/overlay-generation-seal";
import { OverlayStorageFile, type PersistentOverlayStorage } from "./vfs/overlay-storage";
import { LiveOverlayCompactor, type LiveFilesystemCompactor, NoValidOverlayGenerationError, validateSavedKifsProfile } from "./vfs/overlay-generation-selection";
import { UnconfirmedOverlayActivationError } from "./vfs/overlay-generation-activation";
import { OverlayGenerationMetadata } from "./vfs/overlay-generation-metadata";
import {
  VirtualPlatformIO,
  NodeTimeProvider,
  DEFAULT_MOUNT_SPEC,
  HostFileSystem,
} from "./vfs";
import * as rootImage from "./vfs/root-image-facts";
import type { LazyFetch } from "./vfs/lazy-download-event";
import type { LazyPrepare } from "./vfs/lazy-fetch-bytes";
import { imageReadFromContainer } from "./vfs/rootfs-lazy-archives";
import { NodeImageReader } from "./vfs/node-image-reader";
import { resolveForNodeKernelSession } from "./vfs/default-mounts-node";
import type { MountConfig } from "./vfs/types";
import type { MountSpec } from "./vfs/default-mounts";
import {
  createClosedLazyAssetFetcherFromOwnedAssets,
  createClosedLazyAssetSourceFetcher,
} from "./vfs/closed-lazy-assets";
import { TcpNetworkBackend } from "./networking/tcp-backend";
import { OfflineEgressBackend } from "./networking/offline-egress-backend";
import { NodeLazyAssetResolver } from "./node-lazy-asset-resolver";
import { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import { nodeKgpuConfig } from "./kgpu-node";
import { createNodeForkResumeServiceWorker } from "./fork-resume-service-node";
import { FILE_MODES } from "./generated/abi";
import { uninitializedKernelPipeResult } from "./kernel-pipe-transport";
import { createProcessMemoryRetirementPressureHook } from "./process-memory";
import type { ProcessMemories } from "./process-memories";
import type { MachineUsage, PlatformIO } from "./types";
import type {
  MainToKernelMessage,
  KernelToMainMessage,
  InitMessage,
  HttpRequestMessage,
} from "./node-kernel-protocol";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { closeKernelRealmStorageAsync, kernelRealmDestroyResult } from "./kernel-realm-destroy";
import { StorageCloseLedger } from "./storage-close-ledger";
import {
  configureRootfsOverlayFromImage,
  isMissingPathError,
  isRootfsMissingFileError,
  readNamespaceFileWithRetry,
  readNamespaceFileRangeWithRetry,
} from "./process-lifecycle";
import { ProgramRuntime } from "./program-runtime";
import { NodePcmDriver } from "./audio/node-pcm-driver";

if (!parentPort) {
  throw new Error("node-kernel-worker-entry must run in a worker_thread");
}

const port = parentPort;

// --- State ---

let kernelWorker: CentralizedKernelWorker;
let groupedSession: GroupedSessionRuntime | undefined;
let persistentOverlay: PersistentOverlayStorage | null = null;
let persistentOverlayIndex: PersistentOverlayStorage | null = null;
let liveOverlayCompactor: LiveFilesystemCompactor | null = null;
let overlayGenerationMetadata: OverlayGenerationMetadata | null = null;
let persistentOverlayLock: import("node:sqlite").DatabaseSync | null = null;
let pcmDriver: NodePcmDriver | null = null;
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
  );
let vfsExecIO: PlatformIO | null = null;
/** The transport this boot resolves the `/` image's deferred addresses
 *  through: a closed-asset bundle, a closed-asset source, or the dev fallback
 *  in `buildVirtualPlatformIO`. Handed to the kernel's rootfs in `handleInit`
 *  as the fetcher behind `host_resolve_resource`. */
let rootfsLazyFetcher: LazyFetch | undefined;
let rootfsLazyPrepare: LazyPrepare | undefined;
let resolvedStore: ResolvedStore | undefined;
/** Canonical mount points of the host filesystems mounted beneath the
 *  kernel-owned `/` (session-seed trees, extra host mounts). Handed to the
 *  kernel's rootfs so it does not claim their paths. */
let rootfsForeignPrefixes: string[] = [];
const vfsChangeSubscriptions = new Map<string, () => void>();
let initReady = false;
let kernelFatalReported = false;
/** Per-boot scratch directory; cleaned up on `destroy`. Only set when the
 *  worker constructs a `VirtualPlatformIO` from the default mount spec. */
let sessionDir: string | null = null;
let nodeImageReader: NodeImageReader | null = null;
const PCM_DESTROY_DRAIN_TIMEOUT_MS = 2000;

const vforkMechanismTraceEnabled = Boolean(process.env.KERNEL_SYSCALL_LOG);

/** The programs of this machine; see program-runtime.ts. */
const runtime = new ProgramRuntime({
  kernel: () => kernelWorker,
  memories: () => processMemories,
  grouped: () => groupedSession,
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
  programs, terminals: ptyByPid, creators: processMemoryCreators,
  snapshotGate: rootfsSnapshotGate, jobs: ownedJobs,
} = runtime;
const { reportHostDiagnostic, respond, respondError } = runtime.lifecycle;

function post(msg: KernelToMainMessage) {
  if ((msg.type === "stdout" || msg.type === "stderr") && ownedJobs.output(msg.pid, msg.type, msg.data)) return;
  if (msg.type === "exit") ownedJobs.exited(msg.pid, msg.status);
  port.postMessage(msg);
}

function terminatePoisonedKernelWorker(error: Error): void {
  connectedNamesFile?.close(); connectedNamesFile = undefined;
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

function respondTransferredBytes(requestId: number, result: Uint8Array) {
  port.postMessage(
    { type: "response", requestId, result } satisfies KernelToMainMessage,
    [result.buffer as ArrayBuffer],
  );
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

/**
 * Materialise the default mount spec into a `VirtualPlatformIO` backed by
 * the rootfs image at `/` and per-boot host-fs scratch dirs everywhere
 * else. The session dir is created once per boot and torn down by
 * `cleanupSessionDir` on `destroy`.
 */
async function buildVirtualPlatformIO(
  rootfsImage: ArrayBuffer | undefined,
  rootfsMountSpec?: MountSpec[],
  extraMounts?: Array<{
    mountPoint: string;
    hostPath: string;
    readonly?: boolean;
    exclusiveNativeWriters?: boolean;
    nativePermissions?: boolean;
    uid?: number;
    gid?: number;
  }>,
  sessionSeedTrees?: InitMessage["sessionSeedTrees"],
  rootfsLazyAssets?: InitMessage["rootfsLazyAssets"],
  rootfsLazyAssetSources?: InitMessage["rootfsLazyAssetSources"],
): Promise<VirtualPlatformIO> {
  const bootSessionDir = mkdtempSync(join(tmpdir(), "wasm-posix-session-"));
  sessionDir = bootSessionDir;
  let specMounts: MountConfig[];
  try {
    specMounts = await resolveForNodeKernelSession(
      rootfsMountSpec ?? DEFAULT_MOUNT_SPEC,
      rootfsImage === undefined ? new Uint8Array() : new Uint8Array(rootfsImage),
      bootSessionDir,
      sessionSeedTrees,
      (extraMounts ?? []).map((mount) => mount.mountPoint),
    );
  } catch (error) {
    // WHY: imported-seal rejection occurs before scratch setup, but the Node
    // worker already owns its per-boot session directory. Release that
    // ownership before surfacing the failed initialization.
    await cleanupSessionDir();
    throw error;
  }
  const extras: MountConfig[] = (extraMounts ?? []).map((m) => ({
    mountPoint: m.mountPoint,
    backend: new HostFileSystem(m.hostPath, m.mountPoint, {
      exclusiveNativeWriters: m.exclusiveNativeWriters,
      nativePermissions: m.nativePermissions,
      uid: m.uid,
      gid: m.gid,
    }),
    readonly: m.readonly,
  }));
  // `/dev/shm` and `/dev` are not host mounts any more: POSIX shared memory is
  // served by the in-kernel tmpfs, and the kernel's devfs owns `/dev`. A host
  // backend for either would be a second authority the kernel never consults.
  // `/` is the kernel's too: `resolveForNodeKernelSession` emits no mount for
  // an image, so every mount left here sits beneath the kernel-owned `/`.
  const mounts = [
    ...specMounts,
    ...extras,
  ];
  if (rootImage.record(rootfsMountSpec ?? DEFAULT_MOUNT_SPEC)) {
    const fromRepository = rootfsLazyAssets === undefined && rootfsLazyAssetSources === undefined;
    rootfsLazyFetcher = rootfsLazyAssets !== undefined
      ? createClosedLazyAssetFetcherFromOwnedAssets(rootfsLazyAssets)
      : rootfsLazyAssetSources !== undefined
      ? createClosedLazyAssetSourceFetcher(rootfsLazyAssetSources)
      : createRepoLazyAssetFetcher();
    rootfsLazyPrepare = fromRepository ? prepareRepoLazyAsset : undefined;
  }
  // The host mounts are exactly the sibling filesystems the kernel's rootfs
  // must not claim; hand their prefixes over so they keep resolving through
  // their own backend. (The kernel excludes its own tmpfs prefixes itself.)
  rootfsForeignPrefixes = mounts.map((m) => m.mountPoint);
  return new VirtualPlatformIO(mounts, new NodeTimeProvider());
}

let repoLazyAssetResolver: NodeLazyAssetResolver | undefined;

let sessionCleanup: Promise<void> | undefined;
const storageCloseLedger = new StorageCloseLedger();

function cleanupSessionDir(): Promise<void> {
  sessionCleanup ??= closeKernelRealmStorageAsync([
    () => { overlayGenerationMetadata?.dispose(); overlayGenerationMetadata = null; },
    () => kernelWorker?.disposeRootfsDeferredTransport(),
    async () => { await resolvedStore?.close(); resolvedStore = undefined; },
    async () => { await repoLazyAssetResolver?.close(); repoLazyAssetResolver = undefined; },
    () => { persistentOverlay?.close(); persistentOverlay = null; },
    () => { persistentOverlayIndex?.close(); persistentOverlayIndex = null; },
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
    vfsExecIO = null;
    rootImage.forget();
    rootfsLazyFetcher = undefined;
    rootfsLazyPrepare = undefined;
    rootfsForeignPrefixes = [];
  });
  return sessionCleanup;
}

const remoteSegmentRuntime = new RemoteSegmentRuntime();
let connectedNamesFile: ConnectedNamesFile | undefined;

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
  validateSavedKifsProfile(msg.kifsUpgradeProfile, msg.experimentalResizablePersistencePath !== undefined);
  const v3Identity = msg.experimentalKifsV3Identity;
  if (v3Identity !== undefined) {
    if (msg.rootfsImageFile === undefined || msg.rootfsImage !== undefined
      || msg.rootfsImageIntegrity !== undefined || msg.rootfsPersistentImageBinding !== undefined
      || msg.experimentalFixedPersistencePath !== undefined || msg.experimentalResizablePersistencePath !== undefined
      || msg.requireExistingRootfsPersistence || (msg.extraMounts?.length ?? 0) !== 0
      || msg.rootfsMountSpec !== undefined || (msg.sessionSeedTrees?.length ?? 0) !== 0) {
      throw new Error("KIFS v3 requires a standalone disposable rootfs file with default mounts");
    }
  } else if (msg.rootfsImageFile !== undefined) {
    if (msg.rootfsImage !== undefined) {
      throw new Error("rootfs image cannot have both file and in-memory sources");
    }
    if (msg.rootfsPersistentImageBinding !== undefined && msg.rootfsImageIntegrity !== undefined) {
      throw new Error("persistent image binding cannot be combined with whole-image integrity metadata");
    }
    nodeImageReader = NodeImageReader.open(msg.rootfsImageFile, msg.rootfsImageIntegrity, msg.rootfsPersistentImageBinding !== undefined);
  } else if (msg.rootfsImageIntegrity !== undefined) {
    throw new Error("rootfs image file integrity requires a file source");
  } else if (msg.rootfsPersistentImageBinding !== undefined) {
    throw new Error("persistent image binding requires a file source");
  }
  const hasRootfsImage = msg.rootfsImage !== undefined || nodeImageReader !== null || v3Identity !== undefined;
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
    ? await buildVirtualPlatformIO(
      msg.rootfsImage,
      msg.rootfsMountSpec,
      msg.extraMounts,
      msg.sessionSeedTrees,
      msg.rootfsLazyAssets,
      msg.rootfsLazyAssetSources,
    )
    : new NodePlatformIO();
  vfsExecIO = hasRootfsImage ? io : null;
  if (msg.enableTcpNetwork && msg.offlineEgressLink) {
    throw new Error("enableTcpNetwork and offlineEgressLink are exclusive: a machine has one egress link");
  }
  if (msg.enableTcpNetwork) {
    io.network = new TcpNetworkBackend();
  } else if (msg.offlineEgressLink) {
    io.network = new OfflineEgressBackend();
  }
  // The session network wraps the configured backend (or none) for the
  // machine's life, so a session can start or end under running programs.
  io.network = msg.remoteNetwork
    ? await remoteSegmentRuntime.initialize(msg.remoteNetwork, io.network)
    : remoteSegmentRuntime.install(io.network);

  kernelWorker = new CentralizedKernelWorker(
    {
      maxWorkers: msg.config.maxWorkers,
      dataBufferSize: msg.config.dataBufferSize ?? 65536,
      useSharedMemory: msg.config.useSharedMemory ?? true,
      kernelMaxPages: msg.config.kernelMaxPages,
      rootfsMetadataBytes: msg.config.rootfsMetadataBytes,
      maxVfsFileReadBytes: msg.config.maxVfsFileReadBytes,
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
  let finalizeRootfsTransport: ((standalone?: boolean) => Map<string, number>) | undefined;
  if (v3Identity !== undefined) {
    const path = msg.rootfsImageFile!;
    persistentOverlayLock = await acquireRootfsStorageLock(path);
    const storage = OverlayStorageFile.open(new HostFileSystem(dirname(path)),
      `/${basename(path)}`, false, true, storageCloseLedger);
    persistentOverlay = storage;
    kernelWorker.configureKifsV3Root(storage, v3Identity, rootImage.nosuid());
  }
  if (v3Identity !== undefined || rootImage.has()) {
    const reader = nodeImageReader;
    const rootfsContainer = msg.rootfsImage === undefined
      ? null
      : new Uint8Array(msg.rootfsImage);
    if (v3Identity !== undefined || msg.experimentalFixedPersistencePath !== undefined || msg.experimentalResizablePersistencePath !== undefined) {
      if (sessionDir === null) throw new Error("Persistent rootfs byte storage requires a session directory");
      resolvedStore = openNodeDeferredByteStorage(sessionDir!);
    }
    finalizeRootfsTransport = configureRootfsOverlayFromImage(kernelWorker, {
      ...(v3Identity !== undefined ? { standaloneVolume: true as const } : {
        imageRead: reader === null
          ? imageReadFromContainer(rootfsContainer!)
          : (at, destination) => reader.readAt(at, destination),
        imageLength: reader?.length ?? rootfsContainer!.byteLength,
        persistentImageBinding: msg.rootfsPersistentImageBinding,
      }),
      onLazyProgress: (event) => post({ type: "lazy_download", event }),
      foreignPrefixes: rootfsForeignPrefixes,
      nosuid: rootImage.nosuid(),
      lazyFetcher: rootfsLazyFetcher,
      lazyPrepare: rootfsLazyPrepare,
      resolvedStore,
      lazyUrlBase: msg.rootfsLazyUrlBase,
      lazyAssetDirectory: msg.rootfsLazyAssetDirectory,
    });
  }

  // Kandelo exchange: range requests for offered sources and the kernel's
  // notifications go to the main thread, which owns the sources and leases.
  kernelWorker.setExchangeHandlers({
    requestRange: (source, offset, length) => {
      post({ type: "exchange_range_request", source, offset, length });
    },
    onNotifications: (notifications) => {
      post({ type: "exchange_notifications", notifications });
    },
  });
  if (msg.config.exchangeActivation !== undefined) {
    kernelWorker.setExchangeActivation(msg.config.exchangeActivation);
  }
  if (msg.config.exchangeByteLimit !== undefined) {
    kernelWorker.setExchangeByteLimit(msg.config.exchangeByteLimit);
  }
  await kernelWorker.init(msg.kernelWasmBytes, msg.experimentalResizablePersistencePath !== undefined);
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
    const configured = await retryKernelEntryResult(() =>
      kernelWorker.configureMemoryGroupMachine(totalBytes, maximumGroups));
    if (configured < 0) throw new Error(`Invalid memory-group machine budget: errno ${-configured}`);
    groupedSession = new GroupedSessionRuntime(
      kernelWorker, workerAdapter, true,
      (pid, status) => { post({ type: "exit", pid, status }); ownedJobs.detached(pid); },
      (pid, error) => post({ type: 'host_diagnostic', pid, source: 'grouped runtime', message: error.message }));
  }
  const finishTransport = (standalone = false) => {
    const rootfsResourceLimits = finalizeRootfsTransport?.(standalone);
    if (finalizeRootfsTransport !== undefined && msg.rootfsLazyAssets === undefined && msg.rootfsLazyAssetSources === undefined) {
      // Read metadata after native validation, outside a Wasm import callback.
      // Freshness checking still starts only on the first lazy read, off-thread.
      repoLazyAssetResolver = new NodeLazyAssetResolver(
        [...(rootfsResourceLimits?.keys() ?? [])].filter(
          (url) => !/^[a-z][a-z0-9+.-]*:/i.test(url),
        ),
      );
    }
  };
  if (msg.experimentalResizablePersistencePath === undefined) finishTransport();

  const pcmTransport = kernelWorker.claimPcmTransport(false);
  pcmDriver = new NodePcmDriver({
    clockUpdate: (frames) => kernelWorker.pcmClockUpdate(frames),
    // Node does not run the browser's shared-wake observer. Force one kernel
    // reconciliation/retry pass so blocked write, poll, drain, and close calls
    // observe EIO immediately when the null/physical sink fails.
    onFatal: () => {
      kernelWorker.pcmClockUpdate(0);
    },
  });
  await pcmDriver.prepare(pcmTransport);

  const persistencePath = msg.experimentalResizablePersistencePath ?? msg.experimentalFixedPersistencePath;
  if (msg.requireExistingRootfsPersistence && persistencePath === undefined) {
    throw new Error("requireExistingRootfsPersistence requires a journal path");
  }
  if (persistencePath !== undefined) {
    const path = persistencePath;
    const resizable = msg.experimentalResizablePersistencePath !== undefined;
    const lock = await acquireRootfsStorageLock(path);
    try {
      persistentOverlayLock = lock;
      const backend = new HostFileSystem(dirname(path));
      overlayGenerationMetadata = new OverlayGenerationMetadata(kernelWorker.rootfsTransportMetadataBudget());
      const files = {
        metadata: overlayGenerationMetadata,
        activationCodec: kernelWorker.overlayActivationCodec(),
        sealCodec: kernelWorker.overlaySealCodec(),
        flushDirectory: process.platform === "linux" || process.platform === "darwin"
          ? () => backend.flushRootDirectory() : undefined,
        *listSlots() {
          const prefix = `${basename(path)}.`;
          const directory = opendirSync(dirname(path));
          try {
            for (let entry = directory.readSync(); entry !== null; entry = directory.readSync()) {
              const name = entry.name;
              if (!name.startsWith(prefix)) continue;
              const match = /^(g[0-9]+)\.(?:journal|index|seal)$/.exec(name.slice(prefix.length));
              if (match !== null) {
                if (parseSealedGenerationSlot(match[1]!) === null) {
                  throw new Error("persistent overlay generation slot is invalid");
                }
                yield match[1]!;
              }
            }
          } finally { directory.closeSync(); }
        },
        open: async (slot, file, create) => {
          const name = slot === "legacy" ? file === "journal" ? basename(path) : `${basename(path)}.${file}`
            : `${basename(path)}.${slot}.${file}`;
          if (!create && !existsSync(join(dirname(path), name))) return null;
          return openNodeOverlayStorage(dirname(path), name, create, storageCloseLedger);
        },
        remove: async (slot, file) => {
          try {
            unlinkSync(slot === "legacy" ? file === "journal" ? path : `${path}.${file}` : `${path}.${slot}.${file}`);
          } catch (error) {
            if (!(error instanceof Error && "code" in error && error.code === "ENOENT")) throw error;
          }
        },
      } satisfies import("./vfs/overlay-generation-selection").OverlayGenerationFiles;
      const boot = await kernelWorker.bootComputerPersistence(
        files, resizable, msg.requireExistingRootfsPersistence,
        (message, source) => post({
          type: "host_diagnostic", pid: 0, source: source ?? "Persistent rootfs", message,
        }),
        msg.kifsUpgradeProfile, () => finishTransport(), msg.journalEnabled,
      );
      if ("volume" in boot) {
        persistentOverlay = boot.volume;
        persistentOverlayIndex = boot.redo ?? null;
        finishTransport(true);
        liveOverlayCompactor = kernelWorker.createLiveKifsCompactor(boot, files, (volume, redo) => {
          persistentOverlay = volume;
          persistentOverlayIndex = redo ?? null;
        }, error => post({ type: "host_diagnostic", pid: 0, source: "Persistent rootfs",
          message: `KIFS compaction failed: ${error}` }));
      } else {
        const { active, handoff } = boot;
        persistentOverlay = active.journal;
        persistentOverlayIndex = active.index ?? null;
        processMemoryCreators.assertOpen("persistent compactor initialization");
        liveOverlayCompactor = new LiveOverlayCompactor(active, files, handoff, (next) => {
          persistentOverlay = next.journal;
          persistentOverlayIndex = next.index ?? null;
        }, (error) => {
          if (error instanceof UnconfirmedOverlayActivationError) kernelWorker.failPersistenceWriter(error);
          post({ type: "host_diagnostic", pid: 0, source: "Persistent rootfs", message: `live compaction failed: ${error}` });
        });
      }
    } catch (error) {
      if (persistentOverlayLock !== lock) lock.close();
      throw error;
    }
  }

  connectedNamesFile = new ConnectedNamesFile(kernelWorker, io.network, (error) => {
    post({ type: "host_diagnostic", pid: 0, source: "Connected names", message: `Connected-name publication failed: ${String(error)}` });
  });
  await connectedNamesFile.start();

  processMemoryCreators.assertOpen("kernel readiness");
  initReady = true;
  kernelWorker.startRootfsWriteback();
  liveOverlayCompactor?.start();
  if (liveOverlayCompactor !== null) {
    const compactor = liveOverlayCompactor;
    kernelWorker.setRootfsCompactionHandler(() => compactor.compactNow());
  }
  post({ type: "ready" });
}

// --- Spawn ---

// --- Process lifecycle callbacks ---

// --- Terminate ---

// --- Destroy ---

async function performDestroy() {
  kernelWorker?.stopRootfsWriteback();
  await groupedSession?.destroy();
  groupedSession = undefined;
  await liveOverlayCompactor?.stop();
  liveOverlayCompactor = null;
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
  await pcmDriver?.close();
  pcmDriver = null;
  connectedNamesFile?.close(); connectedNamesFile = undefined;
  remoteSegmentRuntime.close();
  kernelWorker.shutdownPcmTransport();
  await kernelWorker.shutdownKgpu();
  let persistenceSyncFailure: string | undefined;
  if (persistentOverlay !== null) {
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
    for (const { nr, direct: served, fallback } of kernelWorker.directSyscallCounts() ?? []) {
      console.error(`[direct] syscall=${nr} direct=${served} fallback=${fallback}`);
    }
    if (direct) console.error(`[memory] direct-max-stack-bytes=${direct.maxStackBytes} direct-shared-stack-bytes=${direct.sharedStackBytes} direct-live-threads=${direct.liveThreads}`);
  }
  await writeHeapProfile();
  try {
    initReady = false;
    connectedNamesFile?.close(); connectedNamesFile = undefined;
    // WHY: message and syscall callbacks overlap across awaits. The shared gate
    // closes admission synchronously, drains every creator that entered first,
    // and runs this terminal sweep only once. The outer worker-realm termination
    // remains the bounded fallback if an admitted creator does not finish.
    const groupedShutdown = groupedSession?.requestShutdown();
    void groupedShutdown?.catch(() => {});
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

function handlePtyWrite(pid: number, data: Uint8Array) {
  const ptyIdx = ptyByPid.get(pid);
  if (ptyIdx === undefined) return;
  kernelWorker.ptyMasterWrite(ptyIdx, data);
}

function handlePtyResize(pid: number, rows: number, cols: number) {
  const ptyIdx = ptyByPid.get(pid);
  if (ptyIdx === undefined) return;
  kernelWorker.ptySetWinsize(ptyIdx, rows, cols);
}

// --- Generic host-owned kernel pipes ---

function handlePipeRead(
  msg: Extract<MainToKernelMessage, { type: "pipe_read" }>,
) {
  if (!initReady) {
    respond(msg.requestId, uninitializedKernelPipeResult("read"));
    return;
  }
  respond(msg.requestId, kernelWorker.readPipeAvailable(msg.pid, msg.pipeIdx));
}

function handlePipeWrite(
  msg: Extract<MainToKernelMessage, { type: "pipe_write" }>,
) {
  if (!initReady) {
    respond(msg.requestId, uninitializedKernelPipeResult("write"));
    return;
  }
  const written = kernelWorker.writePipeData(msg.pid, msg.pipeIdx, msg.data);
  kernelWorker.notifyPipeReadable(msg.pipeIdx);
  respond(msg.requestId, written);
}

function handleInjectConnection(
  msg: Extract<MainToKernelMessage, { type: "inject_connection" }>,
) {
  if (!initReady) {
    respond(msg.requestId, uninitializedKernelPipeResult("inject"));
    return;
  }
  respond(
    msg.requestId,
    kernelWorker.injectConnection(
      msg.pid,
      msg.fd,
      msg.peerAddr,
      msg.peerPort,
    ),
  );
}

// --- External HTTP request bridge ---

async function handleHttpRequest(msg: HttpRequestMessage) {
  try {
    const options = {
      timeoutMs: msg.timeoutMs,
      maxResponseBytes: msg.maxResponseBytes,
    };
    // A hostname names a machine on the Kandelo network; without one the
    // request is for this machine. Call each directly: binding kernelWorker
    // into a free function would let it escape the entry root.
    const response = msg.hostname === undefined
      ? await kernelWorker.sendHttpRequest(msg.port, msg.request, options)
      : await remoteSegmentRuntime.fetchHttp(msg.hostname, msg.port, msg.request, options);
    respond(msg.requestId, response);
  } catch (e) {
    respondError(msg.requestId, String(e));
  }
}

async function handleClipboardGuestWait(
  msg: Extract<MainToKernelMessage, { type: "clipboard_guest_wait" }>,
) {
  if (!initReady) {
    respondError(msg.requestId, "clipboard copy-out requires an initialized kernel");
    return;
  }
  try {
    respond(
      msg.requestId,
      await kernelWorker.waitForGuestClipboardText({ timeoutMs: msg.timeoutMs }),
    );
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  }
}

async function handleExchangeRequest(
  msg: Extract<MainToKernelMessage, { type: "exchange_request" }>,
) {
  if (!initReady) {
    respondError(msg.requestId, "exchange requires an initialized kernel");
    return;
  }
  try {
    respond(msg.requestId, await kernelWorker.exchangeRequest(msg.request));
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  }
}

function handleExchangeRange(msg: Extract<MainToKernelMessage, { type: "exchange_range" }>) {
  if (!initReady) return;
  if (msg.bytes !== undefined) {
    kernelWorker.exchangeFulfillRange(msg.source, msg.offset, msg.requested, msg.bytes);
  } else {
    kernelWorker.exchangeFailRange(msg.source, msg.errno);
  }
}

async function handleClipboardOffer(
  msg: Extract<MainToKernelMessage, { type: "clipboard_offer" }>,
) {
  if (!initReady) {
    respondError(msg.requestId, "clipboard offer requires an initialized kernel");
    return;
  }
  try {
    respond(
      msg.requestId,
      await kernelWorker.offerClipboardText(msg.text, { timeoutMs: msg.timeoutMs }),
    );
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  }
}

async function handleExportRootfsImage(
  msg: Extract<MainToKernelMessage, { type: "export_rootfs_image" }>,
) {
  if (!kernelWorker?.hasRootfs()) {
    respondError(msg.requestId, "rootfs export requires a VFS-backed kernel");
    return;
  }
  if (!initReady) {
    respondError(msg.requestId, "rootfs export requires an initialized kernel");
    return;
  }
  try {
    const image = await rootfsSnapshotGate.runSnapshot(async () => {
      if (!runtime.idle) {
        throw new Error(
          "rootfs export requires a quiescent kernel with no live or tearing-down processes",
        );
      }
      return kernelWorker.exportRootfsImageBytes(() => {
        if (sessionDir === null) throw new Error("Rootfs snapshot requires a session directory");
        return openNodeDeferredByteStorage(sessionDir);
      });
    });
    respondTransferredBytes(msg.requestId, image);
  } catch (error) {
    respondError(
      msg.requestId,
      error instanceof Error ? error.message : String(error),
    );
  }
}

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
      if (!runtime.idle) {
        throw new Error("rootfs export requires a quiescent kernel with no live or tearing-down processes");
      }
      return save();
    });
    respond(msg.requestId, result);
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  }
}

async function handleReadVfsFile(
  msg: Extract<MainToKernelMessage, { type: "read_vfs_file" }>,
) {
  if (!rootImage.has()) {
    respond(msg.requestId, null);
    return;
  }
  let releaseMutation: (() => void) | undefined;
  try {
    // A read can materialize a deferred file, so it participates in the same
    // exclusion contract as process launches and rootfs snapshots.
    releaseMutation = rootfsSnapshotGate.beginMutation(
      "read or materialize a rootfs file",
    );
    // The kernel owns `/`, including guest copy-on-writes; a missing path or a
    // non-regular file answers null, as before.
    const data = await readNamespaceFileWithRetry(kernelWorker, msg.path);
    if (data === null) {
      respond(msg.requestId, null);
      return;
    }
    respondTransferredBytes(msg.requestId, data);
  } catch (error) {
    if (isRootfsMissingFileError(error)) respond(msg.requestId, null);
    else {
      respondError(
        msg.requestId,
        error instanceof Error ? error.message : String(error),
      );
    }
  } finally {
    releaseMutation?.();
  }
}

async function handleReadVfsFileRange(
  msg: Extract<MainToKernelMessage, { type: "read_vfs_file_range" }>,
) {
  if (!rootImage.has()) {
    respond(msg.requestId, null);
    return;
  }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation("read or materialize a rootfs file range");
    const data = await readNamespaceFileRangeWithRetry(kernelWorker, msg.path, msg.offset, msg.length);
    if (data === null) respond(msg.requestId, null);
    else respondTransferredBytes(msg.requestId, data);
  } catch (error) {
    if (isRootfsMissingFileError(error)) respond(msg.requestId, null);
    else respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  } finally {
    releaseMutation?.();
  }
}

// Directory listing and stat are answered here for the same reason file reads
// are: the worker owns the VFS, so the main thread asks instead of reaching in.
async function handleReadVfsDir(
  msg: Extract<MainToKernelMessage, { type: "read_vfs_dir" }>,
) {
  const vfs = vfsExecIO;
  if (!vfs) { respond(msg.requestId, null); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    // Listing can materialize a deferred tree, so it is serialized with
    // snapshots exactly as a file read is.
    releaseMutation = rootfsSnapshotGate.beginMutation(
      "list or materialize a rootfs directory",
    );
    respond(msg.requestId, await retryKernelEntryResult(() => kernelWorker.rootfsReadDirectory(msg.path)));
  } catch (error) {
    if (isMissingPathError(error)) respond(msg.requestId, null);
    else respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  } finally {
    releaseMutation?.();
  }
}

async function handleStatVfsPath(
  msg: Extract<MainToKernelMessage, { type: "stat_vfs_path" }>,
) {
  const vfs = vfsExecIO;
  if (!vfs) { respond(msg.requestId, null); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation(
      "stat or materialize a rootfs path",
    );
    respond(msg.requestId, await retryKernelEntryResult(() => kernelWorker.rootfsStat(msg.path)));
  } catch (error) {
    if (isMissingPathError(error)) respond(msg.requestId, null);
    else respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  } finally {
    releaseMutation?.();
  }
}

function handlePrepareVfsDirectory(msg: Extract<MainToKernelMessage, { type: "prepare_vfs_directory" }>) {
  if (!rootImage.has()) { respondError(msg.requestId, "VFS is not initialized"); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation("prepare a rootfs directory");
    kernelWorker.rootfsPrepareDirectory(msg.path, msg.mode, msg.uid, msg.gid);
    kernelWorker.syncRootfsPersistence();
    respond(msg.requestId, true);
  } catch (error) {
    respondError(msg.requestId, error instanceof Error ? error.message : String(error));
  } finally {
    releaseMutation?.();
  }
}

async function handleWriteVfsFile(
  msg: Extract<MainToKernelMessage, { type: "write_vfs_file" }>,
) {
  if (!rootImage.has()) {
    respondError(msg.requestId, "VFS is not initialized");
    return;
  }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation(
      "write a rootfs file",
    );
    // Written through the kernel so live guests see it. The kernel creates or
    // replaces the file and applies the requested mode either way.
    await kernelWorker.rootfsWriteFileWaitingForCompaction(
      msg.path,
      msg.data,
      msg.mode & FILE_MODES.S_MODE_BITS,
    );
    kernelWorker.syncRootfsPersistence();
    respond(msg.requestId, true);
  } catch (error) {
    respondError(
      msg.requestId,
      error instanceof Error ? error.message : String(error),
    );
  } finally {
    releaseMutation?.();
  }
}

// --- Message dispatch ---

function handleWatchVfsChanges(msg: Extract<MainToKernelMessage, { type: "watch_vfs_changes" }>) {
  if (msg.enabled) {
    if (!vfsChangeSubscriptions.has(msg.prefix)) {
      const off = kernelWorker.subscribeVfsChanges(msg.prefix, event => post({ type: "vfs_change", event }));
      vfsChangeSubscriptions.set(msg.prefix, off);
    }
  } else {
    vfsChangeSubscriptions.get(msg.prefix)?.();
    vfsChangeSubscriptions.delete(msg.prefix);
  }
}

port.on("message", (msg: MainToKernelMessage) => {
  if (handleRemoteNetworkMessage(remoteSegmentRuntime, msg, initReady, respond, respondError, () => connectedNamesFile!.ready())) return;
  switch (msg.type) {
    case "init":
      void processMemoryCreators.run("kernel initialization", async () => {
        try {
          await handleInit(msg);
        } catch (error) {
          if (error instanceof UnconfirmedOverlayActivationError) kernelWorker.failPersistenceWriter(error);
          try {
            await cleanupSessionDir();
          } catch (cleanupError) {
            throw new AggregateError([error, cleanupError], `kernel initialization cleanup failed: ${cleanupError}`);
          }
          throw error;
        }
      }).catch((error) => {
        connectedNamesFile?.close(); connectedNamesFile = undefined;
        remoteSegmentRuntime.close();
        initReady = false;
        post({
          type: "init_error",
          error: formatHostErrorDiagnostic(error),
          ...(error instanceof NoValidOverlayGenerationError
            ? { recovery: "no-valid-overlay-generation" as const }
            : {}),
        });
      });
      break;
    case "spawn":
      void runtime.spawn(msg, msg.env ?? []);
      break;
    case "append_stdin_data":
      kernelWorker.appendStdinData(msg.pid, msg.data);
      break;
    case "set_stdin_data":
      kernelWorker.setStdinData(msg.pid, msg.data);
      break;
    case "pty_write":
      handlePtyWrite(msg.pid, msg.data);
      break;
    case "pty_resize":
      handlePtyResize(msg.pid, msg.rows, msg.cols);
      break;
    case "pick_listener_target":
      respond(
        msg.requestId,
        initReady
          ? kernelWorker.pickListenerTarget(msg.port)
          : uninitializedKernelPipeResult("pick-listener"),
      );
      break;
    case "inject_connection":
      handleInjectConnection(msg);
      break;
    case "pipe_read":
      handlePipeRead(msg);
      break;
    case "pipe_write":
      handlePipeWrite(msg);
      break;
    case "pipe_close_read":
      if (initReady) kernelWorker.closePipeRead(msg.pid, msg.pipeIdx);
      break;
    case "pipe_close_write":
      if (initReady) kernelWorker.closePipeWrite(msg.pid, msg.pipeIdx);
      break;
    case "pipe_is_write_open":
      respond(
        msg.requestId,
        initReady
          ? kernelWorker.isPipeWriteOpen(msg.pid, msg.pipeIdx)
          : uninitializedKernelPipeResult("is-write-open"),
      );
      break;
    case "wake_blocked_readers":
      if (initReady) kernelWorker.wakeBlockedReaders(msg.pipeIdx);
      break;
    case "wake_blocked_writers":
      if (initReady) kernelWorker.wakeBlockedWriters(msg.pipeIdx);
      break;
    case "terminate_process":
      void runtime.terminate(msg);
      break;
    case "destroy":
      void handleDestroy(msg);
      break;
    case "export_rootfs_image":
      void handleExportRootfsImage(msg);
      break;
    case "export_rootfs_image_to_file":
      void handleExportRootfsImageToFile(msg);
      break;
    case "clipboard_offer":
      void handleClipboardOffer(msg);
      break;
    case "exchange_request":
      void handleExchangeRequest(msg);
      break;
    case "exchange_range":
      handleExchangeRange(msg);
      break;
    case "clipboard_guest_wait":
      void handleClipboardGuestWait(msg);
      break;
    case "read_vfs_file":
      void handleReadVfsFile(msg);
      break;
    case "read_vfs_file_range":
      void handleReadVfsFileRange(msg);
      break;
    case "read_vfs_dir":
      void handleReadVfsDir(msg);
      break;
    case "stat_vfs_path":
      void handleStatVfsPath(msg);
      break;
    case "prepare_vfs_directory":
      handlePrepareVfsDirectory(msg);
      break;
    case "write_vfs_file":
      void handleWriteVfsFile(msg);
      break;
    case "read_owned_job":
    case "cancel_owned_job":
      try {
        if (msg.type === "cancel_owned_job") ownedJobs.cancel(msg.jobId);
        respond(msg.requestId, ownedJobs.read(msg.jobId, msg.offset, msg.limit));
      } catch (error) {
        respondError(
          msg.requestId,
          error instanceof Error ? error.message : String(error),
        );
      }
      break;
    case "release_owned_job":
      try {
        ownedJobs.release(msg.jobId);
        respond(msg.requestId, true);
      } catch (error) {
        respondError(
          msg.requestId,
          error instanceof Error ? error.message : String(error),
        );
      }
      break;
    case "signal_process": {
      try {
        respond(msg.requestId, kernelWorker.signalProcess(msg.pid, msg.signum));
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
      }
      break;
    }
    case "get_fork_count": {
      // Round-trip access to the kernel's per-process fork counter for
      // tests asserting SYS_SPAWN didn't fall back to fork. Result is a
      // u64 BigInt (kernel returns u64::MAX as a "pid not found" sentinel).
      try {
        const count = kernelWorker.getForkCount(msg.pid);
        post({ type: "response", requestId: msg.requestId, result: count });
      } catch (err) {
        post({
          type: "response",
          requestId: msg.requestId,
          result: undefined,
          error: (err as Error)?.message ?? String(err),
        });
      }
      break;
    }
    case "get_kernel_memory_pages": {
      try {
        post({
          type: "response",
          requestId: msg.requestId,
          result: kernelWorker.getKernelMemoryPages(),
        });
      } catch (err) {
        post({
          type: "response",
          requestId: msg.requestId,
          result: undefined,
          error: (err as Error)?.message ?? String(err),
        });
      }
      break;
    }
    case "get_memory_group_usage": {
      void (groupedSession?.usage() ?? Promise.resolve([])).then(
        usage => post({ type: "response", requestId: msg.requestId, result: usage }),
        error => post({ type: "response", requestId: msg.requestId, result: undefined,
          error: error instanceof Error ? error.message : String(error) }),
      );
      break;
    }
    case "get_storage_metadata_memory_usage": {
      try {
        post({ type: "response", requestId: msg.requestId,
          result: kernelWorker.rootfsTransportMetadataBudget().snapshot() });
      } catch (err) {
        post({ type: "response", requestId: msg.requestId,
          result: undefined,
          error: (err as Error)?.message ?? String(err) });
      }
      break;
    }
    case "get_wasm_module_cache_stats":
      post({
        type: "response",
        requestId: msg.requestId,
        result: { ...kernelWorker.wasmModules.stats(), libraries: kernelWorker.sharedLibraries.stats() },
      });
      break;
    case "get_gpu_status":
      post({ type: "response", requestId: msg.requestId, result: kernelWorker.kgpuStatus() });
      break;
    case "get_direct_syscall_counts":
      post({ type: "response", requestId: msg.requestId, result: kernelWorker.directSyscallCounts() ?? null });
      break;
    case "restart_gpu":
      void kernelWorker.restartKgpu().then(
        () => post({ type: "response", requestId: msg.requestId, result: undefined }),
        (err: unknown) => post({ type: "response", requestId: msg.requestId, result: undefined,
          error: (err as Error)?.message ?? String(err) }),
      );
      break;
    case "enum_procs": {
      // Snapshot the kernel's process table for the Inspector → Procs tab.
      // Mirrors the Browser-side handler in browser-kernel-worker-entry.ts.
      try {
        post({ type: "response", requestId: msg.requestId, result: kernelWorker.enumProcs() });
      } catch (err) {
        post({
          type: "response",
          requestId: msg.requestId,
          result: undefined,
          error: (err as Error)?.message ?? String(err),
        });
      }
      break;
    }
    case "read_proc_maps": {
      try {
        post({ type: "response", requestId: msg.requestId, result: kernelWorker.readProcMaps(msg.pid) });
      } catch (err) {
        post({
          type: "response",
          requestId: msg.requestId,
          result: undefined,
          error: (err as Error)?.message ?? String(err),
        });
      }
      break;
    }
    case "set_syscall_trace": {
      if (msg.enabled) kernelWorker.enableSyscallTrace();
      else kernelWorker.disableSyscallTrace();
      break;
    }
    case "watch_vfs_changes": handleWatchVfsChanges(msg); break;
    case "drain_syscall_trace": {
      try {
        post({ type: "response", requestId: msg.requestId, result: kernelWorker.drainSyscallTrace() });
      } catch (err) {
        post({
          type: "response",
          requestId: msg.requestId,
          result: undefined,
          error: (err as Error)?.message ?? String(err),
        });
      }
      break;
    }
    case "http_request":
      handleHttpRequest(msg);
      break;
    case "kms_attach_stats":
      kernelWorker.attachKmsStats(msg.crtcId, msg.stats);
      break;
    case "kms_set_display_size":
      kernelWorker.setKmsDisplaySize(msg.crtcId, msg.width, msg.height, msg.physicalMm, msg.grid).then(
        result => post({ type: "response", requestId: msg.requestId, result }),
        error => post({ type: "response", requestId: msg.requestId, result: undefined,
          error: error instanceof Error ? error.message : String(error) }),
      );
      break;
    case "input_event_inject":
      kernelWorker.injectInputEvent(msg.device, msg.ev_type, msg.code, msg.value);
      break;
    case "input_report":
      kernelWorker.reportInput(msg.records);
      break;
    case "input_event_batch_inject":
      kernelWorker.injectInputEventBatch(msg.records);
      break;
    case "set_input_canvas_dims":
      kernelWorker.setInputCanvasDims(msg.width, msg.height);
      break;
    default: {
      const exhaustive: never = msg;
      void exhaustive;
      reportWorkerProtocolError(
        `unknown main-thread message type: ${String((msg as { type?: unknown }).type)}`,
      );
      break;
    }
  }
});
