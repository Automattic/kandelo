import { processMetadataText, type ProcessMetadataEntry } from "./process-metadata-entry";
import { type StagedRootfsImageStorage, type StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
import { ConnectedNamesFile } from "./networking/connected-names-file";
import { MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION } from './generated/abi';
import { GroupedSessionRuntime } from './grouped-session-runtime';
import { BrowserPcmMirror } from "./audio/browser-pcm-mirror";
import { BrowserFramebufferMirrors } from "./framebuffer/browser-mirror";
import { AudioActivityLatch } from "./audio/audio-activity-latch";
import { markPcmFatalError, pcmControlWords, snapshotPcmTransport } from "./audio/pcm-transport";
import { RemoteSegmentRuntime, handleRemoteNetworkMessage } from "./networking/remote-segment-runtime";
import { formatErrorSummary, formatHostErrorDiagnostic } from "./host-diagnostic";
/**
 * Kernel Worker Entry Point — Dedicated web worker that hosts the
 * CentralizedKernelWorker and manages all process lifecycle.
 *
 * The main thread is a thin UI proxy; this worker owns the kernel Wasm
 * instance, process spawning (fork/exec/clone), and the HTTP connection pump.
 */
import { BrowserProcessMemoryFactory } from "./browser-process-memory-factory";
import { isJavaScriptCoreUserAgent, runtimeMemoryProfileSignals } from "./runtime-memory-profile";
import { installBrowserSetImmediatePolyfill } from "./browser-immediate-polyfill";
import { workerEventLoopTurns } from "./worker-event-loop-turns";

installBrowserSetImmediatePolyfill();
// [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] A machine with no
// process has no other timer here, and its next launch takes this Worker
// several messages. While guests make requests, WaitAsyncDeliveryBound's timer
// keeps the event loop turning instead, and it counts as an activity here when
// it stops (kernel-worker.ts).
workerEventLoopTurns();

import { CentralizedKernelWorker } from "./kernel-worker";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import { browserKgpuConfig } from "./kgpu-browser";
import { createBrowserForkResumeServiceWorker } from "./fork-resume-service-browser";
import { createBrowserRetirementChecksWorker } from "./retirement-checks-browser";
import {
  VirtualPlatformIO,
} from "./vfs/vfs";
import { createClosedLazyAssetFetcherFromOwnedAssets } from "./vfs/closed-lazy-assets";
import { createBrowserLazyFetcher } from "./vfs/browser-lazy-fetcher";
import * as rootImage from "./vfs/root-image-facts";
import { DEFAULT_MOUNT_SPEC } from "./vfs/default-mounts";
import type { LazyFetch } from "./vfs/lazy-download-event";
import { imageReadFromContainer } from "./vfs/rootfs-lazy-archives";
import { OpfsImageReader } from "./vfs/opfs-image-reader";
import { openOpfsFileReference } from "./vfs/opfs-file-reference";
import type { ResolvedStore } from "./vfs/resolved-store";
import { openOpfsDeferredByteStorage } from "./vfs/opfs-deferred-byte-storage";
import { BrowserTimeProvider } from "./vfs/time";
import { OpfsOverlayStorageFile, overlayStorageReader } from "./vfs/overlay-storage";
import type { PersistentOverlayStorage } from "./vfs/overlay-storage";
import { LiveOverlayCompactor, type LiveFilesystemCompactor, NoValidOverlayGenerationError, UnfinishedDiskError, validateSavedKifsProfile } from "./vfs/overlay-generation-selection";
import { UnconfirmedOverlayActivationError } from "./vfs/overlay-generation-activation";
import { OverlayGenerationMetadata } from "./vfs/overlay-generation-metadata";
import { restoreBrowserKernelInitMounts } from "./browser-kernel-vfs-init";
import type { MountConfig } from "./vfs/types";
import { TlsNetworkBackend } from "./networking/tls-network-backend";
import { BROWSER_MITM_CA_BUNDLE_PATH, withBrowserMitmCaEnv } from "./networking/browser-mitm-ca-env";
import { KernelScratchError } from "./kernel-scratch";
import { ERRNO, FILE_MODES } from "./generated/abi";
import {
  createProcessMemoryRetirementPressureHook,
  type ForkAddressSpaceCopy,
} from "./process-memory";
import type { ProcessMemories } from "./process-memories";
import type {
  MainToKernelMessage,
  KernelToMainMessage,
  ProcessLimits,
} from "./browser-kernel-protocol";
import {
  initializeBrowserCorsProxyForWorker,
} from "./browser-kernel-protocol";
import { closeKernelRealmStorage, kernelRealmDestroyResult } from "./kernel-realm-destroy";
import { StorageCloseLedger } from "./storage-close-ledger";
import {
  configureRootfsOverlayFromImage,
  isMissingPathError,
  isRootfsMissingFileError,
  readNamespaceFileWithRetry,
  readNamespaceFileRangeWithRetry,
} from "./process-lifecycle";
import type { LaunchedImage } from "./program-launcher";
import { ProgramRuntime } from "./program-runtime";

const PAGE_SIZE = 65536;
// State
let kernelWorker: CentralizedKernelWorker;
let groupedSession: GroupedSessionRuntime | undefined;
let persistentOverlay: PersistentOverlayStorage | null = null;
let persistentOverlayIndex: PersistentOverlayStorage | null = null;
let liveOverlayCompactor: LiveFilesystemCompactor | null = null;
let overlayGenerationMetadata: OverlayGenerationMetadata | null = null;
let opfsImageReader: OpfsImageReader | null = null;
const storageCloseLedger = new StorageCloseLedger();
let resolvedStore: ResolvedStore | undefined;
let workerAdapter: SupervisedWorkerAdapter;
let io: VirtualPlatformIO;
const vfsChangeSubscriptions = new Map<string, () => void>();
let processMemories: ProcessMemories;
let processForkCopy: ForkAddressSpaceCopy | undefined;
let processMemoryFactory: BrowserProcessMemoryFactory | undefined;
const processMemoryRetirementPressureHook =
  createProcessMemoryRetirementPressureHook();
let defaultEnv: string[] = [];

let initReady = false;
let kernelFatalReported = false;
let vforkMechanismTraceEnabled = false;
/** What this host keeps with an image besides what every host does. */
interface ProcessInfo extends LaunchedImage {
  /** Host-only identity for one execution image. A PID persists across exec. */
  generation: number;
  /** True once this generation published browser display storage. */
  framebufferExposed: boolean;
  /** Exact browser-main alias teardown, shared by competing failure paths. */
  framebufferRelease?: Promise<boolean>;
}

let nextProcessGeneration = 1;
let nextFramebufferReleaseRequestId = 1;
const pendingFramebufferReleaseAcks = new Map<
  number,
  { resolve: (released: boolean) => void; timeout: ReturnType<typeof setTimeout> }
>();
const THREADED_WORKER_TERMINATION_SETTLE_MS = 250;
const NODE_PROCESS_WORKER_TERMINATION_SETTLE_MS = 2000;
const FRAMEBUFFER_RELEASE_ACK_WAIT_MS = 2000;
const PCM_DESTROY_DRAIN_TIMEOUT_MS = 2000;

const framebufferMirrors = new BrowserFramebufferMirrors((pid, generation) => {
  const current = processes.get(pid);
  return current?.generation === generation ? current.memory : undefined;
});

let pcmMirror: BrowserPcmMirror | null = null;
let pcmAudioActivity: AudioActivityLatch | null = null;
let pcmConnection: MessagePort | null = null;

function basename(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx >= 0 ? path.slice(idx + 1) : path;
}

/** When the next program may start, after a Node guest that ended badly. */
let nextStartAt = 0;

/** [RUNTIME-WORKAROUND: CHROMIUM-NODE-WORKER-SETTLE] A second Node launch
 * historically trapped after browser Worker termination. Keep the delay for
 * suspected teardown overlap when a retirement fence is missing. Memory
 * retirement still requires its exact fence. */
function settleAfterNodeGuest(argv: readonly ProcessMetadataEntry[] | undefined): number {
  const name = basename(processMetadataText(argv?.[0] ?? ""));
  if (name !== "node" && name !== "spidermonkey-node" && name !== "spidermonkey-node.wasm") return 0;
  nextStartAt = performance.now() + NODE_PROCESS_WORKER_TERMINATION_SETTLE_MS;
  return NODE_PROCESS_WORKER_TERMINATION_SETTLE_MS;
}

function readServiceLogForProcess(argv: readonly ProcessMetadataEntry[] | undefined): string | null {
  const name = basename(processMetadataText(argv?.[0] ?? ""));
  const logPath = name === "nginx" ? "/var/log/nginx.log" : null;
  if (!logPath) return null;
  const bytes = readFileFromFs(logPath);
  if (!bytes || bytes.byteLength === 0) return `${logPath}: <empty>`;
  const text = new TextDecoder("utf-8", { fatal: false }).decode(bytes).trimEnd();
  return `${logPath}:\n${text || "<empty>"}`;
}

function formatProcessFailureContext(pid: number): string {
  const info = processes.get(pid);
  const serviceLog = readServiceLogForProcess(info?.argv);
  const syscalls = kernelWorker.dumpLastSyscalls(pid) || "<none>";
  return [
    `argv=${JSON.stringify(info?.argv.map(processMetadataText) ?? [])}`,
    serviceLog,
    `last syscalls:\n${syscalls}`,
  ].filter((line): line is string => line !== null).join("\n");
}

/** The programs of this machine; see program-runtime.ts. */
const runtime = new ProgramRuntime<ProcessInfo>({
  kernel: () => kernelWorker,
  memories: () => processMemories,
  grouped: () => groupedSession,
  createWorker: (init) => workerAdapter.createWorker(init),
  post: (message) => post(message),
  publishExit: (pid, image, status) => post({
    type: "exit", pid, generation: image?.generation ?? allocateProcessGeneration(), status,
  }),
  imageFields: () => ({ generation: allocateProcessGeneration(), framebufferExposed: false }),
  terminationProvesQuiescence: false,
  settleMs(image, thread, fenced) {
    const settleMs = thread || image?.threaded ? THREADED_WORKER_TERMINATION_SETTLE_MS : 0;
    return fenced ? settleMs : Math.max(settleMs, settleAfterNodeGuest(image?.argv));
  },
  startDelay() {
    const left = nextStartAt - performance.now();
    return left > 0 ? new Promise((resolve) => setTimeout(resolve, left)) : undefined;
  },
  releaseViews: releaseMainFramebufferGeneration,
  failureContext: formatProcessFailureContext,
  tracing: () => vforkMechanismTraceEnabled,
  wantsTestFault: (variable) => defaultEnv.includes(`${variable}=once`),
  fatal: (error) => terminatePoisonedKernelWorker(error),
});
const {
  images: processes, programs, terminals: ptyByPid, creators: processMemoryCreators,
  snapshotGate: rootfsSnapshotGate, jobs: ownedJobs, vforkLifetimes,
} = runtime;
const { reportHostDiagnostic, respond, respondError } = runtime.lifecycle;

// HTTP bridge port (transferred from main thread → service worker comms)
let bridgePort: MessagePort | null = null;
let bridgeTargetPort: number | null = null; // The specific HTTP port to route bridge requests to
let nextBridgeActivityId = 1;
const activeBridgeRequests = new Set<number>();

function post(msg: KernelToMainMessage, transfer?: Transferable[]) {
  if ((msg.type === "stdout" || msg.type === "stderr") && ownedJobs.output(msg.pid, msg.type, msg.data)) return;
  if (msg.type === "exit") ownedJobs.exited(msg.pid, msg.status);
  (globalThis as any).postMessage(msg, transfer ?? []);
}

function allocateProcessGeneration(): number {
  const generation = nextProcessGeneration++;
  if (!Number.isSafeInteger(generation)) {
    throw new Error("browser process execution generation space exhausted");
  }
  return generation;
}

/**
 * Confirm that BrowserKernel removed this generation's display binding.
 *
 * The main thread owns only independent pixels, never guest Memory. Keep the
 * exact-generation acknowledgement so delayed old-image messages cannot
 * disturb a successor's display. A
 * timeout does not pretend success: callers route the lease through forced
 * retirement, which remains safe because process Memory is never reused. The
 * ownership boundary and RSS evidence are recorded in
 * docs/measurements/2026-07-28-process-memory-retirement-rss.md.
 */
function releaseMainFramebufferGeneration(
  pid: number,
  info: ProcessInfo,
): Promise<boolean> {
  framebufferMirrors.unbind(pid, info.generation);
  if (!info.framebufferExposed) return Promise.resolve(true);
  if (info.framebufferRelease) return info.framebufferRelease;

  const requestId = nextFramebufferReleaseRequestId++;
  info.framebufferRelease = new Promise<boolean>((resolve) => {
    const timeout = setTimeout(() => {
      if (!pendingFramebufferReleaseAcks.delete(requestId)) return;
      resolve(false);
    }, FRAMEBUFFER_RELEASE_ACK_WAIT_MS);
    pendingFramebufferReleaseAcks.set(requestId, { resolve, timeout });
    post({
      type: "fb_release_generation",
      requestId,
      pid,
      generation: info.generation,
    });
  }).then((released) => {
    if (released) {
      // WHY: main keeps a terminal tombstone until this ACK-ordered marker.
      // Quiescence and port ordering mean this or an older generation cannot
      // bind after the marker, so main can reject a racing bind without
      // retaining one tombstone per PID until BrowserKernel destruction.
      post({
        type: "fb_forget_generation",
        pid,
        generation: info.generation,
      });
    }
    return released;
  });
  return info.framebufferRelease;
}

function acknowledgeMainFramebufferRelease(requestId: number): void {
  const pending = pendingFramebufferReleaseAcks.get(requestId);
  if (!pending) return;
  pendingFramebufferReleaseAcks.delete(requestId);
  clearTimeout(pending.timeout);
  pending.resolve(true);
}

function terminatePoisonedKernelWorker(error: Error): void {
  connectedNamesFile?.close(); connectedNamesFile = undefined;
  if (kernelFatalReported) return;
  kernelFatalReported = true;
  const detail = formatError(error);
  try {
    try {
      reportHostDiagnostic({
        pid: 0,
        source: "kernel fatal",
        message: `[kernel-worker] fatal kernel instance failure: ${detail}`,
      });
    } catch (reportError) {
      console.error("[kernel-worker] could not report fatal diagnostic:", reportError);
    }
    try {
      post({ type: "kernel_fatal", error: detail });
    } catch (postError) {
      console.error("[kernel-worker] could not post fatal state:", postError);
    }
  } finally {
    // The kernel can no longer coordinate process teardown. Stop every nested
    // Worker directly, then close this dedicated kernel Worker. The in-class
    // fatal latch makes queued waitAsync/timer callbacks inert during this turn.
    runtime.terminateAll();
    queueMicrotask(() => {
      (globalThis as unknown as { close(): void }).close();
    });
  }
}

function reportBridgePendingRequests(): void {
  post({ type: "http_bridge_pending", count: activeBridgeRequests.size });
}

function beginBridgeRequest(): number {
  const activityId = nextBridgeActivityId++;
  activeBridgeRequests.add(activityId);
  reportBridgePendingRequests();
  return activityId;
}

function endBridgeRequest(activityId: number): void {
  if (!activeBridgeRequests.delete(activityId)) return;
  reportBridgePendingRequests();
}

function resetBridgePendingRequests(): void {
  if (activeBridgeRequests.size === 0) return;
  activeBridgeRequests.clear();
  reportBridgePendingRequests();
}

function formatError(err: unknown): string {
  return formatHostErrorDiagnostic(err);
}

function respondTransferredBytes(requestId: number, result: Uint8Array) {
  post(
    { type: "response", requestId, result },
    [result.buffer as ArrayBuffer],
  );
}


/** How much all processes may use together. */
function openProcessMemories(limits: ProcessLimits, forkCopy: ForkAddressSpaceCopy | undefined): void {
  processForkCopy = forkCopy;
  processMemories = programs.openMemories({
    createMemoryAsync: processMemoryFactory && ((request) => processMemoryFactory!.allocate(request)),
    maxTotalBytes: limits.maxProcessMemoryBytes,
    pressCollector: processMemoryRetirementPressureHook,
    forkCopy,
  });
}

const remoteSegmentRuntime = new RemoteSegmentRuntime();
let connectedNamesFile: ConnectedNamesFile | undefined;

async function handleInit(msg: Extract<MainToKernelMessage, { type: "init" }>) {
  if (msg.observeProcessGenerations === true) runtime.observe();
  processMemoryCreators.assertOpen("kernel initialization");
  initReady = false;
  validateSavedKifsProfile(msg.kifsUpgradeProfile, msg.experimentalResizablePersistenceName !== undefined);
  const v3Identity = msg.experimentalKifsV3Identity;
  if (v3Identity !== undefined) {
    if (msg.opfsImage === undefined || msg.vfsImage.byteLength !== 0
      || msg.opfsImageIntegrity !== undefined || msg.rootfsPersistentImageBinding !== undefined
      || msg.experimentalFixedPersistenceName !== undefined || msg.experimentalResizablePersistenceName !== undefined
      || msg.requireExistingRootfsPersistence || msg.rootfsMountSpec !== undefined) {
      throw new Error("KIFS v3 requires a standalone disposable OPFS file with default mounts");
    }
  } else if (msg.opfsImage !== undefined) {
    if (msg.vfsImage.byteLength !== 0) {
      throw new Error("rootfs image cannot have both OPFS and in-memory sources");
    }
    if (msg.rootfsPersistentImageBinding !== undefined && msg.opfsImageIntegrity !== undefined) {
      throw new Error("persistent image binding cannot be combined with whole-image integrity metadata");
    }
    opfsImageReader = await OpfsImageReader.open(await openOpfsFileReference(msg.opfsImage), msg.opfsImageIntegrity, storageCloseLedger, msg.rootfsPersistentImageBinding !== undefined);
  } else if (msg.rootfsPersistentImageBinding !== undefined) {
    throw new Error("persistent image binding requires an OPFS source");
  }
  if (msg.savedDisk !== undefined && (msg.opfsImage !== undefined || msg.vfsImage.byteLength !== 0
    || msg.experimentalResizablePersistenceName === undefined)) {
    throw new Error("A saved disk needs a name and no image beside it");
  }
  // WHY: structured cloning strips the host-side freeze. Revalidate into one
  // worker-owned immutable copy before either browser network path sees it.
  const {
    lazyFetcher: corsProxyLazyFetcher,
    tlsBackend,
  } = initializeBrowserCorsProxyForWorker(msg.config.corsProxy, {
    useLazyFetcher: msg.closedLazyAssets === undefined,
    createLazyFetcher: (config) => createBrowserLazyFetcher(config),
    createTlsBackend: (options) => new TlsNetworkBackend({
      dnsAliases: msg.config.dnsAliases,
      ...options,
    }),
    reportHostDiagnostic,
  });
  defaultEnv = msg.config.env;
  vforkMechanismTraceEnabled = msg.config.enableSyscallLog === true;
  processMemoryCreators.assertOpen("process memory factory initialization");
  processMemoryFactory = runtimeMemoryProfileSignals({
    userAgent: navigator.userAgent,
    maxTouchPoints: navigator.maxTouchPoints,
  }).chargesDeclaredCeilings ? new BrowserProcessMemoryFactory() : undefined;
  // The kernel worker owns the machine's filesystem. The `/` image is parsed
  // by the kernel itself (configured below, loaded by `init`), and the
  // in-kernel tmpfs serves the scratch prefixes (`/tmp`, `/var/*`,
  // `/home/maker`, `/root`, `/srv`) and POSIX shared memory (`/dev/shm`). The
  // kernel's devfs owns `/dev`. `restoreBrowserKernelInitMounts` validates the
  // mount spec and returns only the host-backed mounts that remain, which on
  // the browser is none: a scratch mount outside the kernel's prefixes is
  // refused there. An imported image's seals are verified by the kernel when
  // it loads the image.
  const specMounts = await restoreBrowserKernelInitMounts(
    msg.vfsImage,
    msg.rootfsMountSpec,
  );
  // What the boot needs from the SPEC is whether `/` is an image and whether
  // it was declared `nosuid`; there is no host `/` backend to ask.
  if (!rootImage.record(msg.rootfsMountSpec ?? DEFAULT_MOUNT_SPEC)) {
    throw new Error("rootfs mount spec missing / mount");
  }
  // The transport for the image's deferred addresses. Relative addresses are
  // resolved against `lazyUrlBase` at fetch time (see
  // `configureRootfsOverlayFromImage`); the image itself is never rewritten.
  let rootfsLazyFetcher: LazyFetch;
  if (msg.closedLazyAssets !== undefined) {
    rootfsLazyFetcher = createClosedLazyAssetFetcherFromOwnedAssets(msg.closedLazyAssets);
  } else if (corsProxyLazyFetcher !== undefined) {
    // WHY: guest networking and lazy VFS downloads are separate fetch paths.
    // Lazy VFS must read and verify release-asset bytes, which requires CORS.
    // CORP alone cannot make an opaque response body readable to JavaScript.
    rootfsLazyFetcher = corsProxyLazyFetcher;
  } else {
    // No closed asset bundle and no CORS proxy: the image's addresses are
    // fetched as ordinary requests, which serves every same-origin asset (the
    // dev server's `binaries/` tree, a deployment's own archives). The Node
    // host has the same default. Without one the kernel answered every lazy
    // read with EIO, though nothing about such an image is unreachable.
    rootfsLazyFetcher = (url, init) =>
      init === undefined ? globalThis.fetch(url) : globalThis.fetch(url, init);
  }
  const mounts: MountConfig[] = [...specMounts];
  // The host mounts are exactly the sibling filesystems the kernel's rootfs
  // must not claim. Mirrors the Node entry.
  const rootfsForeignPrefixes = mounts.map((m) => m.mountPoint);
  io = new VirtualPlatformIO(mounts, new BrowserTimeProvider());

  // Create TLS-MITM network backend. Programs do real TLS handshakes via
  // their compiled-in OpenSSL; the backend terminates TLS locally, makes
  // real fetch() requests, and re-encrypts the responses.
  // The service worker handles CORS proxying transparently in both dev and
  // production, keeping the browser networking path identical across modes.
  await tlsBackend.init();
  // The session network wraps the browser backend for the machine's life, so
  // a network session can start or end while guest programs are running.
  io.network = msg.remoteNetwork
    ? await remoteSegmentRuntime.initialize(msg.remoteNetwork, tlsBackend)
    : remoteSegmentRuntime.install(tlsBackend);

  // The MITM CA certificate is installed after `init`, below: it is
  // per-session runtime data that can never be in an image, and `/` is the
  // kernel's, so it is a kernel write and the kernel has to exist first.
  const caCertPem = tlsBackend.getCACertPEM();

  // Create worker adapter for spawning sub-workers
  // Process and pthread Workers belong to the Worker supervisor, the
  // kernel Worker's sibling (host/src/worker-supervisor.ts).
  const supervisorPort = msg.supervisorPort;
  workerEventLoopTurns().noteMessagesFrom(supervisorPort);
  workerAdapter = new SupervisedWorkerAdapter({
    postMessage: (message, transfer) => supervisorPort.postMessage(message, transfer ?? []),
    onMessage: (handler) => { supervisorPort.onmessage = (event: MessageEvent) => handler(event.data); },
  });
  // Read at each spare's start, once the kernel below exists.
  workerAdapter.setSparePreparation(() => kernelWorker?.directPreparation());

  // Create CentralizedKernelWorker
  kernelWorker = new CentralizedKernelWorker(
    {
      maxWorkers: msg.config.maxWorkers,
      dataBufferSize: PAGE_SIZE,
      useSharedMemory: true,
      maxProcessPages: msg.config.maxMemoryPages,
      defaultThreadSlots: msg.config.defaultThreadSlots,
      kernelMaxPages: msg.config.kernelMaxPages,
      rootfsMetadataBytes: msg.config.rootfsMetadataBytes,
      maxVfsFileReadBytes: msg.config.maxVfsFileReadBytes,
      enableSyscallLog: msg.config.enableSyscallLog,
      syscallLogPtrWidth: msg.config.syscallLogPtrWidth,
      directSyscalls: msg.config.directSyscalls,
      // The logical processors the browser may run workers on.
      cpuCount: navigator.hardwareConcurrency || undefined,
      // The kgpu GPU worker: every machine is a kgpu display machine, with a
      // renderer only with an executor URL and OffscreenCanvas
      // (kgpu-browser.ts).
      kgpu: browserKgpuConfig(msg.config.gpuExecutorUrl, msg.config.gpuTestHooks, msg.config.displayPort),
      forkResumeServiceWorker: createBrowserForkResumeServiceWorker,
      // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Only JavaScriptCore
      // keeps running a terminated Worker's Wasm loop.
      retirementChecksWorker: isJavaScriptCoreUserAgent(navigator.userAgent)
        ? createBrowserRetirementChecksWorker : undefined,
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

  // In a dedicated worker, use Atomics.waitAsync directly — no V8 microtask
  // chain freeze bug (that's main-thread-only).
  kernelWorker.usePolling = false;
  // Give Worker messages a turn before handling the next syscall. An already
  // pending syscall can run in the scheduled relisten task itself.
  kernelWorker.relistenBatchSize = 1;

  kernelWorker.setProcessOutputCallbacks({
    onStdout: (pid, data) => post({ type: "stdout", pid, data }),
    onStderr: (pid, data) => post({ type: "stderr", pid, data }),
  });
  kernelWorker.setNetworkListenObserver((pid, fd, port) => {
    post({ type: "listen_tcp", pid, fd, port });
  });

  // The kernel owns `/`: hand it the boot image and the byte pipe for what the
  // image does not carry before `init` loads them. Mirrors the Node entry.
  let finalizeRootfsTransport: ((standalone?: boolean) => void) | undefined;
  // A new computer's disk is the image it loads from, so both use one handle.
  let installing: import("./vfs/overlay-storage").PersistentOverlayStorage | null = null;
  if (msg.savedDisk?.installImageSha256 !== undefined) {
    installing = await OpfsOverlayStorageFile.openFile(
      msg.experimentalResizablePersistenceName!, "g0", "volume", false, storageCloseLedger);
    if (installing === null) throw new Error("The downloaded image is missing from the computer's storage");
  }
  if (v3Identity !== undefined) {
    const file = await openOpfsFileReference(msg.opfsImage!);
    const storage = await OpfsOverlayStorageFile.openHandle(file, storageCloseLedger);
    persistentOverlay = storage;
    kernelWorker.configureKifsV3Root(storage, v3Identity, rootImage.nosuid());
  }
  if (v3Identity !== undefined || rootImage.has()) {
    if (v3Identity !== undefined || msg.experimentalFixedPersistenceName !== undefined || msg.experimentalResizablePersistenceName !== undefined) {
      resolvedStore = await openOpfsDeferredByteStorage(msg.experimentalResizablePersistenceName ?? msg.experimentalFixedPersistenceName);
    }
    finalizeRootfsTransport = configureRootfsOverlayFromImage(kernelWorker, {
      ...(v3Identity !== undefined || msg.savedDisk !== undefined && installing === null ? { standaloneVolume: true as const } : {
        imageRead: installing !== null ? overlayStorageReader(installing) : opfsImageReader === null
          ? imageReadFromContainer(msg.vfsImage)
          : (at, destination) => opfsImageReader!.readAt(at, destination),
        imageLength: installing?.len() ?? opfsImageReader?.length ?? msg.vfsImage.byteLength,
        persistentImageBinding: msg.rootfsPersistentImageBinding,
      }),
      onLazyProgress: (event) => post({ type: "lazy_download", event }),
      foreignPrefixes: rootfsForeignPrefixes,
      nosuid: rootImage.nosuid(),
      lazyFetcher: rootfsLazyFetcher,
      resolvedStore,
      lazyUrlBase: msg.lazyUrlBase,
      lazyUrlMap: msg.lazyUrlMap,
      lazyAssetDirectory: msg.lazyAssetDirectory,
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
  await kernelWorker.init(msg.kernelWasmBytes, msg.experimentalResizablePersistenceName !== undefined);
  openProcessMemories(msg.config, msg.config.forkCopy);
  // The embedder provisions one machine budget; the kernel creates every
  // group and charges it against that total.
  if (msg.config.memoryGroups !== undefined) {
    const { totalBytes, maximumGroups } = msg.config.memoryGroups;
    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
    // Group participants retire independently while peers keep allocating.
    // On JSC a backing's whole extent must exist before any instance binds,
    // so later allocation never grows shared storage during another VM's
    // teardown. This adapter reports that as a platform fact, and the
    // kernel provisions each backing's extent when it constructs it. The
    // ceiling stays unchanged; allocated payload pages remain budgeted.
    const platformFlags = isJavaScriptCoreUserAgent(navigator.userAgent)
      ? MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION : 0;
    const configured = await retryKernelEntryResult(() =>
      kernelWorker.configureMemoryGroupMachine(totalBytes, maximumGroups, platformFlags));
    if (configured < 0) throw new Error(`Invalid memory-group machine budget: errno ${-configured}`);
    groupedSession = new GroupedSessionRuntime(
      kernelWorker, workerAdapter, false,
      (pid, status, generation) => { post({ type: 'exit', pid, status, generation }); ownedJobs.detached(pid); },
      (pid, error) => post({ type: 'host_diagnostic', pid, source: 'grouped runtime', message: error.message }));
  }
  if (msg.experimentalResizablePersistenceName === undefined) finalizeRootfsTransport?.();

  // Install the TLS-MITM CA certificate so guest OpenSSL trusts it. This runs
  // after `init` because the kernel owns `/`, and before any guest process is
  // launched, which is what the trust requires. Only an image that carries
  // the certificate directory gets the bundle: that directory is what a
  // package with a TLS client installs, and an image without one has nothing
  // to trust it, so the host adds no file or directory of its own to it.
  //
  // A failure is reported, not swallowed: every outbound HTTPS connection this
  // session is terminated by the MITM, so a guest that does not trust the CA
  // would otherwise fail later with a confusing certificate error.
  const installBrowserCa = () => {
    if (!rootImage.has() || v3Identity !== undefined) return;
    try {
      if (msg.experimentalResizablePersistenceName !== undefined) {
        kernelWorker.rootfsUnlinkFile(BROWSER_MITM_CA_BUNDLE_PATH);
      }
      kernelWorker.rootfsWriteFile(
        BROWSER_MITM_CA_BUNDLE_PATH,
        new TextEncoder().encode(caCertPem),
        0o644,
      );
    } catch (error) {
      if (error instanceof KernelScratchError && (error.errno === ERRNO.ENOENT || error.errno === ERRNO.ENOTDIR)) return;
      console.error(
        `[kernel-worker] Failed to install the MITM CA certificate at ${BROWSER_MITM_CA_BUNDLE_PATH};`
        + " guest TLS clients will reject every HTTPS connection this session:",
        error,
      );
      if (msg.experimentalResizablePersistenceName !== undefined) {
        if (!(error instanceof KernelScratchError)
          || (error.errno !== ERRNO.ENOMEM && error.errno !== ERRNO.ENOSPC)) throw error;
        try { kernelWorker.syncRootfsPersistence(); }
        catch { throw error; }
        post({ type: "host_diagnostic", pid: 0, source: "Browser TLS",
          message: `TLS bundle unavailable after a clean persistence sync; guest HTTPS may fail: ${formatError(error)}` });
      }
    }
  };
  if (msg.experimentalResizablePersistenceName === undefined) installBrowserCa();

  // Forward bounded pixels, never an entire process address space.
  kernelWorker.framebuffers.onChange((pid, ev) => {
    const processInfo = processes.get(pid);
    if (!processInfo) return;
    if (ev === "bind") {
      if (processInfo.vforkWorkspace && !processInfo.vforkWorkspace.released) {
        const error = new Error(
          `vfork child ${pid} attempted to bind a borrowed framebuffer before exec`,
        );
        if (vforkLifetimes.isActiveBorrower(processInfo)) {
          vforkLifetimes.requireAddressSpaceContainment(processInfo, error);
          reportHostDiagnostic({
            pid,
            source: "vfork framebuffer ownership",
            message: `[vfork] ${error.message}`,
          });
        }
        return;
      }
      const b = kernelWorker.framebuffers.get(pid);
      if (!b) return;
      const pixels = framebufferMirrors.bind(b, processInfo.generation);
      processInfo.framebufferExposed = true;
      post({
        type: "fb_bind",
        pid,
        generation: processInfo.generation,
        addr: b.addr,
        len: b.len,
        w: b.w,
        h: b.h,
        stride: b.stride,
        fmt: "BGRA32",
        pixels,
      });
    } else {
      framebufferMirrors.unbind(pid, processInfo.generation);
      post({
        type: "fb_unbind",
        pid,
        generation: processInfo.generation,
      });
    }
  });
  // Write-based fb deltas (fbDOOM-style): forward each pixel chunk
  // to the main thread, which mirrors them into its own registry.
  // The bytes here are non-shared (kernel.ts copies from the kernel
  // memory before invoking fbWrite), so they transfer cleanly.
  kernelWorker.framebuffers.onWrite((pid, offset, bytes) => {
    const processInfo = processes.get(pid);
    if (!processInfo) return;
    const buf = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength,
    );
    post(
      {
        type: "fb_write",
        pid,
        generation: processInfo.generation,
        offset,
        bytes: new Uint8Array(buf),
      },
      [buf],
    );
  });

  // Accept bridge port for HTTP request handling
  if (msg.bridgePort) {
    bridgePort = msg.bridgePort;
    resetBridgePendingRequests();
  }

  const persistenceName = msg.experimentalResizablePersistenceName ?? msg.experimentalFixedPersistenceName;
  if (msg.requireExistingRootfsPersistence && persistenceName === undefined) {
    throw new Error("requireExistingRootfsPersistence requires a journal name");
  }
  if (persistenceName !== undefined) {
    if (msg.experimentalResizablePersistenceName !== undefined
      && msg.experimentalFixedPersistenceName !== undefined) {
      throw new Error("fixed and resizable persistence modes are mutually exclusive");
    }
    if (!rootImage.has()) throw new Error("rootfs persistence requires a rootfs image");
    const resizable = msg.experimentalResizablePersistenceName !== undefined;
    overlayGenerationMetadata = new OverlayGenerationMetadata(kernelWorker.rootfsTransportMetadataBudget());
    const files = {
      metadata: overlayGenerationMetadata,
      activationCodec: kernelWorker.overlayActivationCodec(),
      sealCodec: kernelWorker.overlaySealCodec(),
      listSlots: () => OpfsOverlayStorageFile.listSlots(persistenceName),
      open: async (slot, file, create) => {
        if (installing !== null && slot === "g0" && file === "volume") {
          const volume = installing;
          installing = null;
          return volume;
        }
        return OpfsOverlayStorageFile.openFile(persistenceName, slot, file, create, storageCloseLedger);
      },
      remove: (slot, file) => OpfsOverlayStorageFile.removeFile(persistenceName, slot, file),
    } satisfies import("./vfs/overlay-generation-selection").OverlayGenerationFiles;
    const boot = await kernelWorker.bootComputerPersistence(
      files, resizable, msg.requireExistingRootfsPersistence,
      (message, source) => post({
        type: "host_diagnostic", pid: 0, source: source ?? "Persistent rootfs", message,
      }),
      msg.kifsUpgradeProfile, () => finalizeRootfsTransport?.(), msg.journalEnabled, msg.savedDisk,
    );
    if ("volume" in boot) {
      persistentOverlay = boot.volume;
      persistentOverlayIndex = boot.redo ?? null;
      finalizeRootfsTransport?.(true);
      // The disk has everything now, so the image's owner may remove it.
      opfsImageReader?.close();
      opfsImageReader = null;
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
        post({ type: "host_diagnostic", pid: 0, source: "Persistent rootfs", message: `live compaction failed: ${formatError(error)}` });
      });
    }
  }

  if (msg.experimentalResizablePersistenceName !== undefined) installBrowserCa();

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

  const pcmTransport = kernelWorker.claimPcmTransport(true);
  pcmMirror = new BrowserPcmMirror(pcmTransport);
  pcmAudioActivity = new AudioActivityLatch(pcmControlWords(pcmTransport), () => {
    post({ type: "audio_activity" });
  });
  pcmAudioActivity.start();
  const connection = new MessageChannel();
  pcmConnection = connection.port1;
  pcmConnection.onmessage = event => {
    if (event.data?.type === "attach") pcmConnection?.postMessage(pcmMirror?.transport);
  };
  post({
    type: "ready", pcmPort: connection.port2, rootfsFormatVersion: kernelWorker.getRootfsFormatVersion(),
    rootfsJournalEnabled: kernelWorker.getRootfsJournalEnabled(),
  }, [connection.port2]);
}

// ── Spawn ──

// ── Process lifecycle callbacks ──

// ── Terminate ──

// Read a file out of the kernel-owned VFS and return its bytes (or null if it
// does not exist / is not readable). Used by demos that collect artifacts a
// process wrote (e.g. sqlite-test's result DB/logs) without sharing the live
// VFS SharedArrayBuffer with the main thread.
async function handleReadVfsFile(
  msg: Extract<MainToKernelMessage, { type: "read_vfs_file" }>,
) {
  if (!rootImage.has()) { respond(msg.requestId, null); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    // A read can materialize a lazy file and is therefore serialized with
    // snapshots even though an already-materialized read is non-mutating.
    releaseMutation = rootfsSnapshotGate.beginMutation(
      "read or materialize a rootfs file",
    );
    // The kernel owns `/` and the scratch mounts, including guest writes; a
    // missing path or a non-regular file answers null, as before. The bytes
    // come back in a fresh, non-shared buffer, so they structured-clone.
    const data = await readNamespaceFileWithRetry(kernelWorker, msg.path);
    if (data === null) {
      respond(msg.requestId, null);
      return;
    }
    respond(
      msg.requestId,
      msg.includeMode
        ? {
          data,
          mode: kernelWorker.rootfsStat(msg.path).mode & FILE_MODES.S_MODE_BITS,
        }
        : data,
    );
  } catch (error) {
    if (isRootfsMissingFileError(error)) respond(msg.requestId, null);
    else respondError(msg.requestId, formatError(error));
  } finally {
    releaseMutation?.();
  }
}

async function handleReadVfsFileRange(
  msg: Extract<MainToKernelMessage, { type: "read_vfs_file_range" }>,
) {
  if (!rootImage.has()) { respond(msg.requestId, null); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation("read or materialize a rootfs file range");
    const data = await readNamespaceFileRangeWithRetry(kernelWorker, msg.path, msg.offset, msg.length);
    if (data === null) respond(msg.requestId, null);
    else respondTransferredBytes(msg.requestId, data);
  } catch (error) {
    if (isRootfsMissingFileError(error)) respond(msg.requestId, null);
    else respondError(msg.requestId, formatError(error));
  } finally {
    releaseMutation?.();
  }
}

// Directory listing and stat are answered here for the same reason file reads
// are: the worker owns the VFS, so the main thread asks instead of reaching in.
async function handleReadVfsDir(
  msg: Extract<MainToKernelMessage, { type: "read_vfs_dir" }>,
) {
  const vfs = io;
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
    else respondError(msg.requestId, formatError(error));
  } finally {
    releaseMutation?.();
  }
}

async function handleStatVfsPath(
  msg: Extract<MainToKernelMessage, { type: "stat_vfs_path" }>,
) {
  const vfs = io;
  if (!vfs) { respond(msg.requestId, null); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation(
      "stat or materialize a rootfs path",
    );
    respond(msg.requestId, await retryKernelEntryResult(() => kernelWorker.rootfsStat(msg.path)));
  } catch (error) {
    if (isMissingPathError(error)) respond(msg.requestId, null);
    else respondError(msg.requestId, formatError(error));
  } finally {
    releaseMutation?.();
  }
}

// Mutate the mounted filesystem from inside its owning worker. This keeps the
// VFS SAB off the persistent browser main thread while allowing harnesses to
// stage transient files between process spawns.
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

async function handleWriteVfsFile(msg: Extract<MainToKernelMessage, { type: "write_vfs_file" }>): Promise<void> {
  if (!rootImage.has()) { respondError(msg.requestId, "VFS is not initialized"); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation("write a rootfs file");
    // Written through the kernel so live guests see it. The kernel creates or
    // replaces the file and applies the requested mode either way.
    await kernelWorker.rootfsWriteFileWaitingForCompaction(
      msg.path,
      msg.data,
      msg.mode & FILE_MODES.S_MODE_BITS,
    );
    kernelWorker.syncRootfsPersistence();
    respond(msg.requestId, true);
  } catch (err) {
    respondError(msg.requestId, formatError(err));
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
  } catch (err) {
    respondError(msg.requestId, formatError(err));
  } finally {
    releaseMutation?.();
  }
}

function handleUnlinkVfsFile(msg: Extract<MainToKernelMessage, { type: "unlink_vfs_file" }>) {
  if (!rootImage.has()) { respondError(msg.requestId, "VFS is not initialized"); return; }
  let releaseMutation: (() => void) | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation("unlink a rootfs file");
    // The kernel answers false for a path that is not there, as before.
    respond(msg.requestId, kernelWorker.rootfsUnlinkFile(msg.path));
  } catch (err) {
    respondError(msg.requestId, formatError(err));
  } finally {
    releaseMutation?.();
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
    respondError(msg.requestId, "VFS is not initialized");
    return;
  }
  if (!initReady) {
    respondError(msg.requestId, "rootfs export requires an initialized kernel");
    return;
  }
  try {
    const image = await rootfsSnapshotGate.runSnapshot(async () => {
      if (
        !runtime.idle
      ) {
        throw new Error(
          "rootfs export requires a quiescent kernel with no live or tearing-down processes",
        );
      }
      return kernelWorker.exportRootfsImageBytes(() => openOpfsDeferredByteStorage());
    });
    respondTransferredBytes(msg.requestId, image);
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

async function handleExportRootfsImageToFile(
  msg: Extract<MainToKernelMessage, { type: "export_rootfs_image_to_file" }>,
) {
  if (!kernelWorker?.hasRootfs()) {
    respondError(msg.requestId, "VFS is not initialized");
    return;
  }
  if (!initReady) {
    respondError(msg.requestId, "rootfs export requires an initialized kernel");
    return;
  }
  const save = () => storageCloseLedger.run(async () => {
    const handle = await (await openOpfsFileReference(msg.file)).createSyncAccessHandle();
    const close = storageCloseLedger.retain(() => { handle.close(); });
    let completed = false;
    let started = false;
    try {
      if (handle.getSize() !== 0) {
        throw new Error("rootfs export requires an empty OPFS staging file");
      }
      started = true;
      const storage: StagedRootfsImageStorage = {
        writeAllAt(offset, bytes) {
          let written = 0;
          while (written < bytes.byteLength) {
            const count = handle.write(bytes.subarray(written), { at: offset + written });
            if (count <= 0 || count > bytes.byteLength - written) {
              throw new Error("rootfs export OPFS write made no progress");
            }
            written += count;
          }
        },
        readExactAt(offset, bytes) {
          let read = 0;
          while (read < bytes.byteLength) {
            const count = handle.read(bytes.subarray(read), { at: offset + read });
            if (count <= 0 || count > bytes.byteLength - read) {
              throw new Error("rootfs export OPFS read made no progress");
            }
            read += count;
          }
        },
        setSize: (length) => handle.truncate(length),
        flush: () => handle.flush(),
        getSize: () => handle.getSize(),
      };
      const progress = msg.reportProgress
        ? (progress: StagedRootfsImageProgress) => post({ type: "rootfs_image_export_progress", requestId: msg.requestId, progress })
        : undefined;
      const result = msg.portable
        ? { length: await rootfsSnapshotGate.runSnapshot(() =>
            retryKernelEntryResult(() => kernelWorker.stageBootableRootfsImage(storage, progress))) }
        : kernelWorker.writeRootfsImageTo(storage, progress);
      completed = true;
      return result;
    } finally {
      if (started && !completed) {
        try {
          handle.truncate(0);
          handle.flush();
        } catch {}
      }
      close();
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
    respondError(msg.requestId, formatError(error));
  }
}

// ── Pipe operations ──

function handlePipeRead(msg: Extract<MainToKernelMessage, { type: "pipe_read" }>) {
  try {
    respond(
      msg.requestId,
      kernelWorker.readPipeAvailable(msg.pid, msg.pipeIdx),
    );
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

function handlePipeWrite(msg: Extract<MainToKernelMessage, { type: "pipe_write" }>) {
  try {
    const written = kernelWorker.writePipeData(
      msg.pid,
      msg.pipeIdx,
      msg.data,
    );
    // Wake readers and pollers only after the gated write has completed.
    kernelWorker.notifyPipeReadable(msg.pipeIdx);
    respond(msg.requestId, written);
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

function handlePipeCloseRead(
  msg: Extract<MainToKernelMessage, { type: "pipe_close_read" }>,
) {
  kernelWorker.closePipeRead(msg.pid, msg.pipeIdx);
}

function handlePipeCloseWrite(
  msg: Extract<MainToKernelMessage, { type: "pipe_close_write" }>,
) {
  kernelWorker.closePipeWrite(msg.pid, msg.pipeIdx);
}

function handlePipeIsWriteOpen(msg: Extract<MainToKernelMessage, { type: "pipe_is_write_open" }>) {
  try {
    respond(
      msg.requestId,
      kernelWorker.isPipeWriteOpen(msg.pid, msg.pipeIdx),
    );
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

function handleInjectConnection(
  msg: Extract<MainToKernelMessage, { type: "inject_connection" }>,
) {
  try {
    const pipeIdx = kernelWorker.injectConnection(
      msg.pid,
      msg.fd,
      msg.peerAddr,
      msg.peerPort,
    );
    respond(msg.requestId, pipeIdx);
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

function handleWakeBlockedReaders(
  msg: Extract<MainToKernelMessage, { type: "wake_blocked_readers" }>,
) {
  kernelWorker.wakeBlockedReaders(msg.pipeIdx);
}

function handleWakeBlockedWriters(
  msg: Extract<MainToKernelMessage, { type: "wake_blocked_writers" }>,
) {
  kernelWorker.wakeBlockedWriters(msg.pipeIdx);
}

function handleIsStdinConsumed(msg: Extract<MainToKernelMessage, { type: "is_stdin_consumed" }>) {
  respond(msg.requestId, kernelWorker.isStdinConsumed(msg.pid));
}

function handleSignalProcess(
  msg: Extract<MainToKernelMessage, { type: "signal_process" }>,
) {
  try {
    respond(
      msg.requestId,
      kernelWorker.signalProcess(msg.pid, msg.signum),
    );
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

function handlePickListenerTarget(
  msg: Extract<MainToKernelMessage, { type: "pick_listener_target" }>,
) {
  try {
    respond(msg.requestId, kernelWorker.pickListenerTarget(msg.port));
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

async function performDestroy() {
  kernelWorker?.stopRootfsWriteback();
  // Stop admitting frames immediately, but drain process owners in parallel.
  // Observe rejection now and report it only after all other cleanup runs.
  // An early image failure can leave storage open before the kernel exists.
  await groupedSession?.destroy();
  groupedSession = undefined;
  await liveOverlayCompactor?.stop();
  liveOverlayCompactor = null;
  await storageCloseLedger.beginRetirement();
  // Destroy can run before init constructs the adapter. Spares hold no
  // process state; wait until each has ended so none outlives destroy.
  await workerAdapter?.dispose();
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK] The kernel wakes
  // every blocked Worker and lets it leave before it ends any by force:
  // where the defect is present (Bun; older WebKit and Safari builds, see the
  // registry entry), `Worker.terminate()` frees neither the thread nor the
  // memory of one parked in Atomics.wait. See
  // docs/jsc-terminate-atomics-wait-workaround.md.
  // The enclosing creator gate is closed and drained, so no later launch can
  // invalidate this.
  let gracefulDetachComplete = await runtime.shutdown();
  kernelWorker?.wasmModules.clear();
  kernelWorker?.sharedLibraries.clear();
  if (kernelWorker !== undefined && !(await kernelWorker.waitForPcmDrain(PCM_DESTROY_DRAIN_TIMEOUT_MS))) {
    post({
      type: "host_diagnostic",
      pid: 0,
      source: "browser PCM output",
      message:
        "Audio clock did not consume the queued close tail before machine teardown; the remaining tail was discarded.",
    });
  }
  let persistenceSyncFailure: string | undefined;
  if (persistentOverlay !== null) {
    try {
      kernelWorker.syncRootfsPersistence();
    } catch (error) {
      persistenceSyncFailure = `rootfs persistence shutdown sync failed: ${formatError(error)}`;
      console.error(persistenceSyncFailure);
    }
  }
  try {
    await kernelWorker?.shutdownKgpu();
  } catch (error) {
    console.error(`kgpu GPU worker shutdown failed: ${formatError(error)}`);
  }
  let storageCleanupFailure: { error: unknown } | null = null;
  try {
    closeKernelRealmStorage([
      () => framebufferMirrors.clear(),
      () => { connectedNamesFile?.close(); connectedNamesFile = undefined; remoteSegmentRuntime.close(); },
      () => { pcmMirror?.close(); pcmMirror = null; },
      () => { pcmAudioActivity?.stop(); pcmAudioActivity = null; },
      () => { pcmConnection?.close(); pcmConnection = null; },
      () => kernelWorker?.disposeRootfsDeferredTransport(),
      () => { overlayGenerationMetadata?.dispose(); overlayGenerationMetadata = null; },
      () => kernelWorker?.shutdownPcmTransport(),
      () => { persistentOverlay?.close(); persistentOverlay = null; },
      () => { persistentOverlayIndex?.close(); persistentOverlayIndex = null; },
      () => { opfsImageReader?.close(); opfsImageReader = null; },
      () => storageCloseLedger.closeAll(),
    ]);
  } catch (error) {
    storageCleanupFailure = { error };
  }
  try {
    await resolvedStore?.close();
    resolvedStore = undefined;
  } catch (error) {
    storageCleanupFailure = { error: storageCleanupFailure === null ? error
      : new AggregateError([storageCleanupFailure.error, error],
        `kernel storage cleanup failed: ${formatErrorSummary(storageCleanupFailure.error)}; ${formatErrorSummary(error)}`) };
  }
  if (storageCleanupFailure !== null) throw storageCleanupFailure.error;
  initReady = false;
  if (gracefulDetachComplete) {
    try {
      programs.closeMemories();
    } catch (error) {
      gracefulDetachComplete = false;
      console.warn(
        "[browser-kernel-worker] process memories retained an unsafe " +
        `lease during destroy: ${formatError(error)}`,
      );
    }
  }
  if (!gracefulDetachComplete) {
    console.warn(
      "[browser-kernel-worker] destroy retained exact process-generation " +
      "ownership; terminating this kernel Worker realm is the final release " +
      "fallback",
    );
  }
  return kernelRealmDestroyResult(gracefulDetachComplete, persistenceSyncFailure);
}

async function handleDestroy(
  msg: Extract<MainToKernelMessage, { type: "destroy" }>,
) {
  try {
    initReady = false;
    connectedNamesFile?.close(); connectedNamesFile = undefined;
    // WHY: browser message and syscall callbacks overlap whenever an async
    // handler yields. The shared gate closes admission synchronously, drains
    // every creator already in flight, and runs this terminal sweep only once.
    // Browser main still terminates this whole worker realm on timeout.
    const groupedShutdown = groupedSession?.requestShutdown();
    void groupedShutdown?.catch(() => {});
    const destroy = processMemoryCreators.closeAndRunAfterDrain(async () => {
      await groupedShutdown;
      return performDestroy();
    });
    // Carry the gate's terminal refusal through pending allocation rollback;
    // genuine construction or worker-retirement failures keep their diagnostics.
    processMemoryFactory?.dispose(
      processMemoryCreators.closedAdmissionCancellation("process memory construction"),
    );
    kernelWorker?.disposeRootfsDeferredTransport();
    const result = await destroy;
    respond(msg.requestId, result);
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

// ── PTY ──

function handlePtyWrite(msg: Extract<MainToKernelMessage, { type: "pty_write" }>) {
  const ptyIdx = ptyByPid.get(msg.pid);
  if (ptyIdx === undefined) return;
  kernelWorker.ptyMasterWrite(ptyIdx, msg.data);
}

function handlePtyResize(msg: Extract<MainToKernelMessage, { type: "pty_resize" }>) {
  const ptyIdx = ptyByPid.get(msg.pid);
  if (ptyIdx === undefined) return;
  kernelWorker.ptySetWinsize(ptyIdx, msg.rows, msg.cols);
}

function handleMouseInject(msg: Extract<MainToKernelMessage, { type: "mouse_inject" }>) {
  if ("packets" in msg) kernelWorker.injectMouseEventBatch(msg.packets);
  else kernelWorker.injectMouseEvent(msg.dx, msg.dy, msg.buttons);
}

/**
 * Drain up to `maxBytes` from the kernel's `/dev/dsp` ring and post the
 * bytes back to the main thread. The main thread's AudioContext
 * scheduler decodes them into an `AudioBuffer` using
 * (sampleRate, channels) reported by the same call so a runtime config
 * change (`SNDCTL_DSP_SPEED`) is picked up on the next drain.
 */
function handleAudioDrain(msg: Extract<MainToKernelMessage, { type: "audio_drain" }>) {
  const cap = Math.min(msg.maxBytes, 65536);
  const buf = new Uint8Array(cap);
  const n = kernelWorker.drainAudio(buf);
  const sampleRate = kernelWorker.audioSampleRate();
  const channels = kernelWorker.audioChannels();
  // Slice to the actual drained length and transfer the underlying
  // ArrayBuffer so we don't pay a copy fee for the worker → main hop.
  const out = n > 0 ? buf.slice(0, n) : new Uint8Array(0);
  post(
    {
      type: "response",
      requestId: msg.requestId,
      result: { bytes: out, sampleRate, channels },
    },
    [out.buffer],
  );
}

// ── HTTP request bridge (runs inside kernel worker) ──
//
// Two callers:
//   1. The service-worker MessagePort (bridgePort) — for browser pages whose
//      fetch events are intercepted by a service worker.
//   2. The main thread via the `http_request` message — for direct
//      programmatic access without going through a service worker.
//
// Both end up calling kernelWorker.sendHttpRequest() with the same shape.

async function handleHttpRequest(requestId: number, request: any) {
  if (!kernelWorker.isKernelInitialized() || !bridgePort) return;
  const portRef = bridgePort;
  const activityId = beginBridgeRequest();
  const url = request.url || "?";

  try {
    // Resolve the port to dispatch to. The SW bridge configures one
    // bridgeTargetPort per page; if not set, fall back to the first
    // registered listener (matches earlier behavior).
    let port = bridgeTargetPort;
    if (port == null) {
      port = kernelWorker.firstTcpListenerPort();
    }
    if (port == null) {
      console.warn(`[bridge] no listener target for req#${requestId} ${url}`);
      portRef.postMessage({
        type: "http-error",
        requestId,
        error: "No listener target available",
      });
      return;
    }

    console.debug(`[bridge] req#${requestId} ${request.method} ${url} -> port=${port}`);
    const response = await kernelWorker.sendHttpRequest(
      port,
      {
        method: request.method,
        url,
        headers: request.headers ?? {},
        body: request.body ?? null,
      },
      { debugLabel: `req#${requestId}` },
    );
    portRef.postMessage({
      type: "http-response",
      requestId,
      status: response.status,
      headers: response.headers,
      body: response.body,
    });
  } catch (e) {
    console.warn(`[bridge] req#${requestId} ${url} failed:`, e);
    portRef.postMessage({
      type: "http-error",
      requestId,
      error: e instanceof Error ? e.message : String(e),
    });
  } finally {
    endBridgeRequest(activityId);
  }
}

/**
 * Direct main-thread → in-kernel HTTP request. Mirrors the SW bridge path
 * but doesn't require a transferred MessagePort. Replies via the
 * `response` message (resolves to an HttpResponse, or rejects with an
 * error string).
 */
async function handleHttpRequestMessage(msg: {
  requestId: number;
  port: number;
  request: any;
  timeoutMs?: number;
  maxResponseBytes?: number;
  hostname?: string;
}) {
  if (!kernelWorker.isKernelInitialized()) {
    respondError(msg.requestId, "Kernel not initialized");
    return;
  }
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
    respondError(msg.requestId, e instanceof Error ? e.message : String(e));
  }
}

// ── Filesystem helpers ──

function readFileFromFs(path: string): ArrayBuffer | null {
  // A diagnostic read (a service's log for a failure report): one immediate
  // kernel entry, and any failure, including a busy entry gate, is "no log".
  try {
    const data = kernelWorker.rootfsInspectFile(path);
    if (data.byteLength === 0) return null;
    return data.buffer.slice(
      data.byteOffset,
      data.byteOffset + data.byteLength,
    ) as ArrayBuffer;
  } catch {
    return null;
  }
}

// ── Message dispatch ──

const sw = globalThis as unknown as {
  onmessage: ((e: MessageEvent) => void) | null;
  postMessage(msg: unknown, transfer?: Transferable[]): void;
};

sw.onmessage = (e: MessageEvent) => {
  const msg = e.data as MainToKernelMessage;
  if (handleRemoteNetworkMessage(remoteSegmentRuntime, msg, initReady, respond, respondError, () => connectedNamesFile!.ready())) return;
  switch (msg.type) {
    case "init":
      void processMemoryCreators.run("kernel initialization", () =>
        storageCloseLedger.run(() => handleInit(msg))).catch((err) => {
        if (err instanceof UnconfirmedOverlayActivationError) kernelWorker.failPersistenceWriter(err);
        const error = formatError(err);
        connectedNamesFile?.close(); connectedNamesFile = undefined;
        remoteSegmentRuntime.close();
        initReady = false;
        console.error("[kernel-worker] init failed:", err);
        post({
          type: "init_error",
          error,
          ...(err instanceof NoValidOverlayGenerationError
            ? { recovery: "no-valid-overlay-generation" as const }
            : err instanceof UnfinishedDiskError ? { recovery: "unfinished-disk" as const } : {}),
        });
      });
      break;
    case "read_owned_job":
    case "cancel_owned_job":
      try {
        if (msg.type === "cancel_owned_job") ownedJobs.cancel(msg.jobId);
        respond(msg.requestId, ownedJobs.read(msg.jobId, msg.offset, msg.limit));
      } catch (error) { respondError(msg.requestId, formatError(error)); }
      break;
    case "release_owned_job":
      try {
        ownedJobs.release(msg.jobId);
        respond(msg.requestId, true);
      } catch (error) { respondError(msg.requestId, formatError(error)); }
      break;
    case "spawn": void runtime.spawn(msg, withBrowserMitmCaEnv(msg.env ?? defaultEnv)); break;
    case "terminate_process": void runtime.terminate(msg); break;
    case "read_vfs_file": void handleReadVfsFile(msg); break;
    case "read_vfs_file_range": void handleReadVfsFileRange(msg); break;
    case "read_vfs_dir": void handleReadVfsDir(msg); break;
    case "set_process_limits":
      try {
        if (!initReady || processes.size > 0) throw new Error("Process limits must be set before the first process");
        kernelWorker.setMaximumProcessPages(msg.limits.maxMemoryPages);
        openProcessMemories(msg.limits, processForkCopy);
        respond(msg.requestId, true);
      } catch (error) { respondError(msg.requestId, formatError(error)); }
      break;
    case "stat_vfs_path": void handleStatVfsPath(msg); break;
    case "write_vfs_file": void handleWriteVfsFile(msg); break;
    case "prepare_vfs_directory": handlePrepareVfsDirectory(msg); break;
    case "unlink_vfs_file": handleUnlinkVfsFile(msg); break;
    case "export_rootfs_image": void handleExportRootfsImage(msg); break;
    case "export_rootfs_image_to_file":
      void storageCloseLedger.run(() => handleExportRootfsImageToFile(msg))
        .catch(error => respondError(msg.requestId, formatError(error)));
      break;
    case "clipboard_offer": void handleClipboardOffer(msg); break;
    case "exchange_request": void handleExchangeRequest(msg); break;
    case "exchange_range": handleExchangeRange(msg); break;
    case "clipboard_guest_wait": void handleClipboardGuestWait(msg); break;
    case "append_stdin_data": kernelWorker.appendStdinData(msg.pid, msg.data); break;
    case "set_stdin_data": kernelWorker.setStdinData(msg.pid, msg.data); break;
    case "pty_write": handlePtyWrite(msg); break;
    case "pty_resize": handlePtyResize(msg); break;
    case "inject_connection": handleInjectConnection(msg); break;
    case "pipe_read": handlePipeRead(msg); break;
    case "pipe_write": handlePipeWrite(msg); break;
    case "pipe_close_read": handlePipeCloseRead(msg); break;
    case "pipe_close_write": handlePipeCloseWrite(msg); break;
    case "pipe_is_write_open": handlePipeIsWriteOpen(msg); break;
    case "wake_blocked_readers": handleWakeBlockedReaders(msg); break;
    case "wake_blocked_writers": handleWakeBlockedWriters(msg); break;
    case "is_stdin_consumed": handleIsStdinConsumed(msg); break;
    case "signal_process": handleSignalProcess(msg); break;
    case "pick_listener_target": handlePickListenerTarget(msg); break;
    case "http_request": handleHttpRequestMessage(msg); break;
    case "destroy": void handleDestroy(msg); break;
    case "get_fork_count": {
      // Round-trip access to the kernel's per-process fork counter for
      // tests asserting SYS_SPAWN didn't fall back to fork. Mirrors the
      // Node-side `get_fork_count` request in node-kernel-worker-entry.ts.
      try {
        const count = kernelWorker.getForkCount(msg.pid);
        respond(msg.requestId, count);
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
      }
      break;
    }
    case "get_kernel_memory_pages": {
      try {
        respond(msg.requestId, kernelWorker.getKernelMemoryPages());
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
      }
      break;
    }
    case "get_memory_group_usage": {
      void (groupedSession?.usage() ?? Promise.resolve([])).then(
        usage => respond(msg.requestId, usage),
        error => respondError(msg.requestId, formatError(error)),
      );
      break;
    }
    case "get_storage_metadata_memory_usage": {
      try {
        respond(msg.requestId, kernelWorker.rootfsTransportMetadataBudget().snapshot());
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
      }
      break;
    }
    case "get_wasm_module_cache_stats":
      respond(msg.requestId, { ...kernelWorker.wasmModules.stats(), libraries: kernelWorker.sharedLibraries.stats() });
      break;
    case "get_gpu_status":
      respond(msg.requestId, kernelWorker.kgpuStatus());
      break;
    case "get_direct_syscall_counts":
      respond(msg.requestId, kernelWorker.directSyscallCounts() ?? null);
      break;
    case "restart_gpu":
      void kernelWorker.restartKgpu().then(
        () => respond(msg.requestId, undefined),
        error => respondError(msg.requestId, formatError(error)),
      );
      break;
    case "mouse_inject": handleMouseInject(msg); break;
    case "audio_snapshot":
      try {
        respond(msg.requestId, snapshotPcmTransport(kernelWorker.claimPcmTransport(true)));
      } catch (error) {
        respondError(msg.requestId, formatError(error));
      }
      break;
    case "pcm_output_failed":
      markPcmFatalError(pcmControlWords(kernelWorker.claimPcmTransport(true)));
      break;
    case "audio_drain": handleAudioDrain(msg); break;
    case "enum_procs": {
      // Snapshot the kernel's process table for the Inspector → Procs tab.
      // Mirrors the Node-side handler in node-kernel-worker-entry.ts —
      // dual-host parity is load-bearing here.
      try {
        respond(msg.requestId, kernelWorker.enumProcs());
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
      }
      break;
    }
    case "read_proc_maps": {
      try {
        respond(msg.requestId, kernelWorker.readProcMaps(msg.pid));
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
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
        respond(msg.requestId, kernelWorker.drainSyscallTrace());
      } catch (err) {
        respondError(msg.requestId, (err as Error)?.message ?? String(err));
      }
      break;
    }
    case "kms_attach_stats":
      kernelWorker.attachKmsStats(msg.crtcId, msg.stats);
      break;
    case "fb_release_generation_ack":
      acknowledgeMainFramebufferRelease(msg.requestId);
      break;
    case "kms_set_display_size":
      kernelWorker.setKmsDisplaySize(msg.crtcId, msg.width, msg.height, msg.physicalMm, msg.grid).then(
        result => respond(msg.requestId, result),
        error => respondError(msg.requestId, formatError(error)),
      );
      break;
    case "input_event_inject":
      kernelWorker.injectInputEvent(msg.device, msg.ev_type, msg.code, msg.value);
      break;
    case "input_event_batch_inject":
      kernelWorker.injectInputEventBatch(msg.records);
      break;
    case "set_input_canvas_dims":
      kernelWorker.setInputCanvasDims(msg.width, msg.height);
      break;
    default: {
      // Every typed MainToKernelMessage must have a case above. Browser
      // tooling also sends a few deliberately out-of-band control messages,
      // which remain handled below after the compile-time exhaustiveness
      // check.
      const exhaustive: never = msg;
      void exhaustive;
      // Handle non-protocol messages (e.g., bridge port transfer)
      const raw = e.data as any;
      if (raw?.type === "sysprof_start") {
        (globalThis as { __sysprof?: boolean }).__sysprof = true;
        (globalThis as { __sysprofTable?: Map<string, unknown> }).__sysprofTable = new Map();
        (globalThis as { __sysprofStartedAt?: number }).__sysprofStartedAt = performance.now();
        post({ type: "stdout", pid: 0, data: new TextEncoder().encode("[sysprof] started\n") });
      } else if (raw?.type === "pid_map_dump") {
        const out = ["[pid-map] (pid → exec'd path)\n"];
        for (const [pid, { argv }] of processes) out.push(`  pid=${pid} ${processMetadataText(argv[0] ?? "")}\n`);
        post({ type: "stdout", pid: 0, data: new TextEncoder().encode(out.join("")) });
      } else if (raw?.type === "sysprof_dump") {
        const table = (globalThis as { __sysprofTable?: Map<string, { count: number; totalMs: number; maxMs: number }> }).__sysprofTable;
        const gapTable = (globalThis as { __sysprofGap?: Map<number, { count: number; gapTotalMs: number; gapMaxMs: number }> }).__sysprofGap;
        const startedAt = (globalThis as { __sysprofStartedAt?: number }).__sysprofStartedAt ?? 0;
        const elapsed = performance.now() - startedAt;
        const rows = table ? [...table.entries()].map(([k, v]) => ({ key: k, ...v })) : [];
        rows.sort((a, b) => b.totalMs - a.totalMs);
        let out = `[sysprof] ${elapsed.toFixed(0)}ms total, top syscalls by kernel-side time:\n`;
        for (const r of rows.slice(0, 20)) {
          const [pid, nr] = r.key.split(":");
          out += `  pid=${pid} nr=${nr} count=${r.count} total=${r.totalMs.toFixed(0)}ms max=${r.maxMs.toFixed(1)}ms avg=${(r.totalMs / r.count).toFixed(2)}ms\n`;
        }
        // Wall-clock gaps tell us which pid's *user wasm code* is the
        // actual bottleneck — kernel handling itself has been ~negligible.
        if (gapTable) {
          const gapRows = [...gapTable.entries()].map(([pid, v]) => ({ pid, ...v }));
          gapRows.sort((a, b) => b.gapTotalMs - a.gapTotalMs);
          out += `[sysprof] gap-between-syscalls per pid (= time spent in user wasm):\n`;
          for (const r of gapRows.slice(0, 15)) {
            out += `  pid=${r.pid} gaps=${r.count} total=${r.gapTotalMs.toFixed(0)}ms max=${r.gapMaxMs.toFixed(1)}ms avg=${(r.gapTotalMs / r.count).toFixed(2)}ms\n`;
          }
        }
        post({ type: "stdout", pid: 0, data: new TextEncoder().encode(out) });
        (globalThis as { __sysprof?: boolean }).__sysprof = false;
      } else if (raw?.type === "set_bridge_port" && raw.bridgePort) {
        bridgePort = raw.bridgePort;
        resetBridgePendingRequests();
        if (typeof raw.httpPort === "number") {
          bridgeTargetPort = raw.httpPort;
        }
        // Wire up connection pump
        if (bridgePort) {
          bridgePort.onmessage = (event: MessageEvent) => {
            const m = event.data;
            if (m?.type === "http-request") {
              handleHttpRequest(m.requestId, m);
            }
          };
        }
      } else {
        reportHostDiagnostic({
          pid: 0,
          source: "worker protocol",
          message: `[kernel-worker] unknown main-thread message type: ${String(raw?.type)}`,
        }, "warn");
      }
    }
  }
};
