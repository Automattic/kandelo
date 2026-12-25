import { processMetadataText, type ProcessMetadataEntry } from "./process-metadata-entry";
import { type StagedRootfsImageStorage, type StagedRootfsImageProgress } from "./vfs/staged-rootfs-image";
import { ConnectedNamesFile } from "./networking/connected-names-file";
import { byteLaunchMemoryGroup, relayMemoryGroupLaunch, type MemoryGroupRootKernel } from './memory-group-root-launch';
import { MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION } from './generated/abi';
import { GroupedSessionRuntime } from './grouped-session-runtime';
import { ProcessGenerationObservations } from "./process-generation-observation";
import type { ProcessGenerationLeaseDisposition } from "./process-generation-detach";
import { BrowserPcmMirror } from "./audio/browser-pcm-mirror";
import { BrowserFramebufferMirrors } from "./framebuffer/browser-mirror";
import { AudioActivityLatch } from "./audio/audio-activity-latch";
import { markPcmFatalError, pcmControlWords, snapshotPcmTransport } from "./audio/pcm-transport";
import { RemoteSegmentRuntime, handleRemoteNetworkMessage } from "./networking/remote-segment-runtime";
import { OwnedJobs } from "./owned-jobs";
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

import {
  CAPTURED_STDIO,
  CentralizedKernelWorker,
  isCurrentProcessGeneration,
  TERMINAL_STDIO,
} from "./kernel-worker";
import {
  retryKernelEntryResult,
  retryKernelEntryResultForGeneration,
} from "./kernel-entry-retry";
import type { LibraryImage } from "./library-image";
import type {
  ForkBorrowedReplayWorkspace,
  ForkContinuationContext,
  ResolvedSpawnProgram,
  ThreadChannelAttachment,
} from "./kernel-worker";
import type { WorkerHandle } from "./worker-adapter";
import { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import { browserKgpuConfig } from "./kgpu-browser";
import { createBrowserForkResumeServiceWorker } from "./fork-resume-service-browser";
import { createBrowserRetirementChecksWorker } from "./retirement-checks-browser";
import {
  createWorkerAbsence,
  DeferredWorkerHandle,
  type WorkerAbsence,
} from "./deferred-worker-handle";
import {
  PreparedExecTargetError,
  spawnFailureMessage,
  type PreparedExecLaunchPlan,
  type PreparedExecLaunchRequest,
} from "./exec-target";
import {
  readPreparedPlatformFile,
  VirtualPlatformIO,
  vfsPathIsWithin,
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
import {
  BROWSER_MITM_CA_BUNDLE_PATH,
  withBrowserMitmCaEnv,
} from "./networking/browser-mitm-ca-env";
import { patchWasmForThread } from "./worker-main";
import {
  detectPtrWidth,
  extractHeapBase,
  isWasmModuleBytes,
} from "./constants";
import { ThreadExitCoordinator } from "./thread-exit-coordinator";
import {
  classifiedFailureCauseOrFallback,
  classifiedTrapExitStatus,
  hostProcessFailureExitStatus,
  type HostProcessFailureCause,
  observeWasmIndirectCallTrap,
  signalExitStatus,
  type WasmIndirectCallTrap,
} from "./trap-signals";
import {
  removeThreadWorkerRegistryEntry,
  threadWorkerFailureDisposition,
} from "./thread-worker-disposition";
import { VmInterruptTimerManager } from "./vm-interrupt-timer";
import {
  createWorkerQuiescence,
  createThreadWorkerReadiness,
  prepareProcessWorkerAbsence,
  sealProcessWorkerAbsence,
  processWorkerRetirementProven,
  waitForProcessWorkerRetirement,
  retireWorkerBatch,
  type WorkerQuiescence,
  cancelProcessWorkerStartup,
  createProcessWorkerStartupPermit,
} from "./worker-quiescence";
import { RootfsSnapshotGate } from "./rootfs-snapshot-gate";
import {
  ForkReplayGateCoordinator,
  ForkReplayWorkerStartupError,
  observeForkReplayWorker,
  retireForkReplayWorker,
  waitForForkReplayRetirement,
} from "./fork-replay-gate";
import { ForkExternrefProcessOwner } from "./fork-externref-process-owner";
import type { ForkExternrefGeneration } from "./fork-reference-broker";
import {
  ForkHostImportOwnerRuntime,
  type ForkHostImportOwnerWorker,
} from "./fork-host-import-runtime";
import type {
  CentralizedWorkerInitMessage,
  CentralizedThreadInitMessage,
  WorkerErrorMessage,
  WorkerToHostMessage,
} from "./worker-protocol";
import { readThreadTlsRequirements, type ThreadPageAllocator } from "./thread-allocator";
import { DEFAULT_MAX_PAGES, PAGES_PER_THREAD } from "./constants";
import { prepareChannel } from "./process-memory-views";
import { KernelScratchError } from "./kernel-scratch";
import {
  DIRENT_TYPES,
  ERRNO,
  FILE_MODES,
  OPEN_FLAGS,
  PROCESS_FORK_MODE_VFORK,
  type ProcessForkMode,
} from "./generated/abi";
import {
  acquireForkMemoryClone,
  computeProcessMemoryLayout,
  createProcessMemoryRetirementPressureHook,
  DEFAULT_PROCESS_THREAD_SLOTS,
  deriveProcessMemoryRetirementAdmissionThresholds,
  FORK_SAVE_BUFFER_SIZE,
  ProcessMemoryCapacityError,
  ProcessMemoryAllocator,
  ProcessMemoryRetirementBacklogError,
  type ForkAddressSpaceCopy,
  type ProcessMemoryLayout,
  type ProcessMemoryLease,
} from "./process-memory";
import {
  VforkAddressSpaceBusyError,
  VforkLifetimeCoordinator,
  type VforkExactCompletionReason,
  type VforkLifetime,
  type VforkLifetimeDisposition,
} from "./vfork-lifetime";
import {
  ExactProcessGenerationDetachLedger,
  type ExactProcessGenerationDetachResult,
} from "./process-generation-detach";
import {
  ProcessMemoryCreatorGate,
  isProcessMemoryCreatorAdmissionClosed,
} from "./process-memory-creator-gate";
import { sampleProcessMemoryStats } from "./fork-mechanism-trace";
import type {
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
  ProcessLimits,
} from "./browser-kernel-protocol";
import {
  initializeBrowserCorsProxyForWorker,
} from "./browser-kernel-protocol";
import { closeKernelRealmStorage, kernelRealmDestroyResult } from "./kernel-realm-destroy";
import { StorageCloseLedger } from "./storage-close-ledger";
import { createDestroyProgressReporter } from "./destroy-progress-reporter";
import {
  configureRootfsOverlayFromImage,
  createProcessLifecycle,
  isMissingPathError,
  isRootfsMissingFileError,
  readRootfsFileWithRetry,
  readNamespaceFileWithRetry,
  readNamespaceFileRangeWithRetry,
  retireSupersededExecGeneration,
  signalFromExitStatus,
  prepareProcessPty,
  type ProcessGenerationOwnership,
  type VforkWorkspaceOwnership,
} from "./process-lifecycle";

const PAGE_SIZE = 65536;
const O_WRONLY_CREAT_TRUNC =
  OPEN_FLAGS.O_WRONLY | OPEN_FLAGS.O_CREAT | OPEN_FLAGS.O_TRUNC;
// State
let kernelWorker: CentralizedKernelWorker;
/** The three kernel calls a root's memory-group launch needs, and no more
 * of the kernel worker than that. */
const memoryGroupRootKernel: MemoryGroupRootKernel = {
  launchCreateMemoryGroup: (pid, attributes, joinExisting) => kernelWorker.launchCreateMemoryGroup(pid, attributes, joinExisting),
  launchJoinMemoryGroup: (pid, name) => kernelWorker.launchJoinMemoryGroup(pid, name),
  memoryGroupLaunchTarget: pid => kernelWorker.memoryGroupLaunchTarget(pid),
};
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
let maxPages: number = DEFAULT_MAX_PAGES;
let defaultThreadSlots: number = DEFAULT_PROCESS_THREAD_SLOTS;
let processMemoryAllocator: ProcessMemoryAllocator;
let processForkCopy: ForkAddressSpaceCopy | undefined;
let processMemoryFactory: BrowserProcessMemoryFactory | undefined;
const processMemoryRetirementPressureHook =
  createProcessMemoryRetirementPressureHook();
let defaultEnv: string[] = [];
const ENOEXEC = 8;

let initReady = false;
let initFailure: string | null = null;
let kernelFatalReported = false;
const rootfsSnapshotGate = new RootfsSnapshotGate();
const processMemoryCreators = new ProcessMemoryCreatorGate();
let vforkMechanismTraceEnabled = false;
let injectVforkWorkerStartFailure = false;
let injectedVforkWorkerStartFailure = false;
let injectExecWorkerConstructionFailure = false;
let injectedExecWorkerConstructionFailure = false;

// Process tracking
interface ForkReplayContext {
  fnPtr: number;
  argPtr: number;
  forkBufAddr: number;
}

interface ProcessInfo extends ProcessGenerationOwnership {
  startupPermit?: Int32Array;
  workerAbsence?: WorkerAbsence;
  /** Host-only identity for one execution image. A PID persists across exec. */
  generation: number;
  memory: WebAssembly.Memory;
  memoryLease: ProcessMemoryLease;
  workerQuiescence: WorkerQuiescence;
  execRetirement: WorkerQuiescence;
  memoryRetirementSafe: boolean;
  /** True once this generation published browser display storage. */
  framebufferExposed: boolean;
  /** Exact browser-main alias teardown, shared by competing failure paths. */
  framebufferRelease?: Promise<boolean>;
  programBytes: SharedArrayBuffer;
  /**
   * Compiled from `programBytes` by the kernel worker's shared module cache
   * when the image was launched. Fork children inherit it, so a fork never
   * compiles.
   */
  programModule: WebAssembly.Module;
  /** The compiled libraries its Worker received (shared-libraries.ts). */
  libraries: readonly LibraryImage[];
  worker: WorkerHandle;
  argv: ProcessMetadataEntry[];
  channelOffset: number;
  ptrWidth: 4 | 8;
  /** Kernel-owned sticky secure-execution state for this exact image. */
  secureExec: boolean;
  layout: ProcessMemoryLayout;
  threadAllocator: ThreadPageAllocator;
  /** Exact broker authority for this PID's current Wasm image. */
  externrefGeneration: ForkExternrefGeneration;
  /** Non-_start continuation root inherited from a pthread fork until exec. */
  forkReplayContext?: ForkReplayContext;
  /** Parent-owned control slot borrowed only until exact exec/exit teardown. */
  vforkWorkspace?: VforkWorkspaceOwnership;
}
const processes = new Map<number, ProcessInfo>();
/**
 * Ordinary fork and spawn children the kernel has created whose Worker
 * generation is not registered yet. A signal can end such a child while its
 * launch waits (on WebKit the memory allocation yields to the event loop), and
 * the kernel then reports its exit with no Worker generation to tear down.
 * finishProcessExit publishes that exit, or the main thread never learns the
 * pid ended and anything waiting for it waits until it gives up.
 */
const unlaunchedChildren = new Set<number>();
let observeProcessGenerations = false;
const generationObservations = new ProcessGenerationObservations(event =>
  post({ type: "process_generation_event", event }));

function registerObservedProcess(pid: number, info: ProcessInfo): void {
  unlaunchedChildren.delete(pid);
  // Prepare before publication/start. Only this exact handle may later prove
  // no main realm ever existed; observers record absence separately from ACK.
  prepareProcessWorkerAbsence(info, () => generationObservations.mainAbsent(info));
  // An exec replaces the pid's generation: its old image lost a user.
  const replaced = processes.get(pid);
  processes.set(pid, info);
  if (replaced) kernelWorker.sharedLibraries.released(replaced.libraries);
  if (replaced && replaced.programModule !== info.programModule) {
    kernelWorker.wasmModules.released(replaced.programModule);
  }
  if (!observeProcessGenerations) return;
  // Correlation is never lifecycle authority. An unauthenticated/uncertain
  // observation stays absent; it must not change the existing admission.
  try {
    const executionId = externrefProcessOwner.generationId(info.externrefGeneration);
    generationObservations.admit(pid, info, executionId);
  } catch { /* no authenticated observation */ }
}

const vforkLifetimes = new VforkLifetimeCoordinator<ProcessInfo>();
const externrefProcessOwner = new ForkExternrefProcessOwner();
const forkHostImportOwnerRuntime =
  new ForkHostImportOwnerRuntime(externrefProcessOwner);
const forkHostImportsByWorker =
  new WeakMap<object, ForkHostImportOwnerWorker>();
const processTeardowns = new Map<ProcessInfo["worker"], Promise<void>>();
const vmInterruptTimers = new VmInterruptTimerManager<ProcessInfo>(
  (pid) => processes.get(pid),
);
// Includes standalone thread-worker teardown promises that may outlive the
// process map entry they came from.
const workerTeardowns = new Set<Promise<void>>();
let nextProcessGeneration = 1;
let nextFramebufferReleaseRequestId = 1;
const pendingFramebufferReleaseAcks = new Map<
  number,
  { resolve: (released: boolean) => void; timeout: ReturnType<typeof setTimeout> }
>();
const threadedProcessPids = new Set<number>();
const THREADED_WORKER_TERMINATION_SETTLE_MS = 250;
const NODE_PROCESS_WORKER_TERMINATION_SETTLE_MS = 2000;
const PROCESS_WORKER_QUIESCENCE_WAIT_MS = 100;
const EXEC_WORKER_RETIREMENT_WAIT_MS = 5000;
const FRAMEBUFFER_RELEASE_ACK_WAIT_MS = 2000;
// [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
// On destroy we wake every Atomics.wait-blocked worker so it cooperatively
// exits, because on runtimes with this defect (Bun today; WebKit builds up to
// at least webkit-2311 and the Safari of July 2026) Worker.terminate() can't
// free a blocked worker. These bound the wait for those workers to run their
// exit path and drain. See docs/jsc-terminate-atomics-wait-workaround.md.
const DESTROY_KILL_DRAIN_TIMEOUT_MS = 1500;
const DESTROY_KILL_DRAIN_POLL_MS = 15;
const PCM_DESTROY_DRAIN_TIMEOUT_MS = 2000;

/**
 * The shared lifecycle implementation both host entries call.
 *
 * `terminationProvesQuiescence` is `false` here: `Worker.terminate()` returns
 * `void`, gives no completion signal, and cannot be observed to have stopped a
 * guest parked in `Atomics.wait`, so `BrowserWorkerHandle` has to synthesize
 * the `exit` event itself. Anything released after a browser termination must
 * be force-retired rather than exactly released. The Node entry declares
 * `true` for the same field, and that one difference is why its thread-slot
 * reclaim and exec-rollback paths look different from these.
 */
const lifecycle = createProcessLifecycle<ProcessInfo>({
  post: (message) => post(message),
  terminationProvesQuiescence: false,
  isVforkMechanismTraceEnabled: () => vforkMechanismTraceEnabled,
  vforkLifetimes,
  vmInterruptTimers,
  reserveThreadSlotStartPage: (pid, bytes) =>
    kernelWorker.reserveHostRegion(pid, bytes),
  forkHostImportsByWorker,
});
const {
  bindForkHostImports,
  completeVforkGenerationTeardown,
  dispatchForkHostImport,
  handleVmInterruptTimer,
  releaseVforkWorkspace,
  reportHostDiagnostic,
  respond,
  respondError,
  threadAllocatorForLayout,
  traceVforkMechanism,
} = lifecycle;

/**
 * Workers we deliberately terminated — exec, exit, top-level destroy. The
 * synthesized "exit" event from {@link BrowserWorkerHandle} fires on
 * `worker.terminate()` indistinguishably from an unexpected death; this
 * WeakSet lets the crash detector skip the deliberate cases. Mirrors the
 * `intentionallyTerminated` set on the Node host (PR #410).
 */
const intentionallyTerminated = new WeakSet<object>();

const framebufferMirrors = new BrowserFramebufferMirrors((pid, generation) => {
  const current = processes.get(pid);
  return current?.generation === generation ? current.memory : undefined;
});

let pcmMirror: BrowserPcmMirror | null = null;
let pcmAudioActivity: AudioActivityLatch | null = null;
let pcmConnection: MessagePort | null = null;

// Per-PID thread module cache: lazily compiled on first clone(), shared across
// all threads of the same process. Keyed by PID of the process that spawned threads.
const threadModuleCache = new Map<number, WebAssembly.Module>();
interface ThreadWorkerInfo {
  worker: WorkerHandle;
  channelOffset: number;
  tid: number;
  basePage: number;
  quiescent: boolean;
  startupPermit: Int32Array;
  workerAbsence: WorkerAbsence;
  workerQuiescence: WorkerQuiescence;
  execRetirement: WorkerQuiescence;
  /** Settled when worker-main reports the thread left the guest by exiting. */
  threadExit: WorkerQuiescence;
  termination?: Promise<void>;
  readiness: ReturnType<typeof createThreadWorkerReadiness>;
}
const threadWorkers = new Map<number, ThreadWorkerInfo[]>();
const threadExits = new ThreadExitCoordinator();

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function basename(path: string): string {
  const idx = path.lastIndexOf("/");
  return idx >= 0 ? path.slice(idx + 1) : path;
}

function processWorkerTerminationSettleMs(argv: readonly ProcessMetadataEntry[] | undefined): number {
  const name = basename(processMetadataText(argv?.[0] ?? ""));
  // [RUNTIME-WORKAROUND: CHROMIUM-NODE-WORKER-SETTLE]
  // A second Node launch historically trapped after browser Worker termination.
  // Keep the delay for suspected teardown overlap when a retirement fence
  // is missing. Memory retirement still requires its exact fence.
  return name === "node" || name === "spidermonkey-node" || name === "spidermonkey-node.wasm"
    ? NODE_PROCESS_WORKER_TERMINATION_SETTLE_MS
    : 0;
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

async function waitForProcessTeardowns(): Promise<void> {
  while (processTeardowns.size > 0 || workerTeardowns.size > 0) {
    await Promise.allSettled([
      ...processTeardowns.values(),
      ...workerTeardowns,
    ]);
  }
}

async function awaitFinalizedProcessTeardown(
  pid: number,
  exitStatus: number,
  expectedWorker: ProcessInfo["worker"],
  cause?: HostProcessFailureCause,
  reason: VforkExactCompletionReason =
    signalFromExitStatus(exitStatus) === null ? "exit" : "signal",
): Promise<void> {
  if (!processTeardowns.has(expectedWorker)) {
    handleExit(pid, exitStatus, cause, expectedWorker, reason);
  }
  await processTeardowns.get(expectedWorker);
}

async function terminateTrackedWorker(
  worker: WorkerHandle,
  settleMs = 0,
): Promise<void> {
  intentionallyTerminated.add(worker as object);
  forkHostImportsByWorker.get(worker as object)?.close();
  // The Worker supervisor owns the Worker and terminates it only once it
  // holds no in-thread kernel lock (host/src/worker-supervisor.ts).
  const teardown = (async () => {
    await worker.terminate().catch((error) => {
      console.warn(`[kernel-worker] Worker termination failed: ${String(error)}`);
    });
    if (settleMs > 0) await delay(settleMs);
  })();
  workerTeardowns.add(teardown);
  void teardown.finally(() => workerTeardowns.delete(teardown));
  await teardown;
}

async function terminateThreadWorkers(
  pid: number,
  requireExecRetirement = false,
): Promise<boolean> {
  const threads = threadWorkers.get(pid);
  if (!threads) return true;
  threadWorkers.delete(pid);
  // Stop pending clone admissions without manufacturing a Worker/memory fence.
  for (const thread of threads) thread.readiness.retire();
  await Promise.all(threads.map((thread) => {
    // A Worker still loading its entry or building its instance has no
    // blocked syscall to wake. It must return and publish its own fence.
    const canceledStartup = !requireExecRetirement
      && cancelProcessWorkerStartup(thread.startupPermit);
    const timeoutMs = requireExecRetirement || canceledStartup
      ? EXEC_WORKER_RETIREMENT_WAIT_MS
      : PROCESS_WORKER_QUIESCENCE_WAIT_MS;
    return waitForProcessWorkerRetirement(thread, timeoutMs, requireExecRetirement);
  }));
  for (const thread of threads) {
    intentionallyTerminated.add(thread.worker as object);
  }
  const allQuiescent = await retireWorkerBatch({
    workers: threads,
    // The main guest can also grow this memory. Its terminal fence must be
    // present before overlapping sibling-instance destruction.
    // WHY: exec joins this exact batch before publishing its successor;
    // destroy drains creators and joins an in-flight exact exit teardown.
    // This current-main lookup depends on that ordering: admitting a
    // replacement before this await finishes would authorize the wrong image.
    mayRetireTogether: processes.get(pid) !== undefined
      && processWorkerRetirementProven(processes.get(pid)!),
    retirementProven: (thread) => thread.workerAbsence.proven
      || (thread.workerQuiescence.settled
        && (!requireExecRetirement
          || thread.execRetirement.settled
          || thread.threadExit.settled)),
    terminate: (thread) => thread.termination ?? terminateTrackedWorker(
        thread.worker, THREADED_WORKER_TERMINATION_SETTLE_MS,
      ),
    release: (thread) => threadExits.release(pid, thread.channelOffset),
  });
  return allQuiescent;
}
const ptyByPid = new Map<number, number>();

const processGenerationDetaches =
  new ExactProcessGenerationDetachLedger<ProcessGenerationOwnership>(
    (pid) => processes.get(pid),
    (pid, exactGeneration) => {
      const current = processes.get(pid);
      if (current !== exactGeneration) return;
      vmInterruptTimers.clear(pid, current);
      processes.delete(pid);
      // Restart the module's retention window from the process's end.
      kernelWorker.wasmModules.released(current.programModule);
      kernelWorker.sharedLibraries.released(current.libraries);
      threadModuleCache.delete(pid);
      threadedProcessPids.delete(pid);
      ptyByPid.delete(pid);
    },
    (generation, result, pid) => {
      // Every exact generation ends here once its Worker is retired,
      // including an exec's superseded image, which never reaches a kernel
      // detach: free its in-thread kernel descriptors.
      kernelWorker.releaseDirectGeneration(pid, generation.memory);
      generationObservations.retired(generation, result);
    },
  );

async function detachExactProcessGeneration(options: {
  pid: number;
  generation: ProcessGenerationOwnership;
  operation: "deactivate" | "unregister" | "none";
  retire: (commit: (disposition?: ProcessGenerationLeaseDisposition) => void) => void | Promise<void>;
}): Promise<ExactProcessGenerationDetachResult> {
  const { pid, generation, operation, retire } = options;
  const result = await processGenerationDetaches.detach({
    pid,
    generation,
    memory: generation.memory,
    // The exit continuation runs on a later host turn, where another entry
    // (an HTTP pump, a deferred ingress, a process Worker holding the
    // in-thread kernel's lock) may own the kernel; wait for it as launches
    // do. The memory argument keeps a retry exact to this generation.
    detach: () => {
      if (operation === "none") return true;
      if (operation === "deactivate") {
        return retryKernelEntryResult(() => kernelWorker.deactivateProcess(pid, generation.memory));
      }
      return retryKernelEntryResult(() => kernelWorker.unregisterProcess(pid, generation.memory));
    },
    settle: () => {
      if (operation === "none") return;
      return kernelWorker.settleRetiredChannelListeners(
        pid,
        generation.memory,
      );
    },
    retire,
  });
  if (result.status === "released" && "postCommitError" in result) {
    try {
      reportHostDiagnostic({
        pid,
        source: "process memory retirement",
        message:
          `[browser-kernel-worker] pid ${pid} retired its exact process ` +
          `memory before a cleanup callback failed: ${
            formatError(result.postCommitError)
          }`,
      });
    } catch {
      // Ownership is already committed; a closed diagnostic port cannot turn
      // this into a retry that would consume the lease twice.
    }
  }
  return result;
}

function reportRetainedProcessGeneration(
  pid: number,
  source: string,
  result: Extract<
    ExactProcessGenerationDetachResult,
    { status: "retained-error" }
  >,
  status?: number,
): void {
  try {
    reportHostDiagnostic({
      pid,
      source,
      ...(status === undefined ? {} : { status }),
      message:
        `[browser-kernel-worker] retained pid ${pid}'s exact process memory: ` +
        formatError(result.error),
    });
  } catch {
    // WHY: the transaction remains in the retry ledger. A closed diagnostic
    // port must not replace the lifecycle error or discard retry authority.
  }
}

// HTTP bridge port (transferred from main thread → service worker comms)
let bridgePort: MessagePort | null = null;
let bridgeTargetPort: number | null = null; // The specific HTTP port to route bridge requests to
let nextBridgeActivityId = 1;
const activeBridgeRequests = new Set<number>();

const ownedJobs = new OwnedJobs(pid => {
  // A committed child can still be awaiting its Worker; let launch settle first.
  if (processes.has(pid) || groupedSession?.has(pid)) kernelWorker.signalProcess(pid, 9);
}, 256 * 1024, family => kernelWorker.reapOwnedJobExitedProcesses(family), error => {
  terminatePoisonedKernelWorker(error instanceof Error ? error : new Error(String(error)));
});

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
    for (const info of processes.values()) {
      intentionallyTerminated.add(info.worker as object);
      void info.worker.terminate();
    }
    for (const threads of threadWorkers.values()) {
      for (const thread of threads) {
        intentionallyTerminated.add(thread.worker as object);
        void thread.worker.terminate();
      }
    }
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

function reportWorkerProtocolError(message: string): void {
  reportHostDiagnostic({
    pid: 0,
    source: "worker protocol",
    message: `[kernel-worker] ${message}`,
  });
}

interface ProcessMemoryAllocationContext {
  operation: "spawn" | "exec" | "posix_spawn";
  path?: string;
  argv?: readonly ProcessMetadataEntry[];
}

function processMemoryAllocationDiagnostics(
  pid: number,
  ptrWidth: 4 | 8,
  layout: ProcessMemoryLayout,
  heapBase: bigint | number | null,
  context?: ProcessMemoryAllocationContext,
) {
  let totalLiveBufferBytes = 0;
  const liveProcesses = Array.from(processes.entries())
    .sort(([a], [b]) => a - b)
    .map(([livePid, info]) => {
      const bufferBytes = info.memory.buffer.byteLength;
      totalLiveBufferBytes += bufferBytes;
      return {
        pid: livePid,
        argv: info.argv.slice(0, 8),
        ptrWidth: info.ptrWidth,
        currentPages: Math.ceil(bufferBytes / PAGE_SIZE),
        maximumPages: info.layout.maximumPages,
        bufferBytes,
      };
    });

  return {
    operation: context?.operation,
    pid,
    path: context?.path,
    argv: context?.argv,
    ptrWidth,
    heapBase: heapBase == null ? null : heapBase.toString(),
    requestedLayout: {
      initialPages: layout.initialPages,
      maximumPages: layout.maximumPages,
      controlBase: layout.controlBase,
      brkBase: layout.brkBase,
      mmapBase: layout.mmapBase,
      maxAddr: layout.maxAddr,
      threadSlotCount: layout.threadSlotCount,
      threadArenaEndPage: layout.threadArenaEndPage,
    },
    liveProcessCount: processes.size,
    pendingProcessTeardowns: processTeardowns.size,
    pendingWorkerTeardowns: workerTeardowns.size,
    totalLiveBufferBytes,
    liveProcesses,
  };
}

async function createFreshProcessMemory(
  pid: number,
  programBytes: SharedArrayBuffer,
  ptrWidth: 4 | 8,
  processMaxPages = maxPages,
  context?: ProcessMemoryAllocationContext,
): Promise<{
  memory: WebAssembly.Memory;
  memoryLease: ProcessMemoryLease;
  layout: ProcessMemoryLayout;
  threadAllocator: ThreadPageAllocator;
}> {
  const heapBase = extractHeapBase(programBytes);
  const tlsRequirements = readThreadTlsRequirements(programBytes);
  const layout = computeProcessMemoryLayout({
    maxPages: processMaxPages,
    defaultThreadSlots,
    ptrWidth,
    programBytes,
    heapBase,
  });
  let memoryLease: ProcessMemoryLease;
  try {
    memoryLease = await processMemoryAllocator.acquireWhenAvailable({
      ptrWidth,
      initialPages: layout.initialPages,
      maximumPages: layout.maximumPages,
    });
  } catch (e) {
    // Only the closed owner's private cancellation is expected teardown.
    // Constructor/transport failures, including copied error text, stay loud.
    if (!isProcessMemoryCreatorAdmissionClosed(e)) {
      console.error(
        "[kernel-worker] process memory allocation failed",
        JSON.stringify({
          ...processMemoryAllocationDiagnostics(pid, ptrWidth, layout, heapBase, context),
          error: formatError(e),
        }),
      );
    }
    throw e;
  }
  try {
    const memory = memoryLease.memory;
    prepareChannel(memory, layout.channelOffset);
    return {
      memory,
      memoryLease,
      layout,
      threadAllocator: threadAllocatorForLayout(layout, ptrWidth, pid, tlsRequirements),
    };
  } catch (error) {
    // No browser Worker or kernel registration exists yet, so rollback is an
    // exact single-owner release rather than forced retirement.
    memoryLease.release();
    throw error;
  }
}

// ── Init ──

/** How large a process may grow and how much all of them may use together. */
function configureProcessLimits(limits: ProcessLimits, forkCopy: ForkAddressSpaceCopy | undefined): void {
  maxPages = limits.maxMemoryPages;
  processForkCopy = forkCopy;
  processMemoryAllocator = new ProcessMemoryAllocator({
    createMemoryAsync: processMemoryFactory
      ? (request) => processMemoryFactory!.allocate(request)
      : undefined,
    // The sampled byte budget is the concurrency authority. Keep the count
    // ceiling high enough that small address spaces do not inherit the
    // historically unenforced maxWorkers value as a new process-count limit.
    maxMemories: Math.max(1, Math.floor(limits.maxProcessMemoryBytes / PAGE_SIZE)),
    maxTotalBytes: limits.maxProcessMemoryBytes,
    ...deriveProcessMemoryRetirementAdmissionThresholds(limits.maxWorkers, limits.maxProcessMemoryBytes),
    retirementPressureHook: processMemoryRetirementPressureHook,
    forkCopy,
  });
}

const remoteSegmentRuntime = new RemoteSegmentRuntime();
let connectedNamesFile: ConnectedNamesFile | undefined;

async function handleInit(msg: Extract<MainToKernelMessage, { type: "init" }>) {
  observeProcessGenerations = msg.observeProcessGenerations === true;
  if (observeProcessGenerations) generationObservations.enable();
  processMemoryCreators.assertOpen("kernel initialization");
  initReady = false;
  initFailure = null;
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
  defaultThreadSlots = msg.config.defaultThreadSlots ?? DEFAULT_PROCESS_THREAD_SLOTS;
  defaultEnv = msg.config.env;
  vforkMechanismTraceEnabled = msg.config.enableSyscallLog === true;
  injectVforkWorkerStartFailure = defaultEnv.includes(
    "KANDELO_TEST_VFORK_WORKER_START_FAILURE=once",
  );
  injectedVforkWorkerStartFailure = false;
  injectExecWorkerConstructionFailure = defaultEnv.includes(
    "KANDELO_TEST_EXEC_WORKER_CONSTRUCTION_FAILURE=once",
  );
  injectedExecWorkerConstructionFailure = false;
  processMemoryCreators.assertOpen("process memory factory initialization");
  processMemoryFactory = runtimeMemoryProfileSignals({
    userAgent: navigator.userAgent,
    maxTouchPoints: navigator.maxTouchPoints,
  }).chargesDeclaredCeilings ? new BrowserProcessMemoryFactory() : undefined;
  configureProcessLimits(msg.config, msg.config.forkCopy);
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
  const prepareExecLaunch = async (request: PreparedExecLaunchRequest) => {
        const creatorAdmission = processMemoryCreators.acquire(
          "an exec process Worker",
        );
        try {
          const { pid } = request;
          const execGeneration = processes.get(pid);
          const previousWorker = execGeneration?.worker;
          // The kernel decided the new image's backend. A member's exec
          // stays in its group when the program has a grouped build and
          // leaves it otherwise; an ordinary process execs ordinary or,
          // when the kernel names a group, execs into it.
          const result = await (groupedSession?.has(pid)
            ? (request.memoryGroup !== undefined ? groupedSession.exec(request) : handleLeaveExec(request))
            : request.memoryGroup !== undefined ? handleJoinExec(request)
            : handleExec(request));
          if (
            typeof result === "number"
            && result < 0
            && execGeneration
            && processes.get(pid) === execGeneration
            && vforkLifetimes.isActiveBorrower(execGeneration)
          ) {
            vforkLifetimes.noteFailedExec(execGeneration, -result);
          }
          if (typeof result === "number") {
            creatorAdmission.release();
            return result;
          }

          let planState: "ready" | "settled" = "ready";
          return {
            onCommitFailure: async (commitResult?: number) => {
              if (planState !== "ready") return;
              planState = "settled";
              try {
                await result.onCommitFailure(commitResult);
              } finally {
                creatorAdmission.release();
              }
            },
            startAfterCommit: async () => {
              if (planState !== "ready") {
                throw new Error("exec replacement plan already settled");
              }
              planState = "settled";
              try {
                const startResult = await result.startAfterCommit();
                // Fire after handleExec updates the kernel Process.argv. If this is
                // sent before registerProcess(..., { argv }), Kandelo's Procs tab
                // refreshes against stale cmdline data and only corrects on remount.
                // Fatal post-commit handoffs return 0 too, but install no new worker.
                const installedWorker = processes.get(pid)?.worker;
                if (
                  startResult === 0
                  && installedWorker
                  && installedWorker !== previousWorker
                ) {
                  const executionState =
                    await retryKernelEntryResultForGeneration(
                      () =>
                        processes.get(pid)?.worker === installedWorker
                        && !kernelWorker.isExecHandoffActive(pid),
                      () => kernelWorker.isProcessExecutionActive(pid),
                    );
                  if (
                    executionState.status === "current"
                    && executionState.value
                  ) {
                    post({ type: "proc_event", kind: "exec", pid });
                  }
                }
                if (startResult === 0 && groupedSession?.has(pid)) post({ type: "proc_event", kind: "exec", pid });
                return startResult;
              } finally {
                creatorAdmission.release();
              }
            },
          } satisfies PreparedExecLaunchPlan;
        } catch (error) {
          creatorAdmission.release();
          throw error;
        }
  };

  kernelWorker = new CentralizedKernelWorker(
    {
      maxWorkers: msg.config.maxWorkers,
      dataBufferSize: PAGE_SIZE,
      useSharedMemory: true,
      defaultThreadSlots,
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
        processMemoryAllocator.observeTarget(memory, target);
      },
      onKernelFatal: terminatePoisonedKernelWorker,
      onHostDiagnostic: (diagnostic) => {
        console.error(diagnostic.message);
        post({ type: "host_diagnostic", ...diagnostic });
      },
      onGpuDeviceState: (state) => post({ type: "gpu_device_state", state }),
      onFork: ({
        parentPid,
        childPid,
        mode,
        parentMemory,
        continuation,
        borrowedReplay,
      }) => {
        const launch = (releaseCreatorAdmission?: () => void) => {
          // Publish job-family custody only after creator admission succeeds;
          // a terminal refusal has no host child to publish or report exited.
          ownedJobs.inherit(parentPid, childPid);
          // Tell the main thread a kernel-side fork happened so Inspector
          // panes can refresh their process table without polling.
          post({
            type: "proc_event",
            kind: "spawn",
            pid: childPid,
            ppid: parentPid,
          });
          return handleFork(
            parentPid,
            childPid,
            mode,
            parentMemory,
            continuation,
            borrowedReplay,
            releaseCreatorAdmission,
          );
        };
        return (mode === PROCESS_FORK_MODE_VFORK
          ? processMemoryCreators.runUntilCommitted(
              "a vfork process Worker",
              (commit) => launch(commit),
            )
          : processMemoryCreators.run(
              "a fork process Worker",
              () => launch(),
            ));
      },
      onExec: prepareExecLaunch,
      onGroupedExec: prepareExecLaunch,
      onGroupedFork: request => processMemoryCreators.run('a grouped fork Worker', () => {
        ownedJobs.inherit(request.parentPid, request.childPid);
        post({ type: 'proc_event', kind: 'spawn', pid: request.childPid, ppid: request.parentPid });
        return groupedSession!.fork(request);
      }),
      onGroupedClone: request => processMemoryCreators.run('a grouped pthread Worker', () => groupedSession!.clone(request)),
      onSpawn: (parentPid, childPid, program, envp) => {
        ownedJobs.inherit(parentPid, childPid);
        return processMemoryCreators.run(
          "a posix_spawn process Worker",
          () => handlePosixSpawn(parentPid, childPid, program, envp),
        );
      },
      onChildLaunchRolledBack: childPid => {
        unlaunchedChildren.delete(childPid);
        // Rust has removed the failed child; a retained Worker still blocks
        // completion until its exact generation has detached.
        if (processes.has(childPid)) return;
        ownedJobs.exited(childPid, 127);
        ownedJobs.detached(childPid);
      },
      onClone: (attachment) => processMemoryCreators.run(
        "a pthread Worker",
        () => handleClone(attachment),
      ),
      onThreadExit: (pid, tid) => groupedSession?.threadExit(pid, tid) ?? false,
      onExit: (pid, exitStatus) => handleExit(pid, exitStatus),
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

/**
 * Compile a host-requested program through the kernel worker's shared cache,
 * so its process and every fork child and thread reuse one module. A compile
 * failure answers the request with ENOEXEC, as exec and posix_spawn do.
 */
async function compileTopLevelProgram(
  requestId: number,
  programBytes: ArrayBuffer,
): Promise<WebAssembly.Module | null> {
  try {
    return await kernelWorker.wasmModules.programModule(programBytes);
  } catch (error) {
    if (!(error instanceof WebAssembly.CompileError)) throw error;
    respondError(
      requestId,
      `ENOEXEC: program failed WebAssembly compilation: ${error.message}`,
    );
    return null;
  }
}

async function handleSpawn(msg: Extract<MainToKernelMessage, { type: "spawn" }>) {
  let releaseMutation: (() => void) | undefined;
  let createdPid: number | undefined;
  let createdMemoryLease: ProcessMemoryLease | undefined;
  let createdMemoryRegistered = false;
  let workerCreationAttempted = false;
  let createdWorker: ProcessInfo["worker"] | undefined;
  let createdGeneration: ProcessInfo | undefined;
  let createdExternrefGeneration: ForkExternrefGeneration | undefined;
  let createdForkHostImports: ForkHostImportOwnerWorker | undefined;
  try {
    releaseMutation = rootfsSnapshotGate.beginMutation("spawn a process");
    await waitForProcessTeardowns();

    if ((msg.programBytes !== undefined) === (msg.programPath !== undefined)) {
      respondError(msg.requestId, "spawn requires exactly one of programBytes or programPath");
      return;
    }
    let suppliedProgram: { bytes: SharedArrayBuffer; module: WebAssembly.Module } | undefined;
    if (msg.programBytes !== undefined) {
      if (!isWasmModuleBytes(msg.programBytes)) {
        respondError(msg.requestId, "ENOEXEC: program is not a WebAssembly module");
        return;
      }
      const module = await compileTopLevelProgram(msg.requestId, msg.programBytes);
      if (!module) return;
      suppliedProgram = { bytes: kernelWorker.wasmModules.sharedProgramImage(msg.programBytes), module };
    }

    const pid = await retryKernelEntryResult(() => kernelWorker.createProcess(
      msg.pty ? TERMINAL_STDIO : CAPTURED_STDIO,
    ));
    createdPid = pid;
    if (msg.ownedJob) ownedJobs.create(msg.ownedJob.id, pid, msg.ownedJob.timeoutMs);
    await retryKernelEntryResult(() => kernelWorker.setCredentials(pid, { uid: msg.uid, gid: msg.gid }));
    if (msg.cwd) await retryKernelEntryResult(() => kernelWorker.setCwd(pid, msg.cwd!));
    // A root has no guest parent to ask for its group, so the host relays
    // the request with the root's own credentials. The kernel decides.
    await relayMemoryGroupLaunch(memoryGroupRootKernel, pid, msg.memoryGroup, groupedSession !== undefined);
    const launchEnv = withBrowserMitmCaEnv(msg.env ?? defaultEnv);

    const startProgram = async (
      programBytes: SharedArrayBuffer,
      programModule: WebAssembly.Module,
      argv: ProcessMetadataEntry[],
      committedSecureExec?: boolean,
      memoryGroup?: number,
    ): Promise<number> => {
      const path = msg.programPath ?? msg.argv[0];
      const pages = msg.maxPages ?? maxPages;
      if (memoryGroup !== undefined && groupedSession) {
        const secureExec = committedSecureExec ?? await retryKernelEntryResult(() => kernelWorker.processSecureExec(pid));
        if (msg.pty) {
          ptyByPid.set(pid, await prepareProcessPty(kernelWorker, pid, msg, post));
        } else {
          await retryKernelEntryResult(() => kernelWorker.installHostStdinPipe(pid));
          if (msg.stdin) kernelWorker.setStdinData(pid, msg.stdin instanceof Uint8Array ? msg.stdin : new Uint8Array(msg.stdin));
        }
        await groupedSession.launch(pid, memoryGroup, programBytes, programModule, argv, launchEnv, pages, defaultThreadSlots, secureExec, committedSecureExec !== undefined);
        respond(msg.requestId, pid); return 0;
      }
      const ptrWidth = detectPtrWidth(programBytes);
      const {
        memory,
        memoryLease,
        layout,
        threadAllocator,
      } = await createFreshProcessMemory(pid, programBytes, ptrWidth, pages, {
        operation: "spawn",
        path,
        argv,
      });
      createdMemoryLease = memoryLease;
      const channelOffset = layout.channelOffset;

      // Launch continuations resume on the host event loop, where an active
      // kernel export may legitimately own the entry gate. registerProcess
      // rejects reentrant ingress rather than deferring, so retry on a later
      // host turn instead of turning contention into a launch failure.
      await retryKernelEntryResult(() =>
        kernelWorker.registerProcess(pid, memory, [channelOffset], {
          directProgramModule: committedSecureExec === undefined ? programModule : undefined,
          ptrWidth,
          argv,
          env: launchEnv,
          brkBase: layout.brkBase,
          mmapBase: layout.mmapBase,
          maxAddr: layout.maxAddr,
        }));
      createdMemoryRegistered = true;

      // Same contention as registerProcess above: the gate can still hold
      // work another launch queued (its host stdin pipe install, for one), and
      // the query rejects rather than defers. Retry on a later host turn.
      const secureExec = committedSecureExec ?? await retryKernelEntryResult(() =>
        kernelWorker.processSecureExec(pid));

      // What the process runs, before it runs: the kernel keeps it open as the
      // image's executable (`/proc/<pid>/exe`). A program the host holds as
      // bytes is a handle onto those bytes, never a kernel copy.
      if (committedSecureExec === undefined) {
        const attached = await retryKernelEntryResult(() => kernelWorker.attachProgram(
          pid, { bytes: new Uint8Array(programBytes), name: processMetadataText(argv[0] ?? "") || "program" },
        ));
        if (attached < 0) throw new Error(`spawn: the kernel refused pid ${pid}'s executable (errno ${-attached})`);
      }

      if (msg.pty) {
        ptyByPid.set(pid, await prepareProcessPty(kernelWorker, pid, msg, post));
      } else {
        // fd 0 becomes a kernel pipe the host writes into, so children that
        // inherit it share the stream (and read offset) as POSIX requires.
        kernelWorker.installHostStdinPipe(pid);
        if (msg.stdin) {
          const stdinData = msg.stdin instanceof Uint8Array ? msg.stdin : new Uint8Array(msg.stdin);
          kernelWorker.setStdinData(pid, stdinData);
        }
      }

      const externrefGeneration = externrefProcessOwner.startGeneration(pid);
      createdExternrefGeneration = externrefGeneration;
      let worker: WorkerHandle;
      const forkHostImports = forkHostImportOwnerRuntime.createWorker({
        pid,
        generationId: externrefGeneration.id,
        authorizeSender: () => {
          const current = processes.get(pid);
          if (
            !current
            || current.worker !== worker
            || current.externrefGeneration !== externrefGeneration
          ) {
            throw new Error(`stale fork host-import sender for pid=${pid}`);
          }
        },
      });
      createdForkHostImports = forkHostImports;
      const libraries = kernelWorker.sharedLibraries.forProgram(programModule);
      const initData: CentralizedWorkerInitMessage = {
        type: "centralized_init",
        syscallSubmit: kernelWorker.syscallSubmitModules(),
        forkResumeStatus: kernelWorker.forkResumeStatus(),
        retirementChecks: kernelWorker.retirementChecksModule(),
        forkResumeModules: kernelWorker.forkResumeModules(programModule),
        libraries,
        realtimeClock: kernelWorker.getWorkerRealtimeClock(),
        direct: kernelWorker.directAttachment(pid, pid, memory),
        statLeaseBinding: kernelWorker.createStatLeaseBinding(pid, memory, ptrWidth, programModule),
        pid,
        programBytes,
        programTemplateId: kernelWorker.wasmModules.programTemplateId(programBytes),
        programModule,
        memory,
        channelOffset,
        secureExec,
        externrefGenerationId: externrefGeneration.id,
        forkHostImports: forkHostImports.init,
        env: launchEnv,
        argv,
        cwd: msg.cwd,
        ptrWidth,
        kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
        kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
        programArtifactPolicy: kernelWorker.programArtifactPolicy(programModule, programBytes),
      };

      workerCreationAttempted = true;
      worker = workerAdapter.createWorker(initData);
      createdWorker = worker;
      bindForkHostImports(worker, forkHostImports);
      createdGeneration = {
        generation: allocateProcessGeneration(),
        memory,
        memoryLease,
        workerQuiescence: createWorkerQuiescence(),
        execRetirement: createWorkerQuiescence(),
        memoryRetirementSafe: true,
        framebufferExposed: false,
        programBytes,
        programModule,
        libraries,
        worker,
        argv,
        channelOffset,
        ptrWidth,
        secureExec,
        layout,
        threadAllocator,
        externrefGeneration,
      };
      registerObservedProcess(pid, createdGeneration);

      installProcessWorkerListeners(worker, pid);
      createdMemoryLease = undefined;
      createdPid = undefined;
      createdExternrefGeneration = undefined;
      createdForkHostImports = undefined;

      respond(msg.requestId, pid);
      return 0;
    };
    if (msg.programPath !== undefined) {
      const result = await kernelWorker.launchInitialPath(pid, msg.programPath, msg.argv, launchEnv, async (request) => ({
        onCommitFailure: () => {},
        startAfterCommit: () => startProgram(request.targetBytes, request.targetModule, request.argv,
          kernelWorker.takeCommittedExecSecureExec(pid), request.memoryGroup),
      }));
      if (result < 0) throw new PreparedExecTargetError("initial program commit failed", -result);
    } else {
      // Supplied bytes have no retained target for the kernel to judge. Its
      // group still comes from the kernel, which admits no other.
      const memoryGroup = await byteLaunchMemoryGroup(memoryGroupRootKernel, pid,
        groupedSession?.accepts(suppliedProgram!.module) ?? false);
      await startProgram(suppliedProgram!.bytes, suppliedProgram!.module, msg.argv, undefined, memoryGroup);
    }
  } catch (e) {
    createdForkHostImports?.close();
    if (createdExternrefGeneration) {
      externrefProcessOwner.releaseGeneration(createdExternrefGeneration);
    }
    if (createdPid !== undefined) {
      if (createdWorker) await terminateTrackedWorker(createdWorker);
      const lease = createdGeneration?.memoryLease ?? createdMemoryLease;
      if (lease) {
        const generation = createdGeneration ?? {
          memory: lease.memory,
          memoryLease: lease,
        };
        const detachResult = await detachExactProcessGeneration({
          pid: createdPid,
          generation,
          operation: createdMemoryRegistered ? "unregister" : "none",
          retire: async (commit) => {
            const framebufferReleased = createdGeneration
              ? await releaseMainFramebufferGeneration(
                  createdPid!,
                  createdGeneration,
                )
              : true;
            // Browser Worker termination has no completion event. Once
            // creation was attempted, retire through the forced path.
            if (workerCreationAttempted || !framebufferReleased) {
              lease.releaseAfterForcedTermination();
            } else {
              lease.release();
            }
            commit(workerCreationAttempted || !framebufferReleased ? "forced" : "quiescent");
          },
        });
        if (detachResult.status !== "released") {
          reportRetainedProcessGeneration(
            createdPid,
            "initial spawn rollback",
            detachResult,
          );
        }
      }
      if (!createdMemoryRegistered) {
        try {
          kernelWorker.removeProcessFromKernelTable(createdPid);
        } catch {
          // Preserve the original spawn failure.
        }
      }
    }
    if (createdPid !== undefined && !processes.has(createdPid)) ownedJobs.abandon(createdPid);
    respondError(msg.requestId, spawnFailureMessage(e, msg.programPath));
  } finally {
    releaseMutation?.();
  }
}

/**
 * Wire the four ways a process worker can die so the kernel's view of
 * the process matches reality: worker-level uncaught error, worker-main
 * `{type:"error"}` (instantiation/init failure), worker-main
 * `{type:"exit"}` (_start returned without SYS_exit_group, or an
 * "unreachable" trap that worker-main treated as a normal exit), and
 * the synthesized "exit" event from {@link BrowserWorkerHandle} when
 * `worker.onerror` fires or `terminate()` is called externally.
 *
 * Without this, a wasm trap inside a process would post `{type:"exit"}`
 * to the main thread, but the kernel would still see the process as
 * alive — any `waitpid()` in the parent (e.g. dinit waiting on a child,
 * php-fpm master waiting on a worker) would block forever, and the
 * whole demo appears hung.
 *
 * Mirrors the wiring on the Node side (`installCrashSafetyNet` +
 * per-handler "error"/"exit" message routing in
 * `host/src/node-kernel-worker-entry.ts`, PR #410).
 */
function installProcessWorkerListeners(
  worker: WorkerHandle,
  pid: number,
): void {
  kernelWorker.sharedLibraries.listen(worker);
  let exited = false;
  const finalize = (
    status: number,
    cause?: HostProcessFailureCause,
    failure?: Pick<HostDiagnostic, "source" | "message"> & { trap?: WasmIndirectCallTrap },
  ) => {
    if (exited) return;
    if (intentionallyTerminated.has(worker as object)) return;
    if (processes.get(pid)?.worker !== worker) return; // already replaced (e.g. by exec)
    exited = true;
    try {
      if (failure !== undefined) {
        reportHostDiagnostic({
          pid,
          status,
          source: failure.source,
          message: `${failure.message}\n${formatProcessFailureContext(pid)}`,
        });
      }
    } finally {
      // Before any kernel entry for this process: a Worker that died holding
      // the kernel lock would make that entry wait forever.
      const generation = processes.get(pid);
      if (generation === undefined || !kernelWorker.failIfDirectWorkerHeldLock(pid, generation.memory)) {
        handleExit(
          pid,
          status,
          cause,
          worker,
          failure === undefined
            ? (signalFromExitStatus(status) === null ? "exit" : "signal")
            : "trap",
          failure?.trap,
        );
      }
    }
  };

  // Status conventions match the Node host:
  //   128+signal — classified Wasm trap, or the kernel's signal for a
  //         lost Worker (SIGSEGV) when a worker
  //         dies without a trap reason. Matches Linux signal-death status.
  //   -1  — worker-main caught an unclassified instantiation/init error
  //         and posted {type:"error"}.
  //   m.status — worker-main posted {type:"exit"}, normal exit path.
  worker.on("error", (err: Error) => {
    if (intentionallyTerminated.has(worker as object)) return;
    const active = processes.get(pid);
    if (
      active?.worker === worker
      && vforkLifetimes.phaseForChild(active) !== undefined
    ) {
      traceVforkMechanism("worker_crashed", `child=${pid}`);
    }
    const cause = classifiedFailureCauseOrFallback(err);
    const status = hostProcessFailureExitStatus(cause);
    finalize(
      status,
      cause,
      {
        source: "worker.onerror",
        message: `[kernel-worker] worker error pid=${pid}: ${err.message}`,
        trap: observeWasmIndirectCallTrap(err),
      },
    );
  });
  worker.on("exit", (code: number) => {
    // BrowserWorkerHandle synthesizes an "exit" event when the underlying
    // Worker dies via onerror or external terminate(). worker-main itself
    // never triggers this — it posts {type:"exit"} via postMessage instead.
    // Skip the synthesized event when we're the ones terminating (exec,
    // explicit exit/destroy/terminate_process); otherwise we'd tear down
    // kernel state for a process that's still alive in a new wasm worker.
    if (intentionallyTerminated.has(worker as object)) return;
    // BrowserWorkerHandle synthesizes code=1 from onerror; we already
    // finalized via the "error" handler above, so this is a no-op there.
    // If "exit" fires without a prior "error" (worker died via some path
    // we don't yet model), still treat it as a crash.
    if (exited) return;
    const status = hostProcessFailureExitStatus("workerLost");
    finalize(
      status,
      "workerLost",
      {
        source: "worker exit event",
        message:
          `[process-worker] pid=${pid} crashed ` +
          `(worker exit code=${code}, no exit message from wasm)`,
      },
    );
  });
  worker.on("message", (msg: unknown) => {
    const process = processes.get(pid);
    if (!process || process.worker !== worker) return;
    const m = msg as WorkerToHostMessage;
    // Worker equality above binds the exact realm; its PID and main-thread
    // discriminator complete the fence proof. A foreign or malformed ACK
    // cannot authorize retiring this image's memory or exec resources.
    if (m.type === "memory_quiescent" && m.pid === pid && m.tid === undefined) {
      // The browser entry emits this only after worker-main returns. Unlike
      // Browser Worker.terminate(), this is an exact-generation ownership
      // fence and can authorize dropping the allocator's strong reference.
      if (vforkLifetimes.phaseForChild(process) !== undefined) {
        traceVforkMechanism("memory_quiescent", `child=${pid}`);
      }
      generationObservations.mainQuiescent(process);
      process.workerQuiescence.settle();
    }
    if (m.type === "exec_retired" && m.pid === pid && m.tid === undefined) {
      process.execRetirement.settle();
    }
    if (intentionallyTerminated.has(worker as object)) return;
    // Payload lifecycle events must name this process, as on Node. Worker
    // identity alone cannot authenticate a foreign/missing payload PID.
    // Native Worker error/exit events above have no payload PID and keep
    // their independent exact-realm checks.
    if (m.type === "error" && m.pid === pid) {
      const trapReason = m.importFailureTrap ?? m.message;
      const cause = classifiedFailureCauseOrFallback(trapReason);
      const status = classifiedTrapExitStatus(trapReason) ?? -1;
      finalize(
        status,
        cause,
        {
          source: "worker-main error message",
          message: `[process-worker] ${m.message ?? "unknown error"}`,
          trap: m.wasmIndirectCallTrap,
        },
      );
    } else if (m.type === "exit" && m.pid === pid) {
      finalize(m.status ?? 0);
    } else if (m.type === "vm_interrupt_timer" && m.pid === pid) {
      handleVmInterruptTimer(m, pid, process);
    } else if (m.type === "fork_host_import") {
      dispatchForkHostImport(worker, m);
    } else if (m.type === "fork_resume_connect") {
      kernelWorker.connectForkResume(m);
    } else if (m.type === "fork_resume_module" && m.pid === pid) {
      kernelWorker.rememberForkResumeModule(process.programModule, m);
    }
  });
}

// ── Process lifecycle callbacks ──

async function handleFork(
  parentPid: number,
  childPid: number,
  mode: ProcessForkMode,
  parentMemory: WebAssembly.Memory,
  continuation: ForkContinuationContext,
  borrowedReplay?: ForkBorrowedReplayWorkspace,
  releaseCreatorAdmission?: () => void,
): Promise<number[]> {
  traceVforkMechanism(
    "dispatch",
    `mode=${mode} parent=${parentPid} child=${childPid}`,
  );
  if (mode === PROCESS_FORK_MODE_VFORK) {
    if (!borrowedReplay) {
      throw new VforkAddressSpaceBusyError(
        "vfork launch is missing its admitted replay workspace",
      );
    }
    return handleVfork(
      parentPid,
      childPid,
      parentMemory,
      continuation,
      borrowedReplay,
      releaseCreatorAdmission,
    );
  }
  if (releaseCreatorAdmission) {
    throw new Error("ordinary fork cannot release vfork creator admission");
  }
  if (borrowedReplay) {
    throw new Error("ordinary fork cannot borrow replay workspace");
  }
  return handleOrdinaryFork(
    parentPid,
    childPid,
    mode,
    parentMemory,
    continuation,
  );
}

async function containVforkAddressSpace(
  disposition: Extract<
    VforkLifetimeDisposition<ProcessInfo>,
    { kind: "contain-address-space" }
  >,
  childGeneration: ProcessInfo,
  parentPid: number,
): Promise<number[]> {
  const status = hostProcessFailureExitStatus("addressSpaceContained");
  reportHostDiagnostic({
    pid: parentPid,
    status,
    source: "vfork address-space containment",
    message:
      `[vfork] containing shared address space after ambiguous child `
      + `teardown for pid=${disposition.childPid}: ${
        formatError(disposition.cause)
      }`,
  });

  if (processes.get(disposition.childPid) === childGeneration) {
    await finishProcessExit(
      disposition.childPid,
      status,
      "addressSpaceContained",
      childGeneration.worker,
      "trap",
    );
  }
  if (processes.get(parentPid) === disposition.parentGeneration) {
    await finishProcessExit(
      parentPid,
      status,
      "addressSpaceContained",
      disposition.parentGeneration.worker,
      "trap",
    );
  }

  if (
    processes.get(disposition.childPid) === childGeneration
    || processes.get(parentPid) === disposition.parentGeneration
  ) {
    const error = new Error(
      `could not contain ambiguous vfork address space for parent=${parentPid} `
      + `child=${disposition.childPid}`,
      { cause: disposition.cause },
    );
    terminatePoisonedKernelWorker(error);
    throw error;
  }

  // WHY: rejecting onFork could roll back a child PID that already belongs to
  // a successful exec replacement. The original parent's exact channel is now
  // absent, so resolving cannot wake the parked vfork caller.
  return [];
}

async function finishVforkDisposition(
  disposition: VforkLifetimeDisposition<ProcessInfo>,
  childGeneration: ProcessInfo,
  parentPid: number,
): Promise<number[]> {
  if (disposition.kind === "return-error") {
    throw new VforkAddressSpaceBusyError(
      `vfork launch returned errno ${disposition.errno}`,
    );
  }
  if (disposition.kind === "contain-address-space") {
    return containVforkAddressSpace(disposition, childGeneration, parentPid);
  }
  traceVforkMechanism(
    "parent_released",
    `parent=${parentPid} child=${disposition.childPid}`,
  );
  return [childGeneration.channelOffset];
}

async function handleVfork(
  parentPid: number,
  childPid: number,
  parentMemory: WebAssembly.Memory,
  continuation: ForkContinuationContext,
  borrowedReplay: ForkBorrowedReplayWorkspace,
  releaseCreatorAdmission: (() => void) | undefined,
): Promise<number[]> {
  const parentInfo = processes.get(parentPid);
  if (!parentInfo || parentInfo.memory !== parentMemory) {
    throw new Error(`Unknown parent generation for pid ${parentPid}`);
  }
  if (vforkLifetimes.hasActiveAddressSpace(parentMemory)) {
    throw new VforkAddressSpaceBusyError();
  }
  if (
    borrowedReplay.prefixBytes <= 0
    || borrowedReplay.prefixBytes > FORK_SAVE_BUFFER_SIZE
    || borrowedReplay.scratchBytes < 0
    || borrowedReplay.scratchBytes > PAGE_SIZE
  ) {
    throw new VforkAddressSpaceBusyError(
      "vfork replay workspace exceeds one host control slot",
    );
  }

  const memoryStatsBefore = sampleProcessMemoryStats(
    vforkMechanismTraceEnabled,
    processMemoryAllocator,
  );
  const childMemoryLease = parentInfo.memoryLease.retainAlias();
  const memoryStatsAfterAlias = sampleProcessMemoryStats(
    vforkMechanismTraceEnabled,
    processMemoryAllocator,
  );
  let childMemoryLeaseConsumed = false;
  let workspaceAllocation: ReturnType<ThreadPageAllocator["allocate"]>;
  try {
    workspaceAllocation =
      parentInfo.threadAllocator.allocateHostControl(parentMemory);
  } catch (error) {
    childMemoryLease.release();
    throw new VforkAddressSpaceBusyError(
      `vfork control workspace is unavailable: ${formatError(error)}`,
    );
  }
  const workspaceOwnership: VforkWorkspaceOwnership = {
    allocator: parentInfo.threadAllocator,
    slotStartPage: workspaceAllocation.slotStartPage,
    released: false,
  };
  const childChannelOffset = workspaceAllocation.channelOffset;
  const childLayout = parentInfo.layout;
  const ptrWidth = parentInfo.ptrWidth;
  let childWorker: DeferredWorkerHandle | undefined;
  let childGeneration: ProcessInfo | undefined;
  let childExternrefGeneration: ForkExternrefGeneration | undefined;
  let childForkHostImports: ForkHostImportOwnerWorker | undefined;
  let registered = false;
  let lifetimeStarted = false;
  let lifetime: VforkLifetime<ProcessInfo> | undefined;
  const forkReplay = new ForkReplayGateCoordinator(
    `vfork child pid=${childPid}`,
  );

  try {
    const workspaceAddress = workspaceAllocation.slotStartPage * PAGE_SIZE;
    kernelWorker.reserveHostRegionAt(
      childPid,
      workspaceAddress,
      PAGES_PER_THREAD * PAGE_SIZE,
    );
    // See the launch-continuation retry note on the root spawn path.
    await retryKernelEntryResult(() =>
      kernelWorker.registerProcess(childPid, parentMemory, [childChannelOffset], {
        ptrWidth,
        maxAddr: childLayout.maxAddr,
        mmapBase: childLayout.mmapBase,
        borrowedAddressSpace: true,
        inheritedThreadSlot: continuation.slot,
      }));
    registered = true;
    // Inheritance refuses to start while another kernel entry holds the gate
    // (it throws before touching any state), and the caller cannot start the
    // child until it has run. Retry on a later host turn like registration
    // above, so gate contention delays the fork instead of failing it: under
    // a busy desktop (a bus daemon, a bar and their clients) a single refusal
    // surfaced in the guest as `fork: Cannot fork`.
    await retryKernelEntryResult(() =>
      kernelWorker.inheritProcessSharedMappings(parentPid, childPid));

    const forkBufAddr = continuation.forkBufAddr;
    const forkReplayContext: ForkReplayContext | undefined =
      continuation.kind === "thread"
        ? {
            fnPtr: continuation.fnPtr,
            argPtr: continuation.argPtr,
            forkBufAddr,
          }
        : parentInfo.forkReplayContext
          ? { ...parentInfo.forkReplayContext, forkBufAddr }
          : undefined;
    const externrefGrant =
      externrefProcessOwner.forkGenerationFromContinuation(
        parentInfo.externrefGeneration,
        childPid,
        parentMemory,
        ptrWidth,
        forkBufAddr,
      );
    childExternrefGeneration = externrefGrant.generation;
    let launchedWorker: DeferredWorkerHandle;
    const forkHostImports = forkHostImportOwnerRuntime.createWorker({
      pid: childPid,
      generationId: externrefGrant.generation.id,
      authorizeSender: () => {
        const current = processes.get(childPid);
        if (
          !current
          || current.worker !== launchedWorker
          || current.externrefGeneration !== externrefGrant.generation
        ) {
          throw new Error(
            `stale fork host-import sender for vfork child pid=${childPid}`,
          );
        }
      },
    });
    childForkHostImports = forkHostImports;
    const childInitData: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      syscallSubmit: kernelWorker.syscallSubmitModules(),
      forkResumeStatus: kernelWorker.forkResumeStatus(),
      retirementChecks: kernelWorker.retirementChecksModule(),
      forkResumeModules: kernelWorker.forkResumeModules(parentInfo.programModule),
      // It runs on the parent's memory and loader state.
      libraries: parentInfo.libraries,
      realtimeClock: kernelWorker.getWorkerRealtimeClock(),
      direct: kernelWorker.directAttachment(childPid, childPid, parentMemory),
      pid: childPid,
      programBytes: parentInfo.programBytes,
      programTemplateId: kernelWorker.wasmModules.programTemplateId(parentInfo.programBytes),
      programModule: parentInfo.programModule,
      memory: parentMemory,
      channelOffset: childChannelOffset,
      secureExec: await retryKernelEntryResult(() => kernelWorker.processSecureExec(childPid)),
      externrefGenerationId: externrefGrant.generation.id,
      forkHostImports: forkHostImports.init,
      isForkChild: true,
      forkMode: PROCESS_FORK_MODE_VFORK,
      forkMemoryOwnership: "borrowed",
      forkBufAddr,
      forkOwnerControlAddr:
        parentInfo.channelOffset - FORK_SAVE_BUFFER_SIZE,
      forkPrivatePrefixAddr:
        childChannelOffset - FORK_SAVE_BUFFER_SIZE,
      forkPrivatePrefixBytes: borrowedReplay.prefixBytes,
      forkScratchAddr: workspaceAllocation.controlOffset,
      forkScratchBytes: borrowedReplay.scratchBytes,
      forkReplayGate: forkReplay.gate,
      forkChildThreadFnPtr: forkReplayContext?.fnPtr,
      forkChildThreadArgPtr: forkReplayContext?.argPtr,
      ptrWidth,
      kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
      kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
      programArtifactPolicy: kernelWorker.programArtifactPolicy(parentInfo.programModule, parentInfo.programBytes),
    };

    childWorker = new DeferredWorkerHandle(() => {
      if (
        injectVforkWorkerStartFailure
        && !injectedVforkWorkerStartFailure
      ) {
        injectedVforkWorkerStartFailure = true;
        throw new Error("injected vfork Worker constructor failure");
      }
      return workerAdapter.createWorker(childInitData);
    });
    launchedWorker = childWorker;
    bindForkHostImports(childWorker, forkHostImports);
    childGeneration = {
      generation: allocateProcessGeneration(),
      memory: parentMemory,
      memoryLease: childMemoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      memoryRetirementSafe: true,
      framebufferExposed: false,
      programBytes: parentInfo.programBytes,
      programModule: parentInfo.programModule,
      libraries: childInitData.libraries ?? [],
      worker: childWorker,
      argv: parentInfo.argv,
      channelOffset: childChannelOffset,
      ptrWidth,
      secureExec: childInitData.secureExec,
      layout: childLayout,
      threadAllocator: threadAllocatorForLayout(
        childLayout, ptrWidth, childPid, parentInfo.threadAllocator.tlsRequirements,
      ),
      forkReplayContext,
      externrefGeneration: externrefGrant.generation,
      vforkWorkspace: workspaceOwnership,
    };
    if (memoryStatsBefore && memoryStatsAfterAlias) {
      traceVforkMechanism(
        "vfork_prepared",
        `mode=1 parent=${parentPid} child=${childPid} memory_identity=${
          childGeneration.memory === parentMemory ? "same" : "distinct"
        } live_memory_delta=${
          memoryStatsAfterAlias.liveMemories - memoryStatsBefore.liveMemories
        } alias_delta=${
          memoryStatsAfterAlias.liveAliases - memoryStatsBefore.liveAliases
        } parent_channel=${parentInfo.channelOffset} child_channel=${childChannelOffset} `
          + `owner_control=${childInitData.forkOwnerControlAddr} `
          + `child_prefix=${childInitData.forkPrivatePrefixAddr} `
          + `scratch=${childInitData.forkScratchAddr} `
          + `externref_parent=${parentInfo.externrefGeneration.id} `
          + `externref_child=${childGeneration.externrefGeneration.id}`,
      );
    }
    lifetime = vforkLifetimes.begin(
      parentPid,
      childPid,
      parentInfo,
      childGeneration,
    );
    lifetimeStarted = true;
    registerObservedProcess(childPid, childGeneration);
    // Host destroy can now sweep every alias even though onFork deliberately
    // remains pending to park the calling guest thread until exec/_exit.
    releaseCreatorAdmission?.();

    observeForkReplayWorker(
      forkReplay,
      launchedWorker,
      childPid,
      () => processes.get(childPid)?.worker === launchedWorker,
    );
    installProcessWorkerListeners(childWorker, childPid);
    let startFailure: unknown;
    const startDisposition = await retryKernelEntryResult(() =>
      kernelWorker.startProcessWorkerWhenRunnable(
        childPid,
        parentMemory,
        () => {
          vforkLifetimes.markChildMayAccessMemory(childGeneration!);
          traceVforkMechanism(
            "child_may_access_memory",
            `parent=${parentPid} child=${childPid}`,
          );
          try {
            launchedWorker.start();
          } catch (error) {
            startFailure = error;
            forkReplay.cancel(error);
            vforkLifetimes.requireAddressSpaceContainment(
              childGeneration!,
              error,
            );
            traceVforkMechanism(
              "worker_start_failed",
              `parent=${parentPid} child=${childPid}`,
            );
          }
        },
        () => {
          forkReplay.cancel(
            new Error(`Vfork child ${childPid} launch was cancelled`),
          );
          forkHostImports.close();
          void launchedWorker.terminate();
        },
      ),
    );
    if (startDisposition === "stale") {
      throw new VforkAddressSpaceBusyError(
        `Vfork child ${childPid} changed generation before Worker launch`,
      );
    }
    if (startDisposition === "dead") {
      forkReplay.cancel(
        new Error(`Vfork child ${childPid} exited before Worker launch`),
      );
      forkHostImports.close();
      sealProcessWorkerAbsence(childGeneration);
      await terminateTrackedWorker(childWorker);
      const signal = await retryKernelEntryResult(
        () => kernelWorker.finalizePendingChildTermination(childPid),
      );
      await awaitFinalizedProcessTeardown(
        childPid,
        signal > 0 ? signalExitStatus(signal) : 0,
        childWorker,
        undefined, // Rust already recorded this death.
        signal > 0 ? "signal" : "exit",
      );
      return finishVforkDisposition(
        await lifetime.completion,
        childGeneration,
        parentPid,
      );
    }

    try {
      await forkReplay.waitUntilReady();
    } catch (error) {
      const phase = vforkLifetimes.phaseForChild(childGeneration);
      if (phase === "starting") {
        sealProcessWorkerAbsence(childGeneration);
        const signal = await retryKernelEntryResult(
          () => kernelWorker.finalizePendingChildTermination(childPid),
        );
        await awaitFinalizedProcessTeardown(
          childPid,
          signal > 0 ? signalExitStatus(signal) : 0,
          childWorker,
          undefined, // Rust already recorded this death.
          signal > 0 ? "signal" : "exit",
        );
      } else if (phase === "borrowing" && startFailure === undefined) {
        await finishProcessExit(
          childPid,
          hostProcessFailureExitStatus("workerStartupFailed"),
          "workerStartupFailed",
          childWorker,
          "trap",
        );
      }
      return finishVforkDisposition(
        await lifetime.completion,
        childGeneration,
        parentPid,
      );
    }
    if (processes.get(childPid) !== childGeneration) {
      throw new Error(
        `Vfork child ${childPid} changed generation before replay commit`,
      );
    }
    if (!await retryKernelEntryResult(
      () => kernelWorker.shouldLaunchPendingChild(childPid),
    )) {
      throw new Error(`Vfork child ${childPid} exited before replay commit`);
    }
    forkReplay.commit();
    return finishVforkDisposition(
      await lifetime.completion,
      childGeneration,
      parentPid,
    );
  } catch (error) {
    if (childGeneration && lifetimeStarted) {
      const phase = vforkLifetimes.phaseForChild(childGeneration);
      if (phase === "borrowing") {
        vforkLifetimes.requireAddressSpaceContainment(childGeneration, error);
        return finishVforkDisposition(
          await lifetime!.completion,
          childGeneration,
          parentPid,
        );
      }
    }

    forkReplay.cancel(error);
    childForkHostImports?.close();
    if (childGeneration) sealProcessWorkerAbsence(childGeneration);
    if (childWorker) await terminateTrackedWorker(childWorker);
    if (childExternrefGeneration) {
      externrefProcessOwner.releaseGeneration(childExternrefGeneration);
    }
    if (childGeneration && registered) {
      const detachResult = await detachExactProcessGeneration({
        pid: childPid,
        generation: childGeneration,
        operation: "deactivate",
        retire: (commit) => {
          childMemoryLease.release();
          childMemoryLeaseConsumed = true;
          commit("quiescent");
        },
      });
      if (detachResult.status !== "released") {
        reportRetainedProcessGeneration(
          childPid,
          "vfork launch rollback",
          detachResult,
        );
      }
    }
    if (!childMemoryLeaseConsumed) childMemoryLease.release();
    if (!workspaceOwnership.released) {
      workspaceOwnership.released = true;
      workspaceOwnership.allocator.free(workspaceOwnership.slotStartPage);
    }
    if (childGeneration && lifetimeStarted) {
      vforkLifetimes.abortBeforeChildStart(childGeneration, 11);
    }
    throw error;
  }
}

async function handleOrdinaryFork(
  parentPid: number,
  childPid: number,
  mode: ProcessForkMode,
  parentMemory: WebAssembly.Memory,
  continuation: ForkContinuationContext,
): Promise<number[]> {
  unlaunchedChildren.add(childPid);
  // WHY: the clone below admits and copies in one synchronous step, so it
  // cannot wait inside the retirement throttle. admitWhenAvailable waits
  // for room first, while the calling thread stays parked in fork, and
  // runs the check and clone again if the backlog refills before them:
  // healthy fork churn then delays the fork instead of failing it with
  // EAGAIN, as exec already waits. The generation check and the clone
  // both run after the last yield.
  //
  // Teardown and compilation below yield too. A sibling exec may then
  // retire the parent's exact generation, so the committed fork must pass
  // retired-memory admission and capture its bytes before that first await.
  const { parentInfo, memoryStatsBeforeClone, childMemoryLease } =
    await processMemoryAllocator.admitWhenAvailable(
      parentMemory.buffer.byteLength,
      async () => {
        const parentInfo = processes.get(parentPid);
        if (!parentInfo || parentInfo.memory !== parentMemory) {
          throw new Error(`Unknown parent generation for pid ${parentPid}`);
        }
        const memoryStatsBeforeClone = sampleProcessMemoryStats(
          vforkMechanismTraceEnabled,
          processMemoryAllocator,
        );
        const childMemoryLease = processMemoryAllocator.hasAsyncMemoryFactory
          ? await processMemoryAllocator.acquireForkClone(
            parentMemory, parentInfo.ptrWidth, parentInfo.layout.maximumPages,
          )
          : acquireForkMemoryClone(
            processMemoryAllocator, parentMemory, parentInfo.ptrWidth, parentInfo.layout.maximumPages,
          );
        return { parentInfo, memoryStatsBeforeClone, childMemoryLease };
      },
    );
  const ptrWidth = parentInfo.ptrWidth;
  const childLayout = parentInfo.layout;
  const childMemory = childMemoryLease.memory;
  const memoryStatsAfterClone = sampleProcessMemoryStats(
    vforkMechanismTraceEnabled,
    processMemoryAllocator,
  );
  if (memoryStatsBeforeClone && memoryStatsAfterClone) {
    traceVforkMechanism(
      "fork_prepared",
      `mode=${mode} parent=${parentPid} child=${childPid} memory_identity=${
        childMemory === parentMemory ? "same" : "distinct"
      } live_memory_delta=${
        memoryStatsAfterClone.liveMemories - memoryStatsBeforeClone.liveMemories
      }`,
    );
  }
  const childChannelOffset = childLayout.channelOffset;
  let childWorker: DeferredWorkerHandle | undefined;
  let registered = false;
  let workerStartAttempted = false;
  let lifecycleTeardownStarted = false;
  let childGeneration: ProcessInfo | undefined;
  let childExternrefGeneration: ForkExternrefGeneration | undefined;
  let childForkHostImports: ForkHostImportOwnerWorker | undefined;
  const forkReplay = new ForkReplayGateCoordinator(
    `fork child pid=${childPid}`,
  );
  try {
    await waitForProcessTeardowns();
    if (!await retryKernelEntryResult(
      () => kernelWorker.shouldLaunchPendingChild(childPid),
    )) {
      childMemoryLease.release();
      return [];
    }

    // Everything after acquire is one transaction. A copy, registration,
    // allocator, DeferredWorker, or listener failure must not strand the
    // backing outside explicit lease ownership.
    prepareChannel(childMemory, childChannelOffset);

    // See the launch-continuation retry note on the root spawn path. This
    // fork-child registration raced dinit/php-fpm boot traffic in practice
    // (KernelReentrantEntryError → spurious fork failure).
    await retryKernelEntryResult(() =>
      kernelWorker.registerProcess(childPid, childMemory, [childChannelOffset], {
        ptrWidth,
        maxAddr: childLayout.maxAddr,
        mmapBase: childLayout.mmapBase,
        inheritedThreadSlot: continuation.slot,
      }));
    registered = true;
    // Inheritance refuses to start while another kernel entry holds the gate
    // (it throws before touching any state), and the caller cannot start the
    // child until it has run. Retry on a later host turn like registration
    // above, so gate contention delays the fork instead of failing it: under
    // a busy desktop (a bus daemon, a bar and their clients) a single refusal
    // surfaced in the guest as `fork: Cannot fork`.
    await retryKernelEntryResult(() =>
      kernelWorker.inheritProcessSharedMappings(parentPid, childPid));

    const activeForkBufAddr = continuation.forkBufAddr;
    const forkReplayContext: ForkReplayContext | undefined =
      continuation.kind === "thread"
        ? {
            fnPtr: continuation.fnPtr,
            argPtr: continuation.argPtr,
            forkBufAddr: activeForkBufAddr,
          }
        : parentInfo.forkReplayContext
          ? { ...parentInfo.forkReplayContext, forkBufAddr: activeForkBufAddr }
          : undefined;
    const forkBufAddr = activeForkBufAddr;
    const externrefGrant =
      externrefProcessOwner.forkGenerationFromContinuation(
        parentInfo.externrefGeneration,
        childPid,
        parentMemory,
        ptrWidth,
        forkBufAddr,
      );
    childExternrefGeneration = externrefGrant.generation;
    let launchedWorker: DeferredWorkerHandle;
    const forkHostImports = forkHostImportOwnerRuntime.createWorker({
      pid: childPid,
      generationId: externrefGrant.generation.id,
      authorizeSender: () => {
        const current = processes.get(childPid);
        if (
          !current
          || current.worker !== launchedWorker
          || current.externrefGeneration !== externrefGrant.generation
        ) {
          throw new Error(
            `stale fork host-import sender for child pid=${childPid}`,
          );
        }
      },
    });
    childForkHostImports = forkHostImports;
    const childInitData: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      syscallSubmit: kernelWorker.syscallSubmitModules(),
      forkResumeStatus: kernelWorker.forkResumeStatus(),
      retirementChecks: kernelWorker.retirementChecksModule(),
      forkResumeModules: kernelWorker.forkResumeModules(parentInfo.programModule),
      libraries: kernelWorker.sharedLibraries.forFork(parentInfo.programModule, parentInfo.libraries),
      realtimeClock: kernelWorker.getWorkerRealtimeClock(),
      direct: kernelWorker.directAttachment(childPid, childPid, childMemory),
      pid: childPid,
      programBytes: parentInfo.programBytes,
      programTemplateId: kernelWorker.wasmModules.programTemplateId(parentInfo.programBytes),
      programModule: parentInfo.programModule,
      memory: childMemory,
      channelOffset: childChannelOffset,
      secureExec: await retryKernelEntryResult(() => kernelWorker.processSecureExec(childPid)),
      externrefGenerationId: externrefGrant.generation.id,
      forkHostImports: forkHostImports.init,
      isForkChild: true,
      forkMode: mode,
      forkBufAddr,
      forkReplayGate: forkReplay.gate,
      forkChildThreadFnPtr: forkReplayContext?.fnPtr,
      forkChildThreadArgPtr: forkReplayContext?.argPtr,
      // A vfork child's capture root lives in its own slot, not the copied
      // process anchor (which still names the parked parent's root).
      forkLaunchRootFromCaller: vforkLifetimes.isActiveBorrower(parentInfo),
      ptrWidth,
      kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
      kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
      programArtifactPolicy: kernelWorker.programArtifactPolicy(parentInfo.programModule, parentInfo.programBytes),
    };

    childWorker = new DeferredWorkerHandle(
      () => workerAdapter.createWorker(childInitData),
    );
    const worker = childWorker;
    launchedWorker = worker;
    bindForkHostImports(worker, forkHostImports);
    childGeneration = {
      generation: allocateProcessGeneration(),
      memory: childMemory,
      memoryLease: childMemoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      memoryRetirementSafe: true,
      framebufferExposed: false,
      programBytes: parentInfo.programBytes,
      programModule: parentInfo.programModule,
      libraries: childInitData.libraries ?? [],
      worker,
      argv: parentInfo.argv,
      channelOffset: childChannelOffset,
      ptrWidth,
      secureExec: childInitData.secureExec,
      layout: childLayout,
      threadAllocator: threadAllocatorForLayout(
        childLayout, ptrWidth, childPid, parentInfo.threadAllocator.tlsRequirements,
      ),
      forkReplayContext,
      externrefGeneration: externrefGrant.generation,
    };
    registerObservedProcess(childPid, childGeneration);

    observeForkReplayWorker(
      forkReplay,
      launchedWorker,
      childPid,
      () => processes.get(childPid)?.worker === launchedWorker,
      true,
    );
    installProcessWorkerListeners(worker, childPid);
    const startDisposition = await retryKernelEntryResult(() =>
      kernelWorker.startProcessWorkerWhenRunnable(
        childPid,
        childMemory,
        () => {
          workerStartAttempted = true;
          try {
            worker.start();
          } catch (startError) {
            // The parent is still parked in fork(): fail the fork itself
            // rather than return a child that never ran. The rollback below
            // reports this as a Worker startup failure, which the kernel
            // answers with EAGAIN (`runtime_core::fork::launch_errno`).
            forkReplay.cancel(new ForkReplayWorkerStartupError(
              `Fork child ${childPid} Worker could not start: ${formatError(startError)}`,
              { cause: startError },
            ));
            throw startError;
          }
        },
        () => {
          forkReplay.cancel(
            new Error(
              `Fork child ${childPid} launch was cancelled before replay readiness`,
            ),
          );
          forkHostImports.close();
          void launchedWorker.terminate();
        },
        // The cancelled replay above carries the failure to the fork
        // rollback, so the kernel need not treat it as a fault.
        () => true,
      ),
    );
    if (startDisposition === "stale") {
      throw new Error(`Fork child ${childPid} changed generation before Worker launch`);
    }
    if (startDisposition === "dead") {
      forkReplay.cancel(
        new Error(`Fork child ${childPid} exited before Worker launch`),
      );
      forkHostImports.close();
      sealProcessWorkerAbsence(childGeneration!);
      await terminateTrackedWorker(worker);
      const signal = await retryKernelEntryResult(
        () => kernelWorker.finalizePendingChildTermination(childPid),
      );
      lifecycleTeardownStarted = true;
      await awaitFinalizedProcessTeardown(
        childPid,
        signal > 0 ? signalExitStatus(signal) : 0,
        worker,
      );
      return [];
    }
    await forkReplay.waitUntilReady();
    forkReplay.throwIfCancelled();
    if (processes.get(childPid)?.worker !== launchedWorker) {
      throw new Error(
        `Fork child ${childPid} changed generation before replay commit`,
      );
    }
    const mayLaunch = await retryKernelEntryResult(
      () => kernelWorker.shouldLaunchPendingChild(childPid),
    );
    forkReplay.throwIfCancelled();
    if (!mayLaunch) {
      // Rust may deliver a fatal signal after reconstruction but before commit.
      // Exit retains the waitable child and owns exact-generation retirement.
      childForkHostImports?.close();
      const signal = await retryKernelEntryResult(
        () => kernelWorker.finalizePendingChildTermination(childPid),
      );
      forkReplay.throwIfCancelled();
      if (signal < 0) {
        throw new Error(`Cannot confirm exited fork child ${childPid} before replay commit`);
      }
      lifecycleTeardownStarted = true;
      await awaitFinalizedProcessTeardown(
        childPid,
        signal > 0 ? signalExitStatus(signal) : 0,
        launchedWorker,
      );
      return [];
    }
    // WHY: keep the child blocked inside its inherited fork import until the
    // exact fresh Worker generation proves reconstruction completed. onFork
    // resolves only after the shared gate is committed.
    forkReplay.commit();
  } catch (error) {
    if (await waitForForkReplayRetirement(forkReplay, error)) return [];
    if (lifecycleTeardownStarted) throw error;
    const mainNeverCreated = childGeneration
      ? sealProcessWorkerAbsence(childGeneration)
      : !workerStartAttempted;
    forkReplay.cancel(error);
    childForkHostImports?.close();
    if (childWorker) await terminateTrackedWorker(childWorker);
    if (childExternrefGeneration) {
      externrefProcessOwner.releaseGeneration(childExternrefGeneration);
    }
    const generation = childGeneration ?? {
      memory: childMemory,
      memoryLease: childMemoryLease,
    };
    const detachResult = await detachExactProcessGeneration({
      pid: childPid,
      generation,
      operation: registered ? "deactivate" : "none",
      retire: async (commit) => {
        const framebufferReleased = childGeneration
          ? await releaseMainFramebufferGeneration(childPid, childGeneration)
          : true;
        if (!mainNeverCreated || !framebufferReleased) {
          childMemoryLease.releaseAfterForcedTermination();
        } else {
          childMemoryLease.release();
        }
        commit(!mainNeverCreated || !framebufferReleased ? "forced" : "quiescent");
      },
    });
    if (detachResult.status !== "released") {
      reportRetainedProcessGeneration(
        childPid,
        "fork rollback",
        detachResult,
      );
    }
    throw error;
  }

  return [childChannelOffset];
}

async function handleExec(
  request: PreparedExecLaunchRequest,
): Promise<number | PreparedExecLaunchPlan> {
  const {
    pid,
    targetBytes: bytes,
    targetModule: programModule,
    argv: launchArgv,
    envp,
    diagnosticPath,
  } = request;
  const initiatingInfo = processes.get(pid);
  if (!initiatingInfo) return -3; // ESRCH
  const vforkBorrower = vforkLifetimes.isActiveBorrower(initiatingInfo);
  // Preallocate the replacement address space before the irreversible commit.
  const ptrWidth = detectPtrWidth(bytes);
  const metadataResult = kernelWorker.validateExecMetadata(
    launchArgv,
    envp,
    initiatingInfo.ptrWidth,
  );
  if (metadataResult < 0) return metadataResult;
  let prepared: Awaited<ReturnType<typeof createFreshProcessMemory>>;
  try {
    prepared = await createFreshProcessMemory(
      pid,
      bytes,
      ptrWidth,
      maxPages,
      {
        operation: "exec",
        path: diagnosticPath,
        argv: launchArgv,
      },
    );
  } catch (error) {
    if (error instanceof ProcessMemoryRetirementBacklogError) return -11;
    if (error instanceof ProcessMemoryCapacityError) return -12;
    throw error;
  }
  let preparedTransferred = false;
  let preparedLeaseConsumed = false;
  let replacementRegistered = false;
  let replacementStartAttempted = false;
  let oldMemoryRetirementSafe = false;
  let initiatingLeaseConsumed = false;

  // Resolution/compilation yielded to the event loop. Another exec may have
  // replaced the host execution generation for this persistent PID; a stale
  // continuation must not commit exec state against it.
  const isInitiatingExecGeneration = () =>
    processes.get(pid) === initiatingInfo
    && !kernelWorker.isExecHandoffActive(pid);
  const executionState = await retryKernelEntryResultForGeneration(
    isInitiatingExecGeneration,
    () => kernelWorker.isProcessExecutionActive(pid),
  );
  if (executionState.status === "stale" || !executionState.value) {
    prepared.memoryLease.release();
    return -3; // ESRCH
  }
  const addressSpaceState = await retryKernelEntryResultForGeneration(
    isInitiatingExecGeneration,
    () => kernelWorker.prepareAddressSpaceForExec(pid),
  );
  if (addressSpaceState.status === "stale") {
    prepared.memoryLease.release();
    return -3; // ESRCH
  }
  const addressSpaceResult = addressSpaceState.value;
  if (addressSpaceResult < 0) {
    prepared.memoryLease.release();
    return addressSpaceResult;
  }
  let replacementWorker: WorkerHandle | undefined;
  let replacementExternrefGeneration: ForkExternrefGeneration | undefined;
  let replacementForkHostImports: ForkHostImportOwnerWorker | undefined;
  let launchPlanState: "ready" | "discarded" | "started" = "ready";
  const onCommitFailure = (commitResult?: number): void => {
    if (launchPlanState !== "ready") return;
    launchPlanState = "discarded";
    try {
      prepared.memoryLease.release();
      preparedLeaseConsumed = true;
    } catch {
      // Preserve the kernel's authoritative commit result.
    }
    if (
      commitResult !== undefined
      && commitResult < 0
      && vforkBorrower
      && vforkLifetimes.phaseForChild(initiatingInfo) !== undefined
    ) {
      vforkLifetimes.noteFailedExec(initiatingInfo, -commitResult);
    }
  };
  const startAfterCommit = async (): Promise<number> => {
    if (launchPlanState !== "ready") {
      throw new Error(`Exec launch plan for pid ${pid} was already consumed`);
    }
    launchPlanState = "started";
    try {
      vmInterruptTimers.clear(pid, initiatingInfo);

      // Wake the exact old execution generation through the existing internal
      // SIGKILL path. worker-main recognizes the exec-retire marker, skips
      // SYS_EXIT for the persistent PID, returns, and lets worker-entry publish
      // the only browser-safe memory ownership fence.
      // Suppress ordinary crash/exit finalizers before the first retirement
      // wake. The persistent PID is already past exec's commit point, so an
      // error from the discarded generation must never kill the replacement.
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
      }
      for (const thread of threadWorkers.get(pid) ?? []) {
        intentionallyTerminated.add(thread.worker as object);
      }
      // Commit wakes the old mailboxes while it already owns the kernel entry.
      // No Worker message can dispatch until this synchronous continuation
      // marks every old Worker intentional and consumes the host-owned result.
      const transition = kernelWorker.takeCommittedExecTransition(
        pid,
        initiatingInfo.memory,
      );
      const secureExec = transition.secureExec;
      const mainRetirementStarted = transition.retiredChannelOffsets.has(
        initiatingInfo.channelOffset,
      );
      threadedProcessPids.delete(pid);
      if (!kernelWorker.prepareProcessForExec(pid, initiatingInfo.memory)) {
        throw new Error(`Exec pid ${pid} changed generation during commit`);
      }
      replacementExternrefGeneration = externrefProcessOwner.replaceGeneration(
        initiatingInfo.externrefGeneration,
      );

      if (transition.addressSpaceResult < 0) {
        throw new Error("failed to detach the discarded address space");
      }

      const [mainQuiescent, threadsQuiescent] = await Promise.all([
        mainRetirementStarted || sealProcessWorkerAbsence(initiatingInfo)
          ? waitForProcessWorkerRetirement(initiatingInfo, EXEC_WORKER_RETIREMENT_WAIT_MS, true)
          : Promise.resolve(false),
        terminateThreadWorkers(pid, true),
      ]);
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
        forkHostImportsByWorker.get(initiatingInfo.worker as object)?.close();
        await initiatingInfo.worker.terminate().catch(() => {});
      }
      if (mainQuiescent) {
        // Thread fences retire their own exact listeners during slot reclaim.
        // Settle the main channel independently so one unresponsive sibling
        // cannot retain an otherwise finished waitAsync closure.
        await kernelWorker.settleRetiredChannelListeners(
          pid,
          initiatingInfo.memory,
          initiatingInfo.channelOffset,
        );
      }
      const mainFramebufferReleased =
        await releaseMainFramebufferGeneration(pid, initiatingInfo);
      oldMemoryRetirementSafe =
        mainQuiescent
        && threadsQuiescent
        && initiatingInfo.memoryRetirementSafe
        && mainFramebufferReleased;

      // DIAGNOSTIC: track pid → exec path so the sysprof dump can name
      // each pid (otherwise the table is just opaque numbers).
      {
        const g = globalThis as { __pidMap?: Map<number, string> };
        if (!g.__pidMap) g.__pidMap = new Map();
        g.__pidMap.set(pid, diagnosticPath);
      }
      const {
        memory: newMemory,
        memoryLease: newMemoryLease,
        layout: newLayout,
        threadAllocator: newThreadAllocator,
      } = prepared;
      const newChannelOffset = newLayout.channelOffset;
      // See the launch-continuation retry note on the root spawn path.
      const handoffExitSignal = await retryKernelEntryResult(() => {
        const signal = kernelWorker.finalizeExecHandoffTermination(pid);
        if (signal > 0) return signal;
        kernelWorker.registerProcess(pid, newMemory, [newChannelOffset], {
          preserveProcessState: true,
          ptrWidth,
          metadataPtrWidth: initiatingInfo.ptrWidth,
          brkBase: newLayout.brkBase,
          mmapBase: newLayout.mmapBase,
          maxAddr: newLayout.maxAddr,
          // Refresh kernel-owned argv/environment for procfs and kernel APIs.
          argv: launchArgv,
          env: envp,
        });
        return 0;
      });
      if (handoffExitSignal > 0) {
        prepared.memoryLease.release();
        preparedLeaseConsumed = true;
        externrefProcessOwner.releaseGeneration(
          replacementExternrefGeneration,
        );
        replacementExternrefGeneration = undefined;
        await awaitFinalizedProcessTeardown(
          pid,
          signalExitStatus(handoffExitSignal),
          initiatingInfo.worker,
          undefined, // Rust already recorded this death.
          "signal",
        );
        return 0;
      }
      replacementRegistered = true;
      replacementForkHostImports = forkHostImportOwnerRuntime.createWorker({
        pid,
        generationId: replacementExternrefGeneration.id,
        authorizeSender: () => {
          const current = processes.get(pid);
          if (
            !replacementWorker
            || !current
            || current.worker !== replacementWorker
            || current.externrefGeneration !== replacementExternrefGeneration
          ) {
            throw new Error(`stale fork host-import sender for exec pid=${pid}`);
          }
        },
      });

      const startupPermit = createProcessWorkerStartupPermit();
      const libraries = kernelWorker.sharedLibraries.forProgram(programModule);
      const execInitData: CentralizedWorkerInitMessage = {
        type: "centralized_init",
        syscallSubmit: kernelWorker.syscallSubmitModules(),
        forkResumeStatus: kernelWorker.forkResumeStatus(),
        retirementChecks: kernelWorker.retirementChecksModule(),
        forkResumeModules: kernelWorker.forkResumeModules(programModule),
        libraries,
        realtimeClock: kernelWorker.getWorkerRealtimeClock(),
        direct: kernelWorker.directAttachment(pid, pid, newMemory),
        statLeaseBinding: kernelWorker.createStatLeaseBinding(pid, newMemory, ptrWidth, programModule),
        pid,
        startupPermit,
        programBytes: bytes,
        programTemplateId: kernelWorker.wasmModules.programTemplateId(bytes),
        programModule,
        memory: newMemory,
        channelOffset: newChannelOffset,
        secureExec,
        externrefGenerationId: replacementExternrefGeneration.id,
        forkHostImports: replacementForkHostImports.init,
        argv: launchArgv,
        env: envp,
        ptrWidth,
        kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
        kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
        programArtifactPolicy: kernelWorker.programArtifactPolicy(programModule, bytes),
      };

      replacementWorker = new DeferredWorkerHandle(() => {
        if (
          injectExecWorkerConstructionFailure
          && !injectedExecWorkerConstructionFailure
        ) {
          injectedExecWorkerConstructionFailure = true;
          const initialPostFailureData = { ...execInitData };
          Object.defineProperty(
            initialPostFailureData,
            "__kandeloTestInitialPostFailure",
            {
              enumerable: true,
              get: () => {
                throw new Error("injected exec Worker construction failure");
              },
            },
          );
          return workerAdapter.createWorker(initialPostFailureData);
        }
        if (
          envp.some(value => processMetadataText(value) === "KANDELO_TEST_EXEC_WORKER_CONSTRUCTION_FAILURE=once")
          && !injectedExecWorkerConstructionFailure
        ) {
          injectedExecWorkerConstructionFailure = true;
          throw new Error("injected exec Worker construction failure");
        }
        return workerAdapter.createWorker(execInitData);
      });
      bindForkHostImports(replacementWorker, replacementForkHostImports);

      // Clear cached thread module — the new program binary is different
      threadModuleCache.delete(pid);

      const replacementGeneration: ProcessInfo = {
        generation: allocateProcessGeneration(),
        memory: newMemory,
        memoryLease: newMemoryLease,
        startupPermit,
        workerQuiescence: createWorkerQuiescence(),
        execRetirement: createWorkerQuiescence(),
        memoryRetirementSafe: true,
        framebufferExposed: false,
        programBytes: bytes,
        programModule,
        libraries,
        worker: replacementWorker,
        argv: launchArgv,
        channelOffset: newChannelOffset,
        ptrWidth,
        secureExec,
        layout: newLayout,
        threadAllocator: newThreadAllocator,
        externrefGeneration: replacementExternrefGeneration,
      };
      registerObservedProcess(pid, replacementGeneration);
      preparedTransferred = true;

      await retireSupersededExecGeneration(
        processGenerationDetaches, pid, initiatingInfo, oldMemoryRetirementSafe,
      );
      initiatingLeaseConsumed = true;

      // Wire post-exec error/exit handling. The handleFork listener (on the
      // pre-exec worker) is gone with the terminated worker; without re-arming
      // here, a wasm trap in the exec'd binary leaves waitpid blocked forever.
      installProcessWorkerListeners(replacementWorker, pid);
      const startDisposition = await retryKernelEntryResult(() =>
        kernelWorker.startProcessWorkerWhenRunnable(
          pid,
          newMemory,
          () => {
            replacementStartAttempted = true;
            if (!(replacementWorker as DeferredWorkerHandle).start()) {
              throw new Error(`Exec replacement Worker for pid ${pid} was cancelled`);
            }
            if (
              vforkBorrower
              && vforkLifetimes.phaseForChild(initiatingInfo) !== undefined
            ) {
              completeVforkGenerationTeardown(
                initiatingInfo,
                oldMemoryRetirementSafe && initiatingLeaseConsumed,
                "exec",
                new Error(
                  `vfork child ${pid} exec retired without exact browser ownership`,
                ),
              );
            }
          },
          () => {
            replacementForkHostImports?.close();
            void replacementWorker?.terminate();
          },
          (error) => {
            if (
              vforkBorrower
              && vforkLifetimes.phaseForChild(initiatingInfo) !== undefined
            ) {
              completeVforkGenerationTeardown(
                initiatingInfo,
                oldMemoryRetirementSafe && initiatingLeaseConsumed,
                "trap",
                error,
              );
            }
            // The old image is gone, so the process cannot resume it: the
            // refused replacement start ends the process (SIGKILL).
            return failProcessWorkerStart(
              pid,
              replacementWorker as DeferredWorkerHandle,
              "exec post-commit transition",
              error,
            );
          },
        ),
      );
      if (startDisposition === "stale") {
        throw new Error(`Exec pid ${pid} changed generation before Worker launch`);
      }
      if (startDisposition === "dead") {
        replacementForkHostImports.close();
        // Seal the exact local handle before accepting absence. The numeric
        // PID may already name a replacement after the preflight await.
        sealProcessWorkerAbsence(replacementGeneration);
        kernelWorker.finishProcessExecHandoff(pid);
        const signal = await retryKernelEntryResult(
          () => kernelWorker.finalizeExecHandoffTermination(pid),
        );
        if (vforkBorrower) {
          completeVforkGenerationTeardown(
            initiatingInfo,
            oldMemoryRetirementSafe,
            "exec",
            new Error(
              `vfork child ${pid} exec retired without exact browser ownership`,
            ),
          );
        }
        await awaitFinalizedProcessTeardown(
          pid,
          signal > 0 ? signalExitStatus(signal) : 0,
          replacementWorker,
          undefined, // Rust already recorded this death.
          signal > 0 ? "signal" : "exit",
        );
        return 0;
      }
      kernelWorker.finishProcessExecHandoff(pid);
      return 0;
    } catch (err) {
      replacementForkHostImports?.close();
      if (replacementExternrefGeneration) {
        externrefProcessOwner.releaseGeneration(replacementExternrefGeneration);
        replacementExternrefGeneration = undefined;
      }
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
      }
      threadedProcessPids.delete(pid);
      try {
        const failedGenerationMemory =
          preparedTransferred || replacementRegistered
            ? prepared.memoryLease.memory
            : initiatingInfo.memory;
        kernelWorker.prepareProcessForExec(pid, failedGenerationMemory);
      } catch {
        // Continue with best-effort process death below.
      }
      if (replacementWorker && processes.get(pid)?.worker !== replacementWorker) {
        await terminateTrackedWorker(replacementWorker);
      }
      if (!preparedTransferred && !preparedLeaseConsumed) {
        const replacementGeneration = {
          memory: prepared.memoryLease.memory,
          memoryLease: prepared.memoryLease,
        };
        const detachResult = await detachExactProcessGeneration({
          pid,
          generation: replacementGeneration,
          operation: replacementRegistered ? "deactivate" : "none",
          retire: (commit) => {
            if (replacementStartAttempted) {
              prepared.memoryLease.releaseAfterForcedTermination();
            } else {
              prepared.memoryLease.release();
            }
            commit(replacementStartAttempted ? "forced" : "quiescent");
          },
        });
        if (detachResult.status === "released") {
          preparedLeaseConsumed = true;
        } else {
          reportRetainedProcessGeneration(
            pid,
            "exec replacement rollback",
            detachResult,
            hostProcessFailureExitStatus("execTransitionFailed"),
          );
        }
      }
      if (preparedTransferred && !initiatingLeaseConsumed) {
        await retireSupersededExecGeneration(
          processGenerationDetaches, pid, initiatingInfo, oldMemoryRetirementSafe,
        );
        initiatingLeaseConsumed = true;
      }
      if (
        vforkBorrower
        && preparedTransferred
        && vforkLifetimes.phaseForChild(initiatingInfo) !== undefined
      ) {
        completeVforkGenerationTeardown(
          initiatingInfo,
          oldMemoryRetirementSafe && initiatingLeaseConsumed,
          "trap",
          err,
        );
      }

      const message = formatError(err);
      try {
        reportHostDiagnostic({
          pid,
          status: hostProcessFailureExitStatus("execTransitionFailed"),
          source: "exec post-commit transition",
          message: `[exec] post-commit transition failed: ${message}`,
        });
      } catch {
        // A closed host port must not prevent kernel-side reap.
      }
      try { kernelWorker.notifyHostProcessCrashed(pid, "execTransitionFailed"); } catch { /* best-effort */ }
      handleExit(pid, hostProcessFailureExitStatus("execTransitionFailed"), "execTransitionFailed");
      return 0;
    }
  };
  return { onCommitFailure, startAfterCommit };
}

/**
 * Exec an ordinary process into a memory group. Mirrors the Node entry's
 * `handleJoinExec`: the outgoing ordinary image retires exactly as an
 * ordinary exec retires it, and the committed image then starts as a root of
 * the group the kernel decided, in the same process. A refusal before commit
 * returns to the caller; a failure after it ends the process by signal.
 */
async function handleJoinExec(
  request: PreparedExecLaunchRequest,
): Promise<number | PreparedExecLaunchPlan> {
  const {
    pid,
    targetBytes: bytes,
    targetModule: programModule,
    argv: launchArgv,
    envp,
    memoryGroup,
  } = request;
  const initiatingInfo = processes.get(pid);
  const session = groupedSession;
  if (!initiatingInfo || !session || memoryGroup === undefined) return -3; // ESRCH
  // A vfork child borrows its parent's address space; the kernel admits none
  // to a group. Refuse here too so no commit is attempted.
  if (vforkLifetimes.isActiveBorrower(initiatingInfo)) return -95; // EOPNOTSUPP
  const metadataResult = kernelWorker.validateExecMetadata(launchArgv, envp, initiatingInfo.ptrWidth);
  if (metadataResult < 0) return metadataResult;

  const isInitiatingExecGeneration = () =>
    processes.get(pid) === initiatingInfo
    && !kernelWorker.isExecHandoffActive(pid);
  const executionState = await retryKernelEntryResultForGeneration(
    isInitiatingExecGeneration,
    () => kernelWorker.isProcessExecutionActive(pid),
  );
  if (executionState.status === "stale" || !executionState.value) return -3; // ESRCH
  const addressSpaceState = await retryKernelEntryResultForGeneration(
    isInitiatingExecGeneration,
    () => kernelWorker.prepareAddressSpaceForExec(pid),
  );
  if (addressSpaceState.status === "stale") return -3; // ESRCH
  if (addressSpaceState.value < 0) return addressSpaceState.value;

  let launchPlanState: "ready" | "discarded" | "started" = "ready";
  const onCommitFailure = (): void => {
    if (launchPlanState === "ready") launchPlanState = "discarded";
  };
  const startAfterCommit = async (): Promise<number> => {
    if (launchPlanState !== "ready") {
      throw new Error(`Exec launch plan for pid ${pid} was already consumed`);
    }
    launchPlanState = "started";
    let oldMemoryRetirementSafe = false;
    let initiatingGenerationRetired = false;
    const retireInitiatingGeneration = async (): Promise<void> => {
      if (initiatingGenerationRetired) return;
      initiatingGenerationRetired = true;
      // The ordinary generation no longer owns this pid's execution. Remove
      // it from the ordinary map before its Memory is released, so no later
      // lookup treats the persistent pid as an ordinary image.
      if (processes.get(pid) === initiatingInfo) {
        processes.delete(pid);
        kernelWorker.wasmModules.released(initiatingInfo.programModule);
        kernelWorker.sharedLibraries.released(initiatingInfo.libraries);
      }
      threadModuleCache.delete(pid);
      externrefProcessOwner.releaseGeneration(initiatingInfo.externrefGeneration);
      await retireSupersededExecGeneration(
        processGenerationDetaches, pid, initiatingInfo, oldMemoryRetirementSafe,
      );
    };
    try {
      vmInterruptTimers.clear(pid, initiatingInfo);
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
      }
      for (const thread of threadWorkers.get(pid) ?? []) {
        intentionallyTerminated.add(thread.worker as object);
      }
      // Commit wakes the old mailboxes while it already owns the kernel
      // entry; consume the host-owned result before any Worker message runs.
      const transition = kernelWorker.takeCommittedExecTransition(pid, initiatingInfo.memory);
      const secureExec = transition.secureExec;
      const mainRetirementStarted = transition.retiredChannelOffsets.has(initiatingInfo.channelOffset);
      threadedProcessPids.delete(pid);
      if (!kernelWorker.prepareProcessForExec(pid, initiatingInfo.memory)) {
        throw new Error(`Exec pid ${pid} changed generation during commit`);
      }
      if (transition.addressSpaceResult < 0) {
        throw new Error("failed to detach the discarded address space");
      }
      const [mainQuiescent, threadsQuiescent] = await Promise.all([
        mainRetirementStarted || sealProcessWorkerAbsence(initiatingInfo)
          ? waitForProcessWorkerRetirement(initiatingInfo, EXEC_WORKER_RETIREMENT_WAIT_MS, true)
          : Promise.resolve(false),
        terminateThreadWorkers(pid, true),
      ]);
      if (initiatingInfo.worker) {
        forkHostImportsByWorker.get(initiatingInfo.worker as object)?.close();
        await initiatingInfo.worker.terminate().catch(() => {});
      }
      if (mainQuiescent) {
        await kernelWorker.settleRetiredChannelListeners(
          pid,
          initiatingInfo.memory,
          initiatingInfo.channelOffset,
        );
      }
      const mainFramebufferReleased = await releaseMainFramebufferGeneration(pid, initiatingInfo);
      oldMemoryRetirementSafe =
        mainQuiescent
        && threadsQuiescent
        && initiatingInfo.memoryRetirementSafe
        && mainFramebufferReleased;
      const handoffExitSignal = await retryKernelEntryResult(
        () => kernelWorker.finalizeExecHandoffTermination(pid),
      );
      if (handoffExitSignal > 0) {
        await awaitFinalizedProcessTeardown(
          pid,
          signalExitStatus(handoffExitSignal),
          initiatingInfo.worker,
          undefined, // Rust already recorded this death.
          "signal",
        );
        return 0;
      }

      // The group admits this exact committed image, constructs its backing
      // if this is its first launch, and starts the root Worker.
      await session.launch(pid, memoryGroup, bytes, programModule, launchArgv, envp,
        maxPages, defaultThreadSlots, secureExec, true, true);
      kernelWorker.finishProcessExecHandoff(pid);
      await retireInitiatingGeneration();
      return 0;
    } catch (err) {
      // The commit point is behind us and the old image is not runnable. A
      // kernel refusal here (the group filled or was sealed after the
      // decision, or its backing could not be constructed) or a host failure
      // ends the process by signal, as an ordinary exec's post-commit
      // failure does.
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
      }
      threadedProcessPids.delete(pid);
      try {
        kernelWorker.prepareProcessForExec(pid, initiatingInfo.memory);
      } catch {
        // Continue with best-effort process death below.
      }
      try { await retireInitiatingGeneration(); } catch { /* the death below still reports */ }
      const message = formatError(err);
      try {
        reportHostDiagnostic({
          pid,
          status: hostProcessFailureExitStatus("execTransitionFailed"),
          source: "exec post-commit transition",
          message: `[exec] post-commit transition into a memory group failed: ${message}`,
        });
      } catch {
        // A closed host port must not prevent kernel-side reap.
      }
      try { kernelWorker.notifyHostProcessCrashed(pid, "execTransitionFailed"); } catch { /* best-effort */ }
      handleExit(pid, hostProcessFailureExitStatus("execTransitionFailed"), "execTransitionFailed");
      return 0;
    }
  };
  return { onCommitFailure, startAfterCommit };
}

/**
 * A member's exec of a program that has no grouped build. Mirrors the Node
 * entry's `handleLeaveExec`: before commit this only reserves the ordinary
 * image's Memory; after commit the kernel stops the superseded grouped
 * image's Workers, the ordinary image is registered and started in the same
 * process, and the grouped image is retired from its group.
 */
async function handleLeaveExec(
  request: PreparedExecLaunchRequest,
): Promise<number | PreparedExecLaunchPlan> {
  const {
    pid,
    targetBytes: bytes,
    targetModule: programModule,
    argv: launchArgv,
    envp,
    diagnosticPath,
  } = request;
  const session = groupedSession;
  if (!session?.has(pid)) return -3; // ESRCH
  const ptrWidth = detectPtrWidth(bytes);
  const metadataResult = kernelWorker.validateExecMetadata(launchArgv, envp, 4);
  if (metadataResult < 0) return metadataResult;
  let fresh: Awaited<ReturnType<typeof createFreshProcessMemory>>;
  try {
    fresh = await createFreshProcessMemory(pid, bytes, ptrWidth, maxPages, {
      operation: "exec",
      path: diagnosticPath,
      argv: launchArgv,
    });
  } catch (error) {
    if (error instanceof ProcessMemoryRetirementBacklogError) return -11; // EAGAIN
    if (error instanceof ProcessMemoryCapacityError) return -12; // ENOMEM
    throw error;
  }
  const { memory, memoryLease, layout, threadAllocator } = fresh;
  if (!session.has(pid)) {
    memoryLease.release();
    return -3; // ESRCH
  }
  let launchPlanState: "ready" | "discarded" | "started" = "ready";
  const onCommitFailure = (): void => {
    if (launchPlanState !== "ready") return;
    launchPlanState = "discarded";
    memoryLease.release();
  };
  const startAfterCommit = async (): Promise<number> => {
    if (launchPlanState !== "ready") {
      throw new Error(`Exec launch plan for pid ${pid} was already consumed`);
    }
    launchPlanState = "started";
    const channelOffset = layout.channelOffset;
    let superseded: ReturnType<GroupedSessionRuntime["supersede"]>;
    let newWorker: DeferredWorkerHandle | undefined;
    let registered = false;
    let workerStartAttempted = false;
    let generation: ProcessInfo | undefined;
    let externrefGeneration: ForkExternrefGeneration | undefined;
    let forkHostImports: ForkHostImportOwnerWorker | undefined;
    try {
      // On the commit stack: mark the grouped image superseded and consume
      // the commit's transition before any old Worker message dispatches.
      superseded = session.supersede(pid);
      if (!superseded) throw new Error(`Exec pid ${pid} lost its grouped image during commit`);
      const { secureExec } = await kernelWorker.supersedeMemoryGroupImageForExec(pid);
      const handoffExitSignal = await retryKernelEntryResult(
        () => kernelWorker.finalizeExecHandoffTermination(pid),
      );
      if (handoffExitSignal > 0) {
        // A signal ended the process during the handoff. Its grouped image
        // retires and its exit publishes through the grouped exit path.
        memoryLease.release();
        superseded.restore();
        handleExit(pid, signalExitStatus(handoffExitSignal));
        return 0;
      }

      await retryKernelEntryResult(() =>
        kernelWorker.registerProcess(pid, memory, [channelOffset], {
          preserveProcessState: true,
          ptrWidth,
          metadataPtrWidth: 4,
          brkBase: layout.brkBase,
          mmapBase: layout.mmapBase,
          maxAddr: layout.maxAddr,
          argv: launchArgv,
          env: envp,
        }));
      registered = true;

      externrefGeneration = externrefProcessOwner.startGeneration(pid);
      const processExternrefGeneration = externrefGeneration;
      const processForkHostImports = forkHostImportOwnerRuntime.createWorker({
        pid,
        generationId: processExternrefGeneration.id,
        authorizeSender: () => {
          const current = processes.get(pid);
          if (!newWorker || !current || current.worker !== newWorker
              || current.externrefGeneration !== processExternrefGeneration) {
            throw new Error(`stale fork host-import sender for exec pid=${pid}`);
          }
        },
      });
      forkHostImports = processForkHostImports;
      const libraries = kernelWorker.sharedLibraries.forProgram(programModule);
      const initData: CentralizedWorkerInitMessage = {
        type: "centralized_init",
        syscallSubmit: kernelWorker.syscallSubmitModules(),
        forkResumeStatus: kernelWorker.forkResumeStatus(),
        retirementChecks: kernelWorker.retirementChecksModule(),
        forkResumeModules: kernelWorker.forkResumeModules(programModule),
        libraries,
        statLeaseBinding: kernelWorker.createStatLeaseBinding(pid, memory, ptrWidth, programModule),
        pid,
        programBytes: bytes,
        programTemplateId: kernelWorker.wasmModules.programTemplateId(bytes),
        programModule,
        memory,
        channelOffset,
        secureExec,
        externrefGenerationId: processExternrefGeneration.id,
        forkHostImports: processForkHostImports.init,
        argv: launchArgv,
        env: envp,
        ptrWidth,
        kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
        kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
      };
      newWorker = new DeferredWorkerHandle(() => workerAdapter.createWorker(initData));
      const worker = newWorker;
      bindForkHostImports(worker, processForkHostImports);
      threadModuleCache.delete(pid);
      generation = {
        generation: allocateProcessGeneration(),
        memory,
        memoryLease,
        workerQuiescence: createWorkerQuiescence(),
        execRetirement: createWorkerQuiescence(),
        memoryRetirementSafe: true,
        framebufferExposed: false,
        programBytes: bytes,
        programModule,
        libraries,
        worker,
        argv: launchArgv,
        channelOffset,
        ptrWidth,
        secureExec,
        layout,
        threadAllocator,
        externrefGeneration: processExternrefGeneration,
      };
      registerObservedProcess(pid, generation);

      // The ordinary image owns the pid's host registration now, so the
      // grouped image can leave its group without touching it.
      await superseded.retire();

      installProcessWorkerListeners(worker, pid);
      const startDisposition = await retryKernelEntryResult(() =>
        kernelWorker.startProcessWorkerWhenRunnable(
          pid,
          memory,
          () => {
            workerStartAttempted = true;
            worker.start();
          },
          () => {
            processForkHostImports.close();
            void worker.terminate();
          },
          // The grouped image is gone, so a refused start ends the process.
          (error) => failProcessWorkerStart(pid, worker, "exec post-commit transition", error),
        ),
      );
      if (startDisposition === "stale") {
        throw new Error(`Exec pid ${pid} changed generation before Worker launch`);
      }
      if (startDisposition === "dead") {
        processForkHostImports.close();
        sealProcessWorkerAbsence(generation);
        kernelWorker.finishProcessExecHandoff(pid);
        const signal = await retryKernelEntryResult(
          () => kernelWorker.finalizeExecHandoffTermination(pid),
        );
        await awaitFinalizedProcessTeardown(
          pid,
          signal > 0 ? signalExitStatus(signal) : 0,
          worker,
          undefined, // Rust already recorded this death.
          signal > 0 ? "signal" : "exit",
        );
        return 0;
      }
      kernelWorker.finishProcessExecHandoff(pid);
      return 0;
    } catch (err) {
      // The commit point is behind us and the grouped image is not runnable.
      // End the process by signal and release what this transition owns.
      if (generation) sealProcessWorkerAbsence(generation);
      if (newWorker) await terminateTrackedWorker(newWorker);
      forkHostImports?.close();
      if (externrefGeneration) externrefProcessOwner.releaseGeneration(externrefGeneration);
      if (!generation) {
        const detachResult = await detachExactProcessGeneration({
          pid,
          generation: { memory, memoryLease },
          operation: registered ? "deactivate" : "none",
          retire: (commit) => {
            if (workerStartAttempted) memoryLease.releaseAfterForcedTermination();
            else memoryLease.release();
            commit(workerStartAttempted ? "forced" : "quiescent");
          },
        });
        if (detachResult.status !== "released") {
          reportRetainedProcessGeneration(pid, "exec replacement rollback", detachResult, hostProcessFailureExitStatus("execTransitionFailed"));
        }
      }
      if (session.has(pid)) superseded?.restore();
      const message = formatError(err);
      try {
        reportHostDiagnostic({
          pid,
          status: hostProcessFailureExitStatus("execTransitionFailed"),
          source: "exec post-commit transition",
          message: `[exec] post-commit transition out of a memory group failed: ${message}`,
        });
      } catch {
        // A closed host port must not prevent kernel-side reap.
      }
      try { kernelWorker.notifyHostProcessCrashed(pid, "execTransitionFailed"); } catch { /* best-effort */ }
      handleExit(pid, hostProcessFailureExitStatus("execTransitionFailed"), "execTransitionFailed");
      return 0;
    }
  };
  return { onCommitFailure, startAfterCommit };
}

/**
 * Launch a worker for a SYS_SPAWN child whose program is derived from the
 * exact target already committed by the shared worker. Mirrors the Node
 * entry's `handlePosixSpawn`.
 */
async function handlePosixSpawn(
  parentPid: number,
  childPid: number,
  program: ResolvedSpawnProgram,
  envp: ProcessMetadataEntry[],
): Promise<number> {
  unlaunchedChildren.add(childPid);
  const secureExec = kernelWorker.takeCommittedExecSecureExec(childPid);
  await waitForProcessTeardowns();

  // The shared launcher already committed the exact pending child. The
  // post-allocation fence below owns any exit observed across this teardown
  // wait or allocation yield; do not add a separate kernel entry while the
  // postcommit transaction is still draining.
  post({ type: "proc_event", kind: "spawn", pid: childPid, ppid: parentPid });

  const { programBytes, programModule, argv } = program;
  // The kernel decided the child's backend at its commit.
  if (program.memoryGroup !== undefined && groupedSession) {
    // The grouped session owns this child's launch and its exit.
    unlaunchedChildren.delete(childPid);
    await groupedSession.launch(childPid, program.memoryGroup, programBytes, programModule, argv, envp, maxPages, defaultThreadSlots, secureExec, true);
    return 0;
  }
  const ptrWidth = detectPtrWidth(programBytes);
  let fresh: Awaited<ReturnType<typeof createFreshProcessMemory>>;
  try {
    fresh = await createFreshProcessMemory(
      childPid,
      programBytes,
      ptrWidth,
      maxPages,
      {
        operation: "posix_spawn",
        path: argv[0] === undefined ? undefined : processMetadataText(argv[0]),
        argv,
      },
    );
  } catch (error) {
    if (error instanceof ProcessMemoryRetirementBacklogError) {
      return -11; // EAGAIN
    }
    if (error instanceof ProcessMemoryCapacityError) return -12; // ENOMEM
    throw error;
  }
  const {
    memory: newMemory,
    memoryLease,
    layout: newLayout,
    threadAllocator,
  } = fresh;
  // Allocation admission yielded. Do not resurrect a child that exited or was
  // killed while the short retirement admission gate drained.
  if (!await retryKernelEntryResult(
    () => kernelWorker.shouldLaunchPendingChild(childPid),
  )) {
    memoryLease.release();
    return 0;
  }
  const newChannelOffset = newLayout.channelOffset;
  let newWorker: DeferredWorkerHandle | undefined;
  let registered = false;
  let workerStartAttempted = false;
  let lifecycleTeardownStarted = false;
  let childGeneration: ProcessInfo | undefined;
  let externrefGeneration: ForkExternrefGeneration | undefined;
  let forkHostImports: ForkHostImportOwnerWorker | undefined;
  try {
    // Kernel already created the child via kernel_spawn_process. Treat every
    // subsequent host attachment as one rollback-capable transaction.
    // See the launch-continuation retry note on the root spawn path.
    await retryKernelEntryResult(() =>
      kernelWorker.registerProcess(childPid, newMemory, [newChannelOffset], {
        ptrWidth,
        brkBase: newLayout.brkBase,
        mmapBase: newLayout.mmapBase,
        maxAddr: newLayout.maxAddr,
      }));
    registered = true;

    externrefGeneration = externrefProcessOwner.startGeneration(childPid);
    const processExternrefGeneration = externrefGeneration;
    const processForkHostImports = forkHostImportOwnerRuntime.createWorker({
      pid: childPid,
      generationId: processExternrefGeneration.id,
      authorizeSender: () => {
        const current = processes.get(childPid);
        if (
          !newWorker
          || !current
          || current.worker !== newWorker
          || current.externrefGeneration !== processExternrefGeneration
        ) {
          throw new Error(
            `stale fork host-import sender for spawn pid=${childPid}`,
          );
        }
      },
    });
    forkHostImports = processForkHostImports;
    const libraries = kernelWorker.sharedLibraries.forProgram(programModule);
    const initData: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      syscallSubmit: kernelWorker.syscallSubmitModules(),
      forkResumeStatus: kernelWorker.forkResumeStatus(),
      retirementChecks: kernelWorker.retirementChecksModule(),
      forkResumeModules: kernelWorker.forkResumeModules(programModule),
      libraries,
      realtimeClock: kernelWorker.getWorkerRealtimeClock(),
      direct: kernelWorker.directAttachment(childPid, childPid, newMemory),
      pid: childPid,
      programBytes,
      programTemplateId: kernelWorker.wasmModules.programTemplateId(programBytes),
      programModule,
      memory: newMemory,
      channelOffset: newChannelOffset,
      secureExec,
      externrefGenerationId: processExternrefGeneration.id,
      forkHostImports: processForkHostImports.init,
      argv,
      env: envp,
      ptrWidth,
      kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
      kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
      programArtifactPolicy: kernelWorker.programArtifactPolicy(programModule, programBytes),
    };

    newWorker = new DeferredWorkerHandle(() => {
      // Test-only fault boundary: a child spawned with this variable gets
      // the start-message failure Chromium reports when it refuses
      // resources (`DataCloneError: ... out of memory`), from the real
      // Worker postMessage, at the point the kernel's deferred start calls it.
      if (envp.some(value =>
        processMetadataText(value) === "KANDELO_TEST_SPAWN_WORKER_START_FAILURE=once")) {
        const refusedInitData = { ...initData };
        Object.defineProperty(refusedInitData, "__kandeloTestInitialPostFailure", {
          enumerable: true,
          get: () => {
            throw new Error("injected posix_spawn Worker start failure");
          },
        });
        return workerAdapter.createWorker(refusedInitData);
      }
      return workerAdapter.createWorker(initData);
    });
    const worker = newWorker;
    bindForkHostImports(worker, processForkHostImports);
    childGeneration = {
      generation: allocateProcessGeneration(),
      memory: newMemory,
      memoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      memoryRetirementSafe: true,
      framebufferExposed: false,
      programBytes,
      programModule,
      libraries,
      worker,
      argv,
      channelOffset: newChannelOffset,
      ptrWidth,
      secureExec,
      layout: newLayout,
      threadAllocator,
      externrefGeneration: processExternrefGeneration,
    };
    registerObservedProcess(childPid, childGeneration);

    installProcessWorkerListeners(worker, childPid);
    const startDisposition = await retryKernelEntryResult(() =>
      kernelWorker.startProcessWorkerWhenRunnable(
        childPid,
        newMemory,
        () => {
          workerStartAttempted = true;
          worker.start();
        },
        () => {
          processForkHostImports.close();
          void worker.terminate();
        },
        // posix_spawn already returned this pid to the parent, so a refused
        // start ends the child, which the parent reaps (SIGKILL).
        (error) => failProcessWorkerStart(childPid, worker, "posix_spawn Worker start", error),
      ),
    );
    if (startDisposition === "stale") {
      throw new Error(`Spawn child ${childPid} changed generation before Worker launch`);
    }
    if (startDisposition === "dead") {
      processForkHostImports.close();
      sealProcessWorkerAbsence(childGeneration!);
      await terminateTrackedWorker(worker);
      const signal = await retryKernelEntryResult(
        () => kernelWorker.finalizePendingChildTermination(childPid),
      );
      lifecycleTeardownStarted = true;
      await awaitFinalizedProcessTeardown(
        childPid,
        signal > 0 ? signalExitStatus(signal) : 0,
        worker,
      );
      return 0;
    }
  } catch (error) {
    if (lifecycleTeardownStarted) throw error;
    const mainNeverCreated = childGeneration
      ? sealProcessWorkerAbsence(childGeneration)
      : !workerStartAttempted;
    if (newWorker) await terminateTrackedWorker(newWorker);
    forkHostImports?.close();
    if (externrefGeneration) {
      externrefProcessOwner.releaseGeneration(externrefGeneration);
    }
    const generation = childGeneration ?? { memory: newMemory, memoryLease };
    const detachResult = await detachExactProcessGeneration({
      pid: childPid,
      generation,
      operation: registered ? "deactivate" : "none",
      retire: async (commit) => {
        const framebufferReleased = childGeneration
          ? await releaseMainFramebufferGeneration(childPid, childGeneration)
          : true;
        if (!mainNeverCreated || !framebufferReleased) {
          memoryLease.releaseAfterForcedTermination();
        } else {
          memoryLease.release();
        }
        commit(!mainNeverCreated || !framebufferReleased ? "forced" : "quiescent");
      },
    });
    if (detachResult.status !== "released") {
      reportRetainedProcessGeneration(
        childPid,
        "posix_spawn rollback",
        detachResult,
      );
    }
    throw error;
  }

  return 0;
}

async function handleClone(
  attachment: ThreadChannelAttachment,
): Promise<void> {
  const { pid, tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, memory } =
    attachment;
  const processInfo = processes.get(pid);
  if (!processInfo) throw new Error(`Unknown pid ${pid} for clone`);
  threadedProcessPids.add(pid);

  // threadModuleCache holds this process image's thread module for all of
  // its threads (and keeps it reachable in the shared cache while the image
  // lives). Async lookup is fine since clone() blocks on the channel. It is
  // separate from processInfo.programModule (the unpatched module used for
  // fork children) whenever the thread patch changes the bytes.
  let threadModule = threadModuleCache.get(pid);
  let cacheCompiledModule = false;
  if (!threadModule) {
    // Content-addressed: threads of every process running these exact bytes
    // share one thread module.
    threadModule = await kernelWorker.wasmModules.threadModule(
      processInfo.programBytes,
      patchWasmForThread,
    );
    cacheCompiledModule = true;
  }

  // Compilation yields. A sibling pthread may have committed exec while this
  // clone continuation was suspended; never attach the old program/Memory to
  // the replacement exec image for the same process identity.
  const belongsToCompiledProcessImage = () =>
    isCurrentProcessGeneration(
      processes,
      pid,
      processInfo,
      memory,
      kernelWorker.isExecHandoffActive(pid),
    );
  const executionState = await retryKernelEntryResultForGeneration(
    belongsToCompiledProcessImage,
    () => kernelWorker.isProcessExecutionActive(pid),
  );
  if (executionState.status === "stale" || !executionState.value) {
    throw new Error(`Process ${pid} changed generation during clone`);
  }
  if (cacheCompiledModule) threadModuleCache.set(pid, threadModule);

  let alloc: ReturnType<ThreadPageAllocator["allocate"]>;
  try {
    const allocationState = await retryKernelEntryResultForGeneration(
      belongsToCompiledProcessImage,
      () => processInfo.threadAllocator.allocate(memory),
    );
    if (allocationState.status === "stale") {
      throw new Error(`Process ${pid} changed generation during clone allocation`);
    }
    alloc = allocationState.value;
  } catch (e) {
    const message = formatError(e);
    reportHostDiagnostic({
      pid,
      source: "clone allocation",
      message: `[kernel-worker] pid=${pid}: ${message}`,
    });
    throw e;
  }

  // Register fnPtr/argPtr so handleFork can route a fork() from this
  // thread back through its entry point. Mirrors handleClone in
  // host/src/node-kernel-worker-entry.ts.
  try {
    const attachmentState = await retryKernelEntryResultForGeneration(
      belongsToCompiledProcessImage,
      () => kernelWorker.attachThreadChannel(attachment, alloc.channelOffset, alloc.slotByteLength),
    );
    if (attachmentState.status === "stale") {
      throw new Error(`Process ${pid} changed generation during clone attachment`);
    }
  } catch (err) {
    processInfo.threadAllocator.free(alloc.basePage);
    throw err;
  }

  let threadWorker: DeferredWorkerHandle;
  let threadEntry: ThreadWorkerInfo;
  const forkHostImports = forkHostImportOwnerRuntime.createWorker({
    pid,
    generationId: processInfo.externrefGeneration.id,
    authorizeSender: () => {
      const entries = threadWorkers.get(pid);
      if (
        !belongsToCurrentProcessImage()
        || !threadEntry
        || threadEntry.worker !== threadWorker
        || !entries?.includes(threadEntry)
      ) {
        throw new Error(
          `stale fork host-import sender for pid=${pid} tid=${tid}`,
        );
      }
    },
  });
  const startupPermit = createProcessWorkerStartupPermit();
  const threadInitData: CentralizedThreadInitMessage = {
    type: "centralized_thread_init",
    syscallSubmit: kernelWorker.syscallSubmitModules(),
    forkResumeStatus: kernelWorker.forkResumeStatus(),
    retirementChecks: kernelWorker.retirementChecksModule(),
    realtimeClock: kernelWorker.getWorkerRealtimeClock(),
    pid,
    tid,
    libraries: processInfo.libraries,
    direct: kernelWorker.directAttachment(pid, tid, memory),
    startupPermit,
    programBytes: processInfo.programBytes,
    programTemplateId: kernelWorker.wasmModules.programTemplateId(processInfo.programBytes),
    programModule: threadModule,
    memory,
    processChannelOffset: processInfo.channelOffset,
    channelOffset: alloc.channelOffset,
    secureExec: processInfo.secureExec,
    externrefGenerationId: processInfo.externrefGeneration.id,
    forkHostImports: forkHostImports.init,
    fnPtr,
    argPtr,
    stackPtr,
    tlsPtr,
    ctidPtr,
    tls: alloc.tls,
    ptrWidth: processInfo.ptrWidth,
    kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
    kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
  };

  threadWorker = new DeferredWorkerHandle(
    () => workerAdapter.createWorker(threadInitData),
  );
  bindForkHostImports(threadWorker, forkHostImports);
  if (!threadWorkers.has(pid)) threadWorkers.set(pid, []);
  const readiness = createThreadWorkerReadiness();
  threadEntry = {
    readiness,
    worker: threadWorker,
    channelOffset: alloc.channelOffset,
    tid,
    basePage: alloc.slotStartPage,
    startupPermit,
    quiescent: false,
    workerAbsence: createWorkerAbsence(threadWorker, () =>
      generationObservations.threadAbsent(processInfo, threadEntry)),
    workerQuiescence: createWorkerQuiescence(),
    execRetirement: createWorkerQuiescence(),
    threadExit: createWorkerQuiescence(),
  };
  threadWorkers.get(pid)!.push(threadEntry);
  generationObservations.threadAdmitted(processInfo, threadEntry);

  const belongsToCurrentProcessImage = () =>
    isCurrentProcessGeneration(
      processes,
      pid,
      processInfo,
      memory,
      kernelWorker.isExecHandoffActive(pid),
    );
  let reclaimed = false;
  const reclaimThread = async () => {
    if (reclaimed) return;
    reclaimed = true;
    // The Worker is gone: free its in-thread kernel descriptors, or fail the
    // kernel if it died holding the kernel lock.
    kernelWorker.releaseDirectThread(pid, tid, memory);
    if (threadEntry.quiescent || threadEntry.workerAbsence.proven) {
      // An exact terminal ACK, or sealed proof that construction was never
      // attempted, excludes a guest racing slot reuse. Neither timeout nor
      // browser terminate() supplies either ownership proof.
      await kernelWorker.settleRetiredChannelListeners(
        pid,
        memory,
        alloc.channelOffset,
      );
      processInfo.threadAllocator.free(alloc.basePage);
    } else {
      // Hard browser termination is not a quiescence barrier. Keep the slot
      // and ultimately prevents safe retirement of the process backing.
      processInfo.memoryRetirementSafe = false;
    }
    if (belongsToCurrentProcessImage()) {
      threadExits.release(pid, alloc.channelOffset);
    }
    removeThreadWorkerRegistryEntry(threadWorkers, pid, threadEntry);
  };
  const terminateThreadEntry = (): Promise<void> => {
    readiness.retire();
    if (!threadEntry.termination) {
      // Seal before any await: a delayed SIGCONT must never start this slot
      // after absence allowed its channel and allocator page to be reused.
      threadEntry.workerAbsence.seal();
      threadEntry.termination = terminateTrackedWorker(
        threadWorker,
        THREADED_WORKER_TERMINATION_SETTLE_MS,
      ).then(reclaimThread);
    }
    return threadEntry.termination;
  };
  threadExits.register(pid, alloc.channelOffset, terminateThreadEntry);

  const isCurrentThreadGeneration = () =>
    !intentionallyTerminated.has(threadWorker as object)
    && belongsToCurrentProcessImage();
  const failThread = (
    reason: string,
    awaitQuiescence = false,
    trap?: WasmIndirectCallTrap,
    importFailureTrap?: WorkerErrorMessage["importFailureTrap"],
  ) => {
    if (!isCurrentThreadGeneration()) {
      void terminateThreadEntry();
      return;
    }
    const disposition = threadWorkerFailureDisposition(reason, importFailureTrap);
    reportHostDiagnostic({
      pid,
      status: disposition.kind === "guest-fatal-trap"
        ? disposition.exitStatus
        : undefined,
      source: "thread worker failure",
      message: `[kernel-worker] pid=${pid} tid=${tid}: ${reason}`,
    });
    // Before any kernel entry for this thread: a Worker that died holding
    // the kernel lock would make that entry wait forever.
    if (kernelWorker.failIfDirectWorkerHeldLock(pid, memory, tid)) {
      void terminateThreadEntry();
      return;
    }
    kernelWorker.finalizeThreadExit(pid, tid, alloc.channelOffset);
    if (!awaitQuiescence) void terminateThreadEntry();
    if (disposition.kind === "guest-fatal-trap") {
      handleExit(pid, disposition.exitStatus, disposition.cause, undefined, "signal", trap);
    }
  };

  kernelWorker.sharedLibraries.listen(threadWorker);
  threadWorker.on("message", (msg: unknown) => {
    const m = msg as WorkerToHostMessage;
    if (m.type === "thread_ready" && m.pid === pid && m.tid === tid) {
      readiness.ready();
    } else if (m.type === "exec_retired" && m.tid === tid) {
      threadEntry.execRetirement.settle();
    } else if (m.type === "thread_exit") {
      threadEntry.threadExit.settle();
      if (!isCurrentThreadGeneration()) {
        void terminateThreadEntry();
        return;
      }
      // The browser wrapper publishes memory_quiescent after worker-main
      // returns. Do not turn this earlier semantic exit into a retirement fence.
    } else if (m.type === "memory_quiescent" && m.tid === tid) {
      if (m.pid === pid) generationObservations.threadQuiescent(processInfo, threadEntry);
      threadEntry.quiescent = true;
      threadEntry.workerQuiescence.settle();
      void terminateThreadEntry();
    } else if (m.type === "error") {
      // worker-main posted {type:"error"} — instantiation failure, top-level
      // throw, etc. Without this the parent's pthread_join blocks forever.
      failThread(
        m.message ?? "thread error",
        true,
        m.wasmIndirectCallTrap,
        m.importFailureTrap,
      );
    } else if (m.type === "vm_interrupt_timer") {
      if (!isCurrentThreadGeneration() || m.pid !== pid) return;
      handleVmInterruptTimer(m, pid, processInfo);
    } else if (m.type === "fork_host_import") {
      dispatchForkHostImport(threadWorker, m);
    } else if (m.type === "fork_resume_connect") {
      kernelWorker.connectForkResume(m);
    }
  });
  threadWorker.on("error", (err: Error) => {
    failThread(`worker error: ${err.message ?? err}`, false, observeWasmIndirectCallTrap(err));
  });

  let startDisposition: ReturnType<
    CentralizedKernelWorker["startProcessWorkerWhenRunnable"]
  >;
  try {
    startDisposition = await retryKernelEntryResult(() =>
      kernelWorker.startProcessWorkerWhenRunnable(
        pid,
        memory,
        () => { threadWorker.start(); },
        () => {
          forkHostImports.close();
          void terminateThreadEntry();
        },
        () => {
          kernelWorker.finalizeThreadExit(pid, tid, alloc.channelOffset);
          const failedClone = kernelWorker.failDeferredCloneLaunch(pid, tid, 12);
          void terminateThreadEntry();
          return failedClone;
        },
      ),
    );
  } catch (error) {
    kernelWorker.finalizeThreadExit(pid, tid, alloc.channelOffset);
    void terminateThreadEntry();
    throw error;
  }
  if (startDisposition === "stale") {
    void terminateThreadEntry();
    throw new Error(`Process ${pid} changed generation before thread Worker launch`);
  }
  // Construction alone does not mean this asynchronous Worker can run yet.
  // Its exact readiness or retirement settles the existing clone transaction;
  // no timeout becomes success and no terminal fence is fabricated.
  await readiness.promise;

}

/**
 * End a launched process whose Worker the engine refused to construct or
 * start: the constructor threw, or the start message could not be delivered
 * (Chromium throws `DataCloneError: ... out of memory` from postMessage).
 * Only this process ends; the kernel records the refused start (SIGKILL) and
 * its parent reaps it like any process the system killed. Mirrors
 * `failProcessWorkerStart` in host/src/node-kernel-worker-entry.ts.
 *
 * WHY TypeScript: Worker construction and postMessage are engine resources
 * only the JavaScript host can reach. The host only reports what it saw;
 * Rust (`runtime_core::host_process_failure`) decides the signal.
 *
 * Returns true so the kernel's deferred start treats the failure as handled
 * rather than as a kernel fault.
 */
function failProcessWorkerStart(
  pid: number,
  worker: ProcessInfo["worker"],
  source: string,
  error: unknown,
): true {
  const status = hostProcessFailureExitStatus("workerStartRefused");
  try {
    reportHostDiagnostic({
      pid,
      status,
      source,
      message: `[process-worker] pid=${pid}: Worker could not start: ${formatError(error)}`,
    });
  } catch {
    // A closed host port must not prevent kernel-side reap.
  }
  handleExit(pid, status, "workerStartRefused", worker, "trap");
  return true;
}

function handleExit(
  pid: number,
  exitStatus: number,
  cause?: HostProcessFailureCause,
  expectedWorker = processes.get(pid)?.worker,
  vforkReason: VforkExactCompletionReason =
    signalFromExitStatus(exitStatus) === null ? "exit" : "signal",
  trap?: WasmIndirectCallTrap,
): void {
  if (groupedSession?.exit(pid, exitStatus)) return;
  void finishProcessExit(
    pid,
    exitStatus,
    cause,
    expectedWorker,
    vforkReason,
    trap,
  );
}

async function finishProcessExit(
  pid: number,
  exitStatus: number,
  // What the host observed if the Worker ended without the kernel seeing an
  // exit. Omitted when Rust already recorded the death (its report is then a
  // no-op) or the Worker posted an exit: a lost Worker either way.
  cause: HostProcessFailureCause = "workerLost",
  expectedWorker = processes.get(pid)?.worker,
  vforkReason: VforkExactCompletionReason =
    signalFromExitStatus(exitStatus) === null ? "exit" : "signal",
  trap?: WasmIndirectCallTrap,
): Promise<void> {
  if (!expectedWorker) {
    if (unlaunchedChildren.delete(pid)) {
      // Nothing of the child's own was attached, so it is detached as it ends.
      post({ type: "exit", pid, generation: allocateProcessGeneration(), status: exitStatus });
      ownedJobs.detached(pid);
    }
    return;
  }
  const info = processes.get(pid);
  if (!info || info.worker !== expectedWorker) return;
  generationObservations.exited(info, exitStatus);
  if (processTeardowns.has(expectedWorker)) return;
  vmInterruptTimers.clear(pid, info);

  const threadedSettleMs = threadedProcessPids.has(pid)
    ? THREADED_WORKER_TERMINATION_SETTLE_MS
    : 0;
  threadedProcessPids.delete(pid);

  const teardown = (async () => {
    // Synthesize a signal-style reap *before* `deactivateProcess` in
    // case the worker died without sending SYS_EXIT_GROUP (uncaught
    // wasm trap -> onerror, worker-main `{type:"error"}` -> finalize(-1),
    // externally terminated Worker -> "exit" event). Without this, a
    // concurrent waitpid in the parent blocks until destroy because
    // the kernel never marked the child as a zombie. Idempotent via
    // `hostReaped`: when the kernel already processed a clean
    // SYS_EXIT_GROUP for this pid, this is a no-op. Mirrors
    // `finalizeProcessWorker` in host/src/node-kernel-worker-entry.ts.
    try { kernelWorker.notifyHostProcessCrashed(pid, cause, trap); } catch { /* best-effort */ }

    // Keep the pid registered until the process worker is gone. musl's
    // _Exit() loops on SYS_exit after SYS_exit_group returns; while worker
    // termination is in flight those duplicate exits still need channel
    // completions, otherwise the worker can park in Atomics.wait with no
    // registered listener left to wake it.
    // Rust exit/signal delivery can precede the Worker observing its wake.
    // Release parked siblings through the idempotent exited-channel transport.
    // A canceled startup may still be loading its Worker entry module.
    // Wait for the real fence using the existing exec retirement bound.
    const retirementWait = cancelProcessWorkerStartup(info.startupPermit)
      ? EXEC_WORKER_RETIREMENT_WAIT_MS
      : PROCESS_WORKER_QUIESCENCE_WAIT_MS;
    try {
      await kernelWorker.killBlockedProcessForTeardown(pid);
    } catch (error) {
      console.warn(`[kernel-worker] pid=${pid} retirement wake failed: ${String(error)}`);
    }
    await waitForProcessWorkerRetirement(info, retirementWait);
    const threadsQuiescent = await terminateThreadWorkers(pid);
    // A previously forced thread retirement can leave no registry entry.
    const workersRetiredExactly = processWorkerRetirementProven(info)
      && threadsQuiescent
      && info.memoryRetirementSafe;
    const settleMs = workersRetiredExactly
      ? threadedSettleMs
      : Math.max(threadedSettleMs, processWorkerTerminationSettleMs(info.argv));
    await terminateTrackedWorker(expectedWorker, settleMs);

    // Check if this is a "top-level" process or a fork child. For now,
    // always deactivate after worker termination; the main thread tracks
    // exit promises, and no further guest syscalls can arrive on this
    // channel once the worker is gone.
    let exactMemoryTeardown = false;
    const detachResult = await detachExactProcessGeneration({
      pid,
      generation: info,
      operation: "deactivate",
      retire: async (commit) => {
        const mainFramebufferReleased =
          await releaseMainFramebufferGeneration(pid, info);
        exactMemoryTeardown =
          processWorkerRetirementProven(info)
          && threadsQuiescent
          && info.memoryRetirementSafe
          && mainFramebufferReleased;
        if (exactMemoryTeardown) {
          info.memoryLease.release();
        } else {
          // Browser Worker.terminate() returns before the underlying Worker
          // has necessarily stopped. A missing terminal fence uses forced
          // retirement; the backing is never handed to another process.
          info.memoryLease.releaseAfterForcedTermination();
        }
        commit(exactMemoryTeardown ? "quiescent" : "forced");
      },
    });
    if (detachResult.status !== "released") {
      completeVforkGenerationTeardown(
        info,
        false,
        vforkReason,
        detachResult.error,
      );
      reportRetainedProcessGeneration(
        pid,
        "process channel teardown",
        detachResult,
        exitStatus,
      );
      return;
    }

    externrefProcessOwner.releaseGeneration(info.externrefGeneration);
    completeVforkGenerationTeardown(
      info,
      exactMemoryTeardown,
      vforkReason,
      new Error(
        `vfork child ${pid} exited without exact browser ownership fences`,
      ),
    );

    if (!detachResult.mayReapPid) return;
    try {
      await retryKernelEntryResult(() => kernelWorker.reapHostOwnedExitedProcess(pid));
    } catch (error) {
      reportHostDiagnostic({
        pid,
        status: exitStatus,
        source: "host-owned process reap",
        message:
          `[browser-kernel-worker] failed to reap completed host-owned pid ${pid}: ` +
          formatError(error),
      });
    }
    // Exit was published earlier; completion also requires exact detachment.
    ownedJobs.detached(pid);
  })();
  processTeardowns.set(expectedWorker, teardown);
  if (retireForkReplayWorker(expectedWorker, teardown)) {
    // Replay cancellation can wake guest glue before the queued Rust
    // retirement wake sets its marker. Exit already owns this exact child;
    // keep its fence listeners active without diagnosing a second crash.
    intentionallyTerminated.add(expectedWorker);
  }

  post({
    type: "exit",
    pid,
    generation: info.generation,
    status: exitStatus,
  });

  try {
    await teardown;
  } finally {
    processTeardowns.delete(expectedWorker);
  }
}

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
        processes.size !== 0 ||
        processTeardowns.size !== 0 ||
        workerTeardowns.size !== 0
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
      if (processes.size !== 0 || processTeardowns.size !== 0 || workerTeardowns.size !== 0) {
        throw new Error("rootfs export requires a quiescent kernel with no live or tearing-down processes");
      }
      return save();
    });
    respond(msg.requestId, result);
  } catch (error) {
    respondError(msg.requestId, formatError(error));
  }
}

async function handleTerminateProcess(msg: Extract<MainToKernelMessage, { type: "terminate_process" }>) {
  const pid = msg.pid;
  if (groupedSession?.has(pid)) {
    await retryKernelEntryResult(() => kernelWorker.signalProcess(pid, 9));
    respond(msg.requestId, true); return;
  }
  const info = processes.get(pid);
  if (info) vmInterruptTimers.clear(pid, info);

  // [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
  // Wake the target to a cooperative exit before any hard `Worker.terminate()`
  // below. WHY: a live process worker is never idle in its JS event loop — it
  // is parked in an in-wasm `Atomics.wait` on its syscall channel (a blocked
  // read/accept/wait, or musl's post-exit_group `_Exit` loop). Where the defect
  // is present (Bun today; older WebKit and Safari builds, see the registry
  // entry), `Worker.terminate()` cannot reap a worker parked in `Atomics.wait`:
  // its OS thread and committed working set survive the call.
  // `terminate_process` is how a terminal session's process is torn down, so
  // every machine switch that went straight to `terminateTrackedWorker` leaked
  // one `WebCore: Worker` thread (measured +1 per switch, non-decaying) until
  // Safari/iOS threw "Out of memory". Delivering SIGKILL through the normal
  // kernel signal path completes each parked channel with EINTR and queues
  // SIGKILL so the guest glue runs `kernel_exit`; worker-main then returns to
  // its JS event loop and posts `{exit}`, whose `finishProcessExit` terminates
  // the now-idle worker — a state every runtime *can* reclaim. This mirrors
  // `performDestroy`'s Phase-1 wake, but scoped to a single pid so sibling
  // processes (e.g. php-test tearing down several servers) keep running.
  // Delivering SIGKILL through the ordinary signal path is not enough: it wakes
  // only *registered* blockers (signal waits, futex, wait4, pipe readers),
  // never a channel merely parked at CH_PENDING on a blocked read/accept, which
  // is where an idle shell sits. See
  // docs/jsc-terminate-atomics-wait-workaround.md.
  //
  // A bounded drain, not an unbounded wait: a guest wedged in a non-syscalling
  // wasm loop never reaches a checkpoint to observe the wake, so after the
  // deadline we fall through to the force-terminate path below. That path still
  // leaks the one worker where the defect is present — the truthful cost of an
  // unresponsive guest,
  // not the common case this fix addresses.
  if (info?.worker && processes.get(pid) === info) {
    try {
      await kernelWorker.killBlockedProcessForTeardown(pid);
    } catch (error) {
      console.warn(
        `[browser-kernel-worker] terminate_process could not wake pid ${pid} ` +
        `for cooperative exit; forcing: ${formatError(error)}`,
      );
    }
    const drainDeadline = Date.now() + DESTROY_KILL_DRAIN_TIMEOUT_MS;
    while (processes.get(pid) === info && Date.now() < drainDeadline) {
      await delay(DESTROY_KILL_DRAIN_POLL_MS);
    }
    // The SIGKILL-woken worker ran its exit path and `finishProcessExit`
    // already terminated it (while idle) and detached its generation. Nothing
    // is left to tear down or detach here.
    if (!processes.has(pid)) {
      respond(msg.requestId, true);
      return;
    }
    console.warn(
      `[browser-kernel-worker] terminate_process pid=${pid} did not exit ` +
      `cooperatively within ${DESTROY_KILL_DRAIN_TIMEOUT_MS}ms; force-terminating ` +
      `(this can leak one worker thread on JavaScriptCore)`,
    );
  }

  // Terminate thread workers
  const threads = threadWorkers.get(pid);
  if (threads) {
    for (const t of threads) {
      await (
        t.termination ??
        terminateTrackedWorker(t.worker, THREADED_WORKER_TERMINATION_SETTLE_MS)
      );
      try {
        kernelWorker.notifyThreadExit(pid, t.tid);
        kernelWorker.removeChannel(pid, t.channelOffset);
      } catch {}
    }
    threadWorkers.delete(pid);
  }

  // Terminate main process worker
  if (info?.worker) {
    await terminateTrackedWorker(info.worker);
  }
  if (info) {
    externrefProcessOwner.releaseGeneration(info.externrefGeneration);
  }

  if (info) {
    const detachResult = await detachExactProcessGeneration({
      pid,
      generation: info,
      operation: "unregister",
      retire: async (commit) => {
        await releaseMainFramebufferGeneration(pid, info);
        // terminate_process has no terminal worker message, so its backing
        // uses forced retirement and is never reused.
        info.memoryLease.releaseAfterForcedTermination();
        commit("forced");
      },
    });
    if (detachResult.status !== "released") {
      reportRetainedProcessGeneration(
        pid,
        "terminate_process teardown",
        detachResult,
        msg.status,
      );
      respondError(
        msg.requestId,
        `failed to detach exact process generation for pid ${pid}`,
      );
      return;
    }
    // A forced terminate posts no exit. A superseded pid belongs to its exec successor.
    if (detachResult.detachDisposition === "removed-or-absent") {
      ownedJobs.exited(pid, msg.status);
      ownedJobs.detached(pid);
    }
  } else {
    try {
      kernelWorker.unregisterProcess(pid);
    } catch (error) {
      respondError(
        msg.requestId,
        `failed to unregister unknown pid ${pid}: ${formatError(error)}`,
      );
      return;
    }
    threadModuleCache.delete(pid);
    threadedProcessPids.delete(pid);
    ptyByPid.delete(pid);
  }
  respond(msg.requestId, true);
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
  // Phase 1 — wake every Atomics.wait-blocked worker so it cooperatively exits.
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
  // WORKAROUND, remove when the engine bug is fixed; see
  // docs/jsc-terminate-atomics-wait-workaround.md. Where the defect is present
  // (Bun today; older WebKit and Safari builds, see the registry entry),
  // `Worker.terminate()` cannot kill (or free the memory of) a worker parked in
  // `Atomics.wait` on its syscall channel — the state every idle/blocked
  // process worker sits in — so terminating them directly leaks their threads +
  // committed working set; in July 2026 each image switch OOMed Safari.
  // killAllBlockedForTeardown completes each blocked syscall with EINTR + a
  // queued SIGKILL; the guest glue then runs kernel_exit, the worker returns to
  // its JS event loop (via {exit}), and it becomes reclaimable. A no-op cost on
  // V8 (Chrome), so it runs unconditionally.
  const destroyProgress = createDestroyProgressReporter((event) =>
    post({ type: "destroy_progress", event }),
  );
  let retiringPids = new Set<number>();
  try {
    if (kernelWorker !== undefined) retiringPids = await kernelWorker.beginKernelTeardown();
  } catch (e) {
    console.error(`[kernel-worker] beginKernelTeardown failed: ${e}`);
  }
  destroyProgress.startDraining(retiringPids.size);
  const drainDeadline = Date.now() + DESTROY_KILL_DRAIN_TIMEOUT_MS;
  const liveWokenCount = () => {
    let live = 0;
    for (const pid of retiringPids) if (processes.has(pid)) live++;
    return live;
  };
  let liveWoken = liveWokenCount();
  while (liveWoken > 0 && Date.now() < drainDeadline) {
    destroyProgress.drained(retiringPids.size - liveWoken);
    await delay(DESTROY_KILL_DRAIN_POLL_MS);
    liveWoken = liveWokenCount();
  }
  destroyProgress.drained(retiringPids.size - liveWoken);
  if (liveWoken > 0) {
    console.warn(`[kernel-worker] destroy drain timed out with woken process(es) still live; force-terminating`);
  }

  // Phase 3 — terminate any stragglers (non-blocked workers, or any that
  // didn't exit in time) + thread workers, then clear every per-pid map.
  // Mirrors performDestroy in node-kernel-worker-entry.ts — without the
  // threadWorkers / ptyByPid clears, those maps stay populated across kernel
  // rebuilds (e.g. iframe reload) and leak.
  const retireCurrentGenerations = async (): Promise<void> => {
    const stragglers = [...processes.entries()];
    destroyProgress.startTerminating(stragglers.length);
    for (const [pid, info] of stragglers) {
      // WHY: exit already owns this exact generation's retirement. Stealing
      // its ledger entry while worker settling is pending mislabels a proven
      // cooperative exit as forced and can release its lease twice.
      const exiting = processTeardowns.get(info.worker);
      if (exiting) await exiting;
      if (processes.get(pid) !== info) {
        destroyProgress.terminatedOne();
        continue;
      }
      const [, threadsRetired] = await Promise.all([
        waitForProcessWorkerRetirement(info, PROCESS_WORKER_QUIESCENCE_WAIT_MS),
        terminateThreadWorkers(pid),
      ]);
      if (info.worker) await terminateTrackedWorker(info.worker);
      externrefProcessOwner.releaseGeneration(info.externrefGeneration);
      const detachResult = await detachExactProcessGeneration({
        pid,
        generation: info,
        operation: "unregister",
        retire: async (commit) => {
          const framebufferReleased = await releaseMainFramebufferGeneration(pid, info);
          const exact = processWorkerRetirementProven(info) && threadsRetired
            && info.memoryRetirementSafe && framebufferReleased;
          if (exact) info.memoryLease.release(); else info.memoryLease.releaseAfterForcedTermination();
          commit(exact ? "quiescent" : "forced");
        },
      });
      if (detachResult.status !== "released") {
        reportRetainedProcessGeneration(
          pid,
          "destroy process teardown",
          detachResult,
        );
      }
      destroyProgress.terminatedOne();
    }
  };
  await retireCurrentGenerations();
  for (const threads of threadWorkers.values()) {
    for (const t of threads) {
      await (
        t.termination ??
        terminateTrackedWorker(t.worker, THREADED_WORKER_TERMINATION_SETTLE_MS)
      );
    }
  }
  await waitForProcessTeardowns();
  // A process teardown can yield while exec installs a successor. Sweep the
  // exact current objects and retry only transactions whose phase threw.
  await retireCurrentGenerations();
  const retryResults = await processGenerationDetaches.retryPending();
  for (const result of retryResults) {
    if (result.status !== "released") {
      console.warn(
        "[browser-kernel-worker] destroy retained an exact process generation: " +
        formatError(result.error),
      );
    }
  }
  vmInterruptTimers.clearAll();
  // The enclosing creator gate is closed and drained, so this exact map/ledger
  // state cannot be invalidated by a later spawn/exec/fork/clone continuation.
  let gracefulDetachComplete =
    processGenerationDetaches.pendingCount === 0 && processes.size === 0;
  threadModuleCache.clear();
  kernelWorker?.wasmModules.clear();
  kernelWorker?.sharedLibraries.clear();
  threadWorkers.clear();
  threadedProcessPids.clear();
  ptyByPid.clear();
  await waitForProcessTeardowns();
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
  initFailure = "kernel worker destroyed";
  if (gracefulDetachComplete) {
    try {
      processMemoryAllocator?.clear();
    } catch (error) {
      gracefulDetachComplete = false;
      console.warn(
        "[browser-kernel-worker] process memory allocator retained an unsafe " +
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

async function readExecFileFromFs(path: string): Promise<ArrayBuffer | null> {
  // The kernel owns `/`, so it is the source of exec bytes for every path it
  // serves. A path it does not own (a host mount beneath `/`) falls through to
  // the host mount table. Mirrors the Node entry.
  if (rootImage.has()) {
    const fromRootfs = await readRootfsFileWithRetry(kernelWorker, path);
    if (fromRootfs) {
      return fromRootfs.buffer.slice(
        fromRootfs.byteOffset,
        fromRootfs.byteOffset + fromRootfs.byteLength,
      ) as ArrayBuffer;
    }
  }
  try {
    const { data } = await readPreparedPlatformFile(io, path);
    return data.buffer.slice(
      data.byteOffset,
      data.byteOffset + data.byteLength,
    ) as ArrayBuffer;
  } catch (error) {
    if (isMissingPathError(error)) return null;
    throw error;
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
        initFailure = error;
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
    case "spawn":
      void processMemoryCreators
        .run("a host-spawned process Worker", () => handleSpawn(msg))
        .catch((error) => respondError(msg.requestId, formatError(error)));
      break;
    case "terminate_process": void handleTerminateProcess(msg); break;
    case "read_vfs_file": void handleReadVfsFile(msg); break;
    case "read_vfs_file_range": void handleReadVfsFileRange(msg); break;
    case "read_vfs_dir": void handleReadVfsDir(msg); break;
    case "set_process_limits":
      try {
        if (!initReady || processes.size > 0) throw new Error("Process limits must be set before the first process");
        configureProcessLimits(msg.limits, processForkCopy);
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
        const m = (globalThis as { __pidMap?: Map<number, string> }).__pidMap;
        const out = ["[pid-map] (pid → exec'd path)\n"];
        if (m) for (const [pid, p] of [...m.entries()].sort((a, b) => a[0] - b[0])) out.push(`  pid=${pid} ${p}\n`);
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
