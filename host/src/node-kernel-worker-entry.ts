import { Session as InspectorSession } from "node:inspector";
import { processMetadataText, type ProcessMetadataEntry } from "./process-metadata-entry";
import { hashStagedRootfsImageAsync, type StagedRootfsImageStorage } from "./vfs/staged-rootfs-image";
import { getHeapStatistics } from "node:v8";
import { ConnectedNamesFile } from "./networking/connected-names-file";
import { byteLaunchMemoryGroup, relayMemoryGroupLaunch, type MemoryGroupRootKernel } from './memory-group-root-launch';
import { GroupedSessionRuntime } from './grouped-session-runtime';
import { ProcessGenerationObservations } from "./process-generation-observation";
import type { ProcessGenerationLeaseDisposition } from "./process-generation-detach";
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
  readFileSync,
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
  readPreparedPlatformFile,
  vfsPathIsWithin,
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
import type { WorkerHandle } from "./worker-adapter";
import { SupervisedWorkerAdapter } from "./supervised-worker-adapter";
import { nodeKgpuConfig } from "./kgpu-node";
import { createNodeForkResumeServiceWorker } from "./fork-resume-service-node";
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
import { readThreadTlsRequirements, type ThreadPageAllocator } from "./thread-allocator";
import { patchWasmForThread } from "./worker-main";
import { ThreadExitCoordinator } from "./thread-exit-coordinator";
import {
  detectPtrWidth,
  extractHeapBase,
  isWasmModuleBytes,
} from "./constants";
import { DEFAULT_MAX_PAGES, PAGES_PER_THREAD, WASM_PAGE_SIZE } from "./constants";
import { prepareChannel } from "./process-memory-views";
import {
  DIRENT_TYPES,
  FILE_MODES,
  PROCESS_FORK_MODE_VFORK,
  type ProcessForkMode,
} from "./generated/abi";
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
import { uninitializedKernelPipeResult } from "./kernel-pipe-transport";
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
import { ProcessMemoryCreatorGate } from "./process-memory-creator-gate";
import { sampleProcessMemoryStats } from "./fork-mechanism-trace";
import type { MachineUsage, PlatformIO } from "./types";
import type {
  CentralizedWorkerInitMessage,
  CentralizedThreadInitMessage,
  WorkerErrorMessage,
  WorkerToHostMessage,
} from "./worker-protocol";
import type {
  HostDiagnostic,
  MainToKernelMessage,
  KernelToMainMessage,
  InitMessage,
  SpawnMessage,
  TerminateProcessMessage,
  HttpRequestMessage,
} from "./node-kernel-protocol";
import { OwnedJobs } from "./owned-jobs";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { closeKernelRealmStorageAsync, kernelRealmDestroyResult } from "./kernel-realm-destroy";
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
import { NodePcmDriver } from "./audio/node-pcm-driver";

if (!parentPort) {
  throw new Error("node-kernel-worker-entry must run in a worker_thread");
}

const port = parentPort;

// --- State ---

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
let persistentOverlayLock: import("node:sqlite").DatabaseSync | null = null;
let pcmDriver: NodePcmDriver | null = null;
let workerAdapter: SupervisedWorkerAdapter;
let maxPages: number = DEFAULT_MAX_PAGES;
let defaultThreadSlots: number = DEFAULT_PROCESS_THREAD_SLOTS;
let processMemoryAllocator: ProcessMemoryAllocator;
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
let injectedExecWorkerConstructionFailure = false;
/** Per-boot scratch directory; cleaned up on `destroy`. Only set when the
 *  worker constructs a `VirtualPlatformIO` from the default mount spec. */
let sessionDir: string | null = null;
let nodeImageReader: NodeImageReader | null = null;
const ENOEXEC = 8;
// [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
// Destroy-time drain bounds; see handleDestroy.
const DESTROY_KILL_DRAIN_TIMEOUT_MS = 1500;
const DESTROY_KILL_DRAIN_POLL_MS = 15;
const PROCESS_WORKER_QUIESCENCE_WAIT_MS = 100;
const EXEC_WORKER_RETIREMENT_WAIT_MS = 5_000;
const PCM_DESTROY_DRAIN_TIMEOUT_MS = 2000;

// Process tracking
interface ForkReplayContext {
  fnPtr: number;
  argPtr: number;
  forkBufAddr: number;
}

interface ProcessInfo extends ProcessGenerationOwnership {
  startupPermit?: Int32Array;
  workerAbsence?: WorkerAbsence;
  workerQuiescence: WorkerQuiescence;
  execRetirement: WorkerQuiescence;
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
const reportedExits = new Set<number>();
const rootfsSnapshotGate = new RootfsSnapshotGate();
const processMemoryCreators = new ProcessMemoryCreatorGate();
const vforkMechanismTraceEnabled = Boolean(process.env.KERNEL_SYSCALL_LOG);

/**
 * The shared lifecycle implementation both host entries call.
 *
 * `terminationProvesQuiescence` is `true` here because Node's
 * `await worker.terminate()` genuinely joins the thread: a worker parked in
 * `Atomics.wait` on a SharedArrayBuffer does not resume once it resolves.
 * The browser entry declares `false` for the same field.
 */
const lifecycle = createProcessLifecycle<ProcessInfo>({
  post: (message) => post(message),
  terminationProvesQuiescence: true,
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

// Workers terminated by the kernel-worker entry itself (handleExit /
// handleExec / handleTerminate). The crash safety-net listener checks
// this set so it doesn't fire for our own teardown calls.
const intentionallyTerminated = new WeakSet<object>();

/**
 * Install a safety-net 'exit' listener on a process worker. If the wasm
 * worker_thread exits unexpectedly (e.g. an uncaught wasm trap that
 * bypasses the SYS_exit_group path), no kernel-side exit handler runs and
 * the host's spawn promise would hang waiting for an exit notification
 * that never comes. This listener detects that case — when the worker we
 * registered here is *still* the one bound to `pid` in `processes` and we
 * didn't terminate it ourselves — and reports the lost Worker to the
 * kernel so the host learns the process is gone. There is no reliable trap
 * reason on this path, so it reports `workerLost` (SIGSEGV).
 */
function installCrashSafetyNet(
  worker: WorkerHandle,
  pid: number,
): void {
  worker.on("exit", (code: number) => {
    if (intentionallyTerminated.has(worker as object)) return;
    const cur = processes.get(pid);
    if (!cur || cur.worker !== worker) return; // already torn down or replaced
    // WHY: a cooperative SYS_exit_group starts teardown before the Worker
    // realm closes, but the Worker can finish naturally before our teardown
    // calls terminate(). Remaining registered during that interval is
    // intentional; diagnosing the normal close as a crash races the exact
    // quiescence fence and emits a false SIGSEGV report.
    if (processTeardowns.has(worker)) return;
    const status = hostProcessFailureExitStatus("workerLost");
    reportHostDiagnostic({
      pid,
      status,
      source: "worker exit event",
      message:
        `[process-worker] pid=${pid} crashed ` +
        `(worker exit code=${code}, no SYS_exit_group from wasm)`,
    });
    void finalizeProcessWorker(pid, worker, status, "workerLost");
  });
}

function installProcessWorkerListeners(
  worker: WorkerHandle,
  pid: number,
  errorLabel = "worker error",
): void {
  kernelWorker.sharedLibraries.listen(worker);
  worker.on("error", (error: Error) =>
    finalizeUnexpectedWorkerError(pid, worker, errorLabel, error));
  worker.on("message", (raw: unknown) => {
    const process = processes.get(pid);
    if (!process || process.worker !== worker) return;
    const message = raw as WorkerToHostMessage;
    if (
      message.type === "memory_quiescent"
      && message.pid === pid
      && message.tid === undefined
    ) {
      if (vforkLifetimes.phaseForChild(process) !== undefined) {
        traceVforkMechanism("memory_quiescent", `child=${pid}`);
      }
      generationObservations.mainQuiescent(process);
      process.workerQuiescence.settle();
      return;
    }
    if (
      message.type === "exec_retired"
      && message.pid === pid
      && message.tid === undefined
    ) {
      process.execRetirement.settle();
      return;
    }
    if (message.type === "error" && message.pid === pid) {
      finalizeProcessWorkerError(pid, worker, message);
    } else if (message.type === "exit" && message.pid === pid) {
      void finalizeProcessWorker(pid, worker, message.status ?? 0);
    } else if (
      message.type === "vm_interrupt_timer"
      && message.pid === pid
    ) {
      handleVmInterruptTimer(message, pid, process);
    } else if (message.type === "fork_host_import") {
      dispatchForkHostImport(worker, message);
    } else if (message.type === "fork_resume_connect") {
      kernelWorker.connectForkResume(message);
    } else if (message.type === "fork_resume_module" && message.pid === pid) {
      kernelWorker.rememberForkResumeModule(process.programModule, message);
    }
  });
  installCrashSafetyNet(worker, pid);
}

// Per-PID thread module cache: lazily compiled on first clone()
const threadModuleCache = new Map<number, WebAssembly.Module>();

// Thread workers per-PID for cleanup
interface ThreadWorkerInfo {
  worker: WorkerHandle;
  channelOffset: number;
  tid: number;
  basePage: number;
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

async function terminateTrackedWorker(
  worker: WorkerHandle,
): Promise<void> {
  intentionallyTerminated.add(worker as object);
  forkHostImportsByWorker.get(worker as object)?.close();
  // The Worker supervisor owns the Worker and terminates it only once it
  // holds no in-thread kernel lock (host/src/worker-supervisor.ts).
  await worker.terminate().catch((error) => {
      console.warn(`[kernel-worker] Worker termination failed: ${String(error)}`);
    });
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
    terminate: (thread) => thread.termination ?? terminateTrackedWorker(thread.worker),
    release: (thread) => threadExits.release(pid, thread.channelOffset),
  });
  return allQuiescent;
}

function reportProcessExit(pid: number, status: number): void {
  if (reportedExits.has(pid)) return;
  reportedExits.add(pid);
  post({ type: "exit", pid, status });
}

// PTY index per-PID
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
          `[node-kernel-worker] pid ${pid} retired its exact process memory ` +
          `before a cleanup callback failed: ${
            result.postCommitError instanceof Error
              ? result.postCommitError.message
              : String(result.postCommitError)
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
  const reason = result.error instanceof Error
    ? result.error.message
    : String(result.error);
  try {
    reportHostDiagnostic({
      pid,
      source,
      ...(status === undefined ? {} : { status }),
      message:
        `[node-kernel-worker] retained pid ${pid}'s exact process memory: ` +
        reason,
    });
  } catch {
    // WHY: the transaction remains in the retry ledger. A closed diagnostic
    // port must not replace the lifecycle error or discard retry authority.
  }
}

// --- Helpers ---

/**
 * Turn an unexpected process-Worker failure into an authoritative signal
 * death, then use the same generation-aware teardown as an ordinary exit.
 *
 * Called from BOTH the `{type:"exit"}` and `{type:"error"}` message
 * handlers below: previously only `exit` ran the cleanup, so a
 * worker that died via `{type:"error"}` (uncaught wasm trap,
 * instantiation failure) left `kernelWorker` with the process still
 * registered. Any concurrent `waitpid` in the parent then hung
 * forever because the kernel never saw the child go zombie.
 *
 * Idempotent: guarded by `cur && cur.worker === worker` so a later
 * `worker.on("exit")` from `installCrashSafetyNet` is a no-op.
 */
async function finalizeProcessWorker(
  pid: number,
  worker: WorkerHandle,
  exitStatus: number,
  // A Worker that posted an exit the kernel did not record is a lost Worker.
  // Normally the kernel already recorded that exit and the report is a no-op.
  cause: HostProcessFailureCause = "workerLost",
  trap?: WasmIndirectCallTrap,
): Promise<void> {
  if (intentionallyTerminated.has(worker as object)) return;
  const cur = processes.get(pid);
  if (!cur || cur.worker !== worker) return;

  // A kernel-side exit callback may already be draining this exact Worker
  // generation. Its teardown deliberately keeps channels registered until
  // every backing Worker is gone, so a trailing worker-main exit/error event
  // must not race in here and deactivate the pid early. The browser entry
  // funnels the same events through finishProcessExit(), whose teardown-map
  // guard provides this ordering directly.
  if (processTeardowns.has(worker)) {
    reportProcessExit(pid, exitStatus);
    return;
  }
  // Synthesize a signal-style death before shared teardown in
  // case the worker died without sending SYS_EXIT_GROUP (uncaught
  // wasm trap, instantiation failure → `{type:"error"}` path).
  // Without this, a concurrent waitpid in the parent blocks until
  // destroy because the kernel never marked the child as a zombie.
  // Idempotent via `hostReaped`: when the kernel already processed
  // a clean SYS_EXIT_GROUP for this pid, this is a no-op.
  // Before any kernel entry for this process: a Worker that died holding the
  // kernel lock would make that entry wait forever.
  if (kernelWorker.failIfDirectWorkerHeldLock(pid, cur.memory)) return;
  try { kernelWorker.notifyHostProcessCrashed(pid, cause, trap); } catch { /* best-effort */ }

  // WHY: ordinary exits and crashes must share one teardown funnel. Keeping a
  // second cleanup sequence here previously let their Worker/channel ordering
  // drift and made it possible to reap Rust state before all Workers stopped.
  await finishProcessExit(pid, exitStatus, worker, "trap");
}

function processWorkerErrorDisposition(reason: string | undefined): {
  exitStatus: number;
  cause: HostProcessFailureCause;
} {
  return {
    exitStatus: classifiedTrapExitStatus(reason) ?? -1,
    cause: classifiedFailureCauseOrFallback(reason),
  };
}

function unexpectedWorkerCrashDisposition(reason: unknown): {
  exitStatus: number;
  cause: HostProcessFailureCause;
} {
  const cause = classifiedFailureCauseOrFallback(reason);
  return { exitStatus: hostProcessFailureExitStatus(cause), cause };
}

/**
 * End a launched process whose Worker the engine refused to construct or
 * start: the constructor threw, or the start message could not be delivered
 * (Chromium throws `DataCloneError: ... out of memory` from postMessage).
 * Only this process ends; the kernel records the refused start (SIGKILL) and
 * its parent reaps it like any process the system killed.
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
  worker: WorkerHandle,
  source: string,
  error: unknown,
): true {
  const status = hostProcessFailureExitStatus("workerStartRefused");
  try {
    reportHostDiagnostic({
      pid,
      status,
      source,
      message:
        `[process-worker] pid=${pid}: Worker could not start: ${formatHostErrorDiagnostic(error)}`,
    });
  } catch {
    // A closed host port must not prevent kernel-side reap.
  }
  void finalizeProcessWorker(pid, worker, status, "workerStartRefused");
  return true;
}

function finalizeProcessWorkerError(
  pid: number,
  worker: WorkerHandle,
  { message, importFailureTrap, wasmIndirectCallTrap }: WorkerErrorMessage,
): void {
  if (intentionallyTerminated.has(worker as object)) return;
  if (processes.get(pid)?.worker !== worker) return;
  const { exitStatus, cause } = processWorkerErrorDisposition(importFailureTrap ?? message);
  reportHostDiagnostic({
    pid,
    status: exitStatus,
    source: "worker-main error message",
    message: `[process-worker] ${message ?? "unknown error"}`,
  });
  void finalizeProcessWorker(pid, worker, exitStatus, cause, wasmIndirectCallTrap);
}

function finalizeUnexpectedWorkerError(
  pid: number,
  worker: WorkerHandle,
  label: string,
  err: unknown,
): void {
  if (intentionallyTerminated.has(worker as object)) return;
  if (processes.get(pid)?.worker !== worker) return;
  const message = err instanceof Error ? (err.message ?? String(err)) : String(err);
  const { exitStatus, cause } = unexpectedWorkerCrashDisposition(err);
  reportHostDiagnostic({
    pid,
    status: exitStatus,
    source: label,
    message: `[kernel-worker] pid=${pid}: ${label}: ${message}`,
  });
  void finalizeProcessWorker(pid, worker, exitStatus, cause, observeWasmIndirectCallTrap(err));
}

const ownedJobs = new OwnedJobs(pid => {
  // A committed child can still be awaiting its Worker; let launch settle first.
  if (processes.has(pid) || groupedSession?.has(pid)) kernelWorker.signalProcess(pid, 9);
}, 256 * 1024, family => kernelWorker.reapOwnedJobExitedProcesses(family), error => {
  terminatePoisonedKernelWorker(error instanceof Error ? error : new Error(String(error)));
});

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
    for (const info of processes.values()) {
      intentionallyTerminated.add(info.worker as object);
      void info.worker.terminate().catch(() => {});
    }
    for (const threads of threadWorkers.values()) {
      for (const thread of threads) {
        intentionallyTerminated.add(thread.worker as object);
        void thread.worker.terminate().catch(() => {});
      }
    }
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

async function createFreshProcessMemory(
  pid: number,
  programBytes: SharedArrayBuffer,
  ptrWidth: 4 | 8,
): Promise<{
  memory: WebAssembly.Memory;
  memoryLease: ProcessMemoryLease;
  layout: ProcessMemoryLayout;
  threadAllocator: ThreadPageAllocator;
}> {
  const heapBase = extractHeapBase(programBytes);
  const tlsRequirements = readThreadTlsRequirements(programBytes);
  const layout = computeProcessMemoryLayout({
    maxPages,
    defaultThreadSlots,
    ptrWidth,
    programBytes,
    heapBase,
  });
  const memoryLease = await processMemoryAllocator.acquireWhenAvailable({
    ptrWidth,
    initialPages: layout.initialPages,
    maximumPages: layout.maximumPages,
  });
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
    // No Worker or kernel registration can exist yet, so the lease still has
    // one owner and may be returned transactionally.
    memoryLease.release();
    throw error;
  }
}

function bufferToArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const out = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(out).set(bytes);
  return out;
}


async function readExecFromVfs(path: string): Promise<ArrayBuffer | null> {
  // The kernel owns `/`, so it is the source of exec bytes for every path it
  // serves. A path it does not own (a host mount beneath `/`) falls through to
  // the host mount table.
  if (rootImage.has()) {
    const fromRootfs = await readRootfsFileWithRetry(kernelWorker, path);
    if (fromRootfs) return bufferToArrayBuffer(fromRootfs);
  }
  const io = vfsExecIO;
  if (!io) return null;
  try {
    const { data, stat } = await readPreparedPlatformFile(io, path);
    if ((stat.mode & FILE_MODES.S_IFMT) === FILE_MODES.S_IFDIR) return null;
    return bufferToArrayBuffer(data);
  } catch (error) {
    if (isMissingPathError(error)) return null;
    throw error;
  }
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
  observeProcessGenerations = msg.observeProcessGenerations === true;
  if (observeProcessGenerations) generationObservations.enable();
  processMemoryCreators.assertOpen("kernel initialization");
  initReady = false;
  injectedExecWorkerConstructionFailure = false;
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
  maxPages = msg.config.maxPages ?? DEFAULT_MAX_PAGES;
  defaultThreadSlots = msg.config.defaultThreadSlots ?? DEFAULT_PROCESS_THREAD_SLOTS;
  processMemoryAllocator = new ProcessMemoryAllocator({
    maxMemories: Math.max(
      1,
      Math.floor(msg.config.maxProcessMemoryBytes / WASM_PAGE_SIZE),
    ),
    maxTotalBytes: msg.config.maxProcessMemoryBytes,
    ...deriveProcessMemoryRetirementAdmissionThresholds(
      msg.config.maxWorkers,
      msg.config.maxProcessMemoryBytes,
    ),
    retirementPressureHook: processMemoryRetirementPressureHook,
    forkCopy: msg.config.forkCopy,
  });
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

  const prepareExecLaunch = async (request: PreparedExecLaunchRequest) => {
        const creatorAdmission = processMemoryCreators.acquire(
          "an exec process Worker",
        );
        try {
          const { pid } = request;
          const execGeneration = processes.get(pid);
          const previousWorker = execGeneration?.worker;
          // The kernel decided the new image's backend. A member's exec
          // stays in its group; an ordinary process either execs ordinary
          // or, when the kernel names a group, execs into it.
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
            // A failed exec returns to the borrowing child. POSIX does not let
            // that release the parent; only a later successful exec or _exit
            // ends the shared-address-space lifetime.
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
                // Notify after handleExec refreshes kernel-side Process.argv so
                // process-table consumers don't refetch stale command names. A
                // post-commit signal death also returns 0 because the old syscall
                // can no longer return; only emit exec when a replacement exists.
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
      dataBufferSize: msg.config.dataBufferSize ?? 65536,
      useSharedMemory: msg.config.useSharedMemory ?? true,
      kernelMaxPages: msg.config.kernelMaxPages,
      rootfsMetadataBytes: msg.config.rootfsMetadataBytes,
      maxVfsFileReadBytes: msg.config.maxVfsFileReadBytes,
      defaultThreadSlots,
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
          // Notify the main thread of every kernel-side process event so
          // Inspector-style UIs (Kandelo) can refresh their process table
          // event-driven. Mirrors the browser-side worker entry.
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
      onExit: handleExit,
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
      (pid, status, generation) => { reportProcessExit(pid, status); ownedJobs.detached(pid); },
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

async function handleSpawn(msg: SpawnMessage) {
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
    const hasProgramBytes = msg.programBytes !== undefined;
    const hasProgramPath = msg.programPath !== undefined;
    if (hasProgramBytes === hasProgramPath) {
      respondError(
        msg.requestId,
        "spawn requires exactly one of programBytes or programPath",
      );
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

    const startProgram = async (
      programBytes: SharedArrayBuffer,
      programModule: WebAssembly.Module,
      argv: ProcessMetadataEntry[],
      committedSecureExec?: boolean,
      memoryGroup?: number,
    ): Promise<number> => {
      if (memoryGroup !== undefined && groupedSession) {
        const secureExec = committedSecureExec ?? await retryKernelEntryResult(() => kernelWorker.processSecureExec(pid));
        if (msg.pty) {
          ptyByPid.set(pid, await prepareProcessPty(kernelWorker, pid, msg, post));
        } else {
          await retryKernelEntryResult(() => kernelWorker.installHostStdinPipe(pid));
          if (msg.stdin) kernelWorker.setStdinData(pid, msg.stdin instanceof Uint8Array ? msg.stdin : new Uint8Array(msg.stdin));
        }
        await groupedSession.launch(pid, memoryGroup, programBytes, programModule, argv, msg.env ?? [], maxPages, defaultThreadSlots, secureExec, committedSecureExec !== undefined);
        respond(msg.requestId, pid); return 0;
      }
      const ptrWidth = detectPtrWidth(programBytes);
      const {
        memory,
        memoryLease,
        layout,
        threadAllocator,
      } = await createFreshProcessMemory(pid, programBytes, ptrWidth);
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
          env: msg.env ?? [],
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

      if (msg.maxAddr != null) {
        kernelWorker.setMaxAddr(pid, msg.maxAddr);
      }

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
        env: msg.env,
        argv,
        ptrWidth,
        kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
        kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
        programArtifactPolicy: kernelWorker.programArtifactPolicy(programModule, programBytes),
      };

      // A constructor may expose Memory to a partially created Worker before it
      // throws, so any failure from this point uses forced retirement.
      workerCreationAttempted = true;
      worker = workerAdapter.createWorker(initData);
      createdWorker = worker;
      bindForkHostImports(worker, forkHostImports);
      createdGeneration = {
        memory,
        memoryLease,
        workerQuiescence: createWorkerQuiescence(),
        execRetirement: createWorkerQuiescence(),
        programBytes,
        programModule,
        libraries,
        worker,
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
      const result = await kernelWorker.launchInitialPath(pid, msg.programPath, msg.argv, msg.env ?? [], async (request) => ({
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
          retire: (commit) => {
            if (workerCreationAttempted) {
              lease.releaseAfterForcedTermination();
            } else {
              lease.release();
            }
            commit(workerCreationAttempted ? "forced" : "quiescent");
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
          // Preserve the original spawn failure in the response.
        }
      }
    }
    if (createdPid !== undefined && !processes.has(createdPid)) ownedJobs.abandon(createdPid);
    respondError(msg.requestId, spawnFailureMessage(e, msg.programPath));
  } finally {
    releaseMutation?.();
  }
}

// --- Process lifecycle callbacks ---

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
        disposition.cause instanceof Error
          ? disposition.cause.message
          : String(disposition.cause)
      }`,
  });

  const childCurrent = processes.get(disposition.childPid);
  if (childCurrent === childGeneration) {
    try {
      kernelWorker.notifyHostProcessCrashed(disposition.childPid, "addressSpaceContained");
    } catch {
      // Continue to the exact-generation teardown funnel.
    }
    await finishProcessExit(
      disposition.childPid,
      status,
      childGeneration.worker,
      "trap",
    );
  }

  if (processes.get(parentPid) === disposition.parentGeneration) {
    try {
      kernelWorker.notifyHostProcessCrashed(parentPid, "addressSpaceContained");
    } catch {
      // Continue to forced host containment even if Rust already exited it.
    }
    await finishProcessExit(
      parentPid,
      status,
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

  // WHY: rejecting onFork here would ask KernelWorker to roll back childPid,
  // which may already name a successful exec replacement. Resolving is safe
  // only because the exact parked parent generation is now absent, so the
  // kernel completion guard cannot publish into its retired channel.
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
  // A sibling pthread can exec or exit the parent image while its calling
  // thread is parked. In that case the original channel no longer exists and
  // the kernel completion guard must observe no current parent generation.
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
  const parentProgram = parentInfo?.programBytes;
  if (!parentProgram || parentInfo.memory !== parentMemory) {
    throw new Error(`Unknown parent generation for pid ${parentPid}`);
  }
  if (vforkLifetimes.hasActiveAddressSpace(parentMemory)) {
    throw new VforkAddressSpaceBusyError();
  }
  if (
    borrowedReplay.prefixBytes <= 0
    || borrowedReplay.prefixBytes > FORK_SAVE_BUFFER_SIZE
    || borrowedReplay.scratchBytes < 0
    || borrowedReplay.scratchBytes > WASM_PAGE_SIZE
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
      `vfork control workspace is unavailable: ${
        error instanceof Error ? error.message : String(error)
      }`,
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
    const workspaceAddress =
      workspaceAllocation.slotStartPage * WASM_PAGE_SIZE;
    kernelWorker.reserveHostRegionAt(
      childPid,
      workspaceAddress,
      PAGES_PER_THREAD * WASM_PAGE_SIZE,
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
      forkResumeModules: kernelWorker.forkResumeModules(parentInfo.programModule),
      // It runs on the parent's memory and loader state.
      libraries: parentInfo.libraries,
      realtimeClock: kernelWorker.getWorkerRealtimeClock(),
      direct: kernelWorker.directAttachment(childPid, childPid, parentMemory),
      pid: childPid,
      programBytes: parentProgram,
      programTemplateId: kernelWorker.wasmModules.programTemplateId(parentProgram),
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
      programArtifactPolicy: kernelWorker.programArtifactPolicy(parentInfo.programModule, parentProgram),
    };

    childWorker = new DeferredWorkerHandle(
      () => workerAdapter.createWorker(childInitData),
    );
    launchedWorker = childWorker;
    bindForkHostImports(childWorker, forkHostImports);
    childGeneration = {
      memory: parentMemory,
      memoryLease: childMemoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      programBytes: parentProgram,
      programModule: parentInfo.programModule,
      libraries: childInitData.libraries ?? [],
      worker: childWorker,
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
    // The exact generation is now sweepable by terminal host destroy. Keep the
    // onFork promise pending to park only the calling guest thread.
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
            // Worker construction can partially publish a realm before throwing.
            // Once marked borrowing, only whole-address-space containment may
            // release the parent's parked syscall.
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
          signal > 0 ? "signal" : "exit",
        );
      } else if (phase === "borrowing" && startFailure === undefined) {
        await finalizeProcessWorker(
          childPid,
          childWorker,
          hostProcessFailureExitStatus("workerStartupFailed"),
          "workerStartupFailed",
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
  // The launch below yields too. A sibling exec may then retire the
  // parent's exact generation, so the committed fork must pass
  // retired-memory admission and own its clone before that first await.
  const { parentInfo, parentProgram, memoryStatsBeforeClone, childMemoryLease } =
    await processMemoryAllocator.admitWhenAvailable(
      parentMemory.buffer.byteLength,
      () => {
        const parentInfo = processes.get(parentPid);
        const parentProgram = parentInfo?.programBytes;
        if (!parentProgram || parentInfo.memory !== parentMemory) {
          throw new Error(`Unknown parent generation for pid ${parentPid}`);
        }
        const memoryStatsBeforeClone = sampleProcessMemoryStats(
          vforkMechanismTraceEnabled,
          processMemoryAllocator,
        );
        const childMemoryLease = acquireForkMemoryClone(
          processMemoryAllocator,
          parentMemory,
          parentInfo.ptrWidth,
          parentInfo.layout.maximumPages,
        );
        return { parentInfo, parentProgram, memoryStatsBeforeClone, childMemoryLease };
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
        memoryStatsAfterClone.liveMemories
        - memoryStatsBeforeClone.liveMemories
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
    if (!await retryKernelEntryResult(
      () => kernelWorker.shouldLaunchPendingChild(childPid),
    )) {
      childMemoryLease.release();
      return [];
    }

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
      forkResumeModules: kernelWorker.forkResumeModules(parentInfo.programModule),
      libraries: kernelWorker.sharedLibraries.forFork(parentInfo.programModule, parentInfo.libraries),
      realtimeClock: kernelWorker.getWorkerRealtimeClock(),
      direct: kernelWorker.directAttachment(childPid, childPid, childMemory),
      pid: childPid,
      programBytes: parentProgram,
      programTemplateId: kernelWorker.wasmModules.programTemplateId(parentProgram),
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
      programArtifactPolicy: kernelWorker.programArtifactPolicy(parentInfo.programModule, parentProgram),
    };

    childWorker = new DeferredWorkerHandle(
      () => workerAdapter.createWorker(childInitData),
    );
    const worker = childWorker;
    launchedWorker = worker;
    bindForkHostImports(worker, forkHostImports);
    childGeneration = {
      memory: childMemory,
      memoryLease: childMemoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      programBytes: parentProgram,
      programModule: parentInfo.programModule,
      libraries: childInitData.libraries ?? [],
      worker,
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
              `Fork child ${childPid} Worker could not start: ${formatHostErrorDiagnostic(startError)}`,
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
    // WHY: only this commit wakes the child inside the inherited fork import.
    // Resolve onFork afterward so the parent cannot observe a child whose
    // continuation has not proved it reached the copied activation.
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
      retire: (commit) => {
        if (!mainNeverCreated) {
          childMemoryLease.releaseAfterForcedTermination();
        } else {
          childMemoryLease.release();
        }
        commit(mainNeverCreated ? "quiescent" : "forced");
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
    targetBytes: programBytes,
    targetModule: programModule,
    argv: launchArgv,
    envp,
  } = request;
  const initiatingInfo = processes.get(pid);
  if (!initiatingInfo) return -3; // ESRCH
  const vforkBorrower = vforkLifetimes.isActiveBorrower(initiatingInfo);
  const newPtrWidth = detectPtrWidth(programBytes);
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
      programBytes,
      newPtrWidth,
    );
  } catch (error) {
    if (error instanceof ProcessMemoryRetirementBacklogError) return -11;
    if (error instanceof ProcessMemoryCapacityError) return -12;
    throw error;
  }
  let preparedTransferred = false;
  let preparedLeaseConsumed = false;
  let replacementRegistered = false;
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

      // Wake the exact old execution generation through the internal exec
      // retirement path. worker-main returns without exiting the persistent
      // kernel process, then worker-entry publishes both exec_retired and
      // memory_quiescent. Those messages are the only proof that the old realm
      // stopped using its Shared Memory; Worker.terminate() alone is not such a
      // fence on every Node-compatible engine.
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
      oldMemoryRetirementSafe = mainQuiescent && threadsQuiescent;
      if (initiatingInfo.worker) {
        await terminateTrackedWorker(initiatingInfo.worker);
      }
      if (mainQuiescent) {
        // Thread fences retire their own exact listeners during slot reclaim.
        // Settle the main listener separately so one unresponsive sibling does
        // not retain an otherwise quiescent generation.
        await kernelWorker.settleRetiredChannelListeners(
          pid,
          initiatingInfo.memory,
          initiatingInfo.channelOffset,
        );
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
          ptrWidth: newPtrWidth,
          metadataPtrWidth: initiatingInfo.ptrWidth,
          brkBase: newLayout.brkBase,
          mmapBase: newLayout.mmapBase,
          maxAddr: newLayout.maxAddr,
          // Refresh kernel-side Process.argv and environment so procfs and
          // kernel APIs reflect the replacement image.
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
      const initData: CentralizedWorkerInitMessage = {
        type: "centralized_init",
        syscallSubmit: kernelWorker.syscallSubmitModules(),
        forkResumeStatus: kernelWorker.forkResumeStatus(),
        forkResumeModules: kernelWorker.forkResumeModules(programModule),
        libraries,
        realtimeClock: kernelWorker.getWorkerRealtimeClock(),
        direct: kernelWorker.directAttachment(pid, pid, newMemory),
        statLeaseBinding: kernelWorker.createStatLeaseBinding(pid, newMemory, newPtrWidth, programModule),
        pid,
        startupPermit,
        programBytes,
        programTemplateId: kernelWorker.wasmModules.programTemplateId(programBytes),
        programModule,
        memory: newMemory,
        channelOffset: newChannelOffset,
        secureExec,
        externrefGenerationId: replacementExternrefGeneration.id,
        forkHostImports: replacementForkHostImports.init,
        argv: launchArgv,
        env: envp,
        ptrWidth: newPtrWidth,
        kernelAbiVersion: kernelWorker.getKernelAbiVersion(),
        kernelAbiContractDigest: kernelWorker.getKernelAbiContractDigest() ?? undefined,
        programArtifactPolicy: kernelWorker.programArtifactPolicy(programModule, programBytes),
      };

      replacementWorker = new DeferredWorkerHandle(() => {
        if (
          (
            process.env.KANDELO_TEST_EXEC_WORKER_CONSTRUCTION_FAILURE === "once"
            || envp.some(value =>
              processMetadataText(value) === "KANDELO_TEST_EXEC_WORKER_CONSTRUCTION_FAILURE=once"
            )
          )
          && !injectedExecWorkerConstructionFailure
        ) {
          injectedExecWorkerConstructionFailure = true;
          throw new Error("injected exec Worker construction failure");
        }
        return workerAdapter.createWorker(initData);
      });
      bindForkHostImports(replacementWorker, replacementForkHostImports);

      // Clear thread module cache — new program binary is different
      threadModuleCache.delete(pid);

      registerObservedProcess(pid, {
        memory: newMemory,
        memoryLease: newMemoryLease,
        startupPermit,
        workerQuiescence: createWorkerQuiescence(),
        execRetirement: createWorkerQuiescence(),
        programBytes,
        programModule,
        libraries,
        worker: replacementWorker,
        channelOffset: newChannelOffset,
        ptrWidth: newPtrWidth,
        secureExec,
        layout: newLayout,
        threadAllocator: newThreadAllocator,
        externrefGeneration: replacementExternrefGeneration,
      });
      preparedTransferred = true;

      // WHY: only terminal messages from every old Worker prove that no realm
      // can still touch this address space. A timeout uses forced retirement,
      // which drops the kernel alias but never recycles the backing.
      await retireSupersededExecGeneration(
        processGenerationDetaches, pid, initiatingInfo, oldMemoryRetirementSafe,
      );
      initiatingLeaseConsumed = true;

      installProcessWorkerListeners(
        replacementWorker,
        pid,
        "exec worker error",
      );
      const startDisposition = await retryKernelEntryResult(() =>
        kernelWorker.startProcessWorkerWhenRunnable(
          pid,
          newMemory,
          () => {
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
                  `vfork child ${pid} exec retired without an exact old-memory fence`,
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
        await terminateTrackedWorker(replacementWorker);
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
              `vfork child ${pid} exec retired without an exact old-memory fence`,
            ),
          );
        }
        await awaitFinalizedProcessTeardown(
          pid,
          signal > 0 ? signalExitStatus(signal) : 0,
          replacementWorker,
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
      // A kernel trap can leave the commit point uncertain. We cannot safely
      // return to the caller, so invalidate the old generation before yielding
      // and report a truthful signal death.
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
      }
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
          // A non-transferred DeferredWorker was never started, so this
          // replacement still has exact single-realm ownership.
          retire: (commit) => {
            prepared.memoryLease.release();
            commit("quiescent");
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

      const message = formatHostErrorDiagnostic(err);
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
      handleExit(pid, hostProcessFailureExitStatus("execTransitionFailed"));
      return 0;
    }
  };
  return { onCommitFailure, startAfterCommit };
}

/**
 * Exec an ordinary process into a memory group. The kernel decided the new
 * image runs in `request.memoryGroup`, before commit, and committed it.
 *
 * The outgoing ordinary image retires exactly as an ordinary exec retires
 * it: its Workers stop, its channels are retired and its Memory is released
 * through the generation ledger. The incoming image then starts as a root of
 * the group with its executable already committed, which is the launch a
 * spawned grouped child takes. The pid, descriptors, signal state and
 * credentials are the kernel's and stay.
 *
 * A refusal before commit returns the errno to the caller, whose image keeps
 * running. After commit the old image is gone, so a failure to start the new
 * one ends the process by signal, as an ordinary exec's does.
 */
async function handleJoinExec(
  request: PreparedExecLaunchRequest,
): Promise<number | PreparedExecLaunchPlan> {
  const {
    pid,
    targetBytes: programBytes,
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
      oldMemoryRetirementSafe = mainQuiescent && threadsQuiescent;
      if (initiatingInfo.worker) {
        await terminateTrackedWorker(initiatingInfo.worker);
      }
      if (mainQuiescent) {
        await kernelWorker.settleRetiredChannelListeners(
          pid,
          initiatingInfo.memory,
          initiatingInfo.channelOffset,
        );
      }
      const handoffExitSignal = await retryKernelEntryResult(
        () => kernelWorker.finalizeExecHandoffTermination(pid),
      );
      if (handoffExitSignal > 0) {
        await awaitFinalizedProcessTeardown(
          pid,
          signalExitStatus(handoffExitSignal),
          initiatingInfo.worker,
          "signal",
        );
        return 0;
      }

      // The group admits this exact committed image, constructs its backing
      // if this is its first launch, and starts the root Worker.
      await session.launch(pid, memoryGroup, programBytes, programModule, launchArgv, envp,
        maxPages, defaultThreadSlots, secureExec, true, true);
      kernelWorker.finishProcessExecHandoff(pid);
      await retireInitiatingGeneration();
      return 0;
    } catch (err) {
      // The commit point is behind us and the old image is not runnable. A
      // kernel refusal here (the group filled or was sealed after the
      // decision, or its backing could not be constructed) or a host failure
      // ends the process by signal, truthfully, as an ordinary exec's
      // post-commit failure does.
      if (initiatingInfo.worker) {
        intentionallyTerminated.add(initiatingInfo.worker as object);
      }
      try {
        kernelWorker.prepareProcessForExec(pid, initiatingInfo.memory);
      } catch {
        // Continue with best-effort process death below.
      }
      try { await retireInitiatingGeneration(); } catch { /* the death below still reports */ }
      const message = formatHostErrorDiagnostic(err);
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
      handleExit(pid, hostProcessFailureExitStatus("execTransitionFailed"));
      return 0;
    }
  };
  return { onCommitFailure, startAfterCommit };
}

/**
 * A member's exec of a program that has no grouped build. The kernel decided
 * the new image is ordinary: a group does not continue through such a
 * program.
 *
 * Before commit this only reserves the ordinary image's Memory, so a refusal
 * returns to the grouped image, which keeps running. After commit the kernel
 * stops the superseded grouped image's Workers, the ordinary image is
 * registered and started in the same process, and the grouped image is
 * retired from its group. The pid, descriptors, signal state and credentials
 * are the kernel's and stay.
 */
async function handleLeaveExec(
  request: PreparedExecLaunchRequest,
): Promise<number | PreparedExecLaunchPlan> {
  const {
    pid,
    targetBytes: programBytes,
    targetModule: programModule,
    argv: launchArgv,
    envp,
  } = request;
  const session = groupedSession;
  if (!session?.has(pid)) return -3; // ESRCH
  const ptrWidth = detectPtrWidth(programBytes);
  const metadataResult = kernelWorker.validateExecMetadata(launchArgv, envp, 4);
  if (metadataResult < 0) return metadataResult;
  let fresh: Awaited<ReturnType<typeof createFreshProcessMemory>>;
  try {
    fresh = await createFreshProcessMemory(pid, programBytes, ptrWidth);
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
        forkResumeModules: kernelWorker.forkResumeModules(programModule),
        libraries,
        statLeaseBinding: kernelWorker.createStatLeaseBinding(pid, memory, ptrWidth, programModule),
        pid,
        programBytes,
        programTemplateId: kernelWorker.wasmModules.programTemplateId(programBytes),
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
      generation = {
        memory,
        memoryLease,
        workerQuiescence: createWorkerQuiescence(),
        execRetirement: createWorkerQuiescence(),
        programBytes,
        programModule,
        libraries,
        worker,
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

      installProcessWorkerListeners(worker, pid, "exec worker error");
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
        await terminateTrackedWorker(worker);
        kernelWorker.finishProcessExecHandoff(pid);
        const signal = await retryKernelEntryResult(
          () => kernelWorker.finalizeExecHandoffTermination(pid),
        );
        await awaitFinalizedProcessTeardown(
          pid,
          signal > 0 ? signalExitStatus(signal) : 0,
          worker,
          signal > 0 ? "signal" : "exit",
        );
        return 0;
      }
      kernelWorker.finishProcessExecHandoff(pid);
      return 0;
    } catch (err) {
      // The commit point is behind us and the grouped image is not runnable.
      // End the process by signal, truthfully, and release what this
      // transition still owns.
      const mainNeverCreated = generation ? sealProcessWorkerAbsence(generation) : !workerStartAttempted;
      if (newWorker) await terminateTrackedWorker(newWorker);
      forkHostImports?.close();
      if (externrefGeneration) externrefProcessOwner.releaseGeneration(externrefGeneration);
      if (!generation) {
        const detachResult = await detachExactProcessGeneration({
          pid,
          generation: { memory, memoryLease },
          operation: registered ? "deactivate" : "none",
          retire: (commit) => {
            if (mainNeverCreated) memoryLease.release();
            else memoryLease.releaseAfterForcedTermination();
            commit(mainNeverCreated ? "quiescent" : "forced");
          },
        });
        if (detachResult.status !== "released") {
          reportRetainedProcessGeneration(pid, "exec replacement rollback", detachResult, hostProcessFailureExitStatus("execTransitionFailed"));
        }
      }
      if (session.has(pid)) superseded?.restore();
      const message = formatHostErrorDiagnostic(err);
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
      handleExit(pid, hostProcessFailureExitStatus("execTransitionFailed"));
      return 0;
    }
  };
  return { onCommitFailure, startAfterCommit };
}

/**
 * Launch a worker for a SYS_SPAWN child whose program is derived from the
 * exact target already committed by the shared worker. This phase only
 * allocates Memory, registers, and launches.
 */
async function handlePosixSpawn(
  parentPid: number,
  childPid: number,
  program: ResolvedSpawnProgram,
  envp: ProcessMetadataEntry[],
): Promise<number> {
  unlaunchedChildren.add(childPid);
  const secureExec = kernelWorker.takeCommittedExecSecureExec(childPid);
  // The shared launcher invokes this callback only after Rust committed the
  // exact pending child. Do not re-enter the kernel while that postcommit
  // transaction is still draining; the first legal liveness fence follows
  // the asynchronous memory allocation below.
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
    );
  } catch (error) {
    if (error instanceof ProcessMemoryRetirementBacklogError) {
      return -11; // EAGAIN
    }
    if (error instanceof ProcessMemoryCapacityError) return -12; // ENOMEM
    throw error;
  }
  const { memory, memoryLease, layout, threadAllocator } = fresh;
  // Allocation admission yielded. Never attach a Worker to a child that
  // became a zombie while the short retirement admission gate drained.
  if (!await retryKernelEntryResult(
    () => kernelWorker.shouldLaunchPendingChild(childPid),
  )) {
    memoryLease.release();
    return 0;
  }
  const channelOffset = layout.channelOffset;
  let newWorker: DeferredWorkerHandle | undefined;
  let registered = false;
  let workerStartAttempted = false;
  let lifecycleTeardownStarted = false;
  let childGeneration: ProcessInfo | undefined;
  let externrefGeneration: ForkExternrefGeneration | undefined;
  let forkHostImports: ForkHostImportOwnerWorker | undefined;
  try {
    // The kernel already created the child Process via kernel_spawn_process.
    // See the launch-continuation retry note on the root spawn path.
    await retryKernelEntryResult(() =>
      kernelWorker.registerProcess(childPid, memory, [channelOffset], {
        ptrWidth,
        brkBase: layout.brkBase,
        mmapBase: layout.mmapBase,
        maxAddr: layout.maxAddr,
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
      forkResumeModules: kernelWorker.forkResumeModules(programModule),
      libraries,
      realtimeClock: kernelWorker.getWorkerRealtimeClock(),
      direct: kernelWorker.directAttachment(childPid, childPid, memory),
      pid: childPid,
      programBytes,
      programTemplateId: kernelWorker.wasmModules.programTemplateId(programBytes),
      programModule,
      memory,
      channelOffset,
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
      // the Worker construction failure an engine reports when it refuses
      // resources, at the point the kernel's deferred start calls it.
      if (envp.some(value =>
        processMetadataText(value) === "KANDELO_TEST_SPAWN_WORKER_START_FAILURE=once")) {
        throw new Error("injected posix_spawn Worker start failure");
      }
      return workerAdapter.createWorker(initData);
    });
    const worker = newWorker;
    bindForkHostImports(worker, processForkHostImports);
    childGeneration = {
      memory,
      memoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      programBytes,
      programModule,
      libraries,
      worker,
      channelOffset,
      ptrWidth,
      secureExec,
      layout,
      threadAllocator,
      externrefGeneration: processExternrefGeneration,
    };
    registerObservedProcess(childPid, childGeneration);

    installProcessWorkerListeners(
      worker,
      childPid,
      "spawn worker error",
    );
    const startDisposition = await retryKernelEntryResult(() =>
      kernelWorker.startProcessWorkerWhenRunnable(
        childPid,
        memory,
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
    const generation = childGeneration ?? { memory, memoryLease };
    const detachResult = await detachExactProcessGeneration({
      pid: childPid,
      generation,
      operation: registered ? "deactivate" : "none",
      retire: (commit) => {
        if (!mainNeverCreated) {
          memoryLease.releaseAfterForcedTermination();
        } else {
          memoryLease.release();
        }
        commit(mainNeverCreated ? "quiescent" : "forced");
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

  // threadModuleCache holds this process image's thread module for all of
  // its threads (and keeps it reachable in the shared cache while the image
  // lives).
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
    const message = formatHostErrorDiagnostic(e);
    reportHostDiagnostic({
      pid,
      source: "clone allocation",
      message: `[kernel-worker] pid=${pid}: ${message}`,
    });
    throw e;
  }
  // Register fnPtr/argPtr so that handleFork can route a fork() from
  // this thread back through its entry point (see ForkContinuationContext
  // in kernel-worker.ts).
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
    // WHY: only a returned backing's fulfilled terminate promise is Node's
    // native join. A constructor that attempted then threw returns no handle
    // to join; its resolved no-op terminate must not authorize slot reuse.
    const safe = threadEntry.workerQuiescence.settled
      || threadEntry.workerAbsence.proven
      || DeferredWorkerHandle.hasCompletedBackingTermination(threadWorker);
    if (safe) {
      await kernelWorker.settleRetiredChannelListeners(
        pid,
        memory,
        alloc.channelOffset,
      );
      processInfo.threadAllocator.free(alloc.basePage);
    } else {
      console.warn(`[kernel-worker] pid=${pid} tid=${tid}: retaining thread slot without an ACK, sealed absence, or joined backing`);
    }
    if (belongsToCurrentProcessImage()) {
      threadExits.release(pid, alloc.channelOffset);
    }
    // Keep an unproven owner in the roster even after its failed launch.
    // Otherwise later process retirement would see no threads and release a
    // backing whose construction outcome was never fenced.
    if (safe) removeThreadWorkerRegistryEntry(threadWorkers, pid, threadEntry);
  };
  const terminateThreadEntry = (): Promise<void> => {
    readiness.retire();
    if (!threadEntry.termination) {
      // Seal before any await: a delayed SIGCONT must never start this slot
      // after absence allowed its channel and allocator page to be reused.
      threadEntry.workerAbsence.seal();
      threadEntry.termination = terminateTrackedWorker(threadWorker).then(
        reclaimThread,
      );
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
      try { kernelWorker.notifyHostProcessCrashed(pid, disposition.cause, trap); } catch { /* best-effort */ }
      void finishProcessExit(pid, disposition.exitStatus);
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
      // memory_quiescent follows after worker-main returns; terminating here
      // would discard the exact ownership fence.
    } else if (m.type === "memory_quiescent" && m.tid === tid) {
      if (m.pid === pid) generationObservations.threadQuiescent(processInfo, threadEntry);
      threadEntry.workerQuiescence.settle();
      void terminateThreadEntry();
    } else if (m.type === "error") {
      failThread(m.message, true, m.wasmIndirectCallTrap, m.importFailureTrap);
    } else if (m.type === "vm_interrupt_timer") {
      if (isCurrentThreadGeneration() && m.pid === pid) {
        handleVmInterruptTimer(m, pid, processInfo);
      }
    } else if (m.type === "fork_host_import") {
      dispatchForkHostImport(threadWorker, m);
    } else if (m.type === "fork_resume_connect") {
      kernelWorker.connectForkResume(m);
    }
  });
  threadWorker.on("error", (err: Error) =>
    failThread(`worker error: ${err.message ?? err}`, false, observeWasmIndirectCallTrap(err)));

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

function handleExit(pid: number, exitStatus: number): void {
  if (groupedSession?.exit(pid, exitStatus)) return;
  const reason: VforkExactCompletionReason =
    signalFromExitStatus(exitStatus) === null ? "exit" : "signal";
  void finishProcessExit(
    pid,
    exitStatus,
    processes.get(pid)?.worker,
    reason,
  );
}

async function awaitFinalizedProcessTeardown(
  pid: number,
  exitStatus: number,
  expectedWorker: ProcessInfo["worker"],
  reason: VforkExactCompletionReason =
    signalFromExitStatus(exitStatus) === null ? "exit" : "signal",
): Promise<void> {
  if (!processTeardowns.has(expectedWorker)) {
    void finishProcessExit(pid, exitStatus, expectedWorker, reason);
  }
  await processTeardowns.get(expectedWorker);
}

async function finishProcessExit(
  pid: number,
  exitStatus: number,
  expectedWorker = processes.get(pid)?.worker,
  vforkReason: VforkExactCompletionReason =
    signalFromExitStatus(exitStatus) === null ? "exit" : "signal",
): Promise<void> {
  if (!expectedWorker) {
    if (unlaunchedChildren.delete(pid)) {
      // Nothing of the child's own was attached, so it is detached as it ends.
      reportProcessExit(pid, exitStatus);
      ownedJobs.detached(pid);
    }
    return;
  }
  const info = processes.get(pid);
  if (!info || info.worker !== expectedWorker) return;
  generationObservations.exited(info, exitStatus);
  vmInterruptTimers.clear(pid, info);

  const existingTeardown = processTeardowns.get(expectedWorker);
  if (existingTeardown) {
    reportProcessExit(pid, exitStatus);
    return;
  }

  const teardown = (async () => {
    // Keep the pid registered until the process worker is gone. musl's
    // _Exit() loops on SYS_exit after SYS_exit_group returns; while worker
    // termination is in flight those duplicate exits still need channel
    // completions, otherwise the worker can park in Atomics.wait with no
    // registered listener left to wake it.
    // Required where the terminate leak is present (Bun today); V8 benefits
    // from the same exact terminal fence instead of relying on forced Worker
    // termination.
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
    const [, threadsQuiescent] = await Promise.all([
      waitForProcessWorkerRetirement(info, retirementWait),
      terminateThreadWorkers(pid),
    ]);
    await terminateTrackedWorker(expectedWorker);
    const exactMemoryTeardown = processWorkerRetirementProven(info) && threadsQuiescent;

    // Deactivate process (zombie until reaped or destroy) after worker
    // termination so no further guest syscalls can arrive on its channel.
    const detachResult = await detachExactProcessGeneration({
      pid,
      generation: info,
      operation: "deactivate",
      retire: (commit) => {
        if (exactMemoryTeardown) {
          info.memoryLease.release();
        } else {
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
        `vfork child ${pid} exited without an exact Worker quiescence fence`,
      ),
    );

    // A superseded old image must not reap the persistent PID that now belongs
    // to its exec successor.
    if (!detachResult.mayReapPid) return;
    try {
      await retryKernelEntryResult(() => kernelWorker.reapHostOwnedExitedProcess(pid));
    } catch (error) {
      reportHostDiagnostic({
        pid,
        status: exitStatus,
        source: "host-owned process reap",
        message:
          `[node-kernel-worker] failed to reap completed host-owned pid ${pid}: ` +
          formatHostErrorDiagnostic(error),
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

  // The process is already a kernel-side zombie at this point. Report the
  // exit before worker-thread teardown so a slow termination cannot make
  // NodeKernelHost.spawn() look like the guest process never exited. The
  // teardown promise remains tracked so destroy() still waits for cleanup.
  reportProcessExit(pid, exitStatus);

  try {
    await teardown;
  } finally {
    processTeardowns.delete(expectedWorker);
  }
}

// --- Terminate ---

async function handleTerminate(msg: TerminateProcessMessage) {
  const pid = msg.pid;
  if (groupedSession?.has(pid)) {
    await retryKernelEntryResult(() => kernelWorker.signalProcess(pid, 9));
    respond(msg.requestId, true); return;
  }
  const info = processes.get(pid);
  if (info) vmInterruptTimers.clear(pid, info);

  // Parity note: the browser host wakes the target to a cooperative exit
  // before this hard terminate (killBlockedProcessForTeardown in
  // browser-kernel-worker-entry.ts's handleTerminateProcess). This handler
  // does not: it terminates the process's workers directly. On Node.js (V8)
  // `Worker.terminate()` reaps a worker parked in `Atomics.wait`, so that
  // frees the thread. Under Bun, which reproduces the
  // JSC-TERMINATE-ATOMICS-WAIT-LEAK defect, a blocked process killed here
  // still leaks its worker: a known gap in this host, not covered by the
  // workaround. Destroy and normal process-exit teardown in this file do
  // wake blocked workers first. See
  // docs/jsc-terminate-atomics-wait-workaround.md.

  // Terminate thread workers
  const threads = threadWorkers.get(pid);
  if (threads) {
    for (const t of threads) {
      intentionallyTerminated.add(t.worker as object);
      forkHostImportsByWorker.get(t.worker as object)?.close();
      await t.worker.terminate().catch(() => {});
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
      // terminate_process is an externally forced boundary, not a
      // cooperative terminal fence. Drop this realm's alias, but never treat
      // the backing as reusable even if Worker.terminate() has resolved.
      retire: (commit) => {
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
        `failed to unregister unknown pid ${pid}: ${
          error instanceof Error ? error.message : String(error)
        }`,
      );
      return;
    }
    threadModuleCache.delete(pid);
    ptyByPid.delete(pid);
  }
  respond(msg.requestId, true);
}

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
  // [RUNTIME-WORKAROUND: JSC-TERMINATE-ATOMICS-WAIT-LEAK]
  // WORKAROUND, remove when the engine bug is fixed; see
  // docs/jsc-terminate-atomics-wait-workaround.md.
  //
  // Where the defect is present, `Worker.terminate()` cannot free a worker
  // parked in Atomics.wait on its syscall channel — the state every blocked
  // process/thread worker sits in — so terminating them directly leaks their
  // threads + committed memory. This host entry backs BOTH Node.js (V8) and
  // Bun; on Bun 1.3.3 the leak reproduces, so we must first wake every blocked
  // worker into a cooperative exit (killAllBlockedForTeardown queues SIGKILL +
  // EINTR; the guest glue runs kernel_exit → wasm trap → the worker idles →
  // terminate() reclaims it). This is harmless on V8, so we do it
  // unconditionally rather than sniff the engine, matching the browser host
  // (which does the same and is likewise a no-op cost on Chrome/V8). Phases
  // mirror browser-kernel-worker-entry.ts performDestroy.
  const destroyProgress = createDestroyProgressReporter((event) =>
    post({ type: "destroy_progress", event }),
  );
  let retiringPids = new Set<number>();
  try { retiringPids = await kernelWorker.beginKernelTeardown(); } catch (e) {
    console.error(`[node-kernel-worker] beginKernelTeardown failed: ${e}`);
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
    await new Promise((r) => setTimeout(r, DESTROY_KILL_DRAIN_POLL_MS));
    liveWoken = liveWokenCount();
  }
  destroyProgress.drained(retiringPids.size - liveWoken);
  if (liveWoken > 0) {
    console.warn(`[node-kernel-worker] destroy drain timed out with woken process(es) still live; force-terminating`);
  }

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
      vmInterruptTimers.clear(pid, info);
      const [workerQuiescent, threadsQuiescent] = await Promise.all([
        waitForProcessWorkerRetirement(info, PROCESS_WORKER_QUIESCENCE_WAIT_MS),
        terminateThreadWorkers(pid),
      ]);
      await terminateTrackedWorker(info.worker);
      externrefProcessOwner.releaseGeneration(info.externrefGeneration);
      const detachResult = await detachExactProcessGeneration({
        pid,
        generation: info,
        operation: "unregister",
        retire: (commit) => {
          if (workerQuiescent && threadsQuiescent) {
            info.memoryLease.release();
          } else {
            info.memoryLease.releaseAfterForcedTermination();
          }
          commit(workerQuiescent && threadsQuiescent ? "quiescent" : "forced");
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
  await Promise.allSettled([...processTeardowns.values()]);
  // A teardown await can race an exec successor into the PID map. Sweep the
  // now-current exact objects, then retry only transactions whose ownership
  // remained unknown because a prior phase threw.
  await retireCurrentGenerations();
  const retryResults = await processGenerationDetaches.retryPending();
  for (const result of retryResults) {
    if (result.status !== "released") {
      console.warn(
        "[node-kernel-worker] destroy retained an exact process generation: " +
        formatHostErrorDiagnostic(result.error),
      );
    }
  }
  // Process workers can still have pthread/JS-worker children. Terminate
  // them explicitly before clearing the map so destroy does not leave worker
  // threads keeping the Vitest fork alive.
  for (const threads of threadWorkers.values()) {
    for (const t of threads) {
      intentionallyTerminated.add(t.worker as object);
      forkHostImportsByWorker.get(t.worker as object)?.close();
      t.worker.terminate().catch(() => {});
    }
  }
  // Only exact-generation transactions may remove map entries. The enclosing
  // creator gate proves no later spawn/exec/fork/clone continuation can install
  // another Worker alias after this check.
  let gracefulDetachComplete =
    processGenerationDetaches.pendingCount === 0 && processes.size === 0;
  vmInterruptTimers.clearAll();
  processTeardowns.clear();
  reportedExits.clear();
  threadModuleCache.clear();
  kernelWorker.wasmModules.clear();
  kernelWorker.sharedLibraries.clear();
  threadWorkers.clear();
  ptyByPid.clear();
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
      processMemoryAllocator.clear();
    } catch (error) {
      gracefulDetachComplete = false;
      console.warn(
        "[node-kernel-worker] process memory allocator retained an unsafe " +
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
      if (processes.size !== 0 || processTeardowns.size !== 0) {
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
      const integrity = msg.portable
        ? await hashStagedRootfsImageAsync(storage,
            await rootfsSnapshotGate.runSnapshot(() =>
              retryKernelEntryResult(() => kernelWorker.stageBootableRootfsImage(storage))))
        : kernelWorker.writeRootfsImageTo(storage);
      closeSync(fd);
      file = undefined;
      if (directory) linkSync(path, msg.path);
      return integrity;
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
    const integrity = msg.portable ? await save() : await rootfsSnapshotGate.runSnapshot(async () => {
      if (processes.size !== 0 || processTeardowns.size !== 0) {
        throw new Error("rootfs export requires a quiescent kernel with no live or tearing-down processes");
      }
      return save();
    });
    respond(msg.requestId, integrity);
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
      void processMemoryCreators
        .run("a host-spawned process Worker", () => handleSpawn(msg))
        .catch((error) => {
          respondError(
            msg.requestId,
            error instanceof Error ? error.message : String(error),
          );
        });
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
      void handleTerminate(msg);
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
