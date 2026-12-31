import { PcmTransportMode } from "./audio/pcm-transport";
import { processMetadataText } from "./process-metadata-entry";
import { type StagedRootfsImageStorage, type StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
import { BrowserPcmMirror } from "./audio/browser-pcm-mirror";
import { BrowserFramebufferMirrors } from "./framebuffer/browser-mirror";
import { markPcmFatalError, pcmControlWords, snapshotPcmTransport } from "./audio/pcm-transport";
import type { ServiceNetwork } from "./networking/service-network";
import { isAbsent, MACHINE_REQUEST, MachineRequestError } from "./machine-request";
import { machineRequests, type ServedRequest } from "./machine-requests";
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

import type { CentralizedKernelWorker } from "./kernel-worker";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import type { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import { browserKgpuConfig } from "./kgpu-browser";
import { createBrowserForkResumeServiceWorker } from "./fork-resume-service-browser";
import { createBrowserRetirementChecksWorker } from "./retirement-checks-browser";
import { createClosedLazyAssetFetcher } from "./vfs/closed-lazy-assets";
import { createBrowserLazyFetcher } from "./vfs/browser-lazy-fetcher";
import type { PlatformIO } from "./types";
import { imageReadFromContainer } from "./vfs/deferred-fetch";
import { OpfsImageReader } from "./vfs/opfs-image-reader";
import { openOpfsFileReference } from "./vfs/opfs-file-reference";
import type { ResolvedStore } from "./vfs/resolved-store";
import { openOpfsDeferredByteStorage } from "./vfs/opfs-deferred-byte-storage";
import { BrowserTimeProvider } from "./vfs/time";
import { opfsDiskDirectory, OpfsOverlayStorageFile, overlayStorageReader } from "./vfs/overlay-storage";
import { NoValidOverlayGenerationError, OlderComputerError, UnconfirmedDiskError, UnfinishedDiskError } from "./vfs/saved-computer";
import { WebGateway } from "./networking/web-gateway";
import { BROWSER_MITM_CA_BUNDLE_PATH, withBrowserMitmCaEnv } from "./networking/browser-mitm-ca-env";
import { ERRNO } from "./generated/abi";
import {
  createProcessMemoryRetirementPressureHook,
  type ForkAddressSpaceCopy,
} from "./process-memory";
import type { ProcessMemories } from "./process-memories";
import type {
  MainToKernelMessage,
  KernelToMainMessage,
  InitMessage,
  ProcessLimits,
} from "./browser-kernel-protocol";
import { closeKernelRealmStorage, kernelRealmDestroyResult } from "./kernel-realm-destroy";
import { StorageCloseLedger } from "./storage-close-ledger";
import type { LaunchedImage } from "./program-launcher";
import { ProgramRuntime } from "./program-runtime";
import { startComputer } from "./start-computer";

// State
let kernelWorker: CentralizedKernelWorker;
let hasMemoryGroups = false;
let opfsImageReader: OpfsImageReader | null = null;
const storageCloseLedger = new StorageCloseLedger();
let resolvedStore: ResolvedStore | undefined;
let workerAdapter: SupervisedWorkerAdapter;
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
const FRAMEBUFFER_RELEASE_ACK_WAIT_MS = 2000;
const PCM_DESTROY_DRAIN_TIMEOUT_MS = 2000;

const framebufferMirrors = new BrowserFramebufferMirrors((pid, generation) => {
  const current = processes.get(pid);
  return current?.generation === generation ? current.memory : undefined;
});

let pcmMirror: BrowserPcmMirror | null = null;
let pcmConnection: MessagePort | null = null;

function formatProcessFailureContext(pid: number): string {
  const info = processes.get(pid);
  const syscalls = kernelWorker.dumpLastSyscalls(pid) || "<none>";
  return [
    `argv=${JSON.stringify(info?.argv.map(processMetadataText) ?? [])}`,
    `last syscalls:\n${syscalls}`,
  ].join("\n");
}

/** The programs of this machine; see program-runtime.ts. */
const runtime = new ProgramRuntime<ProcessInfo>({
  kernel: () => kernelWorker,
  memories: () => processMemories,
  hasMemoryGroups: () => hasMemoryGroups,
  createWorker: (init) => workerAdapter.createWorker(init),
  post: (message) => post(message),
  publishExit: (pid, image, status) => post({
    type: "exit", pid, generation: image?.generation ?? allocateProcessGeneration(), status,
  }),
  imageFields: () => ({ generation: allocateProcessGeneration(), framebufferExposed: false }),
  terminationProvesQuiescence: false,
  releaseViews: releaseMainFramebufferGeneration,
  failureContext: formatProcessFailureContext,
  tracing: () => vforkMechanismTraceEnabled,
  wantsTestFault: (variable) => defaultEnv.includes(`${variable}=once`),
  fatal: (error) => terminatePoisonedKernelWorker(error),
});
const {
  images: processes, programs, creators: processMemoryCreators,
  snapshotGate: rootfsSnapshotGate, jobs: ownedJobs,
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
  closeNetwork();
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

/** How much all processes may use together, once a page knows it. */
function openProcessMemories(limits: ProcessLimits): void {
  processMemories = programs.openMemories({
    createMemoryAsync: processMemoryFactory && ((request) => processMemoryFactory!.allocate(request)),
    maxTotalBytes: limits.maxProcessMemoryBytes,
    pressCollector: processMemoryRetirementPressureHook,
    forkCopy: processForkCopy,
  });
}

let services: ServiceNetwork | undefined;

function closeNetwork(): void {
  kernelWorker?.sessionLinks.dispose();
  services?.dispose();
}

/**
 * Install the TLS-MITM CA certificate so guest OpenSSL trusts it. This runs
 * after `init` because the kernel owns `/`, and before any guest process is
 * launched, which is what the trust requires. Only an image that carries
 * the certificate directory gets the bundle: that directory is what a
 * package with a TLS client installs, and an image without one has nothing
 * to trust it, so the host adds no file or directory of its own to it.
 *
 * A failure is reported, not swallowed: every outbound HTTPS connection this
 * session is terminated by the MITM, so a guest that does not trust the CA
 * would otherwise fail later with a confusing certificate error.
 */
async function installBrowserCa(kernel: CentralizedKernelWorker, caCertPem: string, saved: boolean): Promise<void> {
  if (!kernel.servesRoot) return;
  try {
    if (saved) {
      await kernel.askMachine(MACHINE_REQUEST.removeFile, BROWSER_MITM_CA_BUNDLE_PATH)
        .catch((error: unknown) => { if (!isAbsent(error)) throw error; });
    }
    const bundle = new TextEncoder().encode(caCertPem);
    await kernel.askMachine(
      MACHINE_REQUEST.writeFile, BROWSER_MITM_CA_BUNDLE_PATH, [0o644, bundle.byteLength], bundle);
  } catch (error) {
    if (isAbsent(error)) return;
    console.error(
      `[kernel-worker] Failed to install the MITM CA certificate at ${BROWSER_MITM_CA_BUNDLE_PATH};`
      + " guest TLS clients will reject every HTTPS connection this session:",
      error,
    );
    if (saved) {
      if (!(error instanceof MachineRequestError)
        || (error.errno !== ERRNO.ENOMEM && error.errno !== ERRNO.ENOSPC)) throw error;
      try { kernel.syncRootfsPersistence(); }
      catch { throw error; }
      post({ type: "host_diagnostic", pid: 0, source: "Browser TLS",
        message: `TLS bundle unavailable after a clean persistence sync; guest HTTPS may fail: ${formatError(error)}` });
    }
  }
}

/** Show the page what programs draw into `/dev/fb0`. */
function forwardFramebuffers(kernel: CentralizedKernelWorker): void {
  // Forward bounded pixels, never an entire process address space.
  kernel.framebuffers.onChange((pid, ev) => {
    const processInfo = processes.get(pid);
    if (!processInfo) return;
    if (ev === "bind") {
      const b = kernel.framebuffers.get(pid);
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
  kernel.framebuffers.onWrite((pid, offset, bytes) => {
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
}

/** The page plays the computer's sound, through a port that it gets from here. */
function connectSound(): MessagePort {
  const pcmTransport = kernelWorker.pcmTransport();
  pcmMirror = new BrowserPcmMirror(pcmTransport);
  // The page is told once that this machine makes sound. A program that speaks
  // one sentence into a sink the user never enabled keeps the hint up after it
  // exits, which is when losing it would cost the user most.
  let heard = false;
  kernelWorker.onAudioState(() => {
    if (!heard) post({ type: "audio_activity" });
    heard = true;
    pcmMirror?.relay();
  });
  const connection = new MessageChannel();
  pcmConnection = connection.port1;
  pcmConnection.onmessage = event => {
    if (event.data?.type === "attach") pcmConnection?.postMessage(pcmMirror?.transport);
  };
  return connection.port2;
}

async function handleInit(msg: InitMessage) {
  const { config, lazyFiles, platform, savedComputer, supervisorPort } = msg;
  const { corsProxy, image } = platform;
  initReady = false;
  if (image === null && savedComputer?.disk === undefined) throw new Error("A computer needs an image or a saved disk");
  if (image !== null && savedComputer?.disk !== undefined) throw new Error("A saved disk needs no image beside it");
  if (image !== null && "file" in image) {
    opfsImageReader = await OpfsImageReader.open(await openOpfsFileReference(image.file), storageCloseLedger);
  }
  const web = new WebGateway({
    dnsAliases: platform.dnsAliases,
    corsProxy,
    onCorsProxyDiagnostic: (message) =>
      reportHostDiagnostic({ pid: 0, source: "browser CORS proxy", message }, "warn"),
  });
  defaultEnv = platform.env;
  vforkMechanismTraceEnabled = platform.enableSyscallLog === true;
  processMemoryFactory = runtimeMemoryProfileSignals({
    userAgent: navigator.userAgent,
    maxTouchPoints: navigator.maxTouchPoints,
  }).chargesDeclaredCeilings ? new BrowserProcessMemoryFactory() : undefined;
  processForkCopy = config.forkCopy;
  const io: PlatformIO = new BrowserTimeProvider();
  io.network = web;
  workerEventLoopTurns().noteMessagesFrom(supervisorPort);

  // A new computer's disk is the image it loads from, so both use one handle.
  let installing: import("./vfs/overlay-storage").PersistentOverlayStorage | null = null;
  if (savedComputer?.disk?.installImageSha256 !== undefined) {
    installing = await OpfsOverlayStorageFile.openEntry(savedComputer.name, "g0.volume", false, storageCloseLedger);
    if (installing === null) throw new Error("The downloaded image is missing from the computer's storage");
  }
  if (savedComputer !== undefined) resolvedStore = await openOpfsDeferredByteStorage(savedComputer.name);
  const reader = opfsImageReader;
  let caCertPem = "";

  await startComputer(msg, runtime, {
    supervisor: {
      postMessage: (message, transfer) => supervisorPort.postMessage(message, transfer ?? []),
      onMessage: (handler) => { supervisorPort.onmessage = (event: MessageEvent) => handler(event.data); },
    },
    io,
    config: {
      enableSyscallLog: platform.enableSyscallLog,
      syscallLogPtrWidth: platform.syscallLogPtrWidth,
      // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
      // Group participants retire independently while peers keep allocating.
      // On JSC a backing's whole extent must exist before any instance binds,
      // so later allocation never grows shared storage during another VM's
      // teardown. The ceiling stays unchanged; allocated payload pages remain
      // budgeted.
      memoryGroups: config.memoryGroups && {
        ...config.memoryGroups, provisionAtConstruction: isJavaScriptCoreUserAgent(navigator.userAgent),
      },
      sound: PcmTransportMode.SharedClock,
      // The logical processors the browser may run workers on.
      cpuCount: navigator.hardwareConcurrency || undefined,
      // The kgpu GPU worker: every machine is a kgpu display machine, with a
      // renderer only with an executor URL and OffscreenCanvas
      // (kgpu-browser.ts).
      kgpu: browserKgpuConfig(platform.gpuExecutorUrl, platform.gpuTestHooks, platform.displayPort),
      forkResumeServiceWorker: createBrowserForkResumeServiceWorker,
      // [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Only JavaScriptCore
      // keeps running a terminated Worker's Wasm loop.
      retirementChecksWorker: isJavaScriptCoreUserAgent(navigator.userAgent)
        ? createBrowserRetirementChecksWorker : undefined,
    },
    image: installing !== null ? { read: overlayStorageReader(installing), length: installing.len() }
      : reader !== null ? {
        read: (at, into) => reader.readAt(at, into), length: reader.length,
        integrity: image !== null && "file" in image ? image.integrity : undefined,
      }
      : image !== null && "bytes" in image ? { read: imageReadFromContainer(image.bytes), length: image.bytes.byteLength }
      : null,
    // WHY: guest networking and lazy VFS downloads are separate fetch paths.
    // Lazy VFS must read and verify release-asset bytes, which requires CORS.
    // CORP alone cannot make an opaque response body readable to JavaScript.
    // Without a proxy, an ordinary request serves every same-origin asset.
    fetchLazyFile: lazyFiles.closedAssets !== undefined ? createClosedLazyAssetFetcher(lazyFiles.closedAssets)
      : corsProxy !== undefined ? createBrowserLazyFetcher(corsProxy)
      : (url, init) => init === undefined ? globalThis.fetch(url) : globalThis.fetch(url, init),
    resolvedStore,
    memories: {
      createMemoryAsync: processMemoryFactory && ((request) => processMemoryFactory!.allocate(request)),
      pressCollector: processMemoryRetirementPressureHook,
    },
    made: ({ kernel, workers, services: network }) => {
      kernelWorker = kernel;
      workerAdapter = workers;
      services = network;
      // Give Worker messages a turn before handling the next syscall. An already
      // pending syscall can run in the scheduled relisten task itself.
      kernel.relistenBatchSize = 1;
      kernel.setNetworkListenObserver((pid, port) => { post({ type: "listen_tcp", pid, port }); });
    },
    openedMemories: (memories) => {
      processMemories = memories;
      hasMemoryGroups = config.memoryGroups !== undefined;
    },
    kernelStarted: (kernel) => {
      // Programs' connections to the web end in this Worker, which answers them
      // with fetch(). The service worker sends cross-origin requests through the
      // CORS proxy in development and in production alike.
      caCertPem = web.start(kernel.netGatewayModule());
      forwardFramebuffers(kernel);
      if (platform.bridgePort) {
        bridgePort = platform.bridgePort;
        resetBridgePendingRequests();
      }
    },
    disk: () => {
      const directory = opfsDiskDirectory(savedComputer!.name, storageCloseLedger);
      return {
        ...directory,
        // The image that is loaded is the disk's first volume already.
        open: async (name, create) => {
          if (installing === null || name !== "g0.volume") return directory.open(name, create);
          const volume = installing;
          installing = null;
          return volume;
        },
      };
    },
    filesReady: async (kernel) => {
      if (savedComputer !== undefined) {
        // The disk has everything now, so the image's owner may remove it.
        opfsImageReader?.close();
        opfsImageReader = null;
      }
      await installBrowserCa(kernel, caCertPem, savedComputer !== undefined);
    },
    fatal: terminatePoisonedKernelWorker,
    post,
  });
  initReady = true;
  const pcmPort = connectSound();
  post({
    type: "ready", pcmPort, rootfsFormatVersion: kernelWorker.getRootfsFormatVersion(),
    rootfsJournalEnabled: kernelWorker.getRootfsJournalEnabled(),
  }, [pcmPort]);
}

// ── Spawn ──

// ── Process lifecycle callbacks ──

// ── Terminate ──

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
      runtime.assertIdle();
      return save();
    });
    respond(msg.requestId, result);
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

async function performDestroy() {
  kernelWorker?.stopRootfsWriteback();
  // Stop admitting frames immediately, but drain process owners in parallel.
  // Observe rejection now and report it only after all other cleanup runs.
  // An early image failure can leave storage open before the kernel exists.
  await kernelWorker?.stopSavedDisk();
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
  if (kernelWorker?.hasSavedDisk) {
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
      closeNetwork,
      () => { pcmMirror?.close(); pcmMirror = null; },
      () => { pcmConnection?.close(); pcmConnection = null; },
      () => kernelWorker?.disposeRootfsDeferredTransport(),
      () => kernelWorker?.shutdownPcmTransport(),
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
    closeNetwork();
    // WHY: browser message and syscall callbacks overlap whenever an async
    // handler yields. The shared gate closes admission synchronously, drains
    // every creator already in flight, and runs this terminal sweep only once.
    // Browser main still terminates this whole worker realm on timeout.
    const groupedShutdown = runtime.closeMemoryGroups();
    void groupedShutdown.catch(() => {});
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

// ── Message dispatch ──

const sw = globalThis as unknown as {
  onmessage: ((e: MessageEvent) => void) | null;
  postMessage(msg: unknown, transfer?: Transferable[]): void;
};

const serve = machineRequests({
  kernel: () => kernelWorker,
  services: () => services!,
  ready: () => initReady,
  runtime,
  post,
  openTemporary: () => openOpfsDeferredByteStorage(),
});

sw.onmessage = (e: MessageEvent) => {
  const msg = e.data as MainToKernelMessage;
  switch (msg.type) {
    case "init":
      void processMemoryCreators.run("kernel initialization", () =>
        storageCloseLedger.run(() => handleInit(msg))).catch((err) => {
        if (err instanceof UnconfirmedDiskError) kernelWorker.failPersistenceWriter(err);
        const error = formatError(err);
        closeNetwork();
        initReady = false;
        console.error("[kernel-worker] init failed:", err);
        post({
          type: "init_error",
          error,
          ...(err instanceof NoValidOverlayGenerationError
            ? { recovery: "no-valid-overlay-generation" as const }
            : err instanceof UnfinishedDiskError ? { recovery: "unfinished-disk" as const }
            : err instanceof OlderComputerError ? { recovery: "older-computer" as const } : {}),
        });
      });
      break;
    case "spawn": void runtime.spawn(msg, withBrowserMitmCaEnv(msg.env ?? defaultEnv)); break;
    case "set_process_limits":
      try {
        if (!initReady || processes.size > 0) throw new Error("Process limits must be set before the first process");
        kernelWorker.setMaximumProcessPages(msg.limits.maxMemoryPages);
        openProcessMemories(msg.limits);
        respond(msg.requestId, true);
      } catch (error) { respondError(msg.requestId, formatError(error)); }
      break;
    case "export_rootfs_image_to_file":
      void storageCloseLedger.run(() => handleExportRootfsImageToFile(msg))
        .catch(error => respondError(msg.requestId, formatError(error)));
      break;
    case "destroy": void handleDestroy(msg); break;
    case "audio_snapshot":
      try {
        respond(msg.requestId, snapshotPcmTransport(kernelWorker.pcmTransport()));
      } catch (error) {
        respondError(msg.requestId, formatError(error));
      }
      break;
    case "pcm_output_failed":
      markPcmFatalError(pcmControlWords(kernelWorker.pcmTransport()));
      break;
    case "fb_release_generation_ack":
      acknowledgeMainFramebufferRelease(msg.requestId);
      break;
    default: {
      if (serve(msg satisfies ServedRequest)) return;
      // Browser tooling also sends a few messages outside the protocol, such
      // as the bridge port.
      const raw = e.data as any;
      if (raw?.type === "set_bridge_port" && raw.bridgePort) {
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
