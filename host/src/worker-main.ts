import { processMetadataBytes, type ProcessMetadataEntry } from "./process-metadata-entry";
import { decodeProgramText, privateProgramBytes, type ProgramBytes } from "./program-bytes";
import { ProcessImportFailures } from "./process-import-failure";
import { beginProcessWorkerExecution, isProcessWorkerStartupCanceled } from "./worker-quiescence";
import { attachDirectKernel, type DirectKernel } from "./direct/direct-kernel-instance";
import { syscallSubmitImports } from "./syscall-submit";
import {
  GROUPED_WORKER_EXTENSIONS,
  isProvidedImportModule,
  programLoaderVersion,
  type LoaderVersion,
  resumesContinuationsAlone,
  suspendsContinuations,
} from './program-extensions';
/**
 * Kernel worker entry points.
 *
 * Programs compiled with channel_syscall.c run in Worker threads.
 * All syscalls go through a shared-memory channel to the
 * CentralizedKernelWorker on the main thread.
 */
import {
  readForkSideModuleContract,
  type ForkSideModuleContract,
} from "./fork-side-module-contract";
import {
  EXEC_RETIRE_SIGNAL_CODE,
  EXIT_RETIRE_SIGNAL_CODE,
  type CentralizedWorkerInitMessage,
  type CentralizedThreadInitMessage,
  type WorkerToHostMessage,
} from "./worker-protocol";
import { BorrowedVforkWorkspace } from "./vfork-workspace";
import {
  createCppExceptionTag,
  createLongjmpTag,
  DynamicLinker,
  getTableEntry,
  tableLength,
  type GroupedSideModuleBinding,
  dylinkActivationOwnerRole,
  dylinkRefusesMapping,
  parseDylinkSection,
  forkResumesOnDemand,
  readForkInstrumentCapabilityClaim,
  requireCppExceptionTag,
  requireLongjmpTag,
  SIDE_STACK_GUARD_IMPORTS,
  type DylinkForkActivationOwner,
  type DylinkForkState,
  type GuestLocalFunctionBinding,
  type DylinkMetadata,
  type LoadedSharedLibrary,
} from "./dylink";
import {
  createLibraryImage,
  installLibraryImages,
  libraryFacts,
  libraryImageByVersion,
  libraryImageOf,
  type LibraryImage,
} from "./library-image";
import {
  DylinkForkArchive,
  DylinkForkTableReplica,
  type DylinkForkArchiveSnapshot,
} from "./dylink-fork-archive";
import {
  inspectWasmArtifactPolicy,
  detectPtrWidth,
  extractAbiVersion,
  readWasmFunctionArity,
  readWasmImportDescriptors,
  WASM_PAGE_SIZE,
  WPK_FORK_CORE_FRAME_IMPORT_NAMES,
} from "./constants";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_TEARDOWN,
  CHANNEL_STATUS_PENDING,
  CH_ARG_SIZE,
  CH_ARGS,
  CH_DATA,
  CH_ERRNO,
  CH_REQUEST_FLAGS,
  CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY,
  CH_RETURN,
  CH_SIG_SI_CODE,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  RETIREMENT_IMAGE_REPLACED,
  RETIREMENT_PROCESS_ENDED,
  RETIREMENT_REASON_OFFSET,
  RETIREMENT_WORD_OFFSET,
  EXTENSION_REQUEST_KGPU_V2,
  EXTENSION_REQUEST_MEMGROUP_V1,
  EXTENSION_REQUEST_GROUPED_SIDE_MODULE_V1,
  ERRNO,
  EXTENSION_REQUEST_KLOG_V1,
  EXTENSION_REQUEST_PSYNC_V1,
  EXTENSION_REQUEST_STACK_FAULT_V1,
  HOST_INTERCEPTED_SYSCALLS,
  OPEN_FLAGS,
  KGPU2_OP_ARG_SIZES,
  MEMGROUP_OP_ARG_SIZES,
  POSIX_ARG_MAX_BYTES,
  PROCESS_FORK_MODE_FORK,
  PROCESS_FORK_MODE_VFORK,
  PROCESS_METADATA_ENTRY_MAX_BYTES,
  PROCESS_STARTUP_MAX_ARGV_COUNT,
  PROCESS_STARTUP_MAX_ENVP_COUNT,
  WPK_FORK_EXPORT_MODULE_TABLE_BASELINE,
  WPK_FORK_EXPORT_MODULE_THREAD_BOOTSTRAP,
  WPK_FORK_MODULE_STATE_IMPORT_RECORD_COMMIT,
  WPK_FORK_MODULE_STATE_IMPORT_RECORD_FIND,
  WPK_FORK_MODULE_STATE_IMPORT_RECORD_RESERVE,
  WPK_FORK_REQUIRED_EXPORTS,
  WPK_FORK_CAP_ACTIVATION_STATE_SAFE,
  WPK_FORK_BOUNDARY_IMPORT,
  WPK_FORK_BOUNDARIES_SECTION,
  WPK_FORK_RESUME_SINK_EXPORT,
  type ProcessForkMode,
  PROCESS_MEMORY_DLOPEN_GENERATION_OFFSET_WASM32,
  PROCESS_MEMORY_DLOPEN_GENERATION_OFFSET_WASM64,
  PROCESS_MEMORY_DLOPEN_HEAD_OFFSET_WASM32,
  PROCESS_MEMORY_DLOPEN_HEAD_OFFSET_WASM64,
  PROCESS_MEMORY_DLOPEN_LOCK_OFFSET_WASM32,
  PROCESS_MEMORY_DLOPEN_LOCK_OFFSET_WASM64,
  PROCESS_MEMORY_DLOPEN_OWNER_OFFSET_WASM32,
  PROCESS_MEMORY_DLOPEN_OWNER_OFFSET_WASM64,
  WPK_FORK_FRAME_IMPORT_RESERVE,
} from "./generated/abi";
import { assertDeclaredEnvImports } from "./env-imports";
import {
  FORK_SAVE_BUFFER_SIZE,
  FORK_SAVE_CONTROL_PREFIX_SIZE,
} from "./process-memory";
import {
  ContinuationAllocationError,
  invokeForkContinuationBegin,
  LinkedForkContinuation,
  readLinkedFrameFormat,
  writeForkContinuationAnchor,
} from "./fork-continuation";
import {
  createForkUnwindTag,
  FORK_UNWIND_TAG_IMPORT_MODULE,
  FORK_UNWIND_TAG_IMPORT_NAME,
  isForkUnwindException,
  requireForkUnwindTag,
} from "./fork-unwind-transport";
import { waitForForkReplayCommit } from "./fork-replay-gate";
import {
  computeForkModuleTemplateId,
  computeForkModuleTemplateIdSync,
  ForkModuleStateArena,
  readForkModuleStateDescriptor,
  readForkModuleStateRoot,
} from "./fork-module-state";
import {
  buildForkActivationStateImports,
  ForkActivationRegistry,
  forkActivationRegistrationFromInstance,
  type ForkActivationTableReplication,
  type ForkActivationReferenceReplayImports,
  type ForkActivationRegistration,
} from "./fork-activation-registry";
import {
  buildForkExceptionImports,
  ForkExceptionBroker,
  forkExceptionProviderFromInstance,
  isForkExceptionReraiseImport,
  readForkExceptionCodecDescriptor,
  type ForkExceptionReferenceReplayImports,
  type ForkExceptionProvider,
} from "./fork-exception-provider";
import { ForkEarlyChildReferenceProvider } from "./fork-early-reference-provider";
import {
  decodeSegmentedForkReferenceTransaction,
  type DecodedSegmentedForkReferenceTransaction,
} from "./fork-reference-segments";
import { FORK_REFERENCE_TRANSACTION_OWNER_ID } from "./fork-reference-transaction";
import {
  forkGcCodecProviderFromInstance,
  readForkGcCodecDescriptor,
  type ForkGcCodecProvider,
} from "./fork-gc-codec";
import { continuationLibraryImports } from "./continuation-library";
import {
  ForkProcessContinuationCoordinator,
  programContinuationSites,
  type ContinuationSitesImport,
  type ForkBorrowedReplayWorkspaceRequirements,
} from "./fork-process-continuation";
import { forkResumeSourceFromInstance } from "./fork-resume-catalog";
import { ForkResumeServiceClient } from "./fork-resume-service";
import {
  ForkResumeCode,
  ForkResumePrograms,
  type ForkResumeSavedFrame,
  forkResumeLargestPayload,
  forkResumeProgramKey,
  prepareOnDemandResume,
  resolveContinuationSites,
  resumeOnDemand,
} from "./fork-on-demand-resume";
import {
  ForkExternrefTokenCache,
  ForkExternrefTokenRecipeProvider,
} from "./fork-reference-broker";
import { ForkHostImportWorkerRuntime } from "./fork-host-import-runtime";
import { GroupProcessAddressSpace } from "./process-address-space";
import { trapProcessWorker } from "./fork-worker-import-exceptions";
import { addsRetirementChecks, compileGuestModule, useRetirementChecks } from "./retirement-checks";
import { createHeapSafepointImport } from "./heap-safepoint";
import { createStackCaptureImport } from "./wasm-stack-capture";
import { makeStatLeaseImport, type StatLeaseBinding } from "./stat-lease";
import { readRealtimeClock, type RealtimeClockBinding } from "./vfs/time";
import {
  CLOCK_IMPORT, CLOCK_MODULE, CLOCK_TIMESPEC_BYTES,
  CLOCK_INVALID_ADDRESS, CLOCK_INVALID_ARGUMENT, CLOCK_UNAVAILABLE,
  FORK_RESUME_FRAME_RESERVE,
  FORK_RESUME_IN_PLACE,
  FORK_RESUME_IN_PLACE_TABLE,
  CONTINUATION_LIBRARY_MODULE,
  CONTINUATION_RESUME2_MODULE, CONTINUATION_RESUME2_SITES,
  CONTINUATION_RESUME3_MODULE, CONTINUATION_RESUME3_SITES,
  CONTINUATION_RESUME_MODULE, CONTINUATION_RESUME_SITES,
} from "./generated/program-extensions";
import {
  KGPU2_IMPORT,
  KGPU2_INVALID_ARGUMENT,
  KGPU2_MODULE,
  KLOG_IMPORT,
  KLOG_INVALID_ARGUMENT,
  KLOG_MODULE,
  MEMGROUP_IMPORT,
  MEMGROUP_INVALID_ARGUMENT,
  MEMGROUP_MODULE,
  LOADER_ACTIVATION_FUNCTION_PREFIX,
  LOADER_ACTIVATION_FUNCTIONS,
  LOADER_ADVANCE,
  LOADER_BIND_DATA,
  LOADER_DATA,
  LOADER_PROGRAM_EXPORTS,
  LOADER_BIND_DIRECT,
  LOADER_BIND_FUNCTION_POINTER,
  LOADER_BIND_WEAK,
  LOADER_IMPORT,
  LOADER_INSPECT,
  LOADER_MAP,
  LOADER_MAX_IMPORTS,
  LOADER_RETIRE,
  LOADER_MODULE,
  LOADER_REASON,
  LOADER_TLS_BASE,
  LOADER2_IMPORT,
  LOADER2_MODULE,
  LOADER3_DEFER_CONSTRUCTORS,
  LOADER3_IMPORT,
  LOADER3_INSPECT_VERSION,
  LOADER3_MAP_VERSION,
  LOADER3_MODULE,
  LOADER3_NAME_VERSION,
  PSYNC_BUFFER_TOO_SMALL,
  PSYNC_IMPORT,
  PSYNC_INVALID_ADDRESS,
  PSYNC_INVALID_ARGUMENT,
  PSYNC_MAGIC,
  PSYNC_MAGIC_OFFSET,
  PSYNC_MODULE,
  PSYNC_PACKET_BYTES,
  PSYNC_REQUEST_OFFSET,
  PSYNC_VERSION,
  PSYNC_VERSION_OFFSET,
  STACK_FAULT_IMPORT,
  STACK_FAULT_MODULE,
  STACK_IMPORT,
  STACK_MODULE,
  STACK2_IMPORT,
  STACK2_MODULE,
  STAT_CACHE_IMPORT,
  STAT_CACHE_MODULE,
  FORK_TABLES_GC_TRANSIT_GET,
  FORK_TABLES_GC_TRANSIT_SET,
  FORK_TABLES_MODULE,
  FORK_RESUME_MODULE,
} from "./generated/program-extensions";
import { GroupedWorkerRuntime, assertDeferredGroupedStart } from "./grouped-worker-runtime";
import { sharedMemoryProgramPath } from "./shared-memory-program";
import { WorkerChannelIPC, type GroupedWorkerWait32 } from "./worker-channel-ipc";
import { ProcessAtomicI32, ProcessAtomicU64 } from "./process-atomic-word";
import { processDataView, processMemoryByteLength, readProcessBytes, writeProcessBytes, checkProcessWriteRange,
  type ProcessMemorySource, type ProcessDataView } from "./process-memory-views";
import {
  ForkImportedGlobalCapture,
  ForkImportedGlobalPlanner,
  type ForkWasmImports,
  type PreparedForkParentActivation,
} from "./fork-imported-globals";
import {
  checkedWasmGuestPointerOffset,
  type WasmGuestPointer,
} from "./wasm-guest-pointer";
// WASI detection helpers are tiny and live in their own file so we can
// import them eagerly without dragging in the 1300-line WasiShim class.
// The shim itself is dynamically imported below, only when a worker
// actually needs to host a wasi_snapshot_preview1 module — which our
// native channel-syscall binaries (mariadbd, dinit, dash, coreutils,
// everything compiled by wasm32-posix) never trigger.
import { isWasiModule, wasiModuleDefinesMemory } from "./wasi-detect";
import { observeWasmIndirectCallTrap } from "./trap-signals";
import { synchronizeReceivedSharedWasmMemory } from "./shared-wasm-memory-growth";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";
import { instantiateOnProcessMemory, instantiateOnProcessMemoryAsync } from "./instance-memory-size";
import {
  registerDecodedWasmModuleReflection,
  registerWasmModuleReflection,
  wasmModuleExports,
  wasmModuleImports,
} from "./wasm-module-reflection";
export interface MessagePort {
  postMessage(msg: unknown, transferList?: unknown[]): void;
  on(event: string, handler: (...args: unknown[]) => void): void;
}

function alignUp(value: number, align: number): number {
  return Math.ceil(value / align) * align;
}

const SYS_MMAP_NR = ABI_SYSCALLS.Mmap;
const PROT_READ_WRITE = 3;
const MAP_PRIVATE_ANONYMOUS = 0x22;
const SIGKILL = 9;
const EINTR_ERRNO = 4;

/** @internal Exported so cross-engine exit-trap recognition is tested. */
export function isWasmUnreachableTrap(error: unknown): boolean {
  // WHY: WebKit describes the same Wasm `unreachable` trap as
  // "Unreachable code should not be executed" while V8 uses lowercase
  // "unreachable". The RuntimeError guard keeps an ordinary JavaScript Error
  // containing that word from masquerading as a committed guest exit.
  return error instanceof WebAssembly.RuntimeError
    && /\bunreachable\b/i.test(error.message);
}

function isExecRetirementTrap(
  error: unknown,
  memory: ProcessMemorySource,
  channelOffset: number,
  exited = false,
): boolean {
  return error instanceof WebAssembly.RuntimeError
    && (isExecRetirementMarker(processDataView(memory), channelOffset)
      || (!exited && isWasmUnreachableTrap(error)
        && retirementReason(memory, channelOffset) === RETIREMENT_IMAGE_REPLACED));
}

/** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Why the host retired
 * this thread, or 0 (docs/in-thread-kernel.md, "Ending
 * Workers on JavaScriptCore"). A memory group stops its threads its own way. */
function retirementReason(memory: ProcessMemorySource, channelOffset: number): number {
  if (memory instanceof GroupProcessAddressSpace) return 0;
  // The host stores the reason, then clears the word. The program's checks
  // read the word with ordinary loads, so read it again in order.
  const word = new BigInt64Array(memory.buffer, channelOffset + RETIREMENT_WORD_OFFSET, 1);
  if (Atomics.load(word, 0) !== 0n) return 0;
  return Atomics.load(new Int32Array(memory.buffer, channelOffset + RETIREMENT_REASON_OFFSET, 1), 0);
}

function processImportFailures(
  memory: ProcessMemorySource,
  channelOffset: number,
  grouped: GroupedWorkerRuntime | undefined,
  didExit: () => boolean,
): ProcessImportFailures {
  const stopped = (): boolean => grouped?.stopRequested === true;
  return new ProcessImportFailures((error) => {
    if (stopped()) return true;
    try {
      return (didExit() && isWasmUnreachableTrap(error))
        || isExecRetirementTrap(error, memory, channelOffset)
        || isTornDownChannelTrap(error, memory, channelOffset)
        || isExitedWorkerRetirement(memory, channelOffset);
    } catch (readError) {
      // The group stop can land after the check above. The marker read then
      // unwinds instead of reading the stopped address space, and the stop
      // itself is the retirement.
      if (stopped()) return true;
      throw readError;
    }
  });
}

function isExitedWorkerRetirement(
  memory: ProcessMemorySource,
  channelOffset: number,
): boolean {
  const view = processDataView(memory);
  return view.getUint32(channelOffset + CH_SIG_SIGNUM, true) === SIGKILL
    && view.getUint32(channelOffset + CH_SIG_SI_CODE, true) === EXIT_RETIRE_SIGNAL_CODE;
}

/**
 * Process teardown retired this Worker's idle channel while the program ran
 * (`Teardown`; host/src/kernel-worker.ts, `#retireIdleChannelForTeardown`):
 * its process had ended, typically while this thread slept in an in-thread
 * kernel call. The submit module (crates/syscall-submit) then leaves Wasm
 * with an `unreachable` trap. A program with retirement checks does the same
 * at its next check once the host retired it because its process ended
 * (host/src/retirement-checks.ts). That is the Worker's retirement, not a guest
 * failure: Rust already recorded the exit, and the wrapper's fence follows.
 *
 * `exited` says the thread's own exit call returned before it trapped. The
 * trap is then that exit's, whatever the reason says since, and the Worker
 * reports the exit.
 */
function isTornDownChannelTrap(
  error: unknown,
  memory: ProcessMemorySource,
  channelOffset: number,
  exited = false,
): boolean {
  return isWasmUnreachableTrap(error)
    && ((!exited && retirementReason(memory, channelOffset) === RETIREMENT_PROCESS_ENDED)
      || processDataView(memory).getUint32(channelOffset + CH_STATUS, true) === CHANNEL_STATUS_TEARDOWN);
}

/**
 * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
 * Whether the kernel's module for this program has no retirement checks
 * because it does not import its channel's address, as a WASI module does
 * not. This Worker then compiles it again with the address in its checks.
 */
function needsOwnRetirementChecks(module: WebAssembly.Module, bytes: ProgramBytes): boolean {
  if (!addsRetirementChecks()) return false;
  // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] Answer from the
  // program's bytes, which JavaScriptCore may be unable to reflect.
  registerWasmModuleReflection(module, bytes);
  return !wasmModuleImports(module).some((entry) =>
    entry.module === "env" && entry.name === "__channel_base" && entry.kind === "global");
}

/** @internal Exported so the teardown decision is tested without a live channel. */
export function isProcessTeardownInterrupt(
  view: ProcessDataView,
  channelOffset: number,
  errno: number,
): boolean {
  return errno === EINTR_ERRNO
    && view.getUint32(channelOffset + CH_SIG_SIGNUM, true) === SIGKILL;
}

/** The process ended while the host prepared a library for a new thread. The
 * thread has not run, and no failure is to be reported. */
class ProcessTeardownInterrupt extends Error {
  constructor() { super("the process ended while a library was mapped"); }
}

function clearWorkerRetirementMarker(
  memory: ProcessMemorySource,
  channelOffset: number,
): void {
  const view = processDataView(memory);
  view.setUint32(channelOffset + CH_SIG_SIGNUM, 0, true);
  view.setUint32(channelOffset + CH_SIG_SI_CODE, 0, true);
}

/** @internal Exported so ABI-generated retirement-marker decoding is tested. */
export function isExecRetirementMarker(
  view: ProcessDataView,
  channelOffset: number,
): boolean {
  return view.getUint32(channelOffset + CH_SIG_SIGNUM, true) === SIGKILL
    && view.getUint32(channelOffset + CH_SIG_SI_CODE, true)
      === EXEC_RETIRE_SIGNAL_CODE;
}

function markDeferredSignalDelivery(
  view: ProcessDataView,
  channelOffset: number,
): void {
  view.setUint32(
    channelOffset + CH_REQUEST_FLAGS,
    CH_REQUEST_FLAG_DEFER_SIGNAL_DELIVERY,
    true,
  );
}

function clearDeferredSignalDelivery(
  view: ProcessDataView,
  channelOffset: number,
): void {
  view.setUint32(channelOffset + CH_REQUEST_FLAGS, 0, true);
}

/**
 * Resume an on-demand fork program's saved stack in this Worker, from the
 * process's main entry or a pthread's start function alike: take the frames
 * and run the generated code, which reads them where the committed chain
 * holds them. `fork` is the leaf, the fork import replay would have reached.
 * Returns what the outermost frame's function returns.
 */
function resumeOnDemandInWorker(options: {
  readonly label: string;
  readonly code: ForkResumeCode;
  readonly continuation: { takeOnDemandFrames(): ForkResumeSavedFrame[] };
  readonly programs: ForkResumePrograms;
  readonly memory: ProcessMemorySource;
  readonly ptrWidth: 4 | 8;
  readonly fork: () => unknown;
}): unknown {
  return resumeOnDemand({
    label: options.label,
    code: options.code,
    memory: options.memory,
    ptrWidth: options.ptrWidth,
    frames: options.programs.frames(options.continuation.takeOnDemandFrames(), options.label),
    leaf: options.fork,
  });
}

/**
 * The `kandelo.fork-resume.v1` in-place resume import: the capture ends at
 * the frame just committed. Either its storage ran out there, and the fork
 * fails, or the frame is a sink (docs/plans/2026-10-02-fork-sinks.md), whose
 * callers never unwind, and `completeCapturedFork` forks now, as replay's
 * `env.__wpk_fork_boundary` does. Then put the function that resumes the
 * frame and the frames below it, the fork returning its result through
 * `fork` (the leaf), in slot 0 of the in-place table of `program`, the
 * program that committed the frame, which calls it next.
 */
function resumeInPlace(options: {
  readonly label: string;
  readonly code: ForkResumeCode | undefined;
  readonly coordinator: ForkProcessContinuationCoordinator;
  readonly programs: ForkResumePrograms;
  readonly program: WebAssembly.Instance | null | undefined;
  readonly memory: ProcessMemorySource;
  readonly ptrWidth: 4 | 8;
  readonly completeCapturedFork: () => void;
  readonly fork: () => unknown;
}): void {
  const { label, code, coordinator, program } = options;
  if (!code || !program) {
    throw new Error(
      `${label}: in-place fork resume without on-demand resume code; `
      + "the main program has not started or resumes by replay",
    );
  }
  const table = program.exports[FORK_RESUME_IN_PLACE_TABLE];
  if (!(table instanceof WebAssembly.Table)) {
    throw new Error(`${label}: on-demand program exports no ${FORK_RESUME_IN_PLACE_TABLE} table`);
  }
  if (coordinator.captureStorageExhausted()) {
    coordinator.beginInPlaceAbort();
  } else {
    options.completeCapturedFork();
  }
  table.set(0, prepareOnDemandResume({
    label,
    code,
    memory: options.memory,
    ptrWidth: options.ptrWidth,
    frames: options.programs.frames(coordinator.takeOnDemandFrames(), label),
    leaf: options.fork,
  }));
}

/**
 * This Worker's connection to the kernel's fork resume generator, made at
 * its first use: the generator's end of a new channel goes to the kernel
 * worker, which hands it on (`fork-resume-service.ts`).
 */
function forkResumeServiceClient(
  port: MessagePort,
  pid: number,
  status: SharedArrayBuffer,
): ForkResumeServiceClient {
  return new ForkResumeServiceClient((generator, response) => {
    port.postMessage(
      { type: "fork_resume_connect", pid, port: generator, response } satisfies WorkerToHostMessage,
      [generator],
    );
  }, status);
}

/** Give a resume module this Worker compiled to the kernel worker's cache. */
function reportResumeModule(
  port: MessagePort,
  pid: number,
): (shape: string, module: WebAssembly.Module) => void {
  return (shape, module) => {
    port.postMessage({ type: "fork_resume_module", pid, shape, module } satisfies WorkerToHostMessage);
  };
}

/** What a Worker supplies to a program that suspends continuations but cannot fork. */
interface ContinuationResume {
  /** The program's `kandelo.continuation-resume` imports, of any version. */
  readonly imports: WebAssembly.Imports;
  /** Name the instance whose site table the import fills. */
  bind(instance: WebAssembly.Instance): void;
}

/**
 * The generated resume code of a program that suspends guest-local
 * continuations but cannot fork, for one Worker of its process, or
 * undefined for any other program. A program that can fork gets the same
 * code through the imports of its fork coordinator.
 */
async function continuationResumeAlone(options: {
  readonly label: string;
  readonly module: WebAssembly.Module;
  /** The original program, not a thread variant, whose code offsets move. */
  readonly programBytes: ProgramBytes;
  readonly templateId: Uint8Array | undefined;
  readonly memory: ProcessMemorySource;
  readonly ptrWidth: 4 | 8;
  readonly code: ForkResumeCode;
}): Promise<ContinuationResume | undefined> {
  const { label, module, programBytes, memory, ptrWidth, code } = options;
  if (!resumesContinuationsAlone(module)) return undefined;
  const key = forkResumeProgramKey(
    options.templateId ?? await computeForkModuleTemplateId(privateProgramBytes(programBytes)),
  );
  const programs = new ForkResumePrograms();
  const resolve: ContinuationSitesImport = (activation, sites, count) =>
    resolveContinuationSites({ label, code, programs, memory, ptrWidth, activation, sites, count });
  const resolveOwn = programContinuationSites(resolve);
  return {
    imports: {
      [CONTINUATION_RESUME_MODULE]: { [CONTINUATION_RESUME_SITES]: resolveOwn },
      [CONTINUATION_RESUME2_MODULE]: { [CONTINUATION_RESUME2_SITES]: resolveOwn },
      [CONTINUATION_RESUME3_MODULE]: { [CONTINUATION_RESUME3_SITES]: resolve },
    },
    bind(instance) {
      programs.add(0, { key, module, bytes: new Uint8Array(programBytes), instance }, label);
    },
  };
}

/**
 * Send a sealed capture's sites to the generator before the fork syscall,
 * so the module is ready, or nearly, when the parent and its child resume.
 * Only a head start: whatever fails here fails again, and is reported, at
 * the resume.
 */
function prepareOnDemandModule(
  code: ForkResumeCode | undefined,
  programs: ForkResumePrograms,
  continuation: ForkProcessContinuationCoordinator,
  label: string,
): void {
  if (code === undefined) return;
  try {
    const captured = continuation.capturedOnDemandSites();
    if (captured !== undefined) code.prepare(programs.sites(captured, label), label);
  } catch {
    // The resume generates and reports.
  }
}

/** `read` once, when first asked. */
function once(read: () => number): () => number {
  let value: number | undefined;
  return () => (value ??= read());
}

function continuationMmap(
  memory: ProcessMemorySource,
  channelOffset: number,
  size: number,
  label: string,
  groupedWait32?: GroupedWorkerWait32,
): number {
  const channel = new WorkerChannelIPC(memory, channelOffset, groupedWait32);
  const base = channelOffset;
  let view = channel.view();
  view.setInt32(base + CH_SYSCALL, SYS_MMAP_NR, true);
  view.setBigInt64(base + CH_ARGS + 0 * CH_ARG_SIZE, 0n, true);
  view.setBigInt64(base + CH_ARGS + 1 * CH_ARG_SIZE, BigInt(size), true);
  view.setBigInt64(
    base + CH_ARGS + 2 * CH_ARG_SIZE,
    BigInt(PROT_READ_WRITE),
    true,
  );
  view.setBigInt64(
    base + CH_ARGS + 3 * CH_ARG_SIZE,
    BigInt(MAP_PRIVATE_ANONYMOUS),
    true,
  );
  view.setBigInt64(base + CH_ARGS + 4 * CH_ARG_SIZE, -1n, true);
  view.setBigInt64(base + CH_ARGS + 5 * CH_ARG_SIZE, 0n, true);
  markDeferredSignalDelivery(view, base);
  channel.publishAndWait();

  view = channel.view();
  const result = Number(view.getBigInt64(base + CH_RETURN, true));
  const err = view.getUint32(base + CH_ERRNO, true);
  clearDeferredSignalDelivery(view, base);
  channel.resetStatus();
  if (err || result < 0) {
    const errno = err || -result;
    throw new ContinuationAllocationError(
      errno,
      size,
      `${label}: mmap(${size}) failed errno=${errno}`,
    );
  }
  return result;
}

function continuationMunmap(
  memory: ProcessMemorySource,
  channelOffset: number,
  addr: number,
  size: number,
  label: string,
  groupedWait32?: GroupedWorkerWait32,
): void {
  const channel = new WorkerChannelIPC(memory, channelOffset, groupedWait32);
  const base = channelOffset;
  const view = channel.view();
  view.setInt32(base + CH_SYSCALL, ABI_SYSCALLS.Munmap, true);
  view.setBigInt64(base + CH_ARGS + 0 * CH_ARG_SIZE, BigInt(addr), true);
  view.setBigInt64(base + CH_ARGS + 1 * CH_ARG_SIZE, BigInt(size), true);
  for (let i = 2; i < 6; i++) {
    view.setBigInt64(base + CH_ARGS + i * CH_ARG_SIZE, 0n, true);
  }
  markDeferredSignalDelivery(view, base);
  channel.publishAndWait();
  const resultView = channel.view();
  const result = Number(resultView.getBigInt64(base + CH_RETURN, true));
  const err = resultView.getUint32(base + CH_ERRNO, true);
  clearDeferredSignalDelivery(resultView, base);
  channel.resetStatus();
  // Teardown interrupts every channel, including this host-side call. The
  // address space dies with the process, and the queued SIGKILL stays in place
  // for the guest's post-syscall exit.
  if (isProcessTeardownInterrupt(resultView, base, err || -result)) return;
  if (err || result < 0) {
    throw new Error(
      `${label}: munmap(0x${addr.toString(16)}, ${size}) failed errno=${err || -result}`,
    );
  }
}

/**
 * Build kernel.* import stubs for channel-mode Wasm modules.
 * Both process and thread workers need these because the musl overlay CRT
 * imports kernel.* functions for argc/argv, environ, fork state, and clone.
 *
 * Startup metadata pointers are checked against their declared process
 * pointer width before any guest-memory view is created.
 */
type KernelImports = Record<string, WebAssembly.ExportValue> & {
  kernel_exit: (status: number) => void;
  kernel_fork: (mode: number) => number;
};

const STARTUP_E2BIG = 7;
const STARTUP_EAGAIN = 11;
const STARTUP_EFAULT = 14;
const STARTUP_EINVAL = 22;
const STARTUP_ERANGE = 34;

function processForkMode(value: number): ProcessForkMode | null {
  if (value === PROCESS_FORK_MODE_FORK) return PROCESS_FORK_MODE_FORK;
  if (value === PROCESS_FORK_MODE_VFORK) return PROCESS_FORK_MODE_VFORK;
  return null;
}

function processForkSyscall(mode: ProcessForkMode): number {
  return mode === PROCESS_FORK_MODE_VFORK
    ? HOST_INTERCEPTED_SYSCALLS.SYS_VFORK
    : HOST_INTERCEPTED_SYSCALLS.SYS_FORK;
}

interface EncodedStartupMetadata {
  argv: readonly Uint8Array[];
  env: readonly Uint8Array[];
}

function encodeStartupMetadata(
  argv: readonly ProcessMetadataEntry[],
  env: readonly ProcessMetadataEntry[],
  ptrWidth: 4 | 8,
): EncodedStartupMetadata {
  if (argv.length > PROCESS_STARTUP_MAX_ARGV_COUNT) {
    throw new RangeError(
      `startup argv count exceeds ${PROCESS_STARTUP_MAX_ARGV_COUNT}: errno ${STARTUP_E2BIG}`,
    );
  }
  if (env.length > PROCESS_STARTUP_MAX_ENVP_COUNT) {
    throw new RangeError(
      `startup environment count exceeds ${PROCESS_STARTUP_MAX_ENVP_COUNT}: errno ${STARTUP_E2BIG}`,
    );
  }

  // The two terminating null pointers count even for empty vectors.
  let representedBytes = 2 * ptrWidth;
  const encodeVector = (
    values: readonly ProcessMetadataEntry[],
    label: string,
  ): readonly Uint8Array[] => values.map((value, index) => {
    if (typeof value !== "string" && !(value instanceof Uint8Array)) {
      throw new TypeError(`${label}[${index}] must be text or a byte array`);
    }
    const encoded = processMetadataBytes(value);
    if (encoded.includes(0)) {
      throw new TypeError(`${label}[${index}] contains a NUL byte`);
    }
    if (encoded.byteLength > PROCESS_METADATA_ENTRY_MAX_BYTES) {
      throw new RangeError(
        `${label}[${index}] exceeds the per-entry startup transfer limit: ` +
          `errno ${STARTUP_E2BIG}`,
      );
    }
    representedBytes += ptrWidth + encoded.byteLength + 1;
    if (
      !Number.isSafeInteger(representedBytes)
      || representedBytes > POSIX_ARG_MAX_BYTES
    ) {
      throw new RangeError(
        `startup argv/environment representation exceeds ARG_MAX: ` +
          `errno ${STARTUP_E2BIG}`,
      );
    }
    return typeof value === "string" ? encoded : encoded.slice();
  });

  // WHY: startup imports can be queried twice (size, then exact copy). Encode
  // once so no caller mutation or coercion can make the second observation
  // name different bytes after the guest has allocated its lifetime region.
  return {
    argv: encodeVector(argv, "startup argv"),
    env: encodeVector(env, "startup environment"),
  };
}

function buildKernelImports(
  memory: ProcessMemorySource,
  channelOffset: number,
  ptrWidth: 4 | 8,
  argv: ProcessMetadataEntry[] | undefined,
  envVars: ProcessMetadataEntry[] | undefined,
  secureExec: boolean,
  onKernelExit?: (status: number) => void,
  groupedWait32?: GroupedWorkerWait32,
): KernelImports {
  const channel = new WorkerChannelIPC(memory, channelOffset, groupedWait32);
  const metadata = encodeStartupMetadata(argv ?? [], envVars ?? [], ptrWidth);
  // The legacy clone payload remains a fixed wasm32 pair in CH_DATA.
  const n = (value: number | bigint): number =>
    typeof value === "bigint" ? Number(value) : value;
  const copyEntry = (
    entries: readonly Uint8Array[],
    index: number,
    bufPtr: WasmGuestPointer,
    bufCapacity: number,
    label: string,
  ): number => {
    if (
      !Number.isSafeInteger(index)
      || index < 0
      || index >= entries.length
      || !Number.isSafeInteger(bufCapacity)
      || bufCapacity < 0
    ) {
      return -STARTUP_EINVAL;
    }
    const encoded = entries[index];
    if (bufCapacity === 0) {
      // Zero capacity is a side-effect-free complete-length query. The CRT
      // follows it with one exact-capacity copy into its mmap-owned region.
      return encoded.byteLength;
    }
    if (bufCapacity < encoded.byteLength) return -STARTUP_ERANGE;
    if (bufPtr === 0 || bufPtr === 0n) return -STARTUP_EFAULT;

    let range: { offset: number; length: number };
    try {
      range = checkedWasmMemoryRange(
        memory,
        bufPtr,
        encoded.byteLength,
        ptrWidth,
        label,
      );
      // Own the launch snapshot; grouped writes preflight every mapped page.
      writeProcessBytes(memory, range.offset, encoded);
    } catch {
      return -STARTUP_EFAULT;
    }
    return encoded.byteLength;
  };

  return {
    // CRT argv support
    kernel_get_argc: (): number => metadata.argv.length,
    kernel_argv_read: (index: number, bufPtr: number | bigint, bufMax: number): number => {
      return copyEntry(metadata.argv, index, bufPtr, bufMax, "kernel_argv_read");
    },

    // CRT environ support
    kernel_environ_count: (): number => metadata.env.length,
    kernel_environ_get: (index: number, bufPtr: number | bigint, bufMax: number): number => {
      return copyEntry(metadata.env, index, bufPtr, bufMax, "kernel_environ_get");
    },

    // Sticky kernel-owned state captured for this exact process image.
    kernel_get_secure_exec: (): number => secureExec ? 1 : 0,

    // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] Called by the
    // channel wait of a program linked before kandelo.syscall-submit, after
    // a bounded wait times out; lets a JavaScriptCore VM
    // finish a collection begun before the thread blocked (suspected cause;
    // see docs/browser-support.md).
    kernel_heap_safepoint: createHeapSafepointImport(),

    // Fork/exec state — not a fork child.
    kernel_is_fork_child: (): number => 0,
    kernel_apply_fork_fd_actions: (): number => 0,
    kernel_get_fork_exec_path: (_buf: number | bigint, _max: number): number =>
      0,
    kernel_get_fork_exec_argc: (): number => 0,
    kernel_get_fork_exec_argv: (
      _index: number,
      _buf: number | bigint,
      _max: number,
    ): number => 0,
    kernel_push_argv: (_ptr: number | bigint, _len: number): number => -38,
    kernel_clear_fork_exec: (): number => 0,

    // Exec dispatches through channel
    kernel_execve: (_pathPtr: number | bigint): number => -38, // ENOSYS

    // Exit dispatches through channel (SYS_EXIT)
    kernel_exit: (status: number): void => {
      const view = processDataView(memory);
      const base = channelOffset;
      if (isExecRetirementMarker(view, base) || isExitedWorkerRetirement(memory, base)) {
        // Rust already committed exec or exit. Unwind without another
        // syscall, then let the entry wrapper publish memory_quiescent.
        // Keep the marker until the Worker boundary: import adapters can
        // re-trap and replace the JavaScript exception identity.
        return trapProcessWorker();
      }
      view.setInt32(base + CH_SYSCALL, ABI_SYSCALLS.Exit, true);
      view.setBigInt64(base + CH_ARGS, BigInt(status), true);
      // Teardown can wake a request before dispatch consumes its flags.
      // Exit is a fresh raw request, never that prior opaque record or
      // cancellation point; inheriting those flags can reject the exit.
      view.setUint32(base + CH_REQUEST_FLAGS, 0, true);

      // Wait until the reusable kernel transaction returns and the host has
      // committed the exit before terminating this disposable process Worker.
      channel.publishAndWait();
      onKernelExit?.(status);
      // Execute unreachable inside Wasm: a RuntimeError thrown by JavaScript
      // is catchable by guest noexcept handlers, which can issue writev on
      // this now-retired channel and leave the Worker blocked forever where
      // terminate() cannot reclaim a blocked Worker (Bun today; older WebKit).
      // This disposable Worker trap also enforces `_Noreturn` for callers
      // without a trailing unreachable; the reusable kernel never traps.
      return trapProcessWorker();
    },

    // Clone dispatches through channel (SYS_CLONE)
    kernel_clone: (
      fnPtr: number | bigint,
      stackPtr: number | bigint,
      flags: number,
      arg: number | bigint,
      ptidPtr: number | bigint,
      tlsPtr: number | bigint,
      ctidPtr: number | bigint,
    ): number => {
      const SYS_CLONE_NR = ABI_SYSCALLS.Clone;
      const view = processDataView(memory);
      const base = channelOffset;
      view.setInt32(base + CH_SYSCALL, SYS_CLONE_NR, true);
      view.setBigInt64(base + CH_ARGS + 0 * CH_ARG_SIZE, BigInt(flags), true);
      view.setBigInt64(
        base + CH_ARGS + 1 * CH_ARG_SIZE,
        BigInt(stackPtr),
        true,
      );
      view.setBigInt64(base + CH_ARGS + 2 * CH_ARG_SIZE, BigInt(ptidPtr), true);
      view.setBigInt64(base + CH_ARGS + 3 * CH_ARG_SIZE, BigInt(tlsPtr), true);
      view.setBigInt64(base + CH_ARGS + 4 * CH_ARG_SIZE, BigInt(ctidPtr), true);
      view.setBigInt64(base + CH_ARGS + 5 * CH_ARG_SIZE, 0n, true);
      // Write fn_ptr and arg_ptr to CH_DATA area for handleClone
      view.setUint32(base + CH_DATA, n(fnPtr), true);
      view.setUint32(base + CH_DATA + 4, n(arg), true);

      markDeferredSignalDelivery(view, base);

      channel.publishAndWait();

      const result = Number(view.getBigInt64(base + CH_RETURN, true));
      const err = view.getUint32(base + CH_ERRNO, true);
      clearDeferredSignalDelivery(view, base);
      channel.resetStatus();

      if (err) return -err;
      return result;
    },

    // Fork dispatches through the mode's dedicated channel syscall.
    kernel_fork: (rawMode: number): number => {
      const mode = processForkMode(rawMode);
      if (mode === null) return -STARTUP_EINVAL;
      const view = processDataView(memory);
      const base = channelOffset;
      view.setInt32(
        base + CH_SYSCALL,
        processForkSyscall(mode),
        true,
      );
      for (let i = 0; i < 6; i++)
        view.setBigInt64(base + CH_ARGS + i * CH_ARG_SIZE, 0n, true);

      markDeferredSignalDelivery(view, base);

      channel.publishAndWait();

      const result = Number(view.getBigInt64(base + CH_RETURN, true));
      const err = view.getUint32(base + CH_ERRNO, true);
      clearDeferredSignalDelivery(view, base);
      channel.resetStatus();

      if (err) return -err;
      return result;
    },
  };
}

/** @internal Exported for focused startup import contract tests. */
export function buildKernelImportsForTest(
  memory: ProcessMemorySource,
  channelOffset: number,
  ptrWidth: 4 | 8,
  argv: ProcessMetadataEntry[] = [],
  env: ProcessMetadataEntry[] = [],
  secureExec: boolean = false,
  groupedWait32?: GroupedWorkerWait32,
): Record<string, WebAssembly.ExportValue> {
  return buildKernelImports(
    memory,
    channelOffset,
    ptrWidth,
    argv,
    env,
    secureExec,
    undefined,
    groupedWait32,
  );
}

interface DlopenReplayOptions {
  readonly memoryOwnership?: "copied" | "borrowed";
  /** The copied child continues the surviving Worker's staged calls. */
  readonly resumeLoaderTransactions?: boolean;
  /** `"fresh"` gives this Worker's thread its own TLS block per
   *  side module (see `DylinkReplayOptions.threadLocalStorage`). */
  readonly threadLocalStorage?: "inherit" | "fresh";
}

export interface DlopenSupport {
  imports: Record<string, WebAssembly.ExportValue>;
  readonly extensionImports: WebAssembly.Imports;
  /** Validate and return the compact copied live-module closure. */
  readForkState: () => DylinkForkState;
  /** Recreate the parent's live module and handle state from linear memory. */
  replayDlopens: (
    validatedState?: DylinkForkState,
    options?: DlopenReplayOptions,
  ) => void;
  /** Unmap this Worker's own side-module TLS blocks before its thread
   *  exits, through its still-open channel. Answers the failures. */
  releaseThreadLocalStorage: () => unknown[];
  /** In a fork child, after the arena restore: track the forking thread's
   *  own side-module TLS blocks (`DynamicLinker.adoptForkingThreadTls`). */
  adoptForkingThreadTls: () => void;
  /** Clear a fork parent's copied archive lock in ordinary child memory. */
  resetForkChildLock: () => void;
  readonly archive: DylinkForkArchive;
  /** Acquire one reentrant process-archive writer depth, blocking if needed. */
  acquireArchiveWriter(): void;
  /** Release exactly one writer depth acquired by this Worker. */
  releaseArchiveWriter(): void;
  /** Acquire one process-archive reader token, blocking behind a writer. */
  acquireArchiveReader(): void;
  /** Release one reader token acquired by this Worker. */
  releaseArchiveReader(): void;
  withArchiveWriter<T>(operation: () => T): T;
  withArchiveReader<T>(operation: () => T): T;
  writerOwned(): boolean;
  /** Run after a fresh writer acquisition and before the protected operation. */
  setWriterAcquireObserver(observer: () => void): void;
  /** Clean up state owned by a failed linker operation before releasing it. */
  setOperationAbortObserver(observer: () => void): void;
  setCommitObserver(
    observer: (
      linkerPublication: DylinkForkArchiveSnapshot | undefined,
      tableMutationCommitted: boolean,
    ) => void,
  ): void;
}

interface ProcessDylinkActivationOwnerOptions {
  readonly importFailures: ProcessImportFailures;
  readonly memory: ProcessMemorySource;
  readonly groupedWait32?: GroupedWorkerWait32;
  readonly ptrWidth: 4 | 8;
  readonly channelOffset: number;
  readonly forkUnwindTag: WebAssembly.Tag | undefined;
  readonly coordinator: ForkProcessContinuationCoordinator;
  readonly registry: ForkActivationRegistry;
  readonly exceptionBroker: ForkExceptionBroker;
  readonly importedStateCapture?: ForkImportedGlobalCapture;
  readonly tableReplication?: ForkActivationTableReplication;
  /**
   * The child planner needs the copied dlopen archive, while the archive
   * reader needs the activation owner installed first. Resolve it lazily at
   * the actual side-module instantiation boundary to break that construction
   * cycle without permitting a side activation to instantiate unplanned.
   */
  readonly importedStatePlanner?: () => ForkImportedGlobalPlanner | null;
  readonly referenceReplay?: () => ProcessReferenceReplayImports;
  readonly registerChildReferenceActivation?: (
    activationId: number,
    module: WebAssembly.Module,
    registration: ForkActivationRegistration,
    typedReferenceProvider: ForkGcCodecProvider,
  ) => void;
  readonly isForkChild: boolean;
  /** See `DylinkForkActivationOwner.processForks`. */
  readonly processForks: boolean;
  /** See `DylinkForkActivationOwner.suspendsContinuations`. */
  readonly suspendsContinuations: boolean;
  readonly invokeProcessFork: () => number;
  /** How side modules built with `--resume on-demand` resume. */
  readonly onDemand: ProcessDylinkOnDemandResume;
  readonly label: string;
}

/**
 * The Worker's on-demand resume state that side-module activations join: an
 * on-demand side module adds its program while it is loaded, so a resume
 * crossing its frames can generate code for them.
 */
interface ProcessDylinkOnDemandResume {
  readonly programs: ForkResumePrograms;
  /** The main program, which exists before any side module does. */
  mainInstance(): WebAssembly.Instance | null | undefined;
  /**
   * The `kandelo.fork-resume.v1` in-place resume import of one activation,
   * whose instance `program` returns once registered.
   */
  resumeInPlace(program: () => WebAssembly.Instance | undefined): () => void;
  /** Drop the resume code that crosses program `key`, which was closed. */
  forget(key: string): void;
}

interface ProcessReferenceReplayImports
  extends
    ForkActivationReferenceReplayImports,
    ForkExceptionReferenceReplayImports {}

/**
 * A side module's fork frame storage, refusing a frame no fork is saving.
 *
 * WHY: a side module saves the frames of a guest-local continuation in the
 * program's storage, but only if both were built for that
 * (`continuation-library.ts`). Otherwise its functions unwind when one
 * suspends and ask for fork storage. The refusal must end the process with
 * its reason: a plain exception would reach the continuation's dispatcher,
 * which catches it and aborts without one.
 */
function forkOnlyFrameStorage<T extends Record<string, WebAssembly.ImportValue>>(
  imports: T,
  reserveName: string,
  library: string,
  coordinator: ForkProcessContinuationCoordinator,
): T {
  const reserve = imports[reserveName] as (size: number | bigint) => number | bigint;
  return {
    ...imports,
    [reserveName]: (size: number | bigint) => {
      if (coordinator.phaseName() === "idle") {
        throw new Error(
          `${library}: a fiber (guest-local continuation) was suspended while a function `
          + "of this library was running on it, which the program or the library was not built for. "
          + "Rebuild both with the current SDK, without wasm-fork-instrument's --resume=replay",
        );
      }
      return reserve(size);
    },
  };
}

/**
 * Bind every instrumented side-module instance to the one process
 * continuation transaction.
 *
 * Activation IDs are monotonic in a parent and copied verbatim through the
 * dlopen replay archive. They are coordinates in KFMS recipes and replay
 * events, not reusable loader handles.
 */
function createProcessDylinkActivationOwner(
  options: ProcessDylinkActivationOwnerOptions,
): DylinkForkActivationOwner {
  let nextActivationId = 1;
  const claimed = new Set<number>();

  const claimActivationId = (
    replayActivationId: number | undefined,
  ): number => {
    const activationId = replayActivationId ?? nextActivationId;
    if (
      !Number.isInteger(activationId) ||
      activationId <= 0 ||
      activationId > 0xffff_ffff
    ) {
      throw new RangeError(
        `${options.label}: side-module activation id ${String(activationId)} is invalid`,
      );
    }
    if (claimed.has(activationId)) {
      throw new Error(
        `${options.label}: side-module activation id ${activationId} was claimed twice`,
      );
    }
    claimed.add(activationId);
    if (activationId >= nextActivationId) {
      if (activationId === 0xffff_ffff) {
        nextActivationId = 0x1_0000_0000;
      } else {
        nextActivationId = activationId + 1;
      }
    }
    return activationId;
  };

  const requireMainInstance = (): WebAssembly.Instance => {
    const main = options.onDemand.mainInstance();
    if (!main) throw new Error(`${options.label}: a side module was loaded before the program started`);
    return main;
  };

  return {
    processForks: options.processForks,
    suspendsContinuations: options.suspendsContinuations,
    programExtensionImports: options.coordinator.forkTablesImports(),
    activationExtensions: [FORK_RESUME_MODULE, CONTINUATION_LIBRARY_MODULE],
    prepare(request) {
      const replaying = request.replayActivationId !== undefined;
      const childPlanner = options.isForkChild ? options.importedStatePlanner?.() ?? null : null;
      const restoreSnapshot = childPlanner !== null;
      if (restoreSnapshot && !replaying) {
        throw new Error(
          `${request.name}: fresh-child replay is missing its activation id`,
        );
      }
      if (
        !options.isForkChild &&
        !options.tableReplication &&
        request.replayActivationId !== undefined
      ) {
        throw new Error(
          `${request.name}: a parent load supplied a replay activation id`,
        );
      }
      // A peer may miss loads that already retired. New guest-owned mappings
      // carry their process-unique ID even when this Worker's archive was empty.
      const activationId = claimActivationId(request.replayActivationId ?? request.guestActivationId);
      let prepared = false;
      let registered = false;
      let released = false;
      let exceptionProvider: ForkExceptionProvider | null = null;
      let importedStatePreparation: PreparedForkParentActivation | null = null;
      let importedStateRegistered = false;
      let importsWrapped = false;
      const continuation = new LinkedForkContinuation(
        options.memory,
        readLinkedFrameFormat(request.module),
        (size) =>
          continuationMmap(
            options.memory,
            options.channelOffset,
            size,
            `${options.label}: ${request.name} continuation`,
            options.groupedWait32,
          ),
        (addr, size) =>
          continuationMunmap(
            options.memory,
            options.channelOffset,
            addr,
            size,
            `${options.label}: ${request.name} continuation`,
            options.groupedWait32,
          ),
        `${options.label}: ${request.name}`,
      );
      if (continuation.format.ptrWidth !== options.ptrWidth) {
        throw new Error(
          `${request.name}: linked continuation pointer width ` +
            `${continuation.format.ptrWidth} does not match the process ` +
            `pointer width ${options.ptrWidth}`,
        );
      }
      const moduleState = readForkModuleStateDescriptor(request.module);
      if (moduleState.ptrWidth !== options.ptrWidth) {
        throw new Error(
          `${request.name}: module-state pointer width ${moduleState.ptrWidth} ` +
            `does not match the process pointer width ${options.ptrWidth}`,
        );
      }
      const templateId = computeForkModuleTemplateIdSync(request.moduleBytes);
      const resumesOnDemand = forkResumesOnDemand(request.module);
      let resumeInstance: WebAssembly.Instance | undefined;
      if (resumesOnDemand) {
        continuation.keepRoomForInPlaceResume(
          once(() => forkResumeLargestPayload(request.module, `${options.label}: ${request.name}`)),
        );
      }

      try {
        options.coordinator.prepareActivation({
          activationId,
          continuation,
          resumesOnDemand,
        });
        prepared = true;
      } catch (error) {
        claimed.delete(activationId);
        throw error;
      }

      const env: Record<string, WebAssembly.ImportValue> = {
        fork: (): number => options.invokeProcessFork(),
        [FORK_UNWIND_TAG_IMPORT_NAME]: requireForkUnwindTag(
          options.forkUnwindTag,
          `${request.name}: fork activation`,
        ) as unknown as WebAssembly.ImportValue,
        ...options.importFailures.wrapModule({
          ...forkOnlyFrameStorage(
            options.coordinator.continuationImports(activationId, (errno) =>
              options.coordinator.beginCaptureAbort(errno),
            ),
            WPK_FORK_FRAME_IMPORT_RESERVE,
            request.displayName,
            options.coordinator,
          ),
          ...buildForkActivationStateImports(
            activationId,
            options.registry,
            options.referenceReplay,
            options.tableReplication,
          ),
          ...buildForkExceptionImports({
            activationId,
            ptrWidth: options.ptrWidth,
            registry: options.registry,
            broker: options.exceptionBroker,
            provider: () => {
              if (!exceptionProvider) {
                throw new Error(
                  `${request.name}: exception codec called before activation registration`,
                );
              }
              return exceptionProvider;
            },
            referenceReplay: options.referenceReplay,
            onFailure: options.importFailures.trap,
          }),
        }, isForkExceptionReraiseImport),
      };

      return {
        activationId,
        env,
        extensionImports: resumesOnDemand
          ? {
              ...continuationLibraryImports(requireMainInstance(), activationId),
              // The in-place resume runs guest code, whose exceptions must
              // stay catchable; frame storage throws only on a failure.
              [FORK_RESUME_MODULE]: options.importFailures.wrapModule(
                forkOnlyFrameStorage(
                  options.coordinator.forkResumeImports(
                    activationId,
                    (errno) => options.coordinator.beginCaptureAbort(errno),
                    options.onDemand.resumeInPlace(() => resumeInstance),
                  )[FORK_RESUME_MODULE]!,
                  FORK_RESUME_FRAME_RESERVE,
                  request.displayName,
                  options.coordinator,
                ),
                (name) => name === FORK_RESUME_IN_PLACE,
              ),
            }
          : undefined,
        // Only a fork child has a capture-time snapshot. Every other Worker
        // shares the live process and rebuilds GOT cells deterministically.
        replayImportState: restoreSnapshot ? "saved" : "resolved",
        savedMutableGlobalImport(moduleName, importName) {
          if (!childPlanner) return undefined;
          if (!importsWrapped) {
            throw new Error(
              `${request.name}: activation ${activationId} requested saved `
              + "import state before wrapping its final imports",
            );
          }
          return childPlanner.savedMutableGlobalImport(
            activationId,
            moduleName,
            importName,
          );
        },
        wrapImports: (imports) => {
          if (released || registered) {
            throw new Error(
              `${request.name}: activation ${activationId} wrapped its imports `
              + "after its instance was registered or released",
            );
          }
          // The loader creates the instance again when the process's memory
          // grew meanwhile (instance-memory-size.ts). Only the last
          // instantiation's reads count.
          importedStatePreparation?.abort();
          importedStatePreparation = null;
          importsWrapped = true;
          let resolvedImports = imports;
          if (childPlanner) {
            resolvedImports = childPlanner.importsForActivation(
              activationId,
              imports as unknown as ForkWasmImports,
            ) as unknown as WebAssembly.Imports;
          }
          if (!options.importedStateCapture) return resolvedImports;
          // WHY: a fresh child must become a parent-capable owner after replay.
          // Plan the copied identities first, then observe the exact Global and
          // Table objects WebAssembly binds so a later fork can publish fresh
          // provenance instead of depending on its parent's consumed arena.
          importedStatePreparation =
            options.importedStateCapture.prepareActivation(
              activationId,
              request.module,
              resolvedImports,
            );
          return importedStatePreparation.imports as unknown as WebAssembly.Imports;
        },
        register(instance) {
          if (released || registered || !prepared) {
            throw new Error(
              `${request.name}: side-module activation ${activationId} ` +
                "cannot be registered in its current state",
            );
          }
          if (options.importedStateCapture) {
            if (!importedStatePreparation) {
              throw new Error(
                `${request.name}: activation ${activationId} did not wrap its final imports`,
              );
            }
            importedStatePreparation.complete(instance);
            importedStateRegistered = true;
          }
          exceptionProvider = forkExceptionProviderFromInstance(
            activationId,
            instance,
            options.importFailures.trap,
          );
          const typedReferenceProvider = forkGcCodecProviderFromInstance(
            activationId,
            request.module,
            instance,
          );
          const registration = forkActivationRegistrationFromInstance({
            activationId,
            module: request.module,
            instance,
            templateId,
            exceptionProvider,
            typedReferenceProvider,
          });
          options.coordinator.registerActivation(
            registration,
            resumesOnDemand ? undefined : forkResumeSourceFromInstance(request.module, instance),
          );
          registered = true;
          if (resumesOnDemand) {
            // The key is the SHA-256 of the side module's bytes, so it names
            // them in every Worker of the kernel.
            options.onDemand.programs.add(activationId, {
              key: forkResumeProgramKey(templateId),
              module: request.module,
              bytes: request.moduleBytes,
              instance,
            }, `${options.label}: ${request.name}`);
            resumeInstance = instance;
          }
          prepared = false;
          if (childPlanner) {
            childPlanner.registerInstance(activationId, instance);
            options.registerChildReferenceActivation?.(
              activationId,
              request.module,
              registration,
              typedReferenceProvider,
            );
          }
          options.importedStateCapture?.bindTableDirtyTrackers(
            new Map(
              options.registry
                .activations()
                .map((activation) => [
                  activation.activationId,
                  activation.tableDirty,
                ]),
            ),
          );
          if (replaying && !restoreSnapshot) {
            const threadBootstrap =
              instance.exports[WPK_FORK_EXPORT_MODULE_THREAD_BOOTSTRAP];
            if (typeof threadBootstrap !== "function") {
              throw new Error(
                `${request.name}: worker replica is missing its table bootstrap`,
              );
            }
            // WHY: this Worker needs fresh instance-local element functions,
            // but process linear memory and constructors are already live.
            // The thread helper initializes tables and proven instance-local
            // PIC address globals and drops active data segments. Shared
            // memory and original-start effects remain process-owned.
            threadBootstrap();
          }
        },
        unregister() {
          if (released) {
            throw new Error(
              `${request.name}: side-module activation ${activationId} was released twice`,
            );
          }
          released = true;
          let failure: unknown;
          const program = options.onDemand.programs.remove(activationId);
          resumeInstance = undefined;
          try {
            if (program !== undefined) {
              try {
                options.onDemand.forget(program.key);
              } catch (error) {
                failure = error;
              }
            }
            if (registered) {
              try {
                options.coordinator.unregisterActivation(activationId);
              } catch (error) {
                failure ??= error;
              }
            } else if (prepared) {
              try {
                options.coordinator.discardPreparedActivation(activationId);
                exceptionProvider?.abort();
              } catch (error) {
                failure ??= error;
              }
            }
            if (importedStateRegistered) {
              try {
                options.importedStateCapture!.unregisterActivation(
                  activationId,
                );
              } catch (error) {
                failure ??= error;
              }
            } else if (importedStatePreparation) {
              try {
                importedStatePreparation.abort();
              } catch (error) {
                failure ??= error;
              }
            }
          } finally {
            registered = false;
            prepared = false;
            exceptionProvider = null;
            importedStatePreparation = null;
            importedStateRegistered = false;
            importsWrapped = false;
          }
          if (failure !== undefined) throw failure;
        },
      };
    },
  };
}

/**
 * Wasm-owned codecs for reference hierarchies that cannot appear in a
 * JavaScript function signature.
 *
 * These are intentionally dependencies, not optional fallbacks. The
 * activation provider registry must resolve them before instantiating a module
 * that imports the corresponding ABI hook.
 */
const MAX_SAFE_BIGINT = BigInt(Number.MAX_SAFE_INTEGER);

function checkedWasmByteLength(
  value: number | bigint,
  context: string,
): number {
  if (typeof value === "number" && !Number.isSafeInteger(value)) {
    throw new RangeError(
      `${context}: length is not an exact non-negative JavaScript integer`,
    );
  }
  const exact = typeof value === "bigint" ? value : BigInt(value);
  if (exact < 0n || exact > MAX_SAFE_BIGINT) {
    throw new RangeError(
      `${context}: length is not an exact non-negative JavaScript integer`,
    );
  }
  return Number(exact);
}

function checkedWasmMemoryRange(
  memory: ProcessMemorySource,
  pointer: WasmGuestPointer,
  lengthValue: number | bigint,
  ptrWidth: 4 | 8,
  context: string,
): { offset: number; length: number } {
  const offset = checkedWasmGuestPointerOffset(pointer, ptrWidth, context);
  const length = checkedWasmByteLength(lengthValue, context);
  const memoryLength = processMemoryByteLength(memory);
  if (offset > memoryLength || length > memoryLength - offset) {
    throw new RangeError(
      `${context}: memory range [${offset}, ${offset + length}) exceeds ${memoryLength} bytes`,
    );
  }
  return { offset, length };
}

/** Worker-local clock reads use the same realtime origin as this machine. */
export function makeWorkerRealtimeClockImport(
  memory: ProcessMemorySource,
  ptrWidth: 4 | 8,
  binding?: RealtimeClockBinding,
): (output: WasmGuestPointer, clockId: number, flags: number) => number {
  const bytes = new Uint8Array(CLOCK_TIMESPEC_BYTES);
  const view = new DataView(bytes.buffer);
  return (output, clockId, flags) => {
    if (flags !== 0) return CLOCK_INVALID_ARGUMENT;
    // The Linux CLOCK_REALTIME ID is zero. Other clocks use the kernel.
    if (!binding || clockId !== 0) return CLOCK_UNAVAILABLE;
    if (output === 0 || output === 0n) return CLOCK_INVALID_ADDRESS;
    try {
      const { offset } = checkedWasmMemoryRange(memory, output, CLOCK_TIMESPEC_BYTES, ptrWidth, CLOCK_IMPORT);
      const { sec, nsec } = readRealtimeClock(binding);
      view.setBigInt64(0, BigInt(sec), true);
      view.setBigInt64(8, BigInt(nsec), true);
      writeProcessBytes(memory, offset, bytes);
      return 0;
    } catch {
      return CLOCK_INVALID_ADDRESS;
    }
  };
}

/**
 * Build dlopen host imports for a process. These are called directly from
 * the user program's dlopen/dlsym/dlclose C stubs (libc/glue/dlopen.c).
 *
 * The DynamicLinker is lazily created on first use since most programs
 * don't use dlopen.
 *
 * Each successful dlopen is also persisted into a per-process archive
 * (linked list in linear memory, with control slots below the main process
 * channel's fork buffer) so the fork child can replay them via
 * `replayDlopens`. The archive anchor is deliberately independent of the
 * call-site rewind buffer: a fork issued by a pthread rewinds from that
 * thread's buffer but still inherits the one process-wide dlopen archive.
 */
/** @internal Exported so the pointer-width host import contract can be tested directly. */
function installedGroupedSideModule(
  grouped: GroupedWorkerRuntime | undefined,
): GroupedSideModuleBinding | undefined {
  if (!grouped) return undefined;
  return {
    memory: grouped.memory,
    root: grouped.descriptor.root,
    scratch: grouped.descriptor.scratch,
    replica: grouped.descriptor.replica,
  };
}

/** How this Worker gives the kernel worker a library it compiled. */
let shareLibrary: ((path: string, image?: LibraryImage) => void) | undefined;

function connectLibraries(port: MessagePort, images: readonly LibraryImage[] | undefined): void {
  installLibraryImages(images);
  shareLibrary = (path, image) => {
    port.postMessage((image
      ? { type: "library_compiled", path, image }
      : { type: "library_requested", path }) satisfies WorkerToHostMessage);
  };
}

export function buildDlopenImports(
  memory: ProcessMemorySource,
  channelOffset: number,
  archiveControlAddr: number,
  getTable: () => WebAssembly.Table | undefined,
  getStackPointer: () => WebAssembly.Global | undefined,
  getInstance: () => WebAssembly.Instance | undefined,
  ptrWidth: 4 | 8,
  longjmpTag: WebAssembly.Tag | undefined,
  cppExceptionTag: WebAssembly.Tag | undefined,
  forkActivationOwner?: DylinkForkActivationOwner,
  forkActivationOwnerUnavailableReason?: string,
  forkUnwindTag?: WebAssembly.Tag,
  onTableMutation?: (
    table: WebAssembly.Table,
    firstIndex: number,
    length: number,
  ) => void,
  hostImportRuntime?: ForkHostImportWorkerRuntime,
  workerIdentity = 1,
  memoryOwnership: "copied" | "borrowed" = "copied",
  forkSideModuleContract?: ForkSideModuleContract,
  stackProgramBytes?: ProgramBytes | (() => ProgramBytes),
  statLeaseBinding?: StatLeaseBinding,
  groupedWait32?: GroupedWorkerWait32,
  groupedSideModule?: GroupedSideModuleBinding,
  importFailures?: ProcessImportFailures,
  /** `dylinkRefusesMapping` for the main program: refuse every mapping. */
  refusesMapping = false,
  realtimeClock?: RealtimeClockBinding,
  /** The process-owned loader the program imports
   * (`programLoaderVersion`). Without it, the first mapping request fixes
   * the version. */
  programLoaderVersion?: LoaderVersion,
): DlopenSupport {
  if (
    !Number.isInteger(workerIdentity) ||
    workerIdentity <= 0 ||
    workerIdentity > 0x7fff_ffff
  ) {
    throw new RangeError(
      `invalid dynamic-loader Worker identity ${String(workerIdentity)}`,
    );
  }
  let linker: DynamicLinker | null = null;
  const loadedLibraries = new Map<string, LoadedSharedLibrary>();
  let instantiatingModules = 0;
  // `kandelo.klog.v1`: the kernel owns the message ring, so the import is a
  // request on this worker's own channel rather than host logic. The kernel
  // stages `buffer` with the request's kernel-host descriptor exactly as it
  // stages a syscall's, so no bytes pass through here.
  const klogImport = (buffer: number | bigint, capacity: number, action: number): number => {
    if (capacity < 0) return KLOG_INVALID_ARGUMENT;
    const { result, errno } = invokeChannelSyscall(EXTENSION_REQUEST_KLOG_V1, [
      action,
      buffer,
      capacity,
    ]);
    return errno !== 0 ? -errno : result;
  };
  // `kandelo.kgpu.v2`: the kernel owns the GPU device, so the import is
  // request 605 on this worker's own channel, staged by the kernel through
  // the request's InOut descriptor like klog's buffer. The size check here
  // is not a policy decision (the kernel re-checks every op): it bounds what
  // the host stages for an arg-sized descriptor to the op's struct (R11).
  // The kernel decides which EAGAIN is final (a KGPU_SUBMIT_NONBLOCK
  // submit); any other is re-executed by the host's retry after a drain.
  const kgpu2Import = (arg: number | bigint, size: number, op: number): number => {
    if (!Object.hasOwn(KGPU2_OP_ARG_SIZES, op) || KGPU2_OP_ARG_SIZES[op] !== size) {
      return KGPU2_INVALID_ARGUMENT;
    }
    const { result, errno } = invokeChannelSyscall(EXTENSION_REQUEST_KGPU_V2, [
      arg,
      size,
      op,
    ]);
    return errno !== 0 ? -errno : result;
  };
  // `kandelo.memgroup.v1`: the kernel owns memory groups, so the import is
  // request 607 on this worker's own channel, staged by the kernel through
  // the request's InOut descriptor like kgpu's argument. The size check here
  // is not a policy decision (the kernel re-checks every op): it bounds what
  // the host stages for an arg-sized descriptor to the op's record.
  const memgroupImport = (arg: number | bigint, size: number, op: number): number => {
    if (!Object.hasOwn(MEMGROUP_OP_ARG_SIZES, op) || MEMGROUP_OP_ARG_SIZES[op] !== size) {
      return MEMGROUP_INVALID_ARGUMENT;
    }
    const { result, errno } = invokeChannelSyscall(EXTENSION_REQUEST_MEMGROUP_V1, [
      arg,
      size,
      op,
    ]);
    return errno !== 0 ? -errno : result;
  };
  const psyncImport = (info: number | bigint, capacity: number, flags: number): number => {
    if (flags !== 0) return PSYNC_INVALID_ARGUMENT;
    if ((capacity >>> 0) < PSYNC_PACKET_BYTES) return PSYNC_BUFFER_TOO_SMALL;
    if (info === 0 || info === 0n) return PSYNC_INVALID_ADDRESS;
    try {
      const range = checkedWasmMemoryRange(memory, info, PSYNC_PACKET_BYTES, ptrWidth, PSYNC_IMPORT);
      const packet = new Uint8Array(PSYNC_PACKET_BYTES);
      const wire = new DataView(packet.buffer);
      wire.setUint32(PSYNC_MAGIC_OFFSET, PSYNC_MAGIC, true);
      wire.setUint32(PSYNC_VERSION_OFFSET, PSYNC_VERSION, true);
      wire.setUint32(PSYNC_REQUEST_OFFSET, EXTENSION_REQUEST_PSYNC_V1, true);
      writeProcessBytes(memory, range.offset, packet);
      return PSYNC_PACKET_BYTES;
    } catch {
      return PSYNC_INVALID_ADDRESS;
    }
  };
  const extensionModules: Record<string, Record<string, WebAssembly.ImportValue>> = {
    // `kandelo.fork-tables.v1`, served by the Worker's fork coordinator.
    // Without a coordinator the namespace is absent and a module requiring
    // it is refused as unsupported.
    ...forkActivationOwner?.programExtensionImports,
    // Every loader version is served; a program imports one (admission
    // refuses one that imports two), and that version fixes how every
    // side module it maps binds (`loaderVersion` below).
    [LOADER_MODULE]: {
      [LOADER_IMPORT]: (packet: WasmGuestPointer, length: number, action: number) =>
        mapGuestModule(1, packet, length, action),
    },
    [LOADER2_MODULE]: {
      [LOADER2_IMPORT]: (packet: WasmGuestPointer, length: number, action: number) =>
        mapGuestModule(2, packet, length, action),
    },
    [LOADER3_MODULE]: {
      [LOADER3_IMPORT]: (packet: WasmGuestPointer, length: number, action: number) =>
        mapGuestModule(3, packet, length, action),
    },
    [KLOG_MODULE]: { [KLOG_IMPORT]: klogImport },
    [KGPU2_MODULE]: { [KGPU2_IMPORT]: kgpu2Import },
    [MEMGROUP_MODULE]: { [MEMGROUP_IMPORT]: memgroupImport },
    [STAT_CACHE_MODULE]: {
      // Grouped address spaces use their normal syscall path for stat.
      [STAT_CACHE_IMPORT]: memory instanceof WebAssembly.Memory
        ? makeStatLeaseImport(memory, ptrWidth, statLeaseBinding)
        : () => 0,
    },
    [PSYNC_MODULE]: { [PSYNC_IMPORT]: psyncImport },
    [CLOCK_MODULE]: { [CLOCK_IMPORT]: makeWorkerRealtimeClockImport(memory, ptrWidth, realtimeClock) },
    [STACK_FAULT_MODULE]: {
      [STACK_FAULT_IMPORT]: (address: number | bigint, mayCatch: number, reserved: number) => {
        // This caller has a stackless signal trampoline ready to consume the
        // completion record immediately. Other host imports defer delivery.
        const { errno } = invokeChannelSyscall(EXTENSION_REQUEST_STACK_FAULT_V1, [
          BigInt.asUintN(ptrWidth * 8, BigInt(address)), mayCatch, reserved,
        ], false);
        return -errno;
      },
    },
    // `kandelo.stack.v1` and `kandelo.stack.v2` write the same packet
    // layout; v2 adds a record for each inlined function.
    ...(stackProgramBytes === undefined ? {} : {
      [STACK_MODULE]: {
        [STACK_IMPORT]: createStackCaptureImport(memory, ptrWidth, stackProgramBytes,
          () => loadedLibraries.size === 0 && instantiatingModules === 0),
      },
      [STACK2_MODULE]: {
        [STACK2_IMPORT]: createStackCaptureImport(memory, ptrWidth, stackProgramBytes,
          () => loadedLibraries.size === 0 && instantiatingModules === 0, undefined, 2),
      },
    }),
  };
  // WHY: the fork-tables GC transit accessors are the transit provider's own
  // Wasm functions and run no host code. A JavaScript wrapper would move every
  // GC reference across the embedding boundary, which their table form never
  // did, so they stay direct.
  const directForkTablesImport = (name: string): boolean =>
    name === FORK_TABLES_GC_TRANSIT_GET || name === FORK_TABLES_GC_TRANSIT_SET;
  const extensionImports: WebAssembly.Imports = importFailures
    ? Object.fromEntries(Object.entries(extensionModules).map(([name, imports]) =>
        [name, name === FORK_TABLES_MODULE
          ? importFailures.wrapModule(imports, directForkTablesImport)
          : importFailures.wrapModule(imports)]))
    : extensionModules;
  const channel = new WorkerChannelIPC(memory, channelOffset, groupedWait32);
  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  const n = (v: number | bigint): number =>
    typeof v === "bigint" ? Number(v) : v;
  const resolvedLibraryPaths = new Map<string, string>();
  const requireOwnedMemory = (operation: string): void => {
    if (memoryOwnership === "borrowed") {
      throw new Error(
        `borrowed vfork child cannot ${operation} before exec or _exit`,
      );
    }
  };

  const headOffset =
    ptrWidth === 8 ? DLOPEN_HEAD_OFFSET_WASM64 : DLOPEN_HEAD_OFFSET_WASM32;
  const lockOffset =
    ptrWidth === 8 ? DLOPEN_LOCK_OFFSET_WASM64 : DLOPEN_LOCK_OFFSET_WASM32;
  const generationOffset =
    ptrWidth === 8
      ? DLOPEN_GENERATION_OFFSET_WASM64
      : DLOPEN_GENERATION_OFFSET_WASM32;
  const ownerOffset =
    ptrWidth === 8 ? DLOPEN_OWNER_OFFSET_WASM64 : DLOPEN_OWNER_OFFSET_WASM32;
  const headSlot = archiveControlAddr - headOffset;
  const archiveLock = new ProcessAtomicI32(memory, archiveControlAddr - lockOffset, groupedWait32);
  const loaderOwner = new ProcessAtomicI32(memory, archiveControlAddr - ownerOffset, groupedWait32);
  const generationSlot = archiveControlAddr - generationOffset;
  const generationWord = new ProcessAtomicU64(memory, generationSlot);
  const headWord = ptrWidth === 8
    ? new ProcessAtomicU64(memory, headSlot)
    : new ProcessAtomicI32(memory, headSlot, groupedWait32);
  const readGenerationFence = (): number => {
    const value = generationWord.load();
    if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new RangeError("dlopen process generation exceeds exact host integers");
    }
    return Number(value);
  };
  const writeGenerationFence = (generation: number): void => {
    requireOwnedMemory("publish a dynamic-loader generation");
    if (!Number.isSafeInteger(generation) || generation <= 0) {
      throw new RangeError(`invalid dlopen process generation ${String(generation)}`);
    }
    generationWord.store(BigInt(generation));
  };
  const readArchiveHead = (): number => {
    const value = headWord.load();
    if (typeof value === "number") return value >>> 0;
    if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new RangeError("dlopen archive head exceeds exact host integers");
    }
    return Number(value);
  };
  const writeArchiveHead = (value: number): void => {
    requireOwnedMemory("replace the dynamic-loader archive");
    if (headWord instanceof ProcessAtomicU64) headWord.store(BigInt(value));
    else headWord.store(value);
  };
  const linkerAllocations = new Map<
    number,
    { rawAddr: number; length: number }
  >();
  let hostDlopenError: string | null = null;
  let mainDlopenDepth = 0;
  let mainArchiveReaderDepth = 0;
  const ownedDlopenTransactions = new Set<number>();
  let tableMutationPending = false;
  let commitObserver:
    | ((
        linkerPublication: DylinkForkArchiveSnapshot | undefined,
        tableMutationCommitted: boolean,
      ) => void)
    | null = null;
  let writerAcquireObserver: (() => void) | null = null;
  let operationAbortObserver: (() => void) | null = null;
  const finishFreshWriterAcquisition = (): void => {
    mainDlopenDepth = 1;
    try {
      writerAcquireObserver?.();
    } catch (error) {
      releaseMainDlopenLock();
      throw error;
    }
  };
  const foreignLoaderOwner = (): number => {
    const owner = loaderOwner.load();
    return owner !== DLOPEN_OWNER_IDLE && owner !== workerIdentity
      ? owner
      : DLOPEN_OWNER_IDLE;
  };
  const releaseRawWriterLock = (): void => {
    const owner = archiveLock.compareExchange(DLOPEN_LOCK_WRITER,
      DLOPEN_LOCK_IDLE,
    );
    if (owner !== DLOPEN_LOCK_WRITER) {
      throw new Error(
        `dlopen process lock lost writer ownership (state=${owner})`,
      );
    }
    archiveLock.notify();
  };
  const claimLoaderOwnership = (): void => {
    if (mainDlopenDepth <= 0) {
      throw new Error("dynamic-loader ownership requires the archive writer");
    }
    const owner = loaderOwner.compareExchange(DLOPEN_OWNER_IDLE,
      workerIdentity,
    );
    if (owner !== DLOPEN_OWNER_IDLE && owner !== workerIdentity) {
      throw new Error(`dynamic-loader ownership belongs to Worker ${owner}`);
    }
  };
  const releaseLoaderOwnershipIfIdle = (): void => {
    if (ownedDlopenTransactions.size !== 0) return;
    const owner = loaderOwner.compareExchange(workerIdentity,
      DLOPEN_OWNER_IDLE,
    );
    if (owner !== workerIdentity && owner !== DLOPEN_OWNER_IDLE) {
      throw new Error(`dynamic-loader ownership changed to Worker ${owner}`);
    }
    loaderOwner.notify();
  };
  const acquireMainDlopenLock = (): boolean => {
    // POSIX loader serialization is blocking. Imports run in process Workers,
    // so Atomics.wait can suspend only the contending pthread while the owner
    // continues its staged guest initializer in a different Worker.
    acquireArchiveWriter();
    return true;
  };
  const releaseMainDlopenLock = (): void => {
    if (mainDlopenDepth <= 0) {
      throw new Error("dlopen process lock released without ownership");
    }
    mainDlopenDepth--;
    if (mainDlopenDepth === 0) {
      releaseRawWriterLock();
    }
  };
  const withArchiveWriter = <T>(operation: () => T): T => {
    acquireArchiveWriter();
    try {
      return operation();
    } finally {
      releaseMainDlopenLock();
    }
  };
  const acquireArchiveWriter = (): void => {
    requireOwnedMemory("acquire the dynamic-loader archive writer");
    if (mainArchiveReaderDepth > 0) {
      throw new Error(
        "cannot acquire the process archive writer while owning a reader",
      );
    }
    if (mainDlopenDepth > 0) {
      mainDlopenDepth++;
      return;
    }
    for (;;) {
      const transactionOwner = foreignLoaderOwner();
      if (transactionOwner !== DLOPEN_OWNER_IDLE) {
        loaderOwner.wait(transactionOwner);
        continue;
      }
      const owner = archiveLock.compareExchange(DLOPEN_LOCK_IDLE,
        DLOPEN_LOCK_WRITER,
      );
      if (owner === DLOPEN_LOCK_IDLE) {
        const racedTransactionOwner = foreignLoaderOwner();
        if (racedTransactionOwner === DLOPEN_OWNER_IDLE) break;
        releaseRawWriterLock();
        loaderOwner.wait(racedTransactionOwner);
        continue;
      }
      archiveLock.wait(owner);
    }
    finishFreshWriterAcquisition();
  };
  const acquireArchiveReader = (): void => {
    requireOwnedMemory("acquire the dynamic-loader archive reader");
    if (mainDlopenDepth > 0) {
      throw new Error(
        "cannot acquire a process archive reader while owning its writer",
      );
    }
    for (;;) {
      const transactionOwner = foreignLoaderOwner();
      if (transactionOwner !== DLOPEN_OWNER_IDLE) {
        // POSIX fork preserves only its calling thread. Waiting here prevents
        // a child from inheriting another thread's half-executed constructor,
        // whose Wasm continuation cannot exist in the child.
        loaderOwner.wait(transactionOwner);
        continue;
      }
      const owner = archiveLock.load();
      if (owner < 0) {
        archiveLock.wait(owner);
        continue;
      }
      if (owner >= DLOPEN_LOCK_MAX_READERS) {
        throw new RangeError("dlopen process archive reader count exhausted");
      }
      if (archiveLock.compareExchange(owner, owner + 1) !== owner) {
        continue;
      }
      mainArchiveReaderDepth++;
      return;
    }
  };
  const releaseArchiveReader = (): void => {
    if (mainArchiveReaderDepth <= 0) {
      throw new Error(
        "dlopen process archive reader released without ownership",
      );
    }
    for (;;) {
      const owner = archiveLock.load();
      if (owner <= DLOPEN_LOCK_IDLE) {
        throw new Error(
          `dlopen process archive reader lost ownership (state=${owner})`,
        );
      }
      if (archiveLock.compareExchange(owner, owner - 1) !== owner) {
        continue;
      }
      mainArchiveReaderDepth--;
      if (owner === 1) archiveLock.notify();
      return;
    }
  };
  const withArchiveReader = <T>(operation: () => T): T => {
    acquireArchiveReader();
    try {
      return operation();
    } finally {
      releaseArchiveReader();
    }
  };
  const notifyCommit = (
    publication: DylinkForkArchiveSnapshot | undefined,
  ): void => {
    const mutated = tableMutationPending;
    tableMutationPending = false;
    commitObserver?.(publication, mutated);
  };
  const abortLinkerOperation = (): void => {
    tableMutationPending = false;
    operationAbortObserver?.();
  };

  const invokeChannelSyscall = (
    syscall: number,
    args: readonly (number | bigint)[],
    deferSignals = true,
  ): { result: number; errno: number } => {
    const view = processDataView(memory);
    const base = channelOffset;
    view.setInt32(base + CH_SYSCALL, syscall, true);
    for (let i = 0; i < 6; i++) {
      view.setBigInt64(
        base + CH_ARGS + i * CH_ARG_SIZE,
        BigInt(args[i] ?? 0),
        true,
      );
    }
    if (deferSignals) markDeferredSignalDelivery(view, base);
    else clearDeferredSignalDelivery(view, base);
    channel.publishAndWait();
    const result = Number(view.getBigInt64(base + CH_RETURN, true));
    const errno = view.getUint32(base + CH_ERRNO, true);
    clearDeferredSignalDelivery(view, base);
    channel.resetStatus();
    return { result, errno };
  };

  // The kernel mmap allocator. Shared with the linker, but also used
  // directly by persistArchiveEntry to obtain blocks for the archive.
  const allocateMemory = (size: number, align: number): number => {
    requireOwnedMemory("allocate dynamic-loader memory");
    const requested = size + Math.max(align, 1) - 1;
    const view = processDataView(memory);
    const base = channelOffset;
    view.setInt32(base + CH_SYSCALL, SYS_MMAP_NR, true);
    view.setBigInt64(base + CH_ARGS + 0 * CH_ARG_SIZE, 0n, true);
    view.setBigInt64(base + CH_ARGS + 1 * CH_ARG_SIZE, BigInt(requested), true);
    view.setBigInt64(
      base + CH_ARGS + 2 * CH_ARG_SIZE,
      BigInt(PROT_READ_WRITE),
      true,
    );
    view.setBigInt64(
      base + CH_ARGS + 3 * CH_ARG_SIZE,
      BigInt(MAP_PRIVATE_ANONYMOUS),
      true,
    );
    view.setBigInt64(base + CH_ARGS + 4 * CH_ARG_SIZE, -1n, true);
    view.setBigInt64(base + CH_ARGS + 5 * CH_ARG_SIZE, 0n, true);

    markDeferredSignalDelivery(view, base);
    channel.publishAndWait();

    const result = Number(view.getBigInt64(base + CH_RETURN, true));
    const err = view.getUint32(base + CH_ERRNO, true);
    clearDeferredSignalDelivery(view, base);
    channel.resetStatus();

    if (isProcessTeardownInterrupt(view, base, err || -result)) throw new ProcessTeardownInterrupt();
    if (err || result < 0) {
      throw new Error(
        `dlopen: mmap(${requested}) failed errno=${err || -result}`,
      );
    }
    const aligned = alignUp(n(result), Math.max(align, 1));
    linkerAllocations.set(aligned, { rawAddr: n(result), length: requested });
    return aligned;
  };

  const deallocateMemory = (
    addr: number,
    size: number,
    allowCopiedArchiveAllocation = false,
  ): void => {
    requireOwnedMemory("release dynamic-loader memory");
    const allocation = linkerAllocations.get(addr);
    if (!allocation && !allowCopiedArchiveAllocation) {
      throw new Error(
        `dlopen rollback: unknown allocation 0x${addr.toString(16)}`,
      );
    }
    const rawAddr = allocation?.rawAddr ?? addr;
    const length = allocation?.length ?? size;
    if (
      !Number.isSafeInteger(rawAddr) ||
      rawAddr <= 0 ||
      !Number.isSafeInteger(length) ||
      length <= 0 ||
      rawAddr > processMemoryByteLength(memory) - length
    ) {
      throw new Error("dlopen archive release names an invalid copied mapping");
    }
    const view = processDataView(memory);
    const base = channelOffset;
    view.setInt32(base + CH_SYSCALL, ABI_SYSCALLS.Munmap, true);
    view.setBigInt64(base + CH_ARGS + 0 * CH_ARG_SIZE, BigInt(rawAddr), true);
    view.setBigInt64(base + CH_ARGS + 1 * CH_ARG_SIZE, BigInt(length), true);
    for (let i = 2; i < 6; i++) {
      view.setBigInt64(base + CH_ARGS + i * CH_ARG_SIZE, 0n, true);
    }

    markDeferredSignalDelivery(view, base);
    channel.publishAndWait();

    const result = Number(view.getBigInt64(base + CH_RETURN, true));
    const err = view.getUint32(base + CH_ERRNO, true);
    clearDeferredSignalDelivery(view, base);
    channel.resetStatus();
    if (err || result < 0) {
      throw new Error(`dlopen rollback: munmap failed errno=${err || -result}`);
    }
    if (allocation) linkerAllocations.delete(addr);
  };

  const describeMemoryAllocation = (
    address: number,
    size: number,
  ): Readonly<{ mappingAddress: number; mappingSize: number }> => {
    const allocation = linkerAllocations.get(address);
    if (!allocation) {
      throw new Error(
        `dlopen: allocation 0x${address.toString(16)} has no mmap owner`,
      );
    }
    if (
      !Number.isSafeInteger(size) ||
      size <= 0 ||
      address > allocation.rawAddr + allocation.length - size
    ) {
      throw new RangeError("dlopen: logical allocation escapes its mmap owner");
    }
    return {
      mappingAddress: allocation.rawAddr,
      mappingSize: allocation.length,
    };
  };

  const adoptMemoryAllocation = (
    allocation: Readonly<{
      address: number;
      size: number;
      mappingAddress: number;
      mappingSize: number;
    }>,
  ): void => {
    const existing = linkerAllocations.get(allocation.address);
    if (existing) {
      if (
        existing.rawAddr === allocation.mappingAddress &&
        existing.length === allocation.mappingSize
      )
        return;
      throw new Error(
        `dlopen replay: allocation 0x${allocation.address.toString(16)} ` +
          "has conflicting mmap ownership",
      );
    }
    if (
      !Number.isSafeInteger(allocation.mappingAddress) ||
      allocation.mappingAddress <= 0 ||
      !Number.isSafeInteger(allocation.mappingSize) ||
      allocation.mappingSize <= 0 ||
      allocation.address < allocation.mappingAddress ||
      allocation.address + allocation.size >
        allocation.mappingAddress + allocation.mappingSize ||
      allocation.mappingAddress >
        processMemoryByteLength(memory) - allocation.mappingSize
    ) {
      throw new RangeError("dlopen replay: invalid copied mmap ownership");
    }
    linkerAllocations.set(allocation.address, {
      rawAddr: allocation.mappingAddress,
      length: allocation.mappingSize,
    });
  };

  const forgetMemoryAllocation = (
    allocation: Readonly<{
      address: number;
      mappingAddress: number;
      mappingSize: number;
    }>,
  ): void => {
    const existing = linkerAllocations.get(allocation.address);
    if (!existing) return;
    if (
      existing.rawAddr !== allocation.mappingAddress ||
      existing.length !== allocation.mappingSize
    ) {
      throw new Error(
        `dlopen replay: allocation 0x${allocation.address.toString(16)} ` +
          "changed before peer unload",
      );
    }
    linkerAllocations.delete(allocation.address);
  };

  /** Read a dependency file through the guest's own syscalls. `open`
   *  overrides the open flags; `beforeClose` runs on the descriptor after
   *  the last read, before it is closed (a failure there fails the read). */
  const readDependencyFile = (
    path: string,
    maxBytes = 64 * 1024 * 1024,
    open?: { flags: number; beforeClose: (fd: number) => void },
  ): Uint8Array | null => {
    if (path.includes("\0")) {
      throw new Error("dlopen dependency path contains NUL");
    }
    const pathBytes = encoder.encode(`${path}\0`);
    const pathAddr = allocateMemory(pathBytes.length, 1);
    let openResult: { result: number; errno: number } | undefined;
    let pathFailure: unknown;
    try {
      writeProcessBytes(memory, pathAddr, pathBytes);
      openResult = invokeChannelSyscall(ABI_SYSCALLS.Openat, [
        -100,
        pathAddr,
        open?.flags ?? 0,
        0,
      ]);
    } catch (error) {
      pathFailure = error;
    } finally {
      try {
        deallocateMemory(pathAddr, pathBytes.length);
      } catch (error) {
        pathFailure ??= error;
      }
    }
    if (pathFailure !== undefined) {
      if (openResult && openResult.errno === 0 && openResult.result >= 0) {
        try {
          invokeChannelSyscall(ABI_SYSCALLS.Close, [openResult.result]);
        } catch {
          // Preserve the path-allocation failure.
        }
      }
      throw pathFailure;
    }
    if (!openResult) {
      throw new Error(`dlopen dependency open(${path}) returned no result`);
    }
    if (openResult.errno === 2 || openResult.errno === 20) return null;
    if (openResult.errno || openResult.result < 0) {
      throw new Error(
        `dlopen dependency open(${path}) failed errno=` +
          `${openResult.errno || -openResult.result}`,
      );
    }

    const fd = openResult.result;
    const chunkSize = 64 * 1024;
    let chunkAddr: number | undefined;
    const chunks: Uint8Array[] = [];
    let total = 0;
    let failure: unknown;
    try {
      chunkAddr = allocateMemory(chunkSize, 16);
      for (;;) {
        const read = invokeChannelSyscall(ABI_SYSCALLS.Read, [
          fd,
          chunkAddr,
          chunkSize,
        ]);
        if (read.errno || read.result < 0) {
          throw new Error(
            `dlopen dependency read(${path}) failed errno=` +
              `${read.errno || -read.result}`,
          );
        }
        if (read.result === 0) break;
        if (read.result > chunkSize) {
          throw new Error(
            `dlopen dependency read(${path}) returned ${read.result} bytes`,
          );
        }
        total += read.result;
        if (total > maxBytes) {
          throw new Error(
            `dlopen dependency ${path} exceeds ${maxBytes} bytes`,
          );
        }
        chunks.push(
          readProcessBytes(memory, chunkAddr, read.result),
        );
      }
      open?.beforeClose(fd);
    } catch (error) {
      failure = error;
    } finally {
      try {
        if (chunkAddr !== undefined) {
          deallocateMemory(chunkAddr, chunkSize);
        }
      } catch (error) {
        failure ??= error;
      }
      try {
        const close = invokeChannelSyscall(ABI_SYSCALLS.Close, [fd]);
        if ((close.errno || close.result < 0) && failure === undefined) {
          failure = new Error(
            `dlopen dependency close(${path}) failed errno=` +
              `${close.errno || -close.result}`,
          );
        }
      } catch (error) {
        failure ??= error;
      }
    }
    if (failure !== undefined) throw failure;

    const bytes = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.length;
    }
    return bytes;
  };

  const resolveLibrarySync = (
    dependency: string,
    requester?: string,
  ): Uint8Array | null => {
    const candidates: string[] = [];
    const addCandidate = (candidate: string): void => {
      if (!candidates.includes(candidate)) candidates.push(candidate);
    };
    if (dependency.startsWith("/")) {
      addCandidate(dependency);
    } else {
      const requesterPath =
        requester === undefined
          ? undefined
          : (resolvedLibraryPaths.get(requester) ?? requester);
      const slash = requesterPath?.lastIndexOf("/") ?? -1;
      if (requesterPath && slash >= 0) {
        const directory = slash === 0 ? "/" : requesterPath.slice(0, slash);
        addCandidate(
          directory === "/" ? `/${dependency}` : `${directory}/${dependency}`,
        );
      }
      addCandidate(dependency);
      addCandidate(`/lib/${dependency}`);
      addCandidate(`/usr/lib/${dependency}`);
      addCandidate(`/usr/local/lib/${dependency}`);
    }

    for (const candidate of candidates) {
      const bytes = readDependencyFile(candidate);
      if (bytes === null) continue;
      resolvedLibraryPaths.set(dependency, candidate);
      return bytes;
    }
    return null;
  };

  const guestAddress = (address: number): WasmGuestPointer =>
    ptrWidth === 4 ? address : BigInt(address);
  const guestRange = (address: number, length: number, name: string) =>
    checkedWasmMemoryRange(memory, guestAddress(address), length, ptrWidth, name);
  const readGuestWord = (view: ProcessDataView, index: number): number => {
    const offset = index * ptrWidth;
    const value = ptrWidth === 4 ? view.getUint32(offset, true) : view.getBigUint64(offset, true);
    return checkedWasmGuestPointerOffset(value, ptrWidth, "guest mapping word");
  };
  const writeGuestWord = (view: ProcessDataView, index: number, value: number): void => {
    const offset = index * ptrWidth;
    if (ptrWidth === 4) view.setUint32(offset, value, true);
    else view.setBigUint64(offset, BigInt(value), true);
  };
  const readGuestExportName = (address: number, name: string): string => {
    const limit = Math.min(address + 4096, processMemoryByteLength(memory));
    let offset = address;
    while (offset < limit) {
      // A grouped address space can have unmapped pages after the string.
      const end = memory instanceof WebAssembly.Memory
        ? limit
        : Math.min(limit, (Math.floor(offset / 65536) + 1) * 65536);
      const bytes = readProcessBytes(memory, offset, end - offset);
      const nul = bytes.indexOf(0);
      if (nul >= 0) {
        const length = offset - address + nul;
        if (!length) break;
        return decoder.decode(offset === address
          ? bytes.subarray(0, nul)
          : readProcessBytes(memory, address, length));
      }
      offset = end;
    }
    throw new Error(`guest mapping import ${name} has no provider export name`);
  };
  // The archive identity includes a guest generation. A later load may
  // reuse the address without matching a pthread's old engine instance.
  // The prefix names no loader version: both versions map through it.
  const guestMappingPrefix = "\0kandelo.loader/";
  const guestMappingKeyPattern = /\0kandelo\.loader\/\d+\/\d+/g;
  const guestGenerationOffset = 2 * ptrWidth + 8;
  const guestRecordSize = guestGenerationOffset + 4;
  const guestPathOffset = guestRecordSize + 4;
  const guestMappingName = (address: number): string => {
    const range = guestRange(address, guestRecordSize, "guest mapping record");
    const generation = processDataView(memory, range.offset, range.length)
      .getUint32(guestGenerationOffset, true);
    if (!range.offset || !generation) throw new Error("invalid guest mapping identity");
    return `${guestMappingPrefix}${range.offset}/${generation}`;
  };
  const guestRecord = (name: string): ProcessDataView | undefined => {
    if (!name.startsWith(guestMappingPrefix)) return undefined;
    const address = Number(name.slice(guestMappingPrefix.length).split("/")[0]);
    if (guestMappingName(address) !== name) throw new Error("invalid guest mapping key");
    return processDataView(memory, address, guestRecordSize);
  };
  // The loader version the program imports. Loader v1 binds an
  // executable symbol by export name; v2 binds it through its index row's
  // table slot (the executable has no Wasm export for it), and its Inspect
  // rows name their import module.
  let loaderVersion = programLoaderVersion;
  // The imports a side module takes from its program: the loader binding
  // rule `loader_v1::program_binding`, or under v2 `loader_v2::
  // program_binding` (crates/program-abi), whose name lists are generated
  // here. v2 adds every function import from a module other than `env`,
  // `GOT.*` and the `kandelo.` extensions the host supplies itself
  // (`loader_v2::is_provided_module`), such as N-API's `napi`. The build's
  // export check calls the same rule, so a program that passes it binds
  // every row this answers. INSPECT and the binding vector use this one
  // list, so their positions match.
  const guestBindingImports = (imports: readonly WebAssembly.ModuleImportDescriptor[]) => {
    const bindings: { module: string; name: string; kind: number }[] = [];
    for (const { module, name, kind } of imports) {
      if (module === "env" && kind === "function" &&
          !(LOADER_ACTIVATION_FUNCTIONS as readonly string[]).includes(name) &&
          !name.startsWith(LOADER_ACTIVATION_FUNCTION_PREFIX) &&
          !(LOADER_PROGRAM_EXPORTS as readonly string[]).includes(name)) {
        bindings.push({ module, name, kind: LOADER_BIND_DIRECT });
      } else if (module === "GOT.func" && kind === "global") {
        bindings.push({ module, name, kind: LOADER_BIND_FUNCTION_POINTER });
      } else if (module === "GOT.mem" && kind === "global" &&
                 !(LOADER_DATA as readonly string[]).includes(name)) {
        bindings.push({ module, name, kind: LOADER_BIND_DATA });
      } else if (loaderVersion !== 1 && kind === "function" && isProvidedImportModule(module)) {
        bindings.push({ module, name, kind: LOADER_BIND_DIRECT });
      }
    }
    return bindings;
  };
  const guestModulePath = (moduleName: string): string | undefined => {
    if (!guestRecord(moduleName)) return undefined;
    const address = Number(moduleName.slice(guestMappingPrefix.length).split("/")[0]);
    const field = guestRange(address, guestPathOffset + ptrWidth, "guest mapping path descriptor");
    const view = processDataView(memory, field.offset, field.length);
    const path = readGuestWord(view, guestPathOffset / ptrWidth);
    const length = view.getUint32(guestRecordSize, true);
    if (!path || !length || length >= 4096) throw new Error("invalid guest mapping path");
    const range = guestRange(path, length + 1, "guest mapping path");
    const bytes = readProcessBytes(memory, range.offset, range.length);
    if (bytes.indexOf(0) !== length) throw new Error("invalid guest mapping path");
    return decoder.decode(bytes.subarray(0, length));
  };
  // The reason the linker refused this Worker's last MAP or ADVANCE, kept
  // for the guest's REASON request (libc's dlerror). A message names a
  // guest mapping by its internal key; the guest reads the module's path.
  let guestRefusal: string | undefined;
  const recordGuestRefusal = (message: string | null | undefined): void => {
    if (!message) return;
    guestRefusal = message.replace(guestMappingKeyPattern, (key) => {
      try { return guestModulePath(key) ?? key; } catch { return key; }
    });
  };
  let inspected: { source: number; bytes: Uint8Array<ArrayBuffer>; module: WebAssembly.Module } | undefined;
  let preparedGuestModule: { name: string; module: WebAssembly.Module } | undefined;
  /** libc's module metadata: counts, dependency names, import rows, index. */
  const encodeModuleMetadata = (
    metadata: DylinkMetadata,
    imports: readonly WebAssembly.ModuleImportDescriptor[],
    symtab: Uint8Array,
  ): { size: number; write: (dest: Uint8Array) => void } | undefined => {
    // A v2 row is the kind, the import module, then the name; a v1 row
    // has no module (libc/glue/dlopen.c, bind_imports).
    const rows = guestBindingImports(imports).map(({ module, name, kind }) => ({
      module: loaderVersion !== 1 ? encoder.encode(module) : undefined,
      name: encoder.encode(name),
      kind: metadata.weakImports.has(name) ? kind | LOADER_BIND_WEAK : kind,
    }));
    if (rows.length > LOADER_MAX_IMPORTS) return undefined;
    const dependencies = metadata.neededDynlibs.map(name => encoder.encode(name));
    const size = 12
      + rows.reduce((size, { module, name }) =>
        size + 8 + name.length + 1 + (module ? 4 + module.length + 1 : 0), 0)
      + dependencies.reduce((size, name) => size + 4 + name.length + 1, 0) + symtab.byteLength;
    return {
      size,
      write: (dest) => {
        const view = new DataView(dest.buffer, dest.byteOffset, dest.byteLength);
        view.setUint32(0, rows.length, true);
        view.setUint32(4, symtab.byteLength, true);
        view.setUint32(8, dependencies.length, true);
        let offset = 12;
        const writeName = (name: Uint8Array): void => {
          view.setUint32(offset, name.length + 1, true);
          dest.set(name, offset + 4);
          offset += 4 + name.length + 1;
          dest[offset - 1] = 0;
        };
        for (const dependency of dependencies) writeName(dependency);
        for (const { module, name, kind } of rows) {
          view.setUint32(offset, kind, true);
          offset += 4;
          if (module) writeName(module);
          writeName(name);
        }
        dest.set(symtab, offset);
      },
    };
  };

  function mapGuestModule(
    version: LoaderVersion,
    packetPtr: WasmGuestPointer,
    packetLength: number,
    action: number,
  ): number {
    // A program imports one loader version; a request through the other is
    // not a program admission let through, so refuse it.
    loaderVersion ??= version;
    if (loaderVersion !== version) return -22;
    // libc's dlopen() reports this code as a threaded program that needs
    // table barriers (libc/glue/dlopen.c).
    if (refusesMapping) return -ERRNO.EOPNOTSUPP;
    if (!acquireMainDlopenLock()) return -22;
    let transaction = 0;
    try {
      requireOwnedMemory("map a guest module");
      const packet = checkedWasmMemoryRange(
        memory, packetPtr, packetLength, ptrWidth, "guest module request",
      );
      if (packet.length !== 4 * ptrWidth) return -22;
      const request = processDataView(memory, packet.offset, packet.length);
      const readField = (index: number): number => readGuestWord(request, index);
      if (action === LOADER3_INSPECT_VERSION && version === 3) {
        // A program in a memory group holds images of translated libraries,
        // which keep the ordinary library's symbol index and import rows.
        const image = libraryImageByVersion(readField(0));
        if (!image) return -ERRNO.ENOENT;
        const { index, metadata, imports, ptrWidth: width } = libraryFacts(image);
        if (width !== ptrWidth) return -ERRNO.ENOEXEC;
        const encoded = encodeModuleMetadata(
          metadata, imports, new Uint8Array(image.bytes, index.offset, index.length));
        if (!encoded) return -22;
        if (encoded.size > readField(2)) return encoded.size;
        const output = guestRange(readField(1), encoded.size, "guest module metadata");
        if (memory instanceof WebAssembly.Memory) {
          encoded.write(new Uint8Array(memory.buffer, output.offset, encoded.size));
        } else {
          const staged = new Uint8Array(encoded.size);
          encoded.write(staged);
          writeProcessBytes(memory, output.offset, staged);
        }
        return encoded.size;
      }
      if (action === LOADER3_MAP_VERSION && version === 3) {
        const image = libraryImageByVersion(readField(0));
        const name = guestMappingName(readField(2));
        if (!image || preparedGuestModule || loadedLibraries.has(name)) return -22;
        const linker = getLinker();
        linker.guestTableHighWater(readField(3));
        claimLoaderOwnership();
        guestRefusal = undefined;
        transaction = linker.beginDlopenSync(name, new Uint8Array(image.bytes), false);
        if (transaction <= 0) {
          recordGuestRefusal(linker.dlerror());
          releaseLoaderOwnershipIfIdle();
          return -22;
        }
        ownedDlopenTransactions.add(transaction);
        return transaction;
      }
      if (action === LOADER_INSPECT) {
        inspected = undefined;
        if (readField(1) > 64 * 1024 * 1024) return -22;
        const source = guestRange(readField(0), readField(1), "guest module bytes");
        const output = guestRange(readField(2), readField(3), "guest module metadata");
        const bytes = readProcessBytes(memory, source.offset, source.length);
        const metadata = parseDylinkSection(bytes);
        // A module that exports thread-local symbols loads: the host gives
        // each thread its own block (DynamicLinker's per-thread TLS), so its
        // own thread_local accesses are per thread. dlsym of such a symbol
        // answers the calling thread's object through TLS_BASE (the guest
        // index reports kind 3 and libc adds the symbol's offset to this
        // thread's block). Only two uses stay refused: a GOT.mem import of
        // a thread-local symbol (libc's bind_imports: a data binding has no
        // per-thread base), and dlsym of the executable's own thread-local
        // symbols. WHY not refused here: this check never fired until the
        // dylink export-info TLS flag was read correctly (0x100, not 0x01),
        // and refusing would reject every C++ module with an exported
        // thread_local that loaded before.
        if (!metadata || metadata.neededDynlibs.length > LOADER_MAX_IMPORTS) return -22;
        if (detectPtrWidth(bytes.buffer) !== ptrWidth) return -ERRNO.ENOEXEC;
        // libc may name the file next, and then other Workers run this module.
        const compiled = compileGuestModule(
          bytes as Uint8Array<ArrayBuffer>, "a side module", version === 3 && shareLibrary !== undefined);
        const [symtab, duplicate] = WebAssembly.Module.customSections(compiled, "kandelo.dynsym.v1");
        if (!symtab) return -ERRNO.ENOEXEC;
        if (duplicate) return -ERRNO.EINVAL;
        // Decode the same ordered descriptors used during attachment, even
        // on engines that cannot reflect all supported Wasm reference types.
        const imports = readWasmImportDescriptors(bytes.buffer);
        const encoded = encodeModuleMetadata(metadata, imports, new Uint8Array(symtab));
        if (!encoded) return -22;
        if (encoded.size > output.length) return -105;
        const dest = new Uint8Array(encoded.size);
        encoded.write(dest);
        writeProcessBytes(memory, output.offset, dest);
        inspected = { source: source.offset, bytes, module: compiled };
        return encoded.size;
      }
      if (action === LOADER3_NAME_VERSION && version === 3) {
        const path = guestRange(readField(1), readField(2), "guest library path");
        if (!inspected || path.length > 4096) return -22;
        shareLibrary?.(
          new TextDecoder().decode(readProcessBytes(memory, path.offset, path.length)),
          // A group compiled the translation, not the bytes inspected.
          memory instanceof WebAssembly.Memory
            ? createLibraryImage(readField(0), inspected.module, inspected.bytes) : undefined,
        );
        return 0;
      }
      if (action === LOADER_REASON) {
        const output = guestRange(readField(0), readField(1), "guest loader reason");
        const reason = guestRefusal;
        guestRefusal = undefined;
        if (!reason || !output.length) return 0;
        const text = encoder.encode(reason);
        // Truncate at a UTF-8 boundary, leaving room for the NUL.
        let length = Math.min(text.length, output.length - 1);
        while (length > 0 && length < text.length && (text[length]! & 0xc0) === 0x80) length--;
        const bytes = new Uint8Array(length + 1);
        bytes.set(text.subarray(0, length));
        writeProcessBytes(memory, output.offset, bytes);
        return length;
      }
      const linker = getLinker();
      if (action === LOADER_TLS_BASE) {
        // POSIX dlsym of a thread-local object names the calling thread's
        // instance: this Worker's own instance of the module holds the
        // thread's block base in its mutable __tls_base (the block the
        // linker gave this thread, or the forking thread's in a fork child).
        const library = loadedLibraries.get(guestMappingName(readField(0)));
        const tlsBase = library?.instance.exports.__tls_base;
        if (!library || library.loadState === "initializing" || !(tlsBase instanceof WebAssembly.Global))
          return -ERRNO.ENOENT;
        const base = Number(tlsBase.value);
        if (!base) return -ERRNO.ENOENT;
        writeGuestWord(request, 1, base);
        return 0;
      }
      if (action === LOADER_RETIRE) {
        const retired = linker.retireGuestMapping(guestMappingName(readField(0)));
        if (retired) notifyCommit(forkArchive.sync(linker.forkState()));
        return retired ? 0 : -22;
      }
      if (action === LOADER_MAP) {
        const name = guestMappingName(readField(2));
        if (preparedGuestModule || loadedLibraries.has(name) ||
            readField(1) > 64 * 1024 * 1024) return -22;
        const source = guestRange(readField(0), readField(1), "guest module bytes");
        const prepared = inspected;
        inspected = undefined;
        const reuse = prepared?.source === source.offset && prepared.bytes.length === source.length;
        // A dependency's INSPECT replaces the one-entry cache. The caller
        // retains the original bytes through MAP, including across a fork.
        const bytes = reuse ? prepared.bytes :
          readProcessBytes(memory, source.offset, source.length);
        linker.guestTableHighWater(readField(3));
        claimLoaderOwnership();
        guestRefusal = undefined;
        transaction = linker.beginDlopenSync(name, bytes, false);
        if (transaction <= 0) {
          recordGuestRefusal(linker.dlerror());
          releaseLoaderOwnershipIfIdle();
          return -22;
        }
        // Grouped mappings instantiate the translated artifact selected by
        // the installed path and the digest of these ordinary bytes.
        if (reuse && memory instanceof WebAssembly.Memory)
          preparedGuestModule = { name, module: prepared.module };
        ownedDlopenTransactions.add(transaction);
        return transaction;
      }
      if (action !== LOADER_ADVANCE) return -22;
      transaction = readField(0);
      if (!ownedDlopenTransactions.has(transaction)) return -22;
      const entry = linker.nextDlopenInitialization(
        transaction, version === 3 && readField(1) === LOADER3_DEFER_CONSTRUCTORS);
      const result = processDataView(memory, packet.offset, packet.length);
      writeGuestWord(result, 3, linker.guestTableHighWater());
      if (entry > 0) {
        notifyCommit(forkArchive.sync(linker.forkState()));
        return entry;
      }
      const mapped = entry === 0 ? linker.finishGuestMapping(transaction) : undefined;
      if (!mapped) {
        preparedGuestModule = undefined;
        linker.abortDlopenTransaction(transaction);
        recordGuestRefusal(linker.dlerror());
      }
      ownedDlopenTransactions.delete(transaction);
      releaseLoaderOwnershipIfIdle();
      notifyCommit(forkArchive.sync(linker.forkState()));
      if (!mapped) return -22;
      writeGuestWord(result, 1, mapped.tableBase);
      writeGuestWord(result, 2, mapped.memoryBase);
      return 0;
    } catch (error) {
      if (transaction && ownedDlopenTransactions.delete(transaction)) {
        preparedGuestModule = undefined;
        getLinker().abortDlopenTransaction(transaction, error);
        recordGuestRefusal(getLinker().dlerror());
        releaseLoaderOwnershipIfIdle();
        notifyCommit(forkArchive.sync(getLinker().forkState()));
      }
      return -22;
    } finally {
      releaseMainDlopenLock();
    }
  }

  const getLinker = (): DynamicLinker => {
    if (linker) return linker;
    const table = getTable();
    const sp = getStackPointer();
    if (!table || !sp)
      throw new Error("dlopen: program has no table or stack pointer");

    // Register main program's exported functions and data globals as global
    // symbols so shared libraries can resolve references to libc, libphp, etc.
    // Many libc helpers (e.g. __sigsetjmp_save, __errno_location) are __-
    // prefixed by convention but still need to be visible to side modules.
    // RESERVED names are handled per-module by the dylink env Proxy and must
    // not be shadowed by main exports.
    const RESERVED = new Set([
      "memory",
      "__indirect_function_table",
      "__memory_base",
      "__table_base",
      "__stack_pointer",
      "__c_longjmp",
      "__cpp_exception",
      FORK_UNWIND_TAG_IMPORT_NAME,
      ...SIDE_STACK_GUARD_IMPORTS,
    ]);
    const globalSymbols = new Map<string, Function | WebAssembly.Global>();
    const globalSymbolOwners = new Map<string, string | undefined>();
    const inst = getInstance();
    if (inst) {
      for (const [name, exp] of Object.entries(inst.exports)) {
        if (RESERVED.has(name)) continue;
        if (typeof exp === "function" || exp instanceof WebAssembly.Global) {
          globalSymbols.set(name, exp);
          globalSymbolOwners.set(name, undefined);
        }
      }
    }

    // A main-defined/exported tag is the process ABI authority. If the main
    // image instead imports and re-exports the host tag, the identity is the
    // same; if it has no export, retain the process-owned fallback created
    // before main instantiation. Every side module must receive this one
    // canonical identity for cross-module exception propagation.
    const exportedLongjmpTag = inst?.exports.__c_longjmp;
    const canonicalLongjmpTag =
      exportedLongjmpTag === undefined
        ? longjmpTag
        : requireLongjmpTag(exportedLongjmpTag, "main module export");
    const exportedCppExceptionTag = inst?.exports.__cpp_exception;
    const canonicalCppExceptionTag =
      exportedCppExceptionTag === undefined
        ? cppExceptionTag
        : requireCppExceptionTag(exportedCppExceptionTag, "main module export");

    linker = new DynamicLinker({
      memory,
      table,
      stackPointer: sp,
      stackGuardExports: inst?.exports,
      allocateMemory,
      deallocateMemory,
      describeMemoryAllocation,
      adoptMemoryAllocation,
      forgetMemoryAllocation,
      globalSymbols,
      globalSymbolOwners,
      got: new Map(),
      loadedLibraries,
      takeGuestCompiledModule: (moduleName) => {
        if (preparedGuestModule?.name !== moduleName) return undefined;
        const compiled = preparedGuestModule.module;
        preparedGuestModule = undefined;
        return compiled;
      },
      guestModuleGeneration: (moduleName) => guestRecord(moduleName)?.getUint32(guestGenerationOffset, true),
      guestModulePath,
      guestModuleDependencies: (moduleName, expectedCount) => {
        const record = guestRecord(moduleName);
        if (!record) return undefined;
        const count = record.getUint32(2 * ptrWidth + 4, true);
        if (count !== expectedCount || count > LOADER_MAX_IMPORTS)
          throw new Error("guest mapping dependency count differs from dylink metadata");
        const range = guestRange(readGuestWord(record, 1), count * ptrWidth, "guest dependency vector");
        const vector = processDataView(memory, range.offset, range.length);
        return Array.from({ length: count }, (_, i) => {
          const name = guestMappingName(readGuestWord(vector, i));
          if (!loadedLibraries.has(name))
            throw new Error("guest mapping requires an existing dependency");
          return name;
        });
      },
      guestModuleBindings: (moduleName, imports, replaying, weakImports) => {
        const record = guestRecord(moduleName);
        if (!record) return undefined;
        const names = guestBindingImports(imports);
        if (names.length > LOADER_MAX_IMPORTS || names.length !== record.getUint32(2 * ptrWidth, true))
          throw new Error("guest mapping import count differs from its binding vector");
        const range = guestRange(readGuestWord(record, 0), names.length * 3 * ptrWidth, "guest binding vector");
        const view = processDataView(memory, range.offset, range.length);
        // Function bindings by import module, then name: `env`, and under
        // loader v2 each provided module (`napi`, ...). A module's import
        // object is built from these, so a provided module's functions
        // bind exactly as its rows resolved in the guest.
        const functions = new Map<string, Map<string, Function>>();
        const localFunctions = new Map<string, Map<string, GuestLocalFunctionBinding>>();
        const inModule = <T>(byModule: Map<string, Map<string, T>>, module: string) => {
          let entries = byModule.get(module);
          if (!entries) byModule.set(module, entries = new Map());
          return entries;
        };
        const globals = new Map<string, { address: number; relative: boolean }>();
        const providers = new Set<string>();
        names.forEach(({ module, name, kind }, index) => {
          const address = readGuestWord(view, index * 3);
          const provider = readGuestWord(view, index * 3 + 2);
          const providerName = provider ? guestMappingName(provider) : undefined;
          const relative = providerName === moduleName;
          let exports = inst?.exports;
          if (providerName && !relative) {
            const library = loadedLibraries.get(providerName);
            if (!library) throw new Error(`guest mapping import ${name} has no mapped provider`);
            providers.add(providerName);
            exports = library.instance.exports;
          }
          if (kind !== LOADER_BIND_DIRECT) {
            const key = `${kind === LOADER_BIND_DATA ? "mem" : "func"}:${name}`;
            const prior = globals.get(key);
            if (prior && (prior.address !== address || prior.relative !== relative))
              throw new Error(`guest mapping import ${name} has inconsistent GOT values`);
            globals.set(key, { address, relative });
            return;
          }
          const moduleFunctions = inModule(functions, module);
          const moduleLocalFunctions = inModule(localFunctions, module);
          const nameAddress = readGuestWord(view, index * 3 + 1);
          if (!address && !nameAddress && !provider && weakImports.has(name)) {
            moduleFunctions.set(name, () => {
              const error = new WebAssembly.RuntimeError(`unresolved weak side import ${module}.${name}`);
              if (importFailures) return importFailures.trap(error);
              throw error;
            });
            return;
          }
          const memoryLength = processMemoryByteLength(memory);
          if ((!relative && !address) || !nameAddress || nameAddress >= memoryLength)
            throw new Error(`guest mapping import ${module}.${name} has an invalid binding`);
          const exportName = readGuestExportName(nameAddress, name);
          if (relative) {
            const prior = moduleLocalFunctions.get(name);
            if (moduleFunctions.has(name) || (prior &&
                (prior.address !== address || prior.exportName !== exportName)))
              throw new Error(`guest mapping import ${module}.${name} has inconsistent bindings`);
            moduleLocalFunctions.set(name, { address, exportName });
            return;
          }
          // Under loader v2 the executable's row names its canonical table
          // slot, and its dynamic symbols are not Wasm exports (sdk/lld,
          // --kandelo-table-bound-dynsym). Its slots come from its own
          // element segment: bootstrap installs them before any module is
          // mapped, and in a fork child the table-baseline export does
          // (WPK_FORK_EXPORT_MODULE_TABLE_BASELINE), so the slot's
          // function is the provider in a fork replay too. A side
          // provider's slot is applied after its dependents reattach in a
          // fork replay, so use its fresh export there. A loader v1
          // executable exports every dynamic symbol, and in a fork child
          // its slots are still empty here, so v1 binds by export name.
          const slotTarget = address < tableLength(table) ? getTableEntry(table, address) : null;
          // A table-bound side provider has no export either; its baseline
          // fills its slots when a fork replay instantiates it.
          const target = !providerName && loaderVersion !== 1
            ? slotTarget
            : exports?.[exportName] ?? (loaderVersion === 3 ? slotTarget : undefined);
          if (typeof target !== "function" || (!replaying && slotTarget !== target))
            throw new Error(`guest mapping import ${module}.${name} has no callable provider`);
          const prior = moduleFunctions.get(name);
          if (moduleLocalFunctions.has(name) || (prior && prior !== target))
            throw new Error(`guest mapping import ${module}.${name} has inconsistent bindings`);
          moduleFunctions.set(name, target);
        });
        return { functions, localFunctions, globals, providers };
      },
      programExtensionImports: extensionImports,
      onImportFailure: importFailures?.trap,
      withModuleInstantiation: <T>(operation: () => T): T => {
        instantiatingModules++;
        try { return operation(); } finally { instantiatingModules--; }
      },
      resolveLibrarySync,
      longjmpTag: canonicalLongjmpTag,
      cppExceptionTag: canonicalCppExceptionTag,
      forkUnwindTag,
      ptrWidth,
      forkActivationOwner,
      forkActivationOwnerUnavailableReason,
      forkSideModuleContract,
      onTableMutation: (table, firstIndex, length) => {
        onTableMutation?.(table, firstIndex, length);
        tableMutationPending = true;
      },
      routeFunctionImport: hostImportRuntime
        ? (imported, implementation) =>
            hostImportRuntime.routeFunction(imported, implementation)
        : undefined,
      groupedSideModule: groupedSideModule && {
        memory: groupedSideModule.memory,
        root: groupedSideModule.root,
        scratch: groupedSideModule.scratch,
        replica: groupedSideModule.replica,
        growPrivate: (delta: number) => channel.growPrivate(delta),
        resolveVariant: groupedSideModule.resolveVariant ?? ((libraryName, ordinary) => {
          const source = computeForkModuleTemplateIdSync(ordinary);
          const digest = Array.from(source, (byte) => byte.toString(16).padStart(2, "0")).join("");
          const path = sharedMemoryProgramPath(digest);
          // The boundary comes first and the library last: libc's dlerror
          // buffer holds 256 bytes, so a long path loses only its tail.
          const refuse = (reason: string): Error => new Error(
            `grouped dlopen needs a translated variant (wasm32posix-shared-memory --side-module) `
            + `at memory-group/${digest.slice(0, 12)}…: ${reason}: ${libraryName}`,
          );
          let admitted: Uint8Array | undefined;
          let bytes: Uint8Array | null;
          try {
            // The kernel decides whether the file read is this library's
            // variant (runtime_core::side_module_variant); this worker only
            // reads it and checks it instantiates the bytes admitted.
            bytes = readDependencyFile(path, 64 * 1024 * 1024, {
              flags: OPEN_FLAGS.O_RDONLY | OPEN_FLAGS.O_NOFOLLOW | OPEN_FLAGS.O_CLOEXEC,
              beforeClose: (fd) => {
                const buffer = allocateMemory(64, 1);
                try {
                  writeProcessBytes(memory, buffer, source);
                  const { result, errno } = invokeChannelSyscall(
                    EXTENSION_REQUEST_GROUPED_SIDE_MODULE_V1, [fd, buffer, buffer + 32]);
                  const code = errno || (result < 0 ? -result : 0);
                  if (code !== 0) throw refuse(`refused (errno ${code})`);
                  admitted = readProcessBytes(memory, buffer + 32, 32);
                } finally {
                  deallocateMemory(buffer, 64);
                }
              },
            });
          } catch (error) {
            if (error instanceof Error && error.message.startsWith("grouped dlopen")) throw error;
            // Keep the reason short: the path is already named by its address.
            const message = error instanceof Error ? error.message : String(error);
            const errno = /errno=(\d+)/.exec(message)?.[1];
            throw refuse(errno === undefined ? message : `unreadable (errno ${errno})`);
          }
          if (!bytes) throw refuse("none installed");
          const read = computeForkModuleTemplateIdSync(bytes);
          if (!admitted || read.some((byte, index) => byte !== admitted![index])) {
            throw refuse("changed while it was read");
          }
          return bytes;
        }),
      },
    });
    return linker;
  };

  const forkArchive = new DylinkForkArchive(
    memory,
    ptrWidth,
    readArchiveHead,
    writeArchiveHead,
    (size) => ({
      address: allocateMemory(size, 1),
      size,
    }),
    ({ address, size }) => {
      deallocateMemory(address, size, true);
    },
    "process dylink archive",
    {
      read: readGenerationFence,
      write: writeGenerationFence,
    },
  );

  const readForkState = (): DylinkForkState => forkArchive.read();

  const replayDlopens = (
    validatedState?: DylinkForkState,
    options: DlopenReplayOptions = {},
  ): void => {
    const state = validatedState ?? readForkState();
    if (
      state.nextHandle === 2 &&
      state.libraries.length === 0 &&
      linker === null
    )
      return;

    // Materialize only missing modules, then replace the Worker-local handle
    // view. Pthread Workers can call this for every process generation.
    const lk = getLinker();
    try {
      lk.reconcileForkModules(state, options);
      lk.reconcileForkHandleState(state);
      if (options.resumeLoaderTransactions && state.transactions?.length) {
        if (loaderOwner.load() !== workerIdentity) {
          throw new Error("fork child cannot resume dynamic-loader transactions without their lease");
        }
        // Resume the whole stack so closing a nested transaction keeps the
        // lease for its suspended outer initializer.
        for (const { token } of state.transactions) {
          ownedDlopenTransactions.add(token);
        }
      }
    } catch (error) {
      abortLinkerOperation();
      throw error;
    } finally {
      // Replay materializes a publication already owned by the archive; its
      // local table writes are not a new source mutation to republish.
      tableMutationPending = false;
    }
  };

  const releaseThreadLocalStorage = (): unknown[] =>
    linker === null ? [] : linker.releaseThreadLocalStorage();
  const adoptForkingThreadTls = (): void => linker?.adoptForkingThreadTls();

  const resetForkChildLock = (): void => {
    requireOwnedMemory("reset the parent's dynamic-loader lock");
    archiveLock.store(0);
    archiveLock.notify();
    const copiedOwner = loaderOwner.load();
    if (copiedOwner !== DLOPEN_OWNER_IDLE) {
      // The loader continuation belongs to the one thread that survived fork.
      // Rebind its copied process lease to the child's new Worker coordinate.
      loaderOwner.store(workerIdentity);
    }
    loaderOwner.notify();
  };

  const readDlopenRequest = (
    bytesPtr: WasmGuestPointer,
    bytesLen: number | bigint,
    namePtr: WasmGuestPointer,
    nameLen: number | bigint,
  ): { readonly name: string; readonly bytes: Uint8Array } => {
    const bytesRange = checkedWasmMemoryRange(
      memory,
      bytesPtr,
      bytesLen,
      ptrWidth,
      "__wasm_dlopen_prepare bytes",
    );
    const nameRange = checkedWasmMemoryRange(
      memory,
      namePtr,
      nameLen,
      ptrWidth,
      "__wasm_dlopen_prepare name",
    );
    const bytes = readProcessBytes(memory, bytesRange.offset, bytesRange.length);
    const nameBytes = readProcessBytes(memory, nameRange.offset, nameRange.length);
    // [RUNTIME-WORKAROUND: CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS] Suspected engine defect; the copy below is the workaround.
    // The copy also guards against memory grow/detach, so it stays even if the engine is fixed.
    // WHY: compilation may grow/detach memory, and Firefox/Chrome reject
    // TextDecoder views backed directly by SharedArrayBuffer.
    return {
      // The first Kandelo dlopen import carried only (bytes, length) and
      // historically keyed the module as `dlopen:<buffer>:<length>`. ABI 43's
      // lowering supplies an empty name range for that exact form.
      name: nameRange.length === 0 && bytesRange.length !== 0
        ? `dlopen:${bytesRange.offset}:${bytesRange.length}`
        : decoder.decode(new Uint8Array(nameBytes)),
      bytes: new Uint8Array(bytes),
    };
  };

  const imports: Record<string, WebAssembly.ExportValue> = {
    __wasm_dlopen_main: (): number => {
      if (!acquireMainDlopenLock()) return 0;
      hostDlopenError = null;
      try {
        return getLinker().dlopenMain();
      } finally {
        releaseMainDlopenLock();
      }
    },

    __wasm_dlopen_prepare: (
      bytesPtr: WasmGuestPointer,
      bytesLen: number | bigint,
      namePtr: WasmGuestPointer,
      nameLen: number | bigint,
      flags: number,
    ): number => {
      if (!acquireMainDlopenLock()) return 0;
      hostDlopenError = null;
      let claimedLoader = false;
      try {
        if (!Number.isInteger(flags)) {
          throw new Error(
            "__wasm_dlopen_prepare requires ABI 43 dlopen flags; rebuild the process",
          );
        }
        if (ownedDlopenTransactions.size === 0) {
          claimLoaderOwnership();
          claimedLoader = true;
        }
        const request = readDlopenRequest(bytesPtr, bytesLen, namePtr, nameLen);
        const transaction = getLinker().beginDlopenSync(
          request.name,
          request.bytes,
          (flags & RTLD_GLOBAL) !== 0,
        );
        if (transaction > 0) {
          ownedDlopenTransactions.add(transaction);
        } else if (claimedLoader) {
          releaseLoaderOwnershipIfIdle();
        }
        return transaction;
      } catch (error) {
        if (claimedLoader) releaseLoaderOwnershipIfIdle();
        abortLinkerOperation();
        throw error;
      } finally {
        releaseMainDlopenLock();
      }
    },

    __wasm_dlopen_next: (
      transaction: number,
      handlePtr?: WasmGuestPointer,
    ): number => {
      if (!acquireMainDlopenLock()) return -1;
      hostDlopenError = null;
      try {
        const linker = getLinker();
        if (
          !ownedDlopenTransactions.has(transaction) &&
          loaderOwner.load() === workerIdentity &&
          linker.hasPendingDlopen(transaction)
        ) {
          // A fresh fork child reconstructed this token from the copied
          // archive. Its loader lease was rebound before module replay.
          ownedDlopenTransactions.add(transaction);
        }
        if (handlePtr === undefined) {
          // Transitional standalone callers still use the explicit commit
          // import. ABI-43 libc always supplies the output pointer and takes
          // the atomic finish path below.
          const entry = linker.nextDlopenInitialization(transaction);
          if (entry !== 0) {
            notifyCommit(forkArchive.sync(linker.forkState()));
          }
          if (entry < 0) {
            ownedDlopenTransactions.delete(transaction);
            releaseLoaderOwnershipIfIdle();
          }
          return entry;
        }
        const handleRange = checkedWasmMemoryRange(
          memory,
          handlePtr,
          4,
          ptrWidth,
          "__wasm_dlopen_next handle",
        );
        checkProcessWriteRange(memory, handleRange.offset, handleRange.length);
        const { entry, handle } = linker.advanceDlopenSync(transaction);
        processDataView(memory).setInt32(handleRange.offset, handle, true);
        if (entry > 0) {
          // Publish the exact provisional activation/stage before libc can
          // enter it. A fork from that table call can therefore reconstruct
          // both the fresh side instance and the stopped loader generator.
          notifyCommit(forkArchive.sync(linker.forkState()));
        } else {
          // Completion opens the public handle and removes the private
          // transaction in this same host transition. Rollback likewise
          // removes the issued entry before control returns to Wasm.
          notifyCommit(forkArchive.sync(linker.forkState()));
          ownedDlopenTransactions.delete(transaction);
          releaseLoaderOwnershipIfIdle();
        }
        return entry;
      } catch (error) {
        getLinker().abortDlopenTransaction(transaction, error);
        ownedDlopenTransactions.delete(transaction);
        releaseLoaderOwnershipIfIdle();
        abortLinkerOperation();
        throw error;
      } finally {
        releaseMainDlopenLock();
      }
    },

    __wasm_dlopen_commit: (transaction: number): number => {
      if (!acquireMainDlopenLock()) return 0;
      hostDlopenError = null;
      try {
        const linker = getLinker();
        const handle = linker.commitDlopenSync(transaction);
        notifyCommit(forkArchive.sync(linker.forkState()));
        // WHY: commit deliberately returns zero without destroying a
        // transaction whose initializer is still outstanding. Retaining the
        // process lease keeps another pthread from interleaving loader state
        // if arbitrary Wasm calls this transitional import too early.
        if (!linker.hasPendingDlopen(transaction)) {
          ownedDlopenTransactions.delete(transaction);
          releaseLoaderOwnershipIfIdle();
        }
        return handle;
      } catch (error) {
        getLinker().abortDlopenTransaction(transaction, error);
        ownedDlopenTransactions.delete(transaction);
        releaseLoaderOwnershipIfIdle();
        abortLinkerOperation();
        throw error;
      } finally {
        releaseMainDlopenLock();
      }
    },

    __wasm_dlopen: (
      bytesPtr: WasmGuestPointer,
      bytesLen: number | bigint,
      namePtr: WasmGuestPointer,
      nameLen: number | bigint,
      flags = RTLD_GLOBAL,
    ): number => {
      if (!acquireMainDlopenLock()) return 0;
      hostDlopenError = null;
      let claimedLoader = false;
      try {
        if (!Number.isInteger(flags)) {
          throw new Error("__wasm_dlopen received invalid dlopen flags");
        }
        if (ownedDlopenTransactions.size === 0) {
          claimLoaderOwnership();
          claimedLoader = true;
        }
        const bytesRange = checkedWasmMemoryRange(
          memory,
          bytesPtr,
          bytesLen,
          ptrWidth,
          "__wasm_dlopen bytes",
        );
        const nameRange = checkedWasmMemoryRange(
          memory,
          namePtr,
          nameLen,
          ptrWidth,
          "__wasm_dlopen name",
        );
        // dlopen(NULL, ...) asks for the main program's global symbol scope.
        // No module bytes are involved; return the linker's reserved opaque
        // handle while preserving the existing host-import signature.
        if (bytesRange.length === 0 && nameRange.length === 0) {
          return getLinker().dlopenMain();
        }

        const bytes = readProcessBytes(memory, bytesRange.offset, bytesRange.length);
        // Copy bytes since memory.buffer may detach during Wasm instantiation
        const bytesCopy = new Uint8Array(bytes);
        // [RUNTIME-WORKAROUND: CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS] Suspected engine defect; the copy below is the workaround.
        // TextDecoder.decode() rejects views backed by SharedArrayBuffer
        // in Firefox (and recent Chrome), so copy the name bytes through
        // a non-shared Uint8Array before decoding. Same shape as
        // bytesCopy above.
        const nameBytesView = readProcessBytes(memory, nameRange.offset, nameRange.length);
        const nameBytesCopy = new Uint8Array(nameBytesView);
        const name = decoder.decode(nameBytesCopy);
        const lk = getLinker();
        const handle = lk.dlopenSync(
          name,
          bytesCopy,
          undefined,
          (flags & RTLD_GLOBAL) !== 0,
        );
        if (handle > 0) {
          notifyCommit(forkArchive.sync(lk.forkState()));
        } else {
          abortLinkerOperation();
        }
        return handle;
      } catch (error) {
        abortLinkerOperation();
        throw error;
      } finally {
        if (claimedLoader) releaseLoaderOwnershipIfIdle();
        releaseMainDlopenLock();
      }
    },

    __wasm_dlsym: (
      handle: number,
      namePtr: WasmGuestPointer,
      nameLen: number | bigint,
    ): number => {
      if (!acquireMainDlopenLock()) return 0;
      hostDlopenError = null;
      try {
        // See __wasm_dlopen above: copy off the shared buffer before
        // TextDecoder.decode() touches it.
        const nameRange = checkedWasmMemoryRange(
          memory,
          namePtr,
          nameLen,
          ptrWidth,
          "__wasm_dlsym name",
        );
        const nameBytesView = readProcessBytes(memory, nameRange.offset, nameRange.length);
        const nameBytesCopy = new Uint8Array(nameBytesView);
        const name = decoder.decode(nameBytesCopy);
        const result = getLinker().dlsym(handle, name);
        notifyCommit(undefined);
        return result === null ? 0 : (result as number);
      } catch (error) {
        abortLinkerOperation();
        throw error;
      } finally {
        releaseMainDlopenLock();
      }
    },

    __wasm_dlclose: (handle: number): number => {
      if (!acquireMainDlopenLock()) return -1;
      hostDlopenError = null;
      try {
        const lk = getLinker();
        const result = lk.dlclose(handle);
        if (result === 0) {
          notifyCommit(forkArchive.sync(lk.forkState()));
        } else {
          abortLinkerOperation();
        }
        return result;
      } catch (error) {
        abortLinkerOperation();
        throw error;
      } finally {
        releaseMainDlopenLock();
      }
    },

    __wasm_dlerror: (
      bufPtr: WasmGuestPointer,
      bufMax: number | bigint,
    ): number => {
      const err = hostDlopenError ?? getLinker().dlerror();
      hostDlopenError = null;
      if (!err) return 0;
      const encoded = encoder.encode(err);
      const maxLength = checkedWasmByteLength(bufMax, "__wasm_dlerror buffer");
      const range = checkedWasmMemoryRange(
        memory,
        bufPtr,
        Math.min(encoded.length, maxLength),
        ptrWidth,
        "__wasm_dlerror buffer",
      );
      writeProcessBytes(memory, range.offset, encoded.subarray(0, range.length));
      return range.length;
    },
  };

  if (memoryOwnership === "borrowed") {
    // POSIX permits a vfork child to call only exec-family functions or
    // _exit(). Keep every dynamic-loader entry point fail-closed so undefined
    // guest behavior cannot mutate the suspended parent's archive or memory.
    for (const name of Object.keys(imports)) {
      imports[name] = () => {
        throw new Error(
          `borrowed vfork child cannot call ${name} before exec or _exit`,
        );
      };
    }
  }

  return {
    imports,
    extensionImports,
    readForkState,
    replayDlopens,
    releaseThreadLocalStorage,
    adoptForkingThreadTls,
    resetForkChildLock,
    archive: forkArchive,
    acquireArchiveWriter,
    releaseArchiveWriter: releaseMainDlopenLock,
    acquireArchiveReader,
    releaseArchiveReader,
    withArchiveWriter,
    withArchiveReader,
    writerOwned: () => mainDlopenDepth > 0,
    setWriterAcquireObserver: (observer) => {
      writerAcquireObserver = observer;
    },
    setOperationAbortObserver: (observer) => {
      operationAbortObserver = observer;
    },
    setCommitObserver: (observer) => {
      commitObserver = observer;
    },
  };
}

/**
 * Reject process artifacts that request a kernel function outside the exact
 * channel-mode CRT contract.
 *
 * WHY: supplying a zero-returning placeholder makes an obsolete or corrupt
 * direct-kernel syscall import look like success. It also cannot safely bridge
 * the process and kernel address spaces. Fail before instantiation so stale
 * artifacts are rebuilt through the supported channel path.
 */
export function assertSupportedKernelFunctionImports(
  module: WebAssembly.Module,
  kernelImports: Record<string, WebAssembly.ExportValue>,
): void {
  for (const imp of wasmModuleImports(module)) {
    if (
      imp.kind === "function"
      && imp.module === "kernel"
      && (
        !Object.hasOwn(kernelImports, imp.name)
        || typeof kernelImports[imp.name] !== "function"
      )
    ) {
      throw new Error(
        `Unsupported kernel import kernel.${imp.name}; `
          + "rebuild this program with the current Kandelo SDK",
      );
    }
  }
}

/**
 * Build the exact import object for a channel-mode Wasm module.
 */
function buildImportObject(
  importFailures: ProcessImportFailures,
  module: WebAssembly.Module,
  memory: WebAssembly.Memory,
  kernelImports: Record<string, WebAssembly.ExportValue>,
  channelOffset: number,
  dlopenImports?: Record<string, WebAssembly.ExportValue>,
  ptrWidth: 4 | 8 = 4,
  longjmpTag?: WebAssembly.Tag,
  cppExceptionTag?: WebAssembly.Tag,
  forkUnwindTag?: WebAssembly.Tag,
  postVmInterruptTimer?: (
    timedOutPtr: number,
    vmInterruptPtr: number,
    seconds: number,
  ) => void,
  forkEnvImports?: Record<string, WebAssembly.ImportValue>,
  programExtensionImports?: WebAssembly.Imports,
): WebAssembly.Imports {
  assertSupportedKernelFunctionImports(module, kernelImports);
  // Refuse, before instantiation, a program that imports from env anything
  // the host does not provide (src/env-imports.ts). Library functions come
  // from libc, libc++abi, or libc++; the host never fakes them.
  assertDeclaredEnvImports(module);

  const envImports: Record<string, WebAssembly.ExportValue> = { memory };
  /** Convert wasm64 BigInt pointer to number (safe since addresses < 4GB) */
  const n = (v: number | bigint): number =>
    typeof v === "bigint" ? Number(v) : v;
  /** Wrap a number as the correct return type for pointer-returning imports */
  const retPtr = (v: number): number | bigint =>
    ptrWidth === 8 ? BigInt(v) : v;

  // Provide __channel_base as a mutable wasm global if the module imports it.
  // Each instance gets its own global, immune to cross-thread shared memory corruption.
  // On wasm64, __channel_base is i64 (BigInt); on wasm32 it's i32 (number).
  const moduleImports = wasmModuleImports(module);
  const importsFunction = (name: string): boolean =>
    moduleImports.some(
      (i) => i.module === "env" && i.name === name && i.kind === "function",
    );
  // Only the linked-frame core is all-or-nothing: wasm-opt may remove the
  // other fork runtime imports when the module never calls them.
  const linkedFrameImports = WPK_FORK_CORE_FRAME_IMPORT_NAMES;
  const linkedFrameImportCount = linkedFrameImports.filter((name) =>
    importsFunction(name),
  ).length;
  if (
    linkedFrameImportCount !== 0 &&
    linkedFrameImportCount !== linkedFrameImports.length
  ) {
    throw new Error(
      "incomplete linked fork instrumentation imports; rebuild the program",
    );
  }
  // Supply whichever runtime imports the module kept. A module whose
  // fork-path frames wasm-opt removed entirely can still import the
  // activation-state helpers (module-state records, reference codecs).
  const forkRuntimeImports = moduleImports.filter((imported) =>
    imported.module === "env" &&
    imported.name.startsWith("__wpk_fork_") &&
    !(imported.name === FORK_UNWIND_TAG_IMPORT_NAME &&
      (imported.kind as string) === "tag")
  );
  if (forkRuntimeImports.length !== 0) {
    if (!forkEnvImports) {
      throw new Error(
        "linked fork instrumentation requested without continuation and activation-state owners",
      );
    }
    for (const imported of forkRuntimeImports) {
      const value = forkEnvImports[imported.name];
      if (value === undefined) {
        throw new Error(
          `linked fork activation owner is missing env.${imported.name}`,
        );
      }
      if (
        imported.kind !== "function" &&
        imported.kind !== "global" &&
        imported.kind !== "table"
      ) {
        throw new Error(
          `linked fork activation import env.${imported.name} has invalid kind ` +
            `${imported.kind}`,
        );
      }
      envImports[imported.name] = value as WebAssembly.ExportValue;
    }
  }
  if (
    moduleImports.some(
      (i) =>
        i.module === "env" &&
        i.name === "__channel_base" &&
        i.kind === "global",
    )
  ) {
    if (ptrWidth === 8) {
      envImports.__channel_base = new WebAssembly.Global(
        { value: "i64", mutable: true },
        BigInt(channelOffset),
      );
    } else {
      envImports.__channel_base = new WebAssembly.Global(
        { value: "i32", mutable: true },
        channelOffset,
      );
    }
  }

  // LLVM/lld >= 22 import this tag for setjmp users. The process owns its
  // identity so a longjmp thrown through a side module can be caught by the
  // main image (and vice versa).
  if (
    moduleImports.some(
      (i) =>
        i.module === "env" &&
        i.name === "__c_longjmp" &&
        (i.kind as string) === "tag",
    )
  ) {
    envImports.__c_longjmp = requireLongjmpTag(
      longjmpTag,
      "process module",
    ) as unknown as WebAssembly.ExportValue;
  }

  if (
    moduleImports.some(
      (i) =>
        i.module === "env" &&
        i.name === "__cpp_exception" &&
        (i.kind as string) === "tag",
    )
  ) {
    envImports.__cpp_exception = requireCppExceptionTag(
      cppExceptionTag,
      "process module",
    ) as unknown as WebAssembly.ExportValue;
  }
  if (
    moduleImports.some(
      (i) =>
        i.module === FORK_UNWIND_TAG_IMPORT_MODULE &&
        i.name === FORK_UNWIND_TAG_IMPORT_NAME &&
        (i.kind as string) === "tag",
    )
  ) {
    envImports[FORK_UNWIND_TAG_IMPORT_NAME] = requireForkUnwindTag(
      forkUnwindTag,
      "process module",
    ) as unknown as WebAssembly.ExportValue;
  }

  // Add dlopen imports if provided
  if (dlopenImports) {
    Object.assign(envImports, dlopenImports);
  }

  if (
    moduleImports.some(
      (i) =>
        i.module === "env" &&
        i.name === "__wasm_posix_vm_interrupt_after" &&
        i.kind === "function",
    )
  ) {
    if (!postVmInterruptTimer) {
      throw new Error(
        "VM interrupt timer import requested without a host timer route",
      );
    }
    envImports.__wasm_posix_vm_interrupt_after = (
      timedOutPtr: number | bigint,
      vmInterruptPtr: number | bigint,
      seconds: number | bigint,
    ): void => {
      postVmInterruptTimer(n(timedOutPtr), n(vmInterruptPtr), n(seconds));
    };
  }

  const importObject: WebAssembly.Imports = {
    ...programExtensionImports,
    env: importFailures.wrapModule(envImports, isForkExceptionReraiseImport),
  };
  if (Object.keys(kernelImports).length > 0) {
    importObject.kernel = importFailures.wrapModule(kernelImports);
  }
  return importObject;
}

/** Legacy control-page geometry retained as the per-channel anchor location. */
const FORK_BUF_SIZE = FORK_SAVE_BUFFER_SIZE;

/**
 * Detect a legacy contiguous fork-save-buffer overrun after unwind.
 *
 * Linked continuations do not use this check. It remains exported for
 * stale-buffer regression coverage. Legacy instrumentation keeps
 * `current_pos` — the pointer-width integer at the
 * base of the save buffer (`forkBufAddr + 0`) — seeded to the absolute address
 * `forkBufAddr + frames_start_offset` and advanced by every saved frame. After
 * unwind it is therefore the high-water linear-memory address written (see
 * crates/fork-instrument/src/runtime.rs, `emit_unwind_begin`). Main-process and
 * pthread buffers sit below their syscall channels; fork-capable side modules
 * use independent allocations. The explicit `forkBufSize` keeps the same
 * bounds check truthful for either placement. Frames grow upward, away from
 * the header, so the base word holding `current_pos` stays readable here.
 *
 * The instrumented unwind carries no bounds check of its own — runtime.rs
 * documents the requirement `frames_start_offset + Σframe ≤ buffer_size` but
 * never enforces it. Without this host check the overrun is silent: it
 * corrupts the channel and only surfaces later as an unexplained trap or a
 * fork child that never makes progress. Returns the overrun in bytes, or 0
 * when the save fit within the buffer.
 */
export function forkSaveBufferOverrun(
  memory: ProcessMemorySource,
  forkBufAddr: number,
  ptrWidth: 4 | 8,
  forkBufSize: number,
): number {
  const view = processDataView(memory);
  const currentPos =
    ptrWidth === 8
      ? Number(view.getBigUint64(forkBufAddr, true))
      : view.getUint32(forkBufAddr, true);
  const bufferEnd = forkBufAddr + forkBufSize;
  return currentPos > bufferEnd ? currentPos - bufferEnd : 0;
}

// Control slots below the process main channel's fork buffer, which this
// loader owns (crates/shared process_memory::DLOPEN_*_OFFSET_*, generated).
// Fork's memcpy carries the parent's dlopen archive into the child intact;
// the child walks it to replay each module before wpk_fork rewind. These are
// intentionally not relative to a pthread's rewind buffer: a grouped child
// forked from a pthread runs on that thread's channel, and the kernel copies
// the process's words to it before launch
// (Storage::adopt_fork_loader_control in runtime-core).
const DLOPEN_HEAD_OFFSET_WASM32 = PROCESS_MEMORY_DLOPEN_HEAD_OFFSET_WASM32;
const DLOPEN_HEAD_OFFSET_WASM64 = PROCESS_MEMORY_DLOPEN_HEAD_OFFSET_WASM64;
// Atomic host-private reader/writer arbitration between process-main dlopen
// and pthread fork. A negative value is the exclusive main-worker dlopen
// writer; a positive value counts concurrent pthread forks from their
// pre-unwind archive check through memory-copy/SYS_FORK and parent rewind.
// This preserves Kandelo's existing concurrent-pthread-fork behavior while
// preventing a new archive entry from racing any fork snapshot. A fork child
// clears its copied value before replay because its memory is independent.
const DLOPEN_LOCK_OFFSET_WASM32 = PROCESS_MEMORY_DLOPEN_LOCK_OFFSET_WASM32;
const DLOPEN_LOCK_OFFSET_WASM64 = PROCESS_MEMORY_DLOPEN_LOCK_OFFSET_WASM64;
// Positive identity of the Worker whose ordinary Wasm stack owns every live
// staged loader transaction. Unlike the short archive writer, this lease spans
// guest bootstrap/relocation/constructor calls. Same-owner fork is legal;
// another pthread must wait because its child cannot inherit the owner's stack.
const DLOPEN_OWNER_OFFSET_WASM32 = PROCESS_MEMORY_DLOPEN_OWNER_OFFSET_WASM32;
const DLOPEN_OWNER_OFFSET_WASM64 = PROCESS_MEMORY_DLOPEN_OWNER_OFFSET_WASM64;
// One fixed, naturally aligned u64 fence lets instrumented Wasm detect a
// newer process table snapshot without crossing into JavaScript on the steady
// state path. The archive header remains the authoritative validated value.
const DLOPEN_GENERATION_OFFSET_WASM32 = PROCESS_MEMORY_DLOPEN_GENERATION_OFFSET_WASM32;
const DLOPEN_GENERATION_OFFSET_WASM64 = PROCESS_MEMORY_DLOPEN_GENERATION_OFFSET_WASM64;
const DLOPEN_MAX_CONTROL_OFFSET = Math.max(
  DLOPEN_HEAD_OFFSET_WASM32,
  DLOPEN_HEAD_OFFSET_WASM64,
  DLOPEN_LOCK_OFFSET_WASM32,
  DLOPEN_LOCK_OFFSET_WASM64,
  DLOPEN_OWNER_OFFSET_WASM32,
  DLOPEN_OWNER_OFFSET_WASM64,
  DLOPEN_GENERATION_OFFSET_WASM32,
  DLOPEN_GENERATION_OFFSET_WASM64,
);
if (
  FORK_BUF_SIZE % 16 !== 0 ||
  FORK_SAVE_CONTROL_PREFIX_SIZE + FORK_BUF_SIZE !== WASM_PAGE_SIZE ||
  DLOPEN_MAX_CONTROL_OFFSET > FORK_SAVE_CONTROL_PREFIX_SIZE
) {
  throw new Error("invalid fork-save scratch-page geometry");
}
const DLOPEN_LOCK_IDLE = 0;
const DLOPEN_LOCK_WRITER = -1;
const DLOPEN_LOCK_MAX_READERS = 0x7fff_ffff;
const DLOPEN_OWNER_IDLE = 0;
const RTLD_GLOBAL = 0x100;
const WPK_FORK_EXPORTS = WPK_FORK_REQUIRED_EXPORTS.map(({ name }) => name);

interface ProcessTableReplicationOwner extends ForkActivationTableReplication {
  /** Bring this Worker to the latest complete process generation. */
  reconcileNow(): number;
  /** Check the archive fence while the caller already excludes writers. */
  isCurrentUnderLock(): boolean;
  /** Release any mutation writer depths unwound by a Wasm trap. */
  abortActiveMutations(): void;
}

function createProcessTableReplicationOwner(options: {
  readonly generationAddress: number;
  readonly registry: ForkActivationRegistry;
  readonly dlopen: DlopenSupport;
  readonly newArena: () => ForkModuleStateArena;
  readonly materializeModules: (snapshot: DylinkForkArchiveSnapshot) => void;
  readonly restoreSnapshots: boolean;
  /**
   * The vfork parent holds the archive reader from capture until its parked
   * fork syscall returns, so the borrowed child's already-materialized
   * snapshot cannot change. Generation guards may observe that local
   * generation without mutating the parent's reader/writer lock words.
   */
  readonly borrowedImmutableSnapshot?: boolean;
  readonly label: string;
}): ProcessTableReplicationOwner {
  const generationAddress = new WebAssembly.Global(
    { value: "i64", mutable: false },
    BigInt(options.generationAddress),
  );
  let deferredPublication = false;
  let replicaMaterializing = false;
  let suppressInitialSnapshotRestore = !options.restoreSnapshots;
  const mutationContexts: Array<{ readonly deferPublication: boolean }> = [];

  const releaseArena = (root: number): void => {
    if (root === 0) return;
    const arena = options.newArena();
    arena.attach(root);
    arena.release();
  };
  const replica = new DylinkForkTableReplica(
    options.dlopen.archive,
    (snapshot, previousGeneration) => {
      options.materializeModules(snapshot);
      if (suppressInitialSnapshotRestore) {
        // WHY: a fork child restores the exact capture-time table graph from
        // its normal KFMS arena after all activations exist. The archive
        // generation is still adopted now; only this first redundant restore
        // is suppressed. Later pthread/process mutations must be applied.
        suppressInitialSnapshotRestore = false;
        return;
      }
      let patchFloor = previousGeneration;
      if (
        snapshot.tableStateRoot !== 0 &&
        snapshot.tableCheckpointGeneration > previousGeneration
      ) {
        const arena = options.newArena();
        arena.attach(snapshot.tableStateRoot);
        options.registry.restoreTableState(arena);
        // The archive, not this temporary validated view, owns the mappings.
        patchFloor = snapshot.tableCheckpointGeneration;
      }
      for (const patch of snapshot.tablePatches) {
        if (patch.generation! > patchFloor) {
          options.registry.applyFuncrefTablePatch(patch);
        }
      }
    },
    `${options.label}: table replica`,
  );
  if (options.borrowedImmutableSnapshot) {
    // Capture holds the parent's process-archive reader until the parked
    // syscall returns. Adopt the exact immutable generation the child has
    // already materialized so side-module guards report truthful state
    // without attempting to mutate either archive lock word.
    replica.adoptPublishedGeneration(options.dlopen.archive.generation());
  }

  const reconcileLocked = (): number => {
    replicaMaterializing = true;
    try {
      const suppressingInitialRestore = suppressInitialSnapshotRestore;
      const changed = replica.reconcile();
      if (suppressingInitialRestore && !changed) {
        // A child whose copied process has never published a dylink/table
        // archive still completed its one startup reconciliation. Do not
        // suppress the first real peer mutation published later.
        suppressInitialSnapshotRestore = false;
      }
      return replica.generation();
    } finally {
      replicaMaterializing = false;
      // Module constructors and loader table writes performed while applying
      // a validated archive snapshot are effects of that publication, not a
      // new mutation authored by this Worker.
      deferredPublication = false;
    }
  };

  const publishLocked = (): DylinkForkArchiveSnapshot => {
    const arena = options.newArena();
    arena.begin();
    let root: number;
    try {
      root = options.registry.captureTableState(arena);
    } catch (error) {
      if (arena.hasActiveArena()) arena.release();
      throw error;
    }
    let publication;
    try {
      publication = options.dlopen.archive.publishTableState(root);
    } catch (error) {
      arena.release();
      throw error;
    }
    replica.adoptPublishedGeneration(publication.snapshot.generation);
    if (
      publication.previousTableStateRoot !== 0 &&
      publication.previousTableStateRoot !== root
    ) {
      releaseArena(publication.previousTableStateRoot);
    }
    deferredPublication = false;
    return publication.snapshot;
  };

  options.dlopen.setCommitObserver(
    (linkerPublication, tableMutationCommitted) => {
      if (linkerPublication) {
        replica.adoptPublishedGeneration(linkerPublication.generation);
      }
      const hasPriorGuestOverlay =
        linkerPublication?.tableStateRoot !== undefined &&
        (linkerPublication.tableStateRoot !== 0 ||
          linkerPublication.tablePatches.length !== 0);
      // Loader-owned table entries are already deterministic module recipes in
      // the dylink archive. Until a guest/dlsym overlay exists, publishing the
      // same entries again as a typed KFMS snapshot would turn ordinary dlopen
      // into an O(table closure) operation. Once an overlay exists, a module-set
      // change still needs a fresh exact activation manifest.
      if (
        deferredPublication ||
        (!linkerPublication && tableMutationCommitted) ||
        hasPriorGuestOverlay
      ) {
        publishLocked();
      }
    },
  );
  options.dlopen.setWriterAcquireObserver(() => {
    // Called with exclusive process ownership. Reconcile before any linker or
    // guest mutation reads this Worker's instance-local table so the protected
    // operation cannot overwrite a newer peer publication.
    reconcileLocked();
  });

  const reconcileNow = (): number =>
    options.borrowedImmutableSnapshot
      ? replica.generation()
      : options.dlopen.withArchiveWriter(reconcileLocked);
  const abortActiveMutations = (): void => {
    while (mutationContexts.length > 0) {
      mutationContexts.pop();
      options.dlopen.releaseArchiveWriter();
    }
    deferredPublication = false;
  };
  options.dlopen.setOperationAbortObserver(abortActiveMutations);

  return {
    generationAddress,
    beginMutation: (): bigint => {
      const deferPublication = options.dlopen.writerOwned();
      options.dlopen.acquireArchiveWriter();
      mutationContexts.push({ deferPublication });
      return BigInt(replica.generation());
    },
    reconcile: (): bigint => BigInt(reconcileNow()),
    commit: (activationId, ownerId, firstIndex, length): void => {
      const context = mutationContexts.pop();
      if (!context) {
        throw new Error(
          `${options.label}: table mutation committed without ownership`,
        );
      }
      try {
        // Dlopen/start mutations occur before the module manifest and handle
        // graph are publishable. The enclosing linker transaction snapshots
        // once at its commit. Replica materialization is already represented
        // by the generation being applied and must not echo a publication.
        if (context.deferPublication) {
          if (!replicaMaterializing) deferredPublication = true;
        } else {
          const patch = options.registry.captureFuncrefTablePatch(
            activationId,
            ownerId,
            firstIndex,
            length,
          );
          if (
            patch !== null &&
            options.dlopen.archive.canPublishTablePatch(patch)
          ) {
            const publication = options.dlopen.archive.publishTablePatch(patch);
            replica.adoptPublishedGeneration(publication.snapshot.generation);
          } else {
            // Typed/opaque entries stay on the Wasm codec path. The same full
            // checkpoint transparently compacts a bounded patch journal; no
            // table shape or mutation is rejected at either threshold.
            publishLocked();
          }
        }
      } finally {
        options.dlopen.releaseArchiveWriter();
      }
    },
    abort: (): void => {
      const context = mutationContexts.pop();
      if (!context) {
        throw new Error(
          `${options.label}: table mutation aborted without ownership`,
        );
      }
      options.dlopen.releaseArchiveWriter();
    },
    reconcileNow,
    isCurrentUnderLock: () =>
      replica.generation() === options.dlopen.archive.generation(),
    abortActiveMutations,
  };
}

/** @internal Exact publication-lifecycle seam; not re-exported by the host API. */
export function __testCreateProcessTableReplicationOwner(
  options: unknown,
): unknown {
  return createProcessTableReplicationOwner(
    options as Parameters<typeof createProcessTableReplicationOwner>[0],
  );
}

function hasCompleteForkInstrumentation(
  module: WebAssembly.Module,
  pid: number,
): boolean {
  const moduleExports = wasmModuleExports(module);
  const exportNames = new Set(moduleExports.map((e) => e.name));
  const legacyAsyncifyExports = [...exportNames].filter((name) =>
    name.startsWith("asyncify_"),
  );
  if (legacyAsyncifyExports.length > 0) {
    throw new Error(
      `pid=${pid}: user program exports legacy Asyncify instrumentation ` +
        `(${legacyAsyncifyExports.join(", ")}). This host requires ` +
        "wasm-fork-instrument artifacts exporting wpk_fork_*; rebuild the package for the current ABI.",
    );
  }

  const presentWpkExports = WPK_FORK_EXPORTS.filter((name) =>
    exportNames.has(name),
  );
  if (
    presentWpkExports.length > 0 &&
    presentWpkExports.length !== WPK_FORK_EXPORTS.length
  ) {
    const missing = WPK_FORK_EXPORTS.filter((name) => !exportNames.has(name));
    throw new Error(
      `pid=${pid}: incomplete wasm-fork-instrument exports; missing ${missing.join(", ")}. ` +
        "Rebuild the package for the current ABI.",
    );
  }

  const complete = presentWpkExports.length === WPK_FORK_EXPORTS.length;
  if (complete) {
    const claim = readForkInstrumentCapabilityClaim(module);
    if (
      !claim.present ||
      (claim.flags & WPK_FORK_CAP_ACTIVATION_STATE_SAFE) === 0
    ) {
      throw new Error(
        `pid=${pid}: wasm-fork-instrument artifact lacks the required ` +
          "activation-state-safe capability; rebuild it for ABI 43.",
      );
    }
  }
  return complete;
}

/** Report a legacy marker omission after the inspected artifact instantiated. */
function warnMissingProgramAbiMarker(pid: number, abiMarkerMissing: boolean): void {
  if (!abiMarkerMissing || abiMissingWarned) return;
  abiMissingWarned = true;
  console.warn(
    `[worker] pid=${pid}: user program lacks __abi_version export — ` +
      "legacy binary predates ABI marker rollout. Rebuild against the " +
      "current glue (channel_syscall.c) to pick up the check. " +
      "See docs/abi-versioning.md.",
  );
}

/** Warn once per worker process, not once per program load. */
let abiMissingWarned = false;

/**
 * Main process worker entry point.
 */
export async function centralizedWorkerMain(
  port: MessagePort,
  initData: CentralizedWorkerInitMessage,
  grouped?: GroupedWorkerRuntime,
): Promise<void> {
  let processHostImportRuntime: ForkHostImportWorkerRuntime | null = null;
  let kernelExitStatus: number | null = null;
  // In-thread kernel: kept here so the failure path below can
  // tell a trap inside kernel code from a guest trap.
  let directKernelForFaults: DirectKernel | null = null;
  const importFailures = processImportFailures(
    grouped?.source ?? initData.memory, initData.channelOffset, grouped,
    () => kernelExitStatus !== null,
  );
  try {
    connectLibraries(port, initData.libraries);
    const { memory: physicalMemory, programBytes, channelOffset, pid, startupPermit } = initData;
    if (isProcessWorkerStartupCanceled(startupPermit)) return;
    const memory = grouped?.source ?? physicalMemory;
    const ptrWidth = initData.ptrWidth ?? 4;
    // The kernel host's check covers ordinary launch; a grouped Worker
    // admits extensions that launch refuses, so it checks for itself.
    const artifactPolicy = (!grouped ? initData.programArtifactPolicy : undefined)
      ?? inspectWasmArtifactPolicy(programBytes, {
        expectedAbi: initData.kernelAbiVersion,
        expectedAbiContractDigest: initData.kernelAbiContractDigest,
        supportedProgramExtensions: grouped ? GROUPED_WORKER_EXTENSIONS : undefined,
      });
    if (artifactPolicy.failures.length > 0) {
      throw new Error(
        `pid=${pid}: refusing unsafe program artifact before execution: ` +
          artifactPolicy.failures.join("; "),
      );
    }
    useRetirementChecks(grouped ? undefined : initData.retirementChecks, channelOffset, ptrWidth, physicalMemory);
    const prepared = grouped ? grouped.takePreparedProgram(programBytes) : initData.programModule;
    const module = prepared && !needsOwnRetirementChecks(prepared, programBytes)
      ? prepared
      : addsRetirementChecks()
        ? compileGuestModule(new Uint8Array(privateProgramBytes(programBytes)), `pid=${pid}`)
        : await WebAssembly.compile(privateProgramBytes(programBytes));
    // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
    // cannot reflect a fork artifact's imports; answer from its bytes.
    registerWasmModuleReflection(module, programBytes);
    grouped?.validate(module, programBytes, pid, pid);
    if (grouped && ptrWidth !== 4) throw new Error("Grouped execution requires memory32");
    // --- WASI module detection and handling ---
    if (isWasiModule(module)) {
      if (grouped) throw new Error("Grouped WASI execution is unsupported");
      if (wasiModuleDefinesMemory(module)) {
        throw new Error(
          "WASI module defines its own memory. Only modules that import memory " +
            "(compiled with --import-memory) are supported.",
        );
      }

      // Lazy-import the heavy shim only when we actually have a WASI
      // module to host. Native channel-syscall workers (the common
      // case) skip this import entirely.
      const { WasiShim, WasiExit } = await import("./wasi-shim");

      const wasiShim = new WasiShim(
        physicalMemory,
        channelOffset,
        initData.argv || [],
        initData.env || [],
      );
      const wasiImports = importFailures.wrapModule(
        wasiShim.getImports(),
        (name) => name === "proc_exit",
      );
      // Only proc_exit can raise WasiExit. Failures preparing its syscall
      // still belong to the adapter.
      const procExit = wasiImports.proc_exit;
      wasiImports.proc_exit = (code: number) => {
        try {
          procExit(code);
        } catch (error) {
          if (error instanceof WasiExit) throw error;
          return importFailures.trap(error);
        }
      };

      // Build import object: provide wasi_snapshot_preview1 namespace + env.memory
      const importObject: WebAssembly.Imports = {
        wasi_snapshot_preview1: wasiImports as Record<
          string,
          WebAssembly.ExportValue
        >,
        env: { memory: physicalMemory },
      };

      // Stub any additional env imports the module needs
      const moduleImports = wasmModuleImports(module);
      for (const imp of moduleImports) {
        if (imp.module === "env" && imp.name !== "memory") {
          if (!(importObject.env as Record<string, unknown>)[imp.name]) {
            (importObject.env as Record<string, unknown>)[imp.name] =
              imp.kind === "function"
                ? (..._args: unknown[]) => {
                    return importFailures.trap(new Error(
                      `Unimplemented WASI env import: ${imp.name}`,
                    ));
                  }
                : undefined;
          }
        }
      }

      if (!beginProcessWorkerExecution(startupPermit)) return;
      const instance = await WebAssembly.instantiate(module, importObject);
      // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
      noteProcessMemoryInstance(instance);

      // Initialize preopened directories
      wasiShim.init();

      // Signal ready
      port.postMessage({ type: "ready", pid } satisfies WorkerToHostMessage);

      // Run _start
      let exitCode = 0;
      try {
        const start = instance.exports._start as (() => void) | undefined;
        if (start) start();
      } catch (e) {
        if (e instanceof WasiExit) {
          exitCode = e.code;
        } else {
          throw e;
        }
      }

      port.postMessage({
        type: "exit",
        pid,
        status: exitCode,
      } satisfies WorkerToHostMessage);
      return;
    }

    // --- SDK module path (existing) ---
    const processLongjmpTag = createLongjmpTag(ptrWidth);
    const processCppExceptionTag = createCppExceptionTag(ptrWidth);
    const processForkUnwindTag = createForkUnwindTag();
    const kernelImports = buildKernelImports(
      memory,
      channelOffset,
      ptrWidth,
      initData.argv || [],
      initData.env || [],
      initData.secureExec,
      (status) => {
        kernelExitStatus = status;
      },
      grouped?.wait32,
    );
    // In-thread kernel, which the submit module below calls.
    // Its entry is the kernel instance's own export, so the call stays
    // inside Wasm. A grouped Worker's guest addresses are virtual: its
    // in-thread kernel gets the group's memory and this image's page table.
    const directKernel = attachDirectKernel(initData.direct, grouped?.directMemory ?? memory, ptrWidth);
    if (directKernel) directKernelForFaults = directKernel;
    // The program's `kandelo.syscall-submit.v1`/`.v2` import: the kernel's submit
    // module on this memory, trying the direct kernel first when there is
    // one (host/src/syscall-submit.ts).
    const submitImports = syscallSubmitImports(module, {
      modules: initData.syscallSubmit,
      memory,
      ptrWidth,
      direct: directKernel?.syscall,
      grouped,
    });

    // Check if the module has complete wpk_fork_* instrumentation exports,
    // and reject stale legacy fork artifacts before they can run.
    const hasForkInstrumentation = hasCompleteForkInstrumentation(module, pid);
    const forkCapabilityClaim = readForkInstrumentCapabilityClaim(module);
    const resumesOnDemand = forkResumesOnDemand(module);
    const dylinkOwnerRole = dylinkActivationOwnerRole(
      module,
      forkCapabilityClaim,
      hasForkInstrumentation,
    );
    // Fork state — captured by kernel_fork closure
    let forkResult = 0;
    let completeCapturedFork: () => void = () => {
      throw new Error(`pid=${pid}: fork capture completed before the coordinator exists`);
    };
    let forkMode: ProcessForkMode = initData.isForkChild
      ? (processForkMode(initData.forkMode ?? -1) ?? (() => {
          throw new Error(`pid=${pid}: fork child is missing a valid fork mode`);
        })())
      : PROCESS_FORK_MODE_FORK;
    let forkBufAddr = initData.forkBufAddr ?? 0;
    const forkMemoryOwnership = initData.isForkChild
      ? (initData.forkMemoryOwnership ?? "copied")
      : "copied";
    const borrowedForkChild = forkMemoryOwnership === "borrowed";
    if (grouped && (borrowedForkChild || forkMode === PROCESS_FORK_MODE_VFORK)) {
      throw new Error("Grouped vfork replay is unsupported");
    }
    if (borrowedForkChild && forkMode !== PROCESS_FORK_MODE_VFORK) {
      throw new Error(`pid=${pid}: only a vfork child may borrow process memory`);
    }
    if (
      borrowedForkChild
      && !wasmModuleImports(module).some(
        (entry) =>
          entry.module === "env"
          && entry.name === "__channel_base"
          && entry.kind === "global",
      )
    ) {
      throw new Error(
        `pid=${pid}: borrowed vfork requires imported env.__channel_base`,
      );
    }
    const requiredBorrowedNumber = (
      value: number | undefined,
      name: string,
      allowZero = false,
    ): number => {
      if (
        !Number.isSafeInteger(value)
        || value === undefined
        || (allowZero ? value < 0 : value <= 0)
      ) {
        throw new Error(`pid=${pid}: borrowed vfork has invalid ${name}`);
      }
      return value;
    };
    const dlopenArchiveControlAddr = borrowedForkChild
      ? requiredBorrowedNumber(
          initData.forkOwnerControlAddr,
          "owner control address",
        )
      : channelOffset - FORK_BUF_SIZE;
    const borrowedWorkspace = borrowedForkChild
      ? new BorrowedVforkWorkspace(
          physicalMemory,
          ptrWidth,
          {
            prefixAddress: requiredBorrowedNumber(
              initData.forkPrivatePrefixAddr,
              "private prefix address",
            ),
            prefixBytes: requiredBorrowedNumber(
              initData.forkPrivatePrefixBytes,
              "private prefix bytes",
            ),
            scratchAddress: requiredBorrowedNumber(
              initData.forkScratchAddr,
              "scratch address",
            ),
            scratchBytes: requiredBorrowedNumber(
              initData.forkScratchBytes,
              "scratch bytes",
              true,
            ),
          },
          `pid=${pid}: borrowed vfork workspace`,
        )
      : null;
    if (borrowedForkChild) {
      // A vfork child may not create another pthread owner before exec. Keep
      // the request off its channel entirely; Rust's Process marker remains a
      // second defense for malformed or direct host traffic.
      kernelImports.kernel_clone = () => -STARTUP_EAGAIN;
    }

    if (hasForkInstrumentation) {
      const linkedFrameFormat = readLinkedFrameFormat(module);
      const moduleStateFormat = readForkModuleStateDescriptor(module);
      if (moduleStateFormat.ptrWidth !== linkedFrameFormat.ptrWidth) {
        throw new Error(
          `pid=${pid}: module-state pointer width ${moduleStateFormat.ptrWidth} ` +
            `does not match linked frames ${linkedFrameFormat.ptrWidth}`,
        );
      }
      const mainTemplateId = initData.programTemplateId
        ?? await computeForkModuleTemplateId(privateProgramBytes(programBytes));
      const forkContinuation = new LinkedForkContinuation(
        memory,
        linkedFrameFormat,
        (size) => continuationMmap(memory, channelOffset, size, `pid=${pid}`, grouped?.wait32),
        (addr, size) =>
          continuationMunmap(memory, channelOffset, addr, size, `pid=${pid}`, grouped?.wait32),
        `pid=${pid}`,
      );
      let processInstance: WebAssembly.Instance | null = null;
      // Set when the program runs; the in-place resume imports use it.
      let onDemandResumeCode: ForkResumeCode | undefined;
      // Connects to the kernel's generator only when a resume first needs it.
      const forkResumeClient = forkResumeServiceClient(port, pid, initData.forkResumeStatus);
      // The on-demand programs whose frames a resume may cross: the main
      // program once it runs, and side modules while they are loaded.
      const resumePrograms = new ForkResumePrograms();
      const mainResumeInPlace = (program: () => WebAssembly.Instance | null | undefined) =>
        () => resumeInPlace({
          label: `pid=${pid}: in-place fork resume`,
          code: onDemandResumeCode,
          coordinator: processContinuation,
          programs: resumePrograms,
          program: program(),
          memory,
          ptrWidth,
          completeCapturedFork,
          fork: () => kernelImports.kernel_fork(Number(forkMode)),
        });
      if (resumesOnDemand) {
        forkContinuation.keepRoomForInPlaceResume(
          once(() => forkResumeLargestPayload(module, `pid=${pid}`)),
        );
      }

      // WHY: a vfork child replays from its parked parent's module-state
      // arena and must never free it. Once running, it may fork (an ordinary
      // fork copies memory; see crates/runtime-core process_table.rs), and
      // that capture needs arenas of its own, mapped through its own channel.
      // It may release exactly those.
      const borrowedOwnArenaMappings = new Set<number>();
      const newModuleStateArena = (): ForkModuleStateArena =>
        new ForkModuleStateArena(
          memory,
          ptrWidth,
          (size) => {
            const address = continuationMmap(
              memory,
              channelOffset,
              size,
              `pid=${pid}: module state`,
              grouped?.wait32,
            );
            if (borrowedForkChild) borrowedOwnArenaMappings.add(address);
            return address;
          },
          (addr, size) => {
            if (borrowedForkChild) {
              if (!borrowedOwnArenaMappings.delete(addr)) {
                throw new Error(
                  `pid=${pid}: borrowed child cannot release parent module state`,
                );
              }
            }
            continuationMunmap(
              memory,
              channelOffset,
              addr,
              size,
              `pid=${pid}: module state`,
              grouped?.wait32,
            );
          },
          `pid=${pid}`,
        );

      if (
        initData.forkHostImports === undefined ||
        initData.externrefGenerationId === undefined
      ) {
        throw new Error(
          `pid=${pid}: ABI 43 fork artifact requires its process owner ` +
            "host-import mailbox and externref generation",
        );
      }
      const externrefTokens = new ForkExternrefTokenCache(
        initData.externrefGenerationId,
      );
      processHostImportRuntime = new ForkHostImportWorkerRuntime(
        initData.forkHostImports,
        pid,
        initData.externrefGenerationId,
        externrefTokens,
        (wake) => {
          port.postMessage({
            type: "fork_host_import",
            wake,
          } satisfies WorkerToHostMessage);
        },
        { onMailboxFailure: importFailures.trap },
      );
      const externrefRecipes = new ForkExternrefTokenRecipeProvider(
        externrefTokens,
        (value) =>
          processHostImportRuntime!.localExceptions.normalizeUnclaimedForkValue(
            value,
          ),
      );
      // WHY: the borrowed workspace's one scratch page is sized for replaying
      // the parent's capture. After that replay a vfork child that forks
      // captures its own references, so its scratch comes from its own
      // mappings like any process's.
      let borrowedReplayAttached = false;
      const activationRegistry = new ForkActivationRegistry(
        memory,
        externrefRecipes,
        `pid=${pid}: fork activations`,
        (size) => borrowedWorkspace && !borrowedReplayAttached
          ? borrowedWorkspace.allocateScratch(size)
          : continuationMmap(
              memory,
              channelOffset,
              size,
              `pid=${pid}: reference scratch`,
              grouped?.wait32,
            ),
        (addr, size) => {
          if (borrowedWorkspace?.ownsScratch(addr)) {
            borrowedWorkspace.deallocateScratch(addr, size);
            return;
          }
          continuationMunmap(
            memory,
            channelOffset,
            addr,
            size,
            `pid=${pid}: reference scratch`,
            grouped?.wait32,
          );
        },
      );
      // Every process instance, including a freshly reconstructed child, owns
      // the provenance manifest for any fork it may issue later.
      const importedStateCapture = new ForkImportedGlobalCapture(
        `pid=${pid}: imported activation state`,
      );
      let importedStatePlanner: ForkImportedGlobalPlanner | null = null;
      let earlyChildReferences: ForkEarlyChildReferenceProvider | null = null;
      let decodedChildReferences: DecodedSegmentedForkReferenceTransaction | null =
        null;
      let childDylinkState: DylinkForkState | null = null;
      let childDylinkReplayed = false;
      const referenceReplay = (): ProcessReferenceReplayImports =>
        earlyChildReferences ?? activationRegistry.currentReferences();
      const processContinuation = new ForkProcessContinuationCoordinator(
        memory,
        activationRegistry,
        `pid=${pid}: process continuation`,
      );
      let processDlopenSupport: DlopenSupport | null = null;
      let processForkArchiveReaderHeld = false;
      const tableGenerationOffset =
        ptrWidth === 8
          ? DLOPEN_GENERATION_OFFSET_WASM64
          : DLOPEN_GENERATION_OFFSET_WASM32;
      const tableGenerationAddress =
        dlopenArchiveControlAddr - tableGenerationOffset;
      let processTableReplication: ProcessTableReplicationOwner | null = null;
      const tableReplicationImports: ForkActivationTableReplication = {
        generationAddress: new WebAssembly.Global(
          { value: "i64", mutable: false },
          BigInt(tableGenerationAddress),
        ),
        reconcile: (): bigint => processTableReplication?.reconcile() ?? 0n,
        beginMutation: (): bigint =>
          processTableReplication?.beginMutation() ?? 0n,
        commit: (activationId, ownerId, firstIndex, length): void => {
          processTableReplication?.commit(
            activationId,
            ownerId,
            firstIndex,
            length,
          );
        },
        abort: (): void => {
          processTableReplication?.abort();
        },
      };
      const exceptionBroker = new ForkExceptionBroker(
        activationRegistry,
        `pid=${pid}: exception broker`,
        () => earlyChildReferences ?? activationRegistry.currentReferences(),
        (value) =>
          processHostImportRuntime!.localExceptions.normalizeUnclaimedForkException(
            value,
          ),
      );
      let mainExceptionProvider: ForkExceptionProvider | null = null;
      const registerChildReferenceActivation = (
        activationId: number,
        activationModule: WebAssembly.Module,
        registration: ForkActivationRegistration,
        typedReferenceProvider: ForkGcCodecProvider,
      ): void => {
        const early = earlyChildReferences;
        if (!early) {
          throw new Error(
            `pid=${pid}: child activation ${activationId} registered ` +
              "outside early reference reconstruction",
          );
        }
        if (
          registration.activationId !== activationId ||
          typedReferenceProvider.activationId !== activationId
        ) {
          throw new Error(
            `pid=${pid}: child activation ${activationId} provider coordinate mismatch`,
          );
        }
        // Parse against this exact compiled module before publishing any
        // provider. ForkEarlyChildReferenceProvider compares the resulting
        // descriptor to the pre-instantiation declaration.
        readForkGcCodecDescriptor(activationModule);
        // WHY: these catalogs contain fresh-instance identities. Register the
        // activation only after the full registry has harvested static roots,
        // but before a later module's immutable import getter can request one.
        early.registerActivation({
          activationId,
          functions: {
            decode(ordinal) {
              if (
                !Number.isInteger(ordinal) ||
                ordinal < 0 ||
                ordinal >= registration.functionCatalog.length
              ) {
                throw new RangeError(
                  `pid=${pid}: function recipe ${activationId}:` +
                    `${String(ordinal)} is out of bounds`,
                );
              }
              const value = registration.functionCatalog.get(ordinal);
              if (typeof value !== "function") {
                throw new TypeError(
                  `pid=${pid}: function recipe ${activationId}:${ordinal} ` +
                    "did not resolve to a function",
                );
              }
              return value as CallableFunction;
            },
          },
          staticRoots: {
            decode: (ordinal) =>
              activationRegistry.decodeStaticRoot(activationId, ordinal),
          },
          typed: typedReferenceProvider,
          exceptions: registration.exceptionProvider,
        });
      };

      const readProcessLaunchRoot = (): number => {
        if (borrowedForkChild) return forkBufAddr;
        const view = processDataView(memory);
        return ptrWidth === 8
          ? Number(view.getBigUint64(dlopenArchiveControlAddr, true))
          : view.getUint32(dlopenArchiveControlAddr, true);
      };
      let inheritedLaunchRoot = 0;
      let childArena: ForkModuleStateArena | null = null;
      if (initData.isForkChild) {
        if (
          !borrowedForkChild &&
          (initData.forkChildThreadFnPtr !== undefined
            || initData.forkLaunchRootFromCaller === true) &&
          initData.forkBufAddr !== undefined
        ) {
          // A pthread continuation is rooted in the caller's channel page,
          // not the process-main anchor copied into the child. Publish the
          // kernel-validated launch root under activation zero before any
          // child reconstruction recipe is inspected.
          writeForkContinuationAnchor(
            memory,
            dlopenArchiveControlAddr,
            ptrWidth,
            initData.forkBufAddr,
          );
        }
        inheritedLaunchRoot = readProcessLaunchRoot();
        if (
          initData.forkBufAddr !== undefined &&
          inheritedLaunchRoot !== initData.forkBufAddr
        ) {
          throw new Error(
            `pid=${pid}: inherited process launch root ${inheritedLaunchRoot} ` +
              `does not match launch root ${initData.forkBufAddr}`,
          );
        }
        if (
          !Number.isSafeInteger(inheritedLaunchRoot)
          || inheritedLaunchRoot <= 0
        ) {
          throw new Error(
            `pid=${pid}: fork child has no inherited process launch root`,
          );
        }
        const moduleStateRoot = readForkModuleStateRoot(
          memory,
          inheritedLaunchRoot,
          ptrWidth,
        );
        childArena = newModuleStateArena();
        const arenaRoot = ptrWidth === 8
          ? BigInt(moduleStateRoot)
          : moduleStateRoot;
        if (borrowedForkChild) childArena.attachBorrowed(arenaRoot);
        else childArena.attach(arenaRoot);
      }
      processContinuation.prepareActivation({
        activationId: 0,
        continuation: forkContinuation,
        resumesOnDemand,
        ...(borrowedForkChild
          ? {
              publishProcessLaunchRoot: (address: number) => {
                // WHY: the process anchor word belongs to the parked vfork
                // parent. A vfork child that forks publishes its own root at
                // the same offset below its own channel instead. That word
                // starts its borrowed replay prefix, which is dead once replay
                // has finished, and a capture can only begin after that. The
                // kernel host reads the anchor there (channel - FORK_BUF_SIZE)
                // and hands it to the grandchild.
                if (
                  !borrowedReplayAttached
                  || processContinuation.phaseName() === "child-replay"
                ) {
                  throw new Error(
                    `pid=${pid}: borrowed child published a launch root before its replay finished`,
                  );
                }
                writeForkContinuationAnchor(
                  memory,
                  channelOffset - FORK_BUF_SIZE,
                  ptrWidth,
                  address,
                );
                forkBufAddr = address;
              },
            }
          : {
              publishProcessLaunchRoot: (address: number) => {
                // WHY: this copied control-page word is the fresh child's
                // route to the main activation. No JavaScript closure
                // survives fork. A borrowed vfork child receives no writer
                // because this word still belongs to its suspended parent.
                writeForkContinuationAnchor(
                  memory,
                  dlopenArchiveControlAddr,
                  ptrWidth,
                  address,
                );
                forkBufAddr = address;
              },
            }),
        readProcessLaunchRoot,
      });

      const releaseProcessForkArchiveReader = (): void => {
        if (!processForkArchiveReaderHeld) return;
        processForkArchiveReaderHeld = false;
        processDlopenSupport?.releaseArchiveReader();
      };
      const acquireCurrentProcessForkArchiveReader = (): void => {
        if (!processDlopenSupport || !processTableReplication) {
          throw new Error(`pid=${pid}: fork archive owner is not initialized`);
        }
        // WHY: the parked vfork parent holds the archive reader until its
        // syscall returns, so the snapshot this child replayed cannot change
        // while it captures. Taking a reader here would write the parent's
        // lock words, and would leak a reader into the parent if this child
        // died mid-capture.
        if (borrowedForkChild) return;
        for (;;) {
          processTableReplication.reconcileNow();
          processDlopenSupport.acquireArchiveReader();
          processForkArchiveReaderHeld = true;
          if (processTableReplication.isCurrentUnderLock()) return;
          releaseProcessForkArchiveReader();
        }
      };

      // Seal the captured continuation, issue SYS_FORK or SYS_VFORK, and begin
      // parent (or errno abort) replay. The `_start` loop calls it when the
      // private unwind reaches the stack root; `env.__wpk_fork_boundary` calls
      // it when a fork boundary (sink) stopped the unwind inside the live stack.
      // The parent is parked inside sendForkSyscall either way.
      completeCapturedFork = (): void => {
        processContinuation.sealCapture();
        prepareOnDemandModule(onDemandResumeCode, resumePrograms, processContinuation, `pid=${pid}: fork resume`);
        const borrowedReplay = Number(forkMode) === PROCESS_FORK_MODE_VFORK
          ? processContinuation.borrowedReplayWorkspaceRequirements()
          : undefined;
        const childPid = sendForkSyscall(
          memory,
          channelOffset,
          forkMode,
          borrowedReplay,
          grouped?.wait32,
        );
        forkResult = childPid;
        if (childPid < 0) {
          processContinuation.beginAbortReplay(-childPid);
        } else {
          processContinuation.beginParentReplay();
        }
      };

      kernelImports.kernel_fork = (rawMode: number): number => {
        if (!processInstance) return -38; // ENOSYS
        const mode = processForkMode(rawMode);
        if (mode === null) return -STARTUP_EINVAL;

        const phase = processContinuation.phaseName();
        if (phase === "parent-replay" || phase === "child-replay") {
          if (mode !== forkMode) {
            throw new Error(
              `pid=${pid}: fork replay mode ${mode} does not match captured mode ${forkMode}`,
            );
          }
          try {
            processContinuation.finishReplay();
          } finally {
            releaseProcessForkArchiveReader();
          }
          if (initData.isForkChild) {
            const gate = initData.forkReplayGate;
            if (!grouped && !gate) {
              throw new Error(
                `pid=${pid}: fork child is missing its replay commit gate`,
              );
            }
            // Every outer activation has already restored its frame before
            // descending to this import. Reaching here is therefore the exact
            // point at which the host may commit the fresh child.
            port.postMessage({
              type: "fork_replay_ready",
              pid,
            } satisfies WorkerToHostMessage);
            if (grouped) grouped.waitForForkReplay();
            else waitForForkReplayCommit(gate!, `pid=${pid}`);
          }
          return forkResult;
        }
        if (phase === "abort-replay") {
          if (mode !== forkMode) {
            throw new Error(
              `pid=${pid}: fork abort mode ${mode} does not match captured mode ${forkMode}`,
            );
          }
          const errno = forkContinuation.abortErrno();
          try {
            processContinuation.finishAbortReplay();
          } finally {
            releaseProcessForkArchiveReader();
          }
          return -errno;
        }
        if (phase !== "idle") {
          throw new Error(
            `pid=${pid}: fork import reached while process continuation is ${phase}`,
          );
        }
        // A second borrower of the parked parent's memory is refused; an
        // ordinary fork copies it (the kernel enforces the same split).
        if (borrowedForkChild && mode === PROCESS_FORK_MODE_VFORK) {
          return -STARTUP_EAGAIN;
        }
        forkMode = mode;

        // The arena and every activation prefix are allocated before any user
        // frame commits. If this fails, fork returns errno with no partially
        // published activation graph.
        acquireCurrentProcessForkArchiveReader();
        const arena = newModuleStateArena();
        try {
          arena.begin();
          processContinuation.beginCapture(arena);
          importedStateCapture?.appendTo(arena);
        } catch (error) {
          if (processContinuation.phaseName() !== "idle") {
            try {
              processContinuation.abort();
            } catch {
              // Preserve the capture failure; abort has already made the
              // transaction unreachable before attempting cleanup.
            }
          } else if (arena.hasActiveArena()) {
            arena.release();
          }
          releaseProcessForkArchiveReader();
          forkBufAddr = 0;
          if (error instanceof ContinuationAllocationError) return -error.errno;
          throw error;
        }
        return 0; // ignored during unwind
      };

      const dylinkForkActivationOwner = dylinkOwnerRole
        ? createProcessDylinkActivationOwner({
            processForks: dylinkOwnerRole === "forking",
            suspendsContinuations: suspendsContinuations(module),
            memory,
            groupedWait32: grouped?.wait32,
            ptrWidth,
            channelOffset,
            forkUnwindTag: processForkUnwindTag,
            coordinator: processContinuation,
            importFailures,
            registry: activationRegistry,
            exceptionBroker,
            importedStateCapture,
            tableReplication: tableReplicationImports,
            importedStatePlanner: initData.isForkChild
              ? () => importedStatePlanner
              : undefined,
            referenceReplay,
            registerChildReferenceActivation: initData.isForkChild
              ? registerChildReferenceActivation
              : undefined,
            isForkChild: Boolean(initData.isForkChild),
            invokeProcessFork: () => {
              const fork = processInstance?.exports.fork;
              if (typeof fork !== "function") {
                return importFailures.trap(new Error(
                  `pid=${pid}: dylink fork role is missing the main libc fork export`,
                ));
              }
              return Number((fork as () => number)());
            },
            onDemand: {
              programs: resumePrograms,
              mainInstance: () => processInstance,
              resumeInPlace: mainResumeInPlace,
              forget: (key) => onDemandResumeCode?.forget(key),
            },
            label: `pid=${pid}: dylink activations`,
          })
        : undefined;

      // Build import object and instantiate
      const dlopenSupport = buildDlopenImports(
        memory,
        channelOffset,
        dlopenArchiveControlAddr,
        () =>
          processInstance?.exports.__indirect_function_table as
            WebAssembly.Table | undefined,
        () =>
          processInstance?.exports.__stack_pointer as
            WebAssembly.Global | undefined,
        () => processInstance ?? undefined,
        ptrWidth,
        processLongjmpTag,
        processCppExceptionTag,
        dylinkForkActivationOwner,
        dylinkOwnerRole
          ? undefined
          : `pid=${pid}: main artifact lacks the dylink fork role capability`,
        processForkUnwindTag,
        (table, firstIndex, length) => {
          activationRegistry.markTableMutation(table, firstIndex, length);
        },
        processHostImportRuntime,
        pid,
        forkMemoryOwnership,
        readForkSideModuleContract(module),
        programBytes,
        initData.statLeaseBinding,
        grouped?.wait32,
        installedGroupedSideModule(grouped),
        importFailures,
        false,
        initData.realtimeClock,
        programLoaderVersion(module),
      );
      processDlopenSupport = dlopenSupport;
      processTableReplication = createProcessTableReplicationOwner({
        generationAddress: tableGenerationAddress,
        registry: activationRegistry,
        dlopen: dlopenSupport,
        newArena: newModuleStateArena,
        materializeModules: (snapshot) => {
          // A module another thread loaded gets this thread's own TLS block.
          // A fork child's inherited modules come first, through the
          // explicit replay below, with the copied blocks.
          dlopenSupport.replayDlopens(snapshot, {
            memoryOwnership: forkMemoryOwnership,
            threadLocalStorage:
              initData.isForkChild && !childDylinkReplayed ? "inherit" : "fresh",
          });
        },
        // The inherited fork arena restores a child process's complete
        // global/table/reference graph and preserves aliases with live frames.
        // The process table journal is for separately instantiated pthread
        // Workers and later generations, not a second initial child restore.
        restoreSnapshots: !initData.isForkChild,
        borrowedImmutableSnapshot: borrowedForkChild,
        label: `pid=${pid}`,
      });
      if (initData.isForkChild) {
        if (!childArena) {
          throw new Error(
            `pid=${pid}: fork child lost its validated module-state arena`,
          );
        }
        if (!borrowedForkChild) {
          // A parent can be copied while the archive mutex word names its
          // now-nonexistent Worker. The validated archive bytes are immutable
          // for this child launch, so clear that private lock before creating
          // any loader state. A borrower must leave the parent's lock intact.
          dlopenSupport.resetForkChildLock();
        }
        childDylinkState = dlopenSupport.readForkState();
        const records = childArena.recordViews();
        decodedChildReferences = decodeSegmentedForkReferenceTransaction(
          records,
          FORK_REFERENCE_TRANSACTION_OWNER_ID,
        );
        const modules = new Map<number, WebAssembly.Module>([[0, module]]);
        for (const library of childDylinkState.libraries) {
          if (library.activationId === undefined) continue;
          if (modules.has(library.activationId)) {
            throw new Error(
              `pid=${pid}: archived activation ${library.activationId} ` +
                "is duplicated or aliases the main activation",
            );
          }
          const image = libraryImageOf(library.moduleBytes);
          const activationModule = image?.module ?? new WebAssembly.Module(
            library.moduleBytes as unknown as BufferSource,
          );
          // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES]
          // JavaScriptCore cannot reflect a module with an anyref table.
          if (image) registerDecodedWasmModuleReflection(activationModule, libraryFacts(image));
          else registerWasmModuleReflection(activationModule, library.moduleBytes);
          modules.set(library.activationId, activationModule);
        }
        const declarations = [...modules]
          .sort(([left], [right]) => left - right)
          .map(([activationId, activationModule]) => ({
            activationId,
            gcDescriptor: readForkGcCodecDescriptor(activationModule),
            exceptionDescriptor:
              readForkExceptionCodecDescriptor(activationModule),
          }));
        earlyChildReferences = new ForkEarlyChildReferenceProvider({
          records,
          transaction: decodedChildReferences,
          declarations,
          externrefs: externrefRecipes,
          transit: {
            prepare: (maxRecipeId) =>
              activationRegistry.prepareEarlyGcTransit(maxRecipeId),
            publish: (recipeId, value) =>
              activationRegistry.publishEarlyGcTransit(recipeId, value),
            read: (recipeId) => activationRegistry.readEarlyGcTransit(recipeId),
            abort: () => activationRegistry.abortEarlyGcTransit(),
          },
          memory,
          allocateScratch: (size) => borrowedWorkspace
            ? borrowedWorkspace.allocateScratch(size)
            : continuationMmap(
                memory,
                channelOffset,
                size,
                `pid=${pid}: early reference scratch`,
                grouped?.wait32,
              ),
          deallocateScratch: (addr, size) => {
            if (borrowedWorkspace) {
              borrowedWorkspace.deallocateScratch(addr, size);
              return;
            }
            continuationMunmap(
              memory,
              channelOffset,
              addr,
              size,
              `pid=${pid}: early reference scratch`,
              grouped?.wait32,
            );
          },
          label: `pid=${pid}: early child references`,
        });
        importedStatePlanner = new ForkImportedGlobalPlanner(
          records,
          modules,
          earlyChildReferences,
          `pid=${pid}: child imported activation state`,
        );
        const archivedOrder = [
          0,
          ...childDylinkState.libraries.flatMap(({ activationId }) =>
            activationId === undefined ? [] : [activationId],
          ),
        ];
        const plannedOrder = importedStatePlanner.instantiationOrder();
        if (
          archivedOrder.length !== plannedOrder.length ||
          archivedOrder.some(
            (activationId, index) => activationId !== plannedOrder[index],
          )
        ) {
          throw new Error(
            `pid=${pid}: inherited activation import dependencies require order ` +
              `${plannedOrder.join(",")}, but the replay archive provides ` +
              archivedOrder.join(","),
          );
        }
      }
      const forkEnvImports: Record<string, WebAssembly.ImportValue> = {
        ...processContinuation.continuationImports(0, (errno) => {
          processContinuation.beginCaptureAbort(errno);
        }),
        [WPK_FORK_BOUNDARY_IMPORT]: (): void => {
          const phase = processContinuation.phaseName();
          if (phase !== "capture") {
            throw new Error(
              `pid=${pid}: fork boundary reached while process continuation is ${phase}`,
            );
          }
          completeCapturedFork();
        },
        ...buildForkActivationStateImports(
          0,
          activationRegistry,
          referenceReplay,
          tableReplicationImports,
        ),
        ...buildForkExceptionImports({
          activationId: 0,
          ptrWidth,
          registry: activationRegistry,
          broker: exceptionBroker,
          onFailure: importFailures.trap,
          provider: () => {
            if (!mainExceptionProvider) {
              throw new Error(
                `pid=${pid}: exception codec called before registration`,
              );
            }
            return mainExceptionProvider;
          },
          referenceReplay,
        }),
      };
      const importObject = buildImportObject(
        importFailures,
        module,
        physicalMemory,
        kernelImports,
        channelOffset,
        dlopenSupport.imports,
        ptrWidth,
        processLongjmpTag,
        processCppExceptionTag,
        processForkUnwindTag,
        (timedOutPtr, vmInterruptPtr, seconds) => {
          port.postMessage({
            type: "vm_interrupt_timer",
            pid,
            timedOutPtr,
            vmInterruptPtr,
            seconds,
          } satisfies WorkerToHostMessage);
        },
        forkEnvImports,
        {
          ...dlopenSupport.extensionImports,
          ...processContinuation.forkTablesImports(),
          ...processContinuation.forkResumeImports(
            0,
            (errno) => {
              processContinuation.beginCaptureAbort(errno);
            },
            mainResumeInPlace(() => processInstance),
            importFailures.wrap((activation, sites, count) => resolveContinuationSites({
              label: `pid=${pid}: continuation resume`,
              code: onDemandResumeCode,
              programs: resumePrograms,
              memory,
              ptrWidth,
              activation,
              sites,
              count,
            })),
          ),
          ...submitImports,
        },
      );
      const routedImportObject = processHostImportRuntime.routeImportObject(
        programBytes,
        importObject,
        artifactPolicy.functionImports,
      );
      const guardedMainImports = grouped ? grouped.imports(routedImportObject, channelOffset, importFailures) : routedImportObject;
      // WHY: reconstruction supplies copied identities; capture wraps that
      // resolved view so this child can safely become the parent of another
      // fresh instance without retaining the previous fork arena.
      if (!beginProcessWorkerExecution(startupPermit)) {
        processHostImportRuntime.clear();
        return;
      }
      let mainImportedStatePreparation: PreparedForkParentActivation | undefined;
      let instance: WebAssembly.Instance;
      try {
        // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
        // A vfork child runs on its parent's memory, which the parent's
        // other threads may grow meanwhile. Each prepared import object
        // serves one instantiation, so a repeat prepares its own.
        instance = await instantiateOnProcessMemoryAsync(physicalMemory, ptrWidth, () => {
          mainImportedStatePreparation?.abort();
          mainImportedStatePreparation = undefined;
          const reconstructedMainImports = importedStatePlanner
            ? importedStatePlanner.importsForActivation(
                0,
                guardedMainImports as unknown as ForkWasmImports,
              )
            : guardedMainImports;
          mainImportedStatePreparation = importedStateCapture.prepareActivation(
            0,
            module,
            reconstructedMainImports,
          );
          return WebAssembly.instantiate(
            module,
            mainImportedStatePreparation.imports as unknown as WebAssembly.Imports,
          );
        });
        noteProcessMemoryInstance(instance);
      } catch (error) {
        mainImportedStatePreparation?.abort();
        if (earlyChildReferences) {
          try {
            earlyChildReferences.abort();
          } catch {
            // Preserve the instantiation failure. No replay can proceed, and
            // the outer process teardown still clears registered providers.
          }
          earlyChildReferences = null;
        }
        importedStatePlanner?.clear();
        throw error;
      }
      processInstance = instance;
      grouped?.bind(instance, initData.isForkChild ? 0 : 1);
      mainImportedStatePreparation?.complete(instance);
      mainExceptionProvider = forkExceptionProviderFromInstance(0, instance, importFailures.trap);
      const mainTypedReferenceProvider = forkGcCodecProviderFromInstance(
        0,
        module,
        instance,
      );
      const mainRegistration = forkActivationRegistrationFromInstance({
        activationId: 0,
        module,
        instance,
        templateId: mainTemplateId,
        exceptionProvider: mainExceptionProvider,
        typedReferenceProvider: mainTypedReferenceProvider,
      });
      processContinuation.registerActivation(
        mainRegistration,
        resumesOnDemand ? undefined : forkResumeSourceFromInstance(module, instance),
      );
      importedStatePlanner?.registerInstance(0, instance);
      if (initData.isForkChild) {
        registerChildReferenceActivation(
          0,
          module,
          mainRegistration,
          mainTypedReferenceProvider,
        );
      }
      importedStateCapture?.bindTableDirtyTrackers(
        new Map(
          activationRegistry
            .activations()
            .map((activation) => [
              activation.activationId,
              activation.tableDirty,
            ]),
        ),
      );
      if (!initData.isForkChild) {
        try {
          // Registration harvests static roots before bootstrap consumes the
          // converted active segments, and installs the dirty-table owner
          // before the original start can mutate a table.
          activationRegistry.bootstrapActivation(0);
        } catch (error) {
          processTableReplication.abortActiveMutations();
          processContinuation.unregisterActivation(0);
          mainExceptionProvider = null;
          throw error;
        }
      }
      warnMissingProgramAbiMarker(pid, artifactPolicy.abiMarkerMissing);

      if (!initData.isForkChild) {
        setupChannelBase(
          instance,
          module,
          memory,
          channelOffset,
          programBytes,
          ptrWidth,
        );
      } else {
        // Every side activation must exist before the process transaction is
        // attached: module/reference recipes name activation coordinates, not
        // whichever instance happens to load first in the child.
        try {
          if (!childDylinkState) {
            throw new Error("inherited dynamic-linker state was not prepared");
          }
          // Side modules bind executable symbols through the executable's
          // table slots (sdk/lld --kandelo-table-bound-dynsym). The fork
          // restore applies that baseline only after they are mapped, so
          // apply it now; the restore's own call is then a no-op.
          const tableBaseline = instance.exports[WPK_FORK_EXPORT_MODULE_TABLE_BASELINE];
          if (typeof tableBaseline === "function") (tableBaseline as () => void)();
          dlopenSupport.replayDlopens(childDylinkState, {
            memoryOwnership: forkMemoryOwnership,
            threadLocalStorage: "inherit",
            resumeLoaderTransactions: !borrowedForkChild,
          });
          childDylinkReplayed = true;
          // Ordinary children reconcile a copied archive under their private
          // lock. Borrowed children already replayed the validated snapshot;
          // taking either archive lock would mutate the suspended parent.
          if (!borrowedForkChild) processTableReplication.reconcileNow();
        } catch (error) {
          throw new Error(
            `fork-replay-dlopen failed: ${
              error instanceof Error ? error.message : String(error)
            }`,
          );
        }
        if (!childArena) {
          throw new Error(
            `pid=${pid}: fork child lost its validated module-state arena`,
          );
        }
        if (!importedStatePlanner || !earlyChildReferences) {
          throw new Error(
            `pid=${pid}: fork child lost its pre-instantiation reference plan`,
          );
        }
        importedStatePlanner.bindTableDirtyTrackers(
          new Map(
            activationRegistry
              .activations()
              .map((activation) => [
                activation.activationId,
                activation.tableDirty,
              ]),
          ),
        );
        const early = earlyChildReferences;
        const adoptEarlyReferences = (): void => {
          early.adoptInto(activationRegistry.currentReferences());
          earlyChildReferences = null;
        };
        if (borrowedWorkspace) {
          processContinuation.attachBorrowedChild(
            childArena,
            borrowedWorkspace.reservePrefix,
            adoptEarlyReferences,
            decodedChildReferences ?? undefined,
          );
          activationRegistry.currentReferences().releaseIdleScratch();
          borrowedWorkspace.assertAttachComplete();
          borrowedReplayAttached = true;
        } else {
          processContinuation.attachChild(
            childArena,
            adoptEarlyReferences,
            decodedChildReferences ?? undefined,
          );
        }
        decodedChildReferences = null;
        importedStatePlanner.clear();
        importedStatePlanner = null;
        forkResult = 0;
        // The arena restored each instance's __tls_base as the forking
        // thread had it; a vfork child borrows the parent's blocks and
        // owns none.
        if (!borrowedForkChild) dlopenSupport.adoptForkingThreadTls();

        // Child attach restores __tls_base/__stack_pointer for every
        // activation before any continuation frame can execute.
        setupChannelBase(
          instance,
          module,
          memory,
          channelOffset,
          programBytes,
          ptrWidth,
        );
      }

      // Signal ready
      port.postMessage({ type: "ready", pid } satisfies WorkerToHostMessage);

      // Run with wpk_fork_* instrumentation
      let exitCode = 0;
      try {
        const start = instance.exports._start as () => void;
        const resumeStart = instance.exports.wpk_fork_resume_start as
          (() => void) | undefined;
        if (typeof resumeStart !== "function") {
          throw new Error(
            `pid=${pid}: fork-capable program is missing wpk_fork_resume_start`,
          );
        }

        // Choose entry: normal _start, or — for a fork-from-non-main-thread
        // child — call the parent thread's thread function directly. _start
        // is not in the thread's fork-path call chain, so rewinding through
        // it would never reach the saved fork() call site. The thread
        // function's instrumented body sees state==REWINDING on entry and
        // replays the saved frames back to fork().
        let lexicalEntry: () => void;
        let replayEntry: () => void;
        const forkBoundaries = readForkBoundaries(module, pid);
        const replayRoot = initData.isForkChild
          ? processContinuation.peekReplayRoot()
          : null;
        const sinkSignature = replayRoot && replayRoot.activationId === 0
          ? forkBoundaries.get(replayRoot.functionOrdinal)
          : undefined;
        if (sinkSignature !== undefined && !resumesOnDemand) {
          // The continuation is rooted at a fork boundary: the frames above
          // the sink (including _start or the pthread entry) were never
          // captured, and the sink cannot return. It stays the root for any
          // later fork in this child before exec.
          const resumeSink = instance.exports[WPK_FORK_RESUME_SINK_EXPORT] as
            ((signature: number) => void) | undefined;
          if (typeof resumeSink !== "function") {
            throw new Error(
              `pid=${pid}: fork child rooted at a boundary is missing ${WPK_FORK_RESUME_SINK_EXPORT}`,
            );
          }
          lexicalEntry = () => {
            throw new Error(`pid=${pid}: fork child rooted at a boundary entered a lexical path`);
          };
          replayEntry = () => {
            // The entry returns only if the sink itself returned: the frames
            // above it were never captured, so there is nothing to return
            // to. A trap in the child's own code propagates as an exception
            // and ends the process by its signal like any other trap.
            resumeSink(sinkSignature);
            throw new Error(
              `pid=${pid}: fork child returned through its sink frame ` +
                `(function ordinal ${replayRoot!.functionOrdinal}); the frames ` +
                "above it were never captured",
            );
          };
        } else if (initData.isForkChild && initData.forkChildThreadFnPtr != null && !resumesOnDemand) {
          const fnIdx = initData.forkChildThreadFnPtr;
          const childArgPtr = initData.forkChildThreadArgPtr ?? 0;
          const threadArg = ptrWidth === 8 ? BigInt(childArgPtr) : childArgPtr;
          const resumeThread = instance.exports.wpk_fork_resume_thread as
            | ((tableIndex: number, arg: number | bigint) => number | bigint)
            | undefined;
          if (typeof resumeThread !== "function") {
            throw new Error(
              "Fork-from-thread child: missing wpk_fork_resume_thread",
            );
          }
          // A fork child never executes the lexical pthread entry. Keep the
          // two closures structurally complete so the loop can select solely
          // from coordinator phase below.
          lexicalEntry = () => {
            throw new Error(
              "Fork-from-thread child entered lexical thread path",
            );
          };
          replayEntry = () => {
            resumeThread(fnIdx, threadArg);
          };
        } else if (resumesOnDemand) {
          // A child forked from a pthread resumes the same way: its outermost
          // saved frame is the thread's start function instead of the main
          // entry, and its return ends the process as replay's does.
          lexicalEntry = initData.isForkChild && initData.forkChildThreadFnPtr != null
            ? () => {
                throw new Error("Fork-from-thread child entered lexical thread path");
              }
            : start;
          // The parent resumes here after each of its forks, so the
          // compiled modules are kept for this program's life in the
          // Worker. It starts with the modules the kernel worker collected
          // for this program, and reports each it compiles so later
          // launches, its fork children first, can skip generating. On a
          // miss it asks the kernel's generator, which reads the retained
          // program bytes: the kernel's shared image, not a copy.
          resumePrograms.add(0, {
            key: forkResumeProgramKey(mainTemplateId),
            module,
            bytes: new Uint8Array(programBytes),
            instance,
          }, `pid=${pid}`);
          const code = new ForkResumeCode(
            forkResumeClient,
            initData.forkResumeModules,
            reportResumeModule(port, pid),
          );
          onDemandResumeCode = code;
          replayEntry = () => {
            resumeOnDemandInWorker({
              label: `pid=${pid}: fork resume`,
              code,
              continuation: processContinuation,
              programs: resumePrograms,
              memory,
              ptrWidth,
              fork: () => kernelImports.kernel_fork(Number(forkMode)),
            });
            if (sinkSignature !== undefined) {
              // A child rooted at a sink resumes from the sink's frame, whose
              // callers were never captured: like replay's sink entry, it
              // has nothing to return to.
              throw new Error(
                `pid=${pid}: fork child returned through its sink frame ` +
                  `(function ordinal ${replayRoot!.functionOrdinal}); the frames ` +
                  "above it were never captured",
              );
            }
          };
        } else {
          lexicalEntry = start;
          replayEntry = resumeStart;
        }

        for (;;) {
          let transportedForkUnwind = false;
          try {
            const phaseBeforeEntry = processContinuation.phaseName();
            const entry =
              phaseBeforeEntry === "idle" ? lexicalEntry : replayEntry;
            entry();
          } catch (e) {
            if (isForkUnwindException(e, processForkUnwindTag)) {
              transportedForkUnwind = true;
            } else {
              throw e;
            }
          }

          const phase = processContinuation.phaseName();
          if (transportedForkUnwind && phase !== "capture") {
            throw new Error(
              `pid=${pid}: private fork-unwind exception escaped while ` +
                `process continuation is ${phase}`,
            );
          }
          if (phase === "capture") {
            completeCapturedFork();
            continue;
          }
          if (phase !== "idle") {
            throw new Error(
              `pid=${pid}: process entry returned while continuation is ${phase}`,
            );
          }

          // Normal return — program finished
          if (kernelExitStatus === null) {
            kernelImports.kernel_exit(0);
            exitCode = kernelExitStatus ?? 0;
          }
          break;
        }
      } catch (e) {
        // The old address space is already gone from the kernel. Do not run
        // guest cleanup/deallocators that could publish another syscall.
        if (isExitedWorkerRetirement(memory, channelOffset)
          || isExecRetirementTrap(e, memory, channelOffset)
          || isTornDownChannelTrap(e, memory, channelOffset)
          || (kernelExitStatus !== null && isWasmUnreachableTrap(e))) throw e;
        processTableReplication.abortActiveMutations();
        releaseProcessForkArchiveReader();
        if (processContinuation.phaseName() !== "idle") {
          try {
            processContinuation.abort();
          } catch {
            // Preserve the execution failure after aborting its transaction.
          }
        }
        throw e;
      }

      processContinuation.clear();
      releaseProcessForkArchiveReader();
      importedStateCapture?.clear();
      externrefTokens.clear();
      processHostImportRuntime.clear();
      port.postMessage({
        type: "exit",
        pid,
        status: exitCode,
      } satisfies WorkerToHostMessage);
    } else {
      // No fork instrumentation: fork cannot be represented safely because
      // the child cannot resume at the fork call site. Fail loudly if the
      // program reaches kernel_fork instead of silently degrading.
      kernelImports.kernel_fork = (_mode: number): number => {
        throw new Error(
          `pid=${pid}: kernel_fork reached without complete wasm-fork-instrument ` +
            "exports. Rebuild the program with scripts/run-wasm-fork-instrument.sh.",
        );
      };

      let processInstance: WebAssembly.Instance | null = null;
      const dlopenSupport = buildDlopenImports(
        memory,
        channelOffset,
        dlopenArchiveControlAddr,
        () =>
          processInstance?.exports.__indirect_function_table as
            WebAssembly.Table | undefined,
        () =>
          processInstance?.exports.__stack_pointer as
            WebAssembly.Global | undefined,
        () => processInstance ?? undefined,
        ptrWidth,
        processLongjmpTag,
        processCppExceptionTag,
        undefined,
        `pid=${pid}: main artifact has no fork activation coordinator`,
        processForkUnwindTag,
        undefined,
        undefined,
        pid,
        undefined,
        readForkSideModuleContract(module),
        programBytes,
        initData.statLeaseBinding,
        grouped?.wait32,
        installedGroupedSideModule(grouped),
        importFailures,
        dylinkRefusesMapping(module, false),
        initData.realtimeClock,
        programLoaderVersion(module),
      );
      const continuationResume = await continuationResumeAlone({
        label: `pid=${pid}: continuation resume`,
        module,
        programBytes,
        templateId: initData.programTemplateId,
        memory,
        ptrWidth,
        code: new ForkResumeCode(
          forkResumeServiceClient(port, pid, initData.forkResumeStatus),
          initData.forkResumeModules,
          reportResumeModule(port, pid),
        ),
      });
      const importObject = buildImportObject(
        importFailures,
        module,
        physicalMemory,
        kernelImports,
        channelOffset,
        dlopenSupport.imports,
        ptrWidth,
        processLongjmpTag,
        processCppExceptionTag,
        processForkUnwindTag,
        (timedOutPtr, vmInterruptPtr, seconds) => {
          port.postMessage({
            type: "vm_interrupt_timer",
            pid,
            timedOutPtr,
            vmInterruptPtr,
            seconds,
          } satisfies WorkerToHostMessage);
        },
        undefined,
        { ...dlopenSupport.extensionImports, ...continuationResume?.imports, ...submitImports },
      );
      if (!beginProcessWorkerExecution(startupPermit)) return;
      const instance = await WebAssembly.instantiate(module, grouped ? grouped.imports(importObject, channelOffset, importFailures) : importObject);
      noteProcessMemoryInstance(instance);
      processInstance = instance;
      continuationResume?.bind(instance);
      grouped?.bind(instance, initData.isForkChild ? 0 : 1);
      warnMissingProgramAbiMarker(pid, artifactPolicy.abiMarkerMissing);

      setupChannelBase(
        instance,
        module,
        memory,
        channelOffset,
        programBytes,
        ptrWidth,
      );

      port.postMessage({ type: "ready", pid } satisfies WorkerToHostMessage);

      let exitCode = 0;
      try {
        const start = instance.exports._start as (() => void) | undefined;
        if (start) start();
        if (kernelExitStatus !== null) {
          exitCode = kernelExitStatus;
        }
      } catch (e) {
        if (!importFailures.diagnostic && isWasmUnreachableTrap(e)) {
          if (kernelExitStatus !== null) {
            exitCode = kernelExitStatus;
          } else {
            throw e;
          }
        } else {
          throw e;
        }
      }
      if (kernelExitStatus === null) {
        kernelImports.kernel_exit(exitCode);
        exitCode = kernelExitStatus ?? exitCode;
      }

      port.postMessage({
        type: "exit",
        pid,
        status: exitCode,
      } satisfies WorkerToHostMessage);
    }
  } catch (err) {
    // First, before any cleanup: a thread that trapped while holding the
    // kernel lock died inside kernel code. Poisoning the lock makes every
    // other entry, the kernel Worker's included, fail truthfully instead of
    // waiting forever; the kernel Worker then fails the generation.
    const kernelFault = directKernelForFaults?.poisonIfHeld() === true;
    try {
      if (kernelFault) {
        port.postMessage({
          type: "error",
          pid: initData.pid,
          message: `Kernel fault: a direct syscall trapped inside kernel code; the kernel lock is poisoned: ${
            err instanceof Error ? `${err.message}\n${err.stack}` : String(err)
          }`,
        } satisfies WorkerToHostMessage);
        return;
      }
      processHostImportRuntime?.clear();
      const failure = importFailures.diagnostic;
      if (failure) {
        err = failure.error;
      } else {
        if (grouped?.stopRequested) return;
        if (isExitedWorkerRetirement(grouped?.source ?? initData.memory, initData.channelOffset)) {
          // A deferred-signal JS import may throw EINTR before re-entering Wasm.
          // Rust has already recorded exit: publish only the wrapper's fence.
          clearWorkerRetirementMarker(grouped?.source ?? initData.memory, initData.channelOffset);
          return;
        }
        const exited = kernelExitStatus !== null;
        if (isTornDownChannelTrap(err, grouped?.source ?? initData.memory, initData.channelOffset, exited)) return;
        if (isExecRetirementTrap(err, grouped?.source ?? initData.memory, initData.channelOffset, exited)) {
          clearWorkerRetirementMarker(grouped?.source ?? initData.memory, initData.channelOffset);
          port.postMessage({
            type: "exec_retired",
            pid: initData.pid,
          } satisfies WorkerToHostMessage);
          return;
        }
        if (kernelExitStatus !== null && isWasmUnreachableTrap(err)) {
          // Rust already committed exit. Guest cleanup can no longer use its
          // channel; the disposable realm releases its remaining local state.
          port.postMessage({
            type: "exit",
            pid: initData.pid,
            status: kernelExitStatus,
          } satisfies WorkerToHostMessage);
          return;
        }
      }
      let errMsg: string;
      if (err instanceof Error) {
        errMsg = `${err.message}\n${err.stack}`;
      } else if (
        (WebAssembly as any).Exception &&
        err instanceof (WebAssembly as any).Exception
      ) {
        // WebAssembly.Exception isn't an Error subclass in V8, so String(err)
        // produces the useless "[object WebAssembly.Exception]". Surface
        // anything we can read off it for build-time debugging.
        const wex = err as { message?: string; stack?: string };
        errMsg = `WebAssembly.Exception: ${wex.message ?? "<no message>"}\n${wex.stack ?? "<no stack>"}`;
      } else {
        errMsg = String(err);
      }
      port.postMessage({
        type: "error",
        pid: initData.pid,
        message: `Kernel worker failed: ${errMsg}`,
        importFailureTrap: failure ? "unreachable" : undefined,
        wasmIndirectCallTrap: failure ? undefined : observeWasmIndirectCallTrap(err),
      } satisfies WorkerToHostMessage);
    } catch (retirementError) {
      // A sibling may request stop between the first RUN check and a marker
      // read. Revoked grouped storage cannot be read for ordinary markers.
      if (!grouped?.stopRequested) throw retirementError;
    }
  }
}

// [RUNTIME-WORKAROUND: WEBKIT-TEXTDECODER-WRAPPER-CRASH] One decoder for
// every export name: a PHP binary has about 22,000 exports. Constructing a
// TextDecoder per name made each process start create thousands of DOM
// wrappers, and WebKit's page process crashed in cacheWrapper<TextDecoder>
// during those bursts. The cause is suspected, not a confirmed WebKit
// defect: there is no standalone reduction (docs/browser-support.md,
// "WebKit page-process crash while creating TextDecoders").
const EXPORT_NAME_DECODER = new TextDecoder();

/**
 * Set up __channel_base in TLS so __do_syscall knows the channel offset.
 */
/**
 * Detect __channel_base's TLS offset by inspecting the Wasm binary.
 *
 * The __get_channel_base_addr function has a simple body:
 *   i32.const <offset>
 *   global.get <__tls_base>
 *   i32.add
 *   return
 *
 * We find this function by looking at the export wrapper's call target.
 * Returns the i32.const value, or -1 if detection fails.
 */
function detectChannelBaseTlsOffset(programBytes: ProgramBytes): number {
  const src = new Uint8Array(programBytes);
  if (src.length < 8) return -1;

  function readLEB128(buf: Uint8Array, off: number): [number, number] {
    let result = 0,
      shift = 0,
      pos = off;
    for (;;) {
      const byte = buf[pos++];
      result |= (byte & 0x7f) << shift;
      if ((byte & 0x80) === 0) break;
      shift += 7;
    }
    return [result, pos - off];
  }

  // Parse sections to find Export and Code sections
  interface Section {
    id: number;
    contentOffset: number;
    contentSize: number;
  }
  const sections: Section[] = [];
  let numFuncImports = 0;
  let offset = 8;

  while (offset < src.length) {
    const sectionId = src[offset];
    const [sectionSize, sizeBytes] = readLEB128(src, offset + 1);
    sections.push({
      id: sectionId,
      contentOffset: offset + 1 + sizeBytes,
      contentSize: sectionSize,
    });
    offset += 1 + sizeBytes + sectionSize;
  }

  // Count function imports (section 2)
  for (const sec of sections) {
    if (sec.id === 2) {
      let pos = sec.contentOffset;
      const [importCount, countBytes] = readLEB128(src, pos);
      pos += countBytes;
      for (let i = 0; i < importCount; i++) {
        const [modLen, modLenBytes] = readLEB128(src, pos);
        pos += modLenBytes + modLen;
        const [fieldLen, fieldLenBytes] = readLEB128(src, pos);
        pos += fieldLenBytes + fieldLen;
        const kind = src[pos++];
        if (kind === 0) {
          numFuncImports++;
          const [, n] = readLEB128(src, pos);
          pos += n;
        } else if (kind === 1) {
          pos++;
          const f = src[pos++];
          const [, n] = readLEB128(src, pos);
          pos += n;
          if (f & 1) {
            const [, n2] = readLEB128(src, pos);
            pos += n2;
          }
        } else if (kind === 2) {
          const f = src[pos++];
          const [, n] = readLEB128(src, pos);
          pos += n;
          if (f & 1) {
            const [, n2] = readLEB128(src, pos);
            pos += n2;
          }
        } else if (kind === 3) {
          pos += 2;
        }
      }
      break;
    }
  }

  // Find __get_channel_base_addr export
  let channelBaseExportFuncIdx = -1;
  for (const sec of sections) {
    if (sec.id === 7) {
      let pos = sec.contentOffset;
      const [exportCount, countBytes] = readLEB128(src, pos);
      pos += countBytes;
      for (let i = 0; i < exportCount; i++) {
        const [nameLen, nameLenBytes] = readLEB128(src, pos);
        pos += nameLenBytes;
        const name = decodeProgramText(EXPORT_NAME_DECODER, src.subarray(pos, pos + nameLen));
        pos += nameLen;
        const kind = src[pos++];
        const [idx, idxBytes] = readLEB128(src, pos);
        pos += idxBytes;
        if (kind === 0 && name === "__get_channel_base_addr") {
          channelBaseExportFuncIdx = idx;
          break;
        }
      }
      break;
    }
  }

  if (channelBaseExportFuncIdx < 0) return -1;

  // The export may be either:
  // 1. A direct export (no ctors): i32.const <offset>; global.get; i32.add; ...
  // 2. A wrapper: call __wasm_call_ctors; call <actual>; end
  const exportCodeEntry = channelBaseExportFuncIdx - numFuncImports;
  if (exportCodeEntry < 0) return -1;

  for (const sec of sections) {
    if (sec.id !== 10) continue;
    let pos = sec.contentOffset;
    const [, funcCountBytes] = readLEB128(src, pos);
    pos += funcCountBytes;

    // Skip to the exported function's body
    for (let i = 0; i < exportCodeEntry; i++) {
      const [bodySize, bodySizeBytes] = readLEB128(src, pos);
      pos += bodySizeBytes + bodySize;
    }
    const [, bodySizeBytes] = readLEB128(src, pos);
    pos += bodySizeBytes;
    // Skip locals
    const [localCount, lcBytes] = readLEB128(src, pos);
    pos += lcBytes;
    for (let i = 0; i < localCount; i++) {
      const [, n] = readLEB128(src, pos);
      pos += n;
      pos++;
    }

    // i32.const = 0x41, i64.const = 0x42 (wasm64 uses i64 for addresses)
    const I32_CONST = 0x41;
    const I64_CONST = 0x42;

    // Pattern 1: direct export — starts with i32.const/i64.const <offset>
    if (src[pos] === I32_CONST || src[pos] === I64_CONST) {
      pos++;
      const [tlsOffset] = readLEB128(src, pos);
      return tlsOffset;
    }

    // Pattern 3: instrumented/optimized — global.get <tls_base>; i32/i64.const <offset>; i32/i64.add
    if (src[pos] === 0x23) {
      let p3 = pos + 1;
      const [, globalIdxBytes] = readLEB128(src, p3);
      p3 += globalIdxBytes;
      if (src[p3] === I32_CONST || src[p3] === I64_CONST) {
        p3++;
        const [tlsOffset] = readLEB128(src, p3);
        return tlsOffset;
      }
    }

    // Pattern 2: wrapper — call <ctors>; call <actual>; end
    if (src[pos] !== 0x10) return -1;
    pos++;
    const [, ctorIdxBytes] = readLEB128(src, pos);
    pos += ctorIdxBytes;
    if (src[pos] !== 0x10) return -1;
    pos++;
    const [actualFuncIdx] = readLEB128(src, pos);

    const actualCodeEntry = actualFuncIdx - numFuncImports;
    if (actualCodeEntry < 0) return -1;

    let pos2 = sec.contentOffset;
    const [, fcb2] = readLEB128(src, pos2);
    pos2 += fcb2;
    for (let i = 0; i < actualCodeEntry; i++) {
      const [bs, bsb] = readLEB128(src, pos2);
      pos2 += bsb + bs;
    }
    const [, bsb2] = readLEB128(src, pos2);
    pos2 += bsb2;
    const [lc2, lcb2] = readLEB128(src, pos2);
    pos2 += lcb2;
    for (let i = 0; i < lc2; i++) {
      const [, n] = readLEB128(src, pos2);
      pos2 += n;
      pos2++;
    }

    if (src[pos2] !== I32_CONST && src[pos2] !== I64_CONST) return -1;
    pos2++;
    const [tlsOffset] = readLEB128(src, pos2);
    return tlsOffset;
  }

  return -1;
}

function setupChannelBase(
  instance: WebAssembly.Instance,
  module: WebAssembly.Module,
  memory: ProcessMemorySource,
  channelOffset: number,
  programBytes?: ProgramBytes,
  ptrWidth: 4 | 8 = 4,
): void {
  // If the module imports env.__channel_base as a global, the channel offset was
  // already set at instantiation via WebAssembly.Global in buildImportObject.
  const moduleImports = wasmModuleImports(module);
  if (
    moduleImports.some(
      (i) =>
        i.module === "env" &&
        i.name === "__channel_base" &&
        i.kind === "global",
    )
  ) {
    return;
  }

  // Legacy TLS-based approach: write channelOffset into the TLS slot.
  const tlsBase = instance.exports.__tls_base as WebAssembly.Global | undefined;
  const view = processDataView(memory);
  const tlsAddr = tlsBase ? Number(tlsBase.value) : 0;

  if (tlsAddr > 0) {
    let detectedOffset = -1;
    if (programBytes) {
      detectedOffset = detectChannelBaseTlsOffset(programBytes);
    }
    const addr = tlsAddr + (detectedOffset >= 0 ? detectedOffset : 0);
    if (ptrWidth === 8) {
      view.setBigUint64(addr, BigInt(channelOffset), true);
    } else {
      view.setUint32(addr, channelOffset, true);
    }
  }
}

/**
 * Send SYS_FORK through the channel and wait for the result.
 * Returns child pid on success, or -errno on failure.
 */
/**
 * Boundary functions of a fork-instrumented module (`kandelo.wpk_fork.boundaries`):
 * function ordinal -> index of its `wpk_fork_resume_sink` signature case
 * (0xffffffff in an on-demand program, which has no sink entry).
 *
 * A boundary is a sink (docs/plans/2026-10-02-fork-sinks.md): the child can
 * never return through it, so the parent's unwind stops there and the frames
 * above it were never captured. A child whose outermost replay frame belongs
 * to a boundary must start at `wpk_fork_resume_sink`, not at `_start` or a
 * pthread entry.
 */
function readForkBoundaries(module: WebAssembly.Module, pid: number): Map<number, number> {
  const sections = WebAssembly.Module.customSections(module, WPK_FORK_BOUNDARIES_SECTION);
  const boundaries = new Map<number, number>();
  if (sections.length === 0) return boundaries;
  if (sections.length !== 1) {
    throw new Error(`pid=${pid}: expected one ${WPK_FORK_BOUNDARIES_SECTION} section`);
  }
  const view = new DataView(sections[0]!);
  // "KFSB", u16 version 1, u16 reserved 0, u32 count, count x (u32 ordinal, u32 signature)
  if (
    view.byteLength < 12 ||
    view.getUint32(0, false) !== 0x4b46_5342 ||
    view.getUint16(4, true) !== 1 ||
    view.getUint16(6, true) !== 0
  ) {
    throw new Error(`pid=${pid}: malformed ${WPK_FORK_BOUNDARIES_SECTION} header`);
  }
  const count = view.getUint32(8, true);
  if (view.byteLength !== 12 + count * 8) {
    throw new Error(`pid=${pid}: malformed ${WPK_FORK_BOUNDARIES_SECTION} length`);
  }
  for (let i = 0; i < count; i++) {
    boundaries.set(view.getUint32(12 + i * 8, true), view.getUint32(16 + i * 8, true));
  }
  return boundaries;
}

function sendForkSyscall(
  memory: ProcessMemorySource,
  channelOffset: number,
  mode: ProcessForkMode,
  borrowedReplay?: ForkBorrowedReplayWorkspaceRequirements,
  groupedWait32?: GroupedWorkerWait32,
): number {
  const channel = new WorkerChannelIPC(memory, channelOffset, groupedWait32);
  const view = channel.view();
  view.setInt32(
    channelOffset + CH_SYSCALL,
    processForkSyscall(mode),
    true,
  );
  for (let i = 0; i < 6; i++) {
    view.setBigInt64(channelOffset + CH_ARGS + i * CH_ARG_SIZE, 0n, true);
  }
  if (mode === PROCESS_FORK_MODE_VFORK) {
    if (!borrowedReplay) {
      throw new Error("vfork capture is missing borrowed replay workspace");
    }
    view.setBigInt64(
      channelOffset + CH_ARGS,
      BigInt(borrowedReplay.prefixBytes),
      true,
    );
    view.setBigInt64(
      channelOffset + CH_ARGS + CH_ARG_SIZE,
      BigInt(borrowedReplay.scratchBytes),
      true,
    );
  }

  markDeferredSignalDelivery(view, channelOffset);
  channel.publishAndWait();

  const result = Number(view.getBigInt64(channelOffset + CH_RETURN, true));
  const err = view.getUint32(channelOffset + CH_ERRNO, true);
  clearDeferredSignalDelivery(view, channelOffset);
  channel.resetStatus();

  if (err) return -err;
  return result;
}

/** Complete the normal-return pthread exit handshake. The kernel owns the
 * completed channel afterward: no status reset or other post-exit store.
 */
function sendThreadExit(
  memory: ProcessMemorySource,
  channelOffset: number,
  status: number,
  groupedWait32?: GroupedWorkerWait32,
): void {
  const channel = new WorkerChannelIPC(memory, channelOffset, groupedWait32);
  const view = channel.view();
  view.setInt32(channelOffset + CH_SYSCALL, ABI_SYSCALLS.Exit, true);
  view.setBigInt64(channelOffset + CH_ARGS, BigInt(status), true);
  channel.publishAndWait();
}

/**
 * Patch a Wasm binary for use in a thread instance (shared memory).
 *
 * In LLVM's shared-memory Wasm model:
 * - The Start function (section id=8) is `__wasm_init_memory` — it initializes
 *   passive data segments with an atomic guard. Threads must NOT re-run this.
 * - A separate constructor function (`__wasm_call_ctors`) runs C++ global
 *   constructors. LLVM inserts a `call` to this function at the beginning of
 *   every exported function. Threads must NOT re-run constructors either, as
 *   they would clobber shared global state (e.g. resetting LOGGER::file_log_handler
 *   to NULL in MariaDB).
 *
 * This function:
 * 1. Removes the Start section so `__wasm_init_memory` doesn't auto-run.
 * 2. Finds the constructor function by scanning the known LLVM helper exports
 *    for their common call target and replaces that function body with a no-op.
 */
export function patchWasmForThread(bytes: ArrayBuffer): ArrayBuffer {
  const src = new Uint8Array(bytes);
  if (src.length < 8) return bytes;

  function readLEB128(buf: Uint8Array, off: number): [number, number] {
    let result = 0;
    let shift = 0;
    let pos = off;
    for (;;) {
      const byte = buf[pos++];
      result |= (byte & 0x7f) << shift;
      if ((byte & 0x80) === 0) break;
      shift += 7;
    }
    return [result, pos - off];
  }

  function encodeLEB128(value: number): number[] {
    const result: number[] = [];
    do {
      let byte = value & 0x7f;
      value >>>= 7;
      if (value !== 0) byte |= 0x80;
      result.push(byte);
    } while (value !== 0);
    return result;
  }

  // Parse all sections
  interface Section {
    id: number;
    offset: number;
    totalSize: number;
    contentOffset: number;
    contentSize: number;
  }
  const sections: Section[] = [];
  let numFuncImports = 0;
  let hasStartSection = false;
  let offset = 8;

  while (offset < src.length) {
    const sectionId = src[offset];
    const [sectionSize, sizeBytes] = readLEB128(src, offset + 1);
    const contentOffset = offset + 1 + sizeBytes;
    const totalSize = 1 + sizeBytes + sectionSize;
    sections.push({
      id: sectionId,
      offset,
      totalSize,
      contentOffset,
      contentSize: sectionSize,
    });
    if (sectionId === 8) hasStartSection = true;
    offset += totalSize;
  }

  if (!hasStartSection) return bytes;

  // WHY: import descriptors can contain recursive GC types, multi-byte
  // concrete references, table64 limits, and tags. Use the same exact binary
  // parser as ABI admission: WebKit can compile these modules while refusing
  // to expose their import descriptors through engine reflection.
  numFuncImports = readWasmImportDescriptors(bytes)
    .filter((entry) => entry.kind === "function").length;

  // Find the constructor function from executable linker evidence. Custom
  // name sections are optional debug metadata and cannot authorize a body
  // rewrite.
  // Plain lld output puts `call $__wasm_call_ctors` first. After
  // wasm-fork-instrument, wrappers have a rewind prolog before the original
  // body, so scan instructions and choose the call target shared by the known
  // helper exports instead of assuming opcode 0 is the constructor call.
  let ctorFuncIndex = -1;
  let exportedFuncIndices: number[] = [];
  const exportFuncIndicesByName = new Map<string, number>();

  // Collect exported function indices from Export section (id=7)
  for (const sec of sections) {
    if (sec.id === 7) {
      let pos = sec.contentOffset;
      const [exportCount, countBytes] = readLEB128(src, pos);
      pos += countBytes;
      for (let i = 0; i < exportCount; i++) {
        const [nameLen, nameLenBytes] = readLEB128(src, pos);
        pos += nameLenBytes;
        const name = EXPORT_NAME_DECODER.decode(src.subarray(pos, pos + nameLen));
        pos += nameLen;
        const kind = src[pos++];
        const [idx, idxBytes] = readLEB128(src, pos);
        pos += idxBytes;
        if (kind === 0) {
          // function export
          exportedFuncIndices.push(idx);
          exportFuncIndicesByName.set(name, idx);
        }
      }
      break;
    }
  }

  function skipLEB(pos: number): number {
    const [, n] = readLEB128(src, pos);
    return pos + n;
  }

  function skipMemArg(pos: number): number {
    pos = skipLEB(pos); // alignment
    return skipLEB(pos); // offset
  }

  function skipValueType(pos: number): number {
    const kind = src[pos++];
    // `(ref null <heaptype>)` and `(ref <heaptype>)` carry a signed
    // heap-type/type-index LEB. Abstract shorthand references and all numeric
    // value types are single-byte encodings.
    return kind === 0x63 || kind === 0x64 ? skipLEB(pos) : pos;
  }

  function skipBlockType(pos: number): number {
    const kind = src[pos];
    if (kind === 0x40) return pos + 1; // empty
    if (
      (kind >= 0x7b && kind <= 0x7f) ||
      (kind >= 0x65 && kind <= 0x70) ||
      kind === 0x63 ||
      kind === 0x64
    ) {
      return skipValueType(pos);
    }
    return skipLEB(pos); // signed type index
  }

  function getInstructionStartAndEnd(
    codeSection: Section,
    funcIndex: number,
  ): { start: number; end: number } | null {
    const codeEntry = funcIndex - numFuncImports;
    if (codeEntry < 0) return null;

    let pos = codeSection.contentOffset;
    const [funcCount, funcCountBytes] = readLEB128(src, pos);
    pos += funcCountBytes;
    if (codeEntry >= funcCount) return null;

    for (let i = 0; i < codeEntry; i++) {
      const [bodySize, bodySizeBytes] = readLEB128(src, pos);
      pos += bodySizeBytes + bodySize;
    }

    const [bodySize, bodySizeBytes] = readLEB128(src, pos);
    pos += bodySizeBytes;
    const bodyEnd = pos + bodySize;

    const [localCount, localCountBytes] = readLEB128(src, pos);
    pos += localCountBytes;
    for (let i = 0; i < localCount; i++) {
      pos = skipLEB(pos); // count
      pos = skipValueType(pos);
    }

    return { start: pos, end: bodyEnd };
  }

  function scanCallTargets(codeSection: Section, funcIndex: number): number[] {
    const bounds = getInstructionStartAndEnd(codeSection, funcIndex);
    if (!bounds) return [];

    const calls: number[] = [];
    let pos = bounds.start;
    while (pos < bounds.end) {
      const op = src[pos++];
      if (op === 0x10) {
        // call
        const [target, n] = readLEB128(src, pos);
        pos += n;
        calls.push(target);
      } else if (op === 0x11 || op === 0x13) {
        // call_indirect / return_call_indirect
        pos = skipLEB(pos);
        pos = skipLEB(pos);
      } else if (op === 0x12 || op === 0x14 || op === 0x15) {
        pos = skipLEB(pos);
      } else if (op === 0x02 || op === 0x03 || op === 0x04) {
        pos = skipBlockType(pos);
      } else if (
        op === 0x0c ||
        op === 0x0d ||
        (op >= 0x20 && op <= 0x26) ||
        op === 0xd0 ||
        op === 0xd2
      ) {
        pos = skipLEB(pos);
      } else if (op === 0x0e) {
        // br_table
        const [count, n] = readLEB128(src, pos);
        pos += n;
        for (let i = 0; i <= count; i++) pos = skipLEB(pos);
      } else if (op >= 0x28 && op <= 0x3e) {
        pos = skipMemArg(pos);
      } else if (op === 0x3f || op === 0x40) {
        pos++;
      } else if (op === 0x41 || op === 0x42) {
        pos = skipLEB(pos);
      } else if (op === 0x43) {
        pos += 4;
      } else if (op === 0x44) {
        pos += 8;
      } else if (op === 0xfc) {
        const [subop, n] = readLEB128(src, pos);
        pos += n;
        if (subop === 8 || subop === 10 || subop === 12 || subop === 14) {
          pos = skipLEB(skipLEB(pos));
        } else if (subop >= 9 && subop <= 17) {
          pos = skipLEB(pos);
        }
      } else if (op === 0xfe) {
        pos = skipLEB(pos);
        pos = skipMemArg(pos);
      } else if (op === 0xfd) {
        // SIMD is not expected in the helper wrappers. Stop before treating
        // SIMD immediates as opcodes and collecting false call targets.
        break;
      } else {
        // Most numeric, parametric, and control opcodes have no immediates.
      }
    }
    return calls;
  }

  const ctorCandidates = new Map<number, string[]>();
  const addCtorCandidate = (index: number | undefined, source: string): void => {
    if (index === undefined) return;
    const sources = ctorCandidates.get(index) ?? [];
    sources.push(source);
    ctorCandidates.set(index, sources);
  };
  addCtorCandidate(
    exportFuncIndicesByName.get("__wasm_call_ctors"),
    "function export",
  );

  // Find the Code section and identify a call target shared by LLVM helper
  // exports. Instrumented wrappers can have a rewind prolog, so a shared
  // executable target is stronger evidence than a fixed instruction offset.
  for (const sec of sections) {
    if (sec.id === 10 && exportedFuncIndices.length > 0) {
      const helperNames = [
        "__wasm_init_tls",
        "__abi_version",
        "__get_channel_base_addr",
        "_start",
        "__wasm_thread_init",
      ];
      const counts = new Map<number, { count: number; firstOrder: number }>();
      let order = 0;
      for (const name of helperNames) {
        const funcIndex = exportFuncIndicesByName.get(name);
        if (funcIndex === undefined) continue;
        const perFunction = new Set(
          scanCallTargets(sec, funcIndex).filter(
            (target) => target >= numFuncImports,
          ),
        );
        for (const target of perFunction) {
          const entry = counts.get(target);
          if (entry) {
            entry.count++;
          } else {
            counts.set(target, { count: 1, firstOrder: order++ });
          }
        }
      }

      let best: { target: number; count: number; firstOrder: number } | null =
        null;
      for (const [target, value] of counts) {
        if (
          value.count >= 2 &&
          (!best ||
            value.count > best.count ||
            (value.count === best.count && value.firstOrder < best.firstOrder))
        ) {
          best = { target, count: value.count, firstOrder: value.firstOrder };
        }
      }

      if (best) addCtorCandidate(best.target, "shared linker wrappers");

      // A validated ABI marker is itself a linker wrapper in small legacy
      // modules. Its leading direct call is authoritative even when there is
      // no second helper export with which to intersect it.
      const abiMarkerIndex = exportFuncIndicesByName.get("__abi_version");
      if (abiMarkerIndex !== undefined && extractAbiVersion(bytes) !== null) {
        const bounds = getInstructionStartAndEnd(sec, abiMarkerIndex);
        if (bounds && src[bounds.start] === 0x10) {
          const [target] = readLEB128(src, bounds.start + 1);
          addCtorCandidate(target, "__abi_version linker wrapper");
        }
      }
      break;
    }
  }

  if (ctorCandidates.size > 1) {
    const evidence = [...ctorCandidates]
      .map(([index, sources]) => `${index} (${sources.join(", ")})`)
      .join("; ");
    throw new Error(`Conflicting __wasm_call_ctors evidence: ${evidence}`);
  }
  ctorFuncIndex = ctorCandidates.keys().next().value ?? -1;

  const ctorCodeEntry =
    ctorFuncIndex >= 0 ? ctorFuncIndex - numFuncImports : -1;
  if (ctorFuncIndex >= 0) {
    const arity = readWasmFunctionArity(bytes, ctorFuncIndex);
    if (ctorCodeEntry < 0 || arity === null) {
      throw new Error(
        `__wasm_call_ctors function ${ctorFuncIndex} has no defined function body`,
      );
    }
    if (arity.parameters !== 0 || arity.results !== 0) {
      throw new Error(
        `__wasm_call_ctors function ${ctorFuncIndex} must have type () -> (), `
          + `found ${arity.parameters} parameter(s) and ${arity.results} result(s)`,
      );
    }
  }

  // Build output: always skip Start section; optionally neuter constructor function
  const chunks: Uint8Array[] = [];
  chunks.push(src.subarray(0, 8)); // Wasm header

  for (const sec of sections) {
    if (sec.id === 8) {
      continue; // Skip start section
    }

    if (sec.id === 10 && ctorCodeEntry >= 0) {
      // Code section: replace constructor function body with no-op
      let pos = sec.contentOffset;
      const [funcCount, funcCountBytes] = readLEB128(src, pos);
      pos += funcCountBytes;

      // Locate the constructor function body
      let targetBodyStart = pos;
      for (let i = 0; i < ctorCodeEntry; i++) {
        const [bodySize, bodySizeBytes] = readLEB128(src, targetBodyStart);
        targetBodyStart += bodySizeBytes + bodySize;
      }
      const [origBodySize, origBodySizeBytes] = readLEB128(
        src,
        targetBodyStart,
      );
      const origBodyEnd = targetBodyStart + origBodySizeBytes + origBodySize;

      // New body: size=2, content = 0x00 (0 locals) + 0x0B (end)
      const newBody = new Uint8Array([2, 0, 0x0b]);

      // Compute new section content size
      const beforeTarget = targetBodyStart - sec.contentOffset;
      const afterTarget = sec.contentOffset + sec.contentSize - origBodyEnd;
      const newContentSize = beforeTarget + newBody.length + afterTarget;
      const newSectionSizeBytes = encodeLEB128(newContentSize);

      chunks.push(new Uint8Array([10])); // section id
      chunks.push(new Uint8Array(newSectionSizeBytes));
      chunks.push(src.subarray(sec.contentOffset, targetBodyStart)); // func count + bodies before target
      chunks.push(newBody); // patched function body
      chunks.push(
        src.subarray(origBodyEnd, sec.contentOffset + sec.contentSize),
      ); // bodies after target
    } else {
      // Copy section as-is
      chunks.push(src.subarray(sec.offset, sec.offset + sec.totalSize));
    }
  }

  // Concatenate chunks
  const totalLen = chunks.reduce((acc, c) => acc + c.length, 0);
  const out = new Uint8Array(totalLen);
  let pos = 0;
  for (const chunk of chunks) {
    out.set(chunk, pos);
    pos += chunk.length;
  }
  return out.buffer;
}

/**
 * Thread worker entry point.
 *
 * Threads share the parent process's Memory. This function:
 * 1. Instantiates the same Wasm module with shared memory (start section stripped)
 * 2. Allocates TLS for the thread
 * 3. Sets the channel base and stack pointer
 * 4. Calls the thread function via the indirect function table
 * 5. On return: performs CLONE_CHILD_CLEARTID (write 0 + futex wake at ctidPtr)
 *
 * If the thread function calls fork(), this entry point drives the
 * `wpk_fork_*` unwind/SYS_FORK/rewind loop just like the main process worker,
 * but rooted at the pthread function and this thread's channel-local fork
 * buffer.
 */
/**
 * Build the JS argument list for calling a wasm pthread entry function through
 * the indirect function table.
 *
 * Kandelo user programs are post-processed with binaryen's `--fpcast-emu` (see
 * optimize_wasm in scripts/ports/*), which rewrites every indirectly-called
 * function — including pthread entry points, which the host reaches via
 * `table.get(fnPtr)` — to a single uniform trampoline signature with N i64
 * parameters and an i64 result. Calling such a trampoline with the plain C ABI
 * (`fn(argPtr)` where argPtr is a JS number) throws
 * `TypeError: Cannot convert <n> to a BigInt`, because the first parameter is
 * i64. This surfaced as the first fork-instrumented *and* threaded program
 * (pcmanfm) crashing on its first worker thread.
 *
 * A plain (un-emulated) entry has exactly one pointer parameter, so the
 * function wrapper's parameter count distinguishes the two: `length <= 1` is the
 * plain C ABI (i32 pointer on wasm32, i64 on wasm64); `length > 1` is the
 * fpcast-emu trampoline, whose parameters are all i64 — pass the pointer arg
 * first as a BigInt and zero-fill the remaining slots.
 */
function buildThreadEntryArgs(
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  threadFn: (...args: any[]) => unknown,
  argPtr: number,
  ptrWidth: number,
): (number | bigint)[] {
  const argc = threadFn.length;
  if (argc <= 1) {
    const arg = ptrWidth === 8 ? BigInt(argPtr) : argPtr;
    return argc === 0 ? [] : [arg];
  }
  const args: (number | bigint)[] = new Array(argc).fill(0n);
  args[0] = BigInt(argPtr);
  return args;
}

export async function centralizedThreadWorkerMain(
  port: MessagePort,
  initData: CentralizedThreadInitMessage,
  grouped?: GroupedWorkerRuntime,
): Promise<void> {
  connectLibraries(port, initData.libraries);
  const {
    memory: physicalMemory,
    processChannelOffset,
    channelOffset,
    pid,
    tid,
    fnPtr,
    argPtr,
    stackPtr,
    tlsPtr,
    ctidPtr,
  } = initData;
  const { startupPermit } = initData;
  if (isProcessWorkerStartupCanceled(startupPermit)) return;
  const memory = grouped?.source ?? physicalMemory;
  const { offset: tlsOffset, byteLength: tlsByteLength } = initData.tls;
  const ptrWidth = initData.ptrWidth ?? 4;

  // WHY: synchronize the received memory before this isolate binds any view
  // or Wasm instance to a possibly stale fixed-length view of its backing.
  synchronizeReceivedSharedWasmMemory(physicalMemory, ptrWidth);

  let threadInstance: WebAssembly.Instance | undefined;
  let threadProcessContinuation: ForkProcessContinuationCoordinator | null =
    null;
  let threadTableReplication: ProcessTableReplicationOwner | null = null;
  let threadHostImportRuntime: ForkHostImportWorkerRuntime | null = null;
  let threadExternrefTokens: ForkExternrefTokenCache | null = null;
  let processDlopenLock: ProcessAtomicI32 | undefined;
  let processDlopenOwner: ProcessAtomicI32 | undefined;
  let pthreadForkLockHeld = false;
  let kernelThreadExitStatus: number | null = null;
  // In-thread kernel: this thread's own kernel instance, if it
  // runs direct syscalls (see the process Worker's `directKernelForFaults`).
  let threadDirectKernel: DirectKernel | null = null;
  // The thread's loader, once it exists: its side-module TLS blocks are
  // unmapped through this thread's channel before the thread exits.
  // Maintainer-approved host-runtime exception (docs/agent-guidance/
  // host-runtime.md): block ownership lives here, not in the kernel, until
  // the kernel can retire an exited task's mappings in a shared-memory
  // group; then the kernel frees a thread's blocks on any exit and this
  // bookkeeping goes.
  let threadDlopenForExit: DlopenSupport | null = null;
  const releaseThreadTls = (): void => {
    if (
      isExecRetirementMarker(processDataView(memory), channelOffset)
      || isExitedWorkerRetirement(memory, channelOffset)
    ) {
      return; // The kernel already retired the channel; the space goes with it.
    }
    for (const failure of threadDlopenForExit?.releaseThreadLocalStorage() ?? []) {
      console.warn(`pid=${pid} tid=${tid}: side-module TLS release failed: ${String(failure)}`);
    }
  };
  const importFailures = processImportFailures(
    memory, channelOffset, grouped, () => kernelThreadExitStatus !== null,
  );
  const acquirePthreadForkLock = (): boolean => {
    if (!processDlopenLock || !processDlopenOwner) {
      throw new Error(
        `pid=${pid} tid=${tid}: missing process dlopen ownership`,
      );
    }
    if (pthreadForkLockHeld) {
      throw new Error(`pid=${pid} tid=${tid}: pthread fork lock already held`);
    }
    for (;;) {
      const transactionOwner = processDlopenOwner.load();
      if (transactionOwner !== DLOPEN_OWNER_IDLE && transactionOwner !== tid) {
        processDlopenOwner.wait(transactionOwner);
        continue;
      }
      const owner = processDlopenLock.load();
      if (owner < DLOPEN_LOCK_IDLE) {
        // dlopen is finite and publishes the archive generation before
        // releasing this writer token. Waiting preserves ordinary pthread
        // fork/dlopen semantics instead of exposing a scheduler race as
        // ENOTSUP.
        processDlopenLock.wait(owner);
        continue;
      }
      if (owner >= DLOPEN_LOCK_MAX_READERS) {
        throw new Error(
          `pid=${pid} tid=${tid}: process dlopen lock reader overflow`,
        );
      }
      if (
        processDlopenLock.compareExchange(owner, owner + 1) ===
        owner
      ) {
        pthreadForkLockHeld = true;
        return true;
      }
    }
  };
  const releasePthreadForkLock = (): void => {
    if (!pthreadForkLockHeld || !processDlopenLock) return;
    for (;;) {
      const owner = processDlopenLock.load();
      if (owner <= DLOPEN_LOCK_IDLE) {
        pthreadForkLockHeld = false;
        throw new Error(
          `pid=${pid} tid=${tid}: pthread fork lost reader ownership ` +
            `(state=${owner})`,
        );
      }
      if (
        processDlopenLock.compareExchange(owner, owner - 1) ===
        owner
      ) {
        pthreadForkLockHeld = false;
        if (owner === 1) processDlopenLock.notify();
        return;
      }
    }
  };

  try {
    if (grouped) assertDeferredGroupedStart(initData.programBytes);
    useRetirementChecks(grouped ? undefined : initData.retirementChecks, channelOffset, ptrWidth, initData.memory);
    // Strip the start section AND neuter the constructor function body to prevent
    // constructors from re-running. Thread instances share memory with the main
    // thread; re-running constructors would clobber global state.
    // A prepared module was compiled from bytes the kernel patched the same way.
    const prepared = grouped ? grouped.takePreparedProgram(initData.programBytes) : initData.programModule;
    const usesPrepared = prepared !== undefined && !needsOwnRetirementChecks(prepared, initData.programBytes);
    const programBytes = usesPrepared ? null : patchWasmForThread(privateProgramBytes(initData.programBytes));
    const module = usesPrepared
      ? prepared
      : compileGuestModule(new Uint8Array(programBytes!), `pid=${pid} tid=${tid}`);
    // [RUNTIME-WORKAROUND: JSC-MODULE-REFLECTION-GC-TABLES] JavaScriptCore
    // cannot reflect a fork artifact's imports; answer from its bytes.
    registerWasmModuleReflection(
      module,
      programBytes ?? initData.programBytes,
    );

    grouped?.validate(module, programBytes ?? initData.programBytes, pid, tid);
    if (grouped && ptrWidth !== 4) throw new Error("Grouped threads require memory32");
    const hasForkInstrumentation = hasCompleteForkInstrumentation(module, pid);
    const threadResumesOnDemand = hasForkInstrumentation && forkResumesOnDemand(module);
    if (hasForkInstrumentation) {
      if (
        initData.forkHostImports === undefined ||
        initData.externrefGenerationId === undefined
      ) {
        throw new Error(
          `pid=${pid} tid=${tid}: ABI 43 fork artifact requires its process ` +
            "owner host-import mailbox and externref generation",
        );
      }
      threadExternrefTokens = new ForkExternrefTokenCache(
        initData.externrefGenerationId,
      );
      threadHostImportRuntime = new ForkHostImportWorkerRuntime(
        initData.forkHostImports,
        pid,
        initData.externrefGenerationId,
        threadExternrefTokens,
        (wake) => {
          port.postMessage({
            type: "fork_host_import",
            wake,
          } satisfies WorkerToHostMessage);
        },
        { onMailboxFailure: importFailures.trap },
      );
    }
    const threadForkCapabilityClaim = readForkInstrumentCapabilityClaim(module);
    const dylinkOwnerRole = dylinkActivationOwnerRole(
      module,
      threadForkCapabilityClaim,
      hasForkInstrumentation,
    );
    let forkBufAddr = 0;
    const forkAnchorAddr = channelOffset - FORK_BUF_SIZE;
    const threadForkContinuation = hasForkInstrumentation
      ? new LinkedForkContinuation(
          memory,
          readLinkedFrameFormat(module),
          (size) =>
            continuationMmap(
              memory,
              channelOffset,
              size,
              `pid=${pid} tid=${tid}`,
              grouped?.wait32,
            ),
          (addr, size) =>
            continuationMunmap(
              memory,
              channelOffset,
              addr,
              size,
              `pid=${pid} tid=${tid}`,
              grouped?.wait32,
            ),
          `pid=${pid} tid=${tid}`,
        )
      : null;
    if (threadResumesOnDemand) {
      threadForkContinuation!.keepRoomForInPlaceResume(
        once(() => forkResumeLargestPayload(module, `pid=${pid} tid=${tid}`)),
      );
    }
    const threadTemplateId = hasForkInstrumentation
      ? initData.programTemplateId ?? await computeForkModuleTemplateId(privateProgramBytes(initData.programBytes))
      : null;
    const newThreadModuleStateArena = (): ForkModuleStateArena =>
      new ForkModuleStateArena(
        memory,
        ptrWidth,
        (size) =>
          continuationMmap(
            memory,
            channelOffset,
            size,
            `pid=${pid} tid=${tid}: module state`,
            grouped?.wait32,
          ),
        (addr, size) =>
          continuationMunmap(
            memory,
            channelOffset,
            addr,
            size,
            `pid=${pid} tid=${tid}: module state`,
            grouped?.wait32,
          ),
        `pid=${pid} tid=${tid}`,
      );
    const threadActivationRegistry = hasForkInstrumentation
      ? new ForkActivationRegistry(
          memory,
          new ForkExternrefTokenRecipeProvider(
            threadExternrefTokens!,
            (value) =>
              threadHostImportRuntime!.localExceptions.normalizeUnclaimedForkValue(
                value,
              ),
          ),
          `pid=${pid} tid=${tid}: fork activations`,
          (size) =>
            continuationMmap(
              memory,
              channelOffset,
              size,
              `pid=${pid} tid=${tid}: reference scratch`,
              grouped?.wait32,
            ),
          (addr, size) =>
            continuationMunmap(
              memory,
              channelOffset,
              addr,
              size,
              `pid=${pid} tid=${tid}: reference scratch`,
              grouped?.wait32,
            ),
        )
      : null;
    const threadImportedStateCapture = threadActivationRegistry
      ? new ForkImportedGlobalCapture(
          `pid=${pid} tid=${tid}: imported activation state`,
        )
      : null;
    threadProcessContinuation = threadActivationRegistry
      ? new ForkProcessContinuationCoordinator(
          memory,
          threadActivationRegistry,
          `pid=${pid} tid=${tid}: process continuation`,
        )
      : null;
    const threadExceptionBroker = threadActivationRegistry
      ? new ForkExceptionBroker(
          threadActivationRegistry,
          `pid=${pid} tid=${tid}: exception broker`,
          undefined,
          (value) =>
            threadHostImportRuntime!.localExceptions.normalizeUnclaimedForkException(
              value,
            ),
        )
      : null;
    let threadExceptionProvider: ForkExceptionProvider | null = null;
    if (threadProcessContinuation && threadForkContinuation) {
      threadProcessContinuation.prepareActivation({
        activationId: 0,
        continuation: threadForkContinuation,
        resumesOnDemand: threadResumesOnDemand,
        publishProcessLaunchRoot: (address) => {
          writeForkContinuationAnchor(
            memory,
            forkAnchorAddr,
            ptrWidth,
            address,
          );
          forkBufAddr = address;
        },
        readProcessLaunchRoot: () => {
          const view = processDataView(memory);
          return ptrWidth === 8
            ? Number(view.getBigUint64(forkAnchorAddr, true))
            : view.getUint32(forkAnchorAddr, true);
        },
      });
    }
    const processArchiveHeadOffset =
      ptrWidth === 8 ? DLOPEN_HEAD_OFFSET_WASM64 : DLOPEN_HEAD_OFFSET_WASM32;
    const processArchiveHeadAddr =
      processChannelOffset - FORK_BUF_SIZE - processArchiveHeadOffset;
    const processArchiveLockOffset =
      ptrWidth === 8 ? DLOPEN_LOCK_OFFSET_WASM64 : DLOPEN_LOCK_OFFSET_WASM32;
    const processArchiveLockAddr =
      processChannelOffset - FORK_BUF_SIZE - processArchiveLockOffset;
    const processArchiveOwnerOffset =
      ptrWidth === 8 ? DLOPEN_OWNER_OFFSET_WASM64 : DLOPEN_OWNER_OFFSET_WASM32;
    const processArchiveOwnerAddr =
      processChannelOffset - FORK_BUF_SIZE - processArchiveOwnerOffset;
    if (
      !Number.isSafeInteger(processArchiveHeadAddr) ||
      processArchiveHeadAddr <= 0 ||
      processArchiveHeadAddr + ptrWidth > processMemoryByteLength(memory) ||
      !Number.isSafeInteger(processArchiveLockAddr) ||
      processArchiveLockAddr <= 0 ||
      processArchiveLockAddr + 4 > processMemoryByteLength(memory) ||
      !Number.isSafeInteger(processArchiveOwnerAddr) ||
      processArchiveOwnerAddr <= 0 ||
      processArchiveOwnerAddr + 4 > processMemoryByteLength(memory)
    ) {
      throw new Error(
        `pid=${pid} tid=${tid}: invalid process dlopen archive anchor ` +
          `${String(processArchiveHeadAddr)}`,
      );
    }
    processDlopenLock = new ProcessAtomicI32(memory, processArchiveLockAddr, grouped?.wait32);
    processDlopenOwner = new ProcessAtomicI32(memory, processArchiveOwnerAddr, grouped?.wait32);
    const processArchiveControlAddr = processChannelOffset - FORK_BUF_SIZE;
    const processGenerationOffset =
      ptrWidth === 8
        ? DLOPEN_GENERATION_OFFSET_WASM64
        : DLOPEN_GENERATION_OFFSET_WASM32;
    const processGenerationAddress =
      processArchiveControlAddr - processGenerationOffset;
    const threadTableReplicationImports: ForkActivationTableReplication = {
      generationAddress: new WebAssembly.Global(
        { value: "i64", mutable: false },
        BigInt(processGenerationAddress),
      ),
      reconcile: (): bigint => threadTableReplication?.reconcile() ?? 0n,
      beginMutation: (): bigint =>
        threadTableReplication?.beginMutation() ?? 0n,
      commit: (activationId, ownerId, firstIndex, length): void => {
        threadTableReplication?.commit(
          activationId,
          ownerId,
          firstIndex,
          length,
        );
      },
      abort: (): void => {
        threadTableReplication?.abort();
      },
    };
    let forkResult = 0;
    let forkMode: ProcessForkMode = PROCESS_FORK_MODE_FORK;
    // See the process worker's completeCapturedFork: the pthread entry loop
    // and env.__wpk_fork_boundary share it.
    const completeThreadCapturedFork = (): void => {
      if (!threadProcessContinuation) {
        throw new Error(`pid=${pid} tid=${tid}: fork capture without a continuation`);
      }
      threadProcessContinuation.sealCapture();
      prepareOnDemandModule(
        threadResumeCode,
        threadResumePrograms,
        threadProcessContinuation,
        `pid=${pid} tid=${tid}: fork resume`,
      );
      const borrowedReplay = Number(forkMode) === PROCESS_FORK_MODE_VFORK
        ? threadProcessContinuation.borrowedReplayWorkspaceRequirements()
        : undefined;
      const childPid = sendForkSyscall(
        memory,
        channelOffset,
        forkMode,
        borrowedReplay,
        grouped?.wait32,
      );
      forkResult = childPid;
      if (childPid < 0) {
        threadProcessContinuation.beginAbortReplay(-childPid);
      } else {
        threadProcessContinuation.beginParentReplay();
      }
    };

    const kernelImports = buildKernelImports(
      memory,
      channelOffset,
      ptrWidth,
      undefined,
      undefined,
      initData.secureExec,
      (status) => {
        kernelThreadExitStatus = status;
      },
      grouped?.wait32,
    );
    // As in the process Worker: this thread's own kernel instance under its
    // own owner id, which the submit module below calls.
    threadDirectKernel = attachDirectKernel(initData.direct, grouped?.directMemory ?? memory, ptrWidth);
    const threadSubmitImports = syscallSubmitImports(module, {
      modules: initData.syscallSubmit,
      memory,
      ptrWidth,
      direct: threadDirectKernel?.syscall,
      grouped,
    });
    // pthread_exit leaves through kernel_exit, whose SYS_EXIT retires this
    // thread's channel: unmap its side-module TLS blocks first. A normal
    // return does the same before sendThreadExit below.
    const threadKernelExit = kernelImports.kernel_exit;
    kernelImports.kernel_exit = (status: number): void => {
      releaseThreadTls();
      return threadKernelExit(status);
    };
    if (hasForkInstrumentation) {
      kernelImports.kernel_fork = (rawMode: number): number => {
        if (!threadInstance || !threadProcessContinuation) return -38; // ENOSYS
        const mode = processForkMode(rawMode);
        if (mode === null) return -STARTUP_EINVAL;

        const phase = threadProcessContinuation.phaseName();
        if (phase === "parent-replay") {
          if (mode !== forkMode) {
            throw new Error(
              `pid=${pid} tid=${tid}: fork replay mode ${mode} does not ` +
                `match captured mode ${forkMode}`,
            );
          }
          try {
            threadProcessContinuation.finishReplay();
          } finally {
            releasePthreadForkLock();
          }
          return forkResult;
        }
        if (phase === "abort-replay") {
          if (mode !== forkMode) {
            throw new Error(
              `pid=${pid} tid=${tid}: fork abort mode ${mode} does not ` +
                `match captured mode ${forkMode}`,
            );
          }
          const errno = threadForkContinuation!.abortErrno();
          try {
            threadProcessContinuation.finishAbortReplay();
          } finally {
            releasePthreadForkLock();
          }
          return -errno;
        }
        if (phase !== "idle") {
          throw new Error(
            `pid=${pid} tid=${tid}: fork import reached while process ` +
              `continuation is ${phase}`,
          );
        }
        forkMode = mode;

        try {
          // Reconciliation may instantiate a missing side module and execute
          // its start function, so it requires writer ownership. Afterward,
          // acquire the long-lived fork reader and verify no publication won
          // the handoff race before capturing activation state.
          for (;;) {
            threadTableReplication?.reconcileNow();
            acquirePthreadForkLock();
            if (
              !threadTableReplication ||
              threadTableReplication.isCurrentUnderLock()
            ) {
              break;
            }
            releasePthreadForkLock();
          }
        } catch (error) {
          releasePthreadForkLock();
          throw error;
        }

        const arena = newThreadModuleStateArena();
        try {
          arena.begin();
          threadProcessContinuation.beginCapture(arena);
          threadImportedStateCapture?.appendTo(arena);
        } catch (error) {
          if (arena.hasActiveArena()) arena.release();
          releasePthreadForkLock();
          if (error instanceof ContinuationAllocationError) return -error.errno;
          throw error;
        }
        return 0;
      };
    } else {
      kernelImports.kernel_fork = (_mode: number): number => {
        throw new Error(
          `pid=${pid} tid=${tid}: kernel_fork reached without complete ` +
            "wasm-fork-instrument exports. Rebuild the program with " +
            "scripts/run-wasm-fork-instrument.sh.",
        );
      };
    }
    const threadLongjmpTag = createLongjmpTag(ptrWidth);
    const threadCppExceptionTag = createCppExceptionTag(ptrWidth);
    const threadForkUnwindTag = createForkUnwindTag();
    // See the process worker's resumePrograms.
    const threadResumePrograms = new ForkResumePrograms();
    const threadResumeInPlace = (program: () => WebAssembly.Instance | undefined) =>
      () => resumeInPlace({
        label: `pid=${pid} tid=${tid}: in-place fork resume`,
        code: threadResumeCode,
        coordinator: threadProcessContinuation!,
        programs: threadResumePrograms,
        program: program(),
        memory,
        ptrWidth,
        completeCapturedFork: completeThreadCapturedFork,
        fork: () => kernelImports.kernel_fork(Number(forkMode)),
      });
    const replicaActivationOwner =
      dylinkOwnerRole &&
      threadProcessContinuation &&
      threadActivationRegistry &&
      threadExceptionBroker
        ? createProcessDylinkActivationOwner({
            processForks: dylinkOwnerRole === "forking",
            suspendsContinuations: suspendsContinuations(module),
            memory,
            groupedWait32: grouped?.wait32,
            ptrWidth,
            channelOffset,
            forkUnwindTag: threadForkUnwindTag,
            coordinator: threadProcessContinuation,
            importFailures,
            registry: threadActivationRegistry,
            exceptionBroker: threadExceptionBroker,
            importedStateCapture: threadImportedStateCapture ?? undefined,
            tableReplication: threadTableReplicationImports,
            isForkChild: false,
            invokeProcessFork: () => {
              const fork = threadInstance?.exports.fork;
              if (typeof fork !== "function") {
                return importFailures.trap(new Error(
                  `pid=${pid} tid=${tid}: dylink fork role is missing ` +
                    "the main libc fork export",
                ));
              }
              return Number((fork as () => number)());
            },
            onDemand: {
              programs: threadResumePrograms,
              mainInstance: () => threadInstance,
              resumeInPlace: threadResumeInPlace,
              forget: (key) => threadResumeCode?.forget(key),
            },
            label: `pid=${pid} tid=${tid}: dylink table activations`,
          })
        : undefined;
    const threadDlopenSupport = buildDlopenImports(
      memory,
      channelOffset,
      processArchiveControlAddr,
      () =>
        threadInstance?.exports.__indirect_function_table as
          WebAssembly.Table | undefined,
      () =>
        threadInstance?.exports.__stack_pointer as
          WebAssembly.Global | undefined,
      () => threadInstance,
      ptrWidth,
      threadLongjmpTag,
      threadCppExceptionTag,
      replicaActivationOwner,
      dylinkOwnerRole
        ? undefined
        : `pid=${pid} tid=${tid}: main artifact lacks the dylink fork role capability`,
      threadForkUnwindTag,
      (table, firstIndex, length) => {
        threadActivationRegistry?.markTableMutation(table, firstIndex, length);
      },
      threadHostImportRuntime ?? undefined,
      tid,
      undefined,
      readForkSideModuleContract(module),
      () => programBytes ?? patchWasmForThread(privateProgramBytes(initData.programBytes)),
      undefined,
      grouped?.wait32,
      installedGroupedSideModule(grouped),
      importFailures,
      dylinkRefusesMapping(module, hasForkInstrumentation),
      initData.realtimeClock,
      programLoaderVersion(module),
    );
    threadDlopenForExit = threadDlopenSupport;
    if (threadActivationRegistry) {
      threadTableReplication = createProcessTableReplicationOwner({
        generationAddress: processGenerationAddress,
        registry: threadActivationRegistry,
        dlopen: threadDlopenSupport,
        newArena: newThreadModuleStateArena,
        materializeModules: (snapshot) => {
          // Every module is another thread's to this one: its own TLS blocks.
          threadDlopenSupport.replayDlopens(snapshot, { threadLocalStorage: "fresh" });
        },
        restoreSnapshots: true,
        label: `pid=${pid} tid=${tid}`,
      });
    }
    const threadCoordinator = threadProcessContinuation;
    const threadForkEnvImports =
      threadCoordinator && threadActivationRegistry && threadExceptionBroker
        ? {
            ...threadCoordinator.continuationImports(0, (errno) => {
              threadCoordinator.beginCaptureAbort(errno);
            }),
            [WPK_FORK_BOUNDARY_IMPORT]: (): void => {
              const phase = threadCoordinator.phaseName();
              if (phase !== "capture") {
                throw new Error(
                  `pid=${pid} tid=${tid}: fork boundary reached while process ` +
                    `continuation is ${phase}`,
                );
              }
              completeThreadCapturedFork();
            },
            ...buildForkActivationStateImports(
              0,
              threadActivationRegistry,
              undefined,
              threadTableReplicationImports,
            ),
            ...buildForkExceptionImports({
              activationId: 0,
              ptrWidth,
              registry: threadActivationRegistry,
              broker: threadExceptionBroker,
              onFailure: importFailures.trap,
              provider: () => {
                if (!threadExceptionProvider) {
                  throw new Error(
                    `pid=${pid} tid=${tid}: exception codec called before registration`,
                  );
                }
                return threadExceptionProvider;
              },
            }),
          }
        : undefined;
    const threadContinuationResume = hasForkInstrumentation
      ? undefined
      : await continuationResumeAlone({
          label: `pid=${pid} tid=${tid}: continuation resume`,
          module,
          programBytes: initData.programBytes,
          templateId: initData.programTemplateId,
          memory,
          ptrWidth,
          code: new ForkResumeCode(forkResumeServiceClient(port, pid, initData.forkResumeStatus)),
        });
    const importObject = buildImportObject(
      importFailures,
      module,
      physicalMemory,
      kernelImports,
      channelOffset,
      threadDlopenSupport.imports,
      ptrWidth,
      threadLongjmpTag,
      threadCppExceptionTag,
      threadForkUnwindTag,
      (timedOutPtr, vmInterruptPtr, seconds) => {
        port.postMessage({
          type: "vm_interrupt_timer",
          pid,
          timedOutPtr,
          vmInterruptPtr,
          seconds,
        } satisfies WorkerToHostMessage);
      },
      threadForkEnvImports,
      {
        ...threadDlopenSupport.extensionImports,
        ...threadCoordinator?.forkTablesImports(),
        ...threadCoordinator?.forkResumeImports(
          0,
          (errno) => {
            threadCoordinator.beginCaptureAbort(errno);
          },
          threadResumeInPlace(() => threadInstance),
          importFailures.wrap((activation, sites, count) => resolveContinuationSites({
            label: `pid=${pid} tid=${tid}: continuation resume`,
            code: threadResumeCode,
            programs: threadResumePrograms,
            memory,
            ptrWidth,
            activation,
            sites,
            count,
          })),
        ),
        ...threadContinuationResume?.imports,
        ...threadSubmitImports,
      },
    );
    const routedThreadImportObject = threadHostImportRuntime
      ? threadHostImportRuntime.routeImportObject(
          initData.programBytes,
          importObject,
        )
      : importObject;
    const guardedThreadImports = grouped ? grouped.imports(routedThreadImportObject, channelOffset, importFailures) : routedThreadImportObject;
    let threadMainImportedState: PreparedForkParentActivation | undefined;
    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
    // The process's other threads run and may grow its memory while this one
    // starts. The thread module has no start section (patchWasmForThread), so
    // creating it again repeats no program code; each prepared import object
    // serves one instantiation.
    const instance = instantiateOnProcessMemory(physicalMemory, ptrWidth, () => {
      threadMainImportedState?.abort();
      threadMainImportedState = threadImportedStateCapture?.prepareActivation(
        0,
        module,
        guardedThreadImports,
      );
      return new WebAssembly.Instance(module, (threadMainImportedState?.imports ??
        guardedThreadImports) as WebAssembly.Imports);
    });
    noteProcessMemoryInstance(instance);
    threadInstance = instance;
    threadContinuationResume?.bind(instance);
    grouped?.bind(instance, 2);
    threadMainImportedState?.complete(instance);
    if (
      hasForkInstrumentation &&
      threadProcessContinuation &&
      threadActivationRegistry &&
      threadTemplateId
    ) {
      const threadBootstrap = instance.exports
        .wpk_fork_module_thread_bootstrap as (() => void) | undefined;
      if (!threadBootstrap) {
        throw new Error(
          `pid=${pid} tid=${tid}: fork module is missing thread bootstrap`,
        );
      }
      threadExceptionProvider = forkExceptionProviderFromInstance(0, instance, importFailures.trap);
      threadProcessContinuation.registerActivation(
        forkActivationRegistrationFromInstance({
          activationId: 0,
          module,
          instance,
          templateId: threadTemplateId,
          exceptionProvider: threadExceptionProvider,
        }),
        threadResumesOnDemand ? undefined : forkResumeSourceFromInstance(module, instance),
      );
      try {
        // The pthread bootstrap consumes passive element segments, so static
        // root harvesting and table-dirty registration must precede it just as
        // they do for the process-main bootstrap.
        threadBootstrap();
        threadImportedStateCapture?.bindTableDirtyTrackers(
          new Map(
            threadActivationRegistry
              .activations()
              .map((activation) => [
                activation.activationId,
                activation.tableDirty,
              ]),
          ),
        );
      } catch (error) {
        threadTableReplication?.abortActiveMutations();
        threadProcessContinuation.unregisterActivation(0);
        threadExceptionProvider = null;
        throw error;
      }
    }

    const threadTable = instance.exports.__indirect_function_table as
      WebAssembly.Table | undefined;
    const threadStackPointer = instance.exports.__stack_pointer as
      WebAssembly.Global | undefined;
    if (
      (!threadTable || !threadStackPointer) &&
      threadDlopenSupport.archive.generation() !== 0
    ) {
      throw new Error(
        `pid=${pid} tid=${tid}: process has dlopen table recipes but ` +
          "the pthread instance has no shared table/stack binding",
      );
    }
    threadTableReplication?.reconcileNow();

    // The host reserves the executable TLS range before starting this worker.
    const wasmInitTls = instance.exports.__wasm_init_tls as
      ((addr: number | bigint) => void) | undefined;
    if (wasmInitTls && tlsOffset > 0) {
      const size = instance.exports.__tls_size;
      const align = instance.exports.__tls_align;
      if (
        !Number.isSafeInteger(tlsOffset + tlsByteLength)
        || tlsByteLength < 0 || tlsOffset + tlsByteLength > processMemoryByteLength(memory)
        || (size instanceof WebAssembly.Global && Number(size.value) > tlsByteLength)
        || (align instanceof WebAssembly.Global && tlsOffset % Number(align.value) !== 0)
      ) {
        throw new Error("pthread executable TLS reservation does not match its Wasm layout");
      }
      wasmInitTls(ptrWidth === 8 ? BigInt(tlsOffset) : tlsOffset);
    }

    // Set __stack_pointer, rounded down to the 16-byte alignment the wasm
    // C ABI requires of it. musl's pthread_create only aligns the new
    // thread's stack to sizeof(uintptr_t) — 4 here — and then subtracts
    // `struct start_args`, so the value it hands to clone is routinely 4
    // mod 8. Clang lays out a callee's frame from an SP it assumes is
    // 16-aligned, so on such a thread every 64-bit vararg is written and
    // read four bytes apart: printf("%lld", 1000) prints garbage, and
    // GDBus EXTERNAL auth claims uid 0 for every process. Rounding down
    // stays inside the thread's own stack region.
    const stackPointer = instance.exports.__stack_pointer as WebAssembly.Global | undefined;
    if (stackPointer) {
      const alignedStackPtr = stackPtr - (stackPtr % 16);
      stackPointer.value = ptrWidth === 8 ? BigInt(alignedStackPtr) : alignedStackPtr;
    }

    // Initialize musl thread pointer if available
    const wasmThreadInit = instance.exports.__wasm_thread_init as
      ((tp: number | bigint) => void) | undefined;
    if (wasmThreadInit && tlsPtr > 0) {
      wasmThreadInit(ptrWidth === 8 ? BigInt(tlsPtr) : tlsPtr);
    }

    // Set __channel_base without calling the exported helper. lld can prefix
    // exported functions with __wasm_call_ctors, and thread workers must not
    // re-run constructors in shared process memory.
    setupChannelBase(
      instance,
      module,
      memory,
      channelOffset,
      initData.programBytes,
      ptrWidth,
    );

    // Call the thread function via indirect function table
    const table = threadTable;
    if (!table) {
      throw new Error(
        "No __indirect_function_table export — cannot call thread function",
      );
    }

    // On wasm64, table indices may require BigInt (table64 extension)
    const tableIdx = ptrWidth === 8 ? BigInt(fnPtr) : fnPtr;
    const threadFn = table.get(tableIdx as number) as
      ((...args: (number | bigint)[]) => number | bigint) | null;
    if (!threadFn) {
      throw new Error(`Thread function at table index ${fnPtr} is null`);
    }

    const threadArg = ptrWidth === 8 ? BigInt(argPtr) : argPtr;
    const threadArgs = buildThreadEntryArgs(threadFn, argPtr, ptrWidth);
    const resumeThread = hasForkInstrumentation
      ? (instance.exports.wpk_fork_resume_thread as
          | ((tableIndex: number, arg: number | bigint) => number | bigint)
          | undefined)
      : undefined;
    if (hasForkInstrumentation && typeof resumeThread !== "function") {
      throw new Error(
        `pid=${pid} tid=${tid}: fork-capable program is missing ` +
          "wpk_fork_resume_thread",
      );
    }
    // An on-demand program's forking thread resumes through generated code
    // rooted at its start function, as the process's main entry does. The
    // generator reads the program's original bytes: the thread patch above
    // blanks the constructor body, which moves every code offset after it,
    // while function indices, which the generated code links by, are
    // unchanged. Modules stay in this Worker: the kernel worker's cache is
    // keyed by the main program module, which this thread-variant Worker
    // does not run.
    if (threadResumesOnDemand) {
      // The original program's key and bytes: the generator reads the
      // original, since the thread variant moves code offsets (D15).
      threadResumePrograms.add(0, {
        key: forkResumeProgramKey(threadTemplateId!),
        module,
        bytes: new Uint8Array(initData.programBytes),
        instance,
      }, `pid=${pid} tid=${tid}`);
    }
    const threadResumeCode = threadResumesOnDemand
      ? new ForkResumeCode(forkResumeServiceClient(port, pid, initData.forkResumeStatus))
      : undefined;
    const resumeThreadEntry = (): number | bigint => {
      if (threadResumeCode === undefined) return resumeThread!(fnPtr, threadArg);
      return resumeOnDemandInWorker({
        label: `pid=${pid} tid=${tid}: fork resume`,
        code: threadResumeCode,
        continuation: threadProcessContinuation!,
        programs: threadResumePrograms,
        memory,
        ptrWidth,
        fork: () => kernelImports.kernel_fork(Number(forkMode)),
      }) as number | bigint;
    };
    if (!beginProcessWorkerExecution(startupPermit)) {
      threadExternrefTokens?.clear();
      threadHostImportRuntime?.clear();
      return;
    }
    // WHY: clone success must not let the parent immediately exit while a
    // published sibling is still asynchronously initializing its instance.
    // This acknowledges TLS/table/channel setup, not terminal quiescence.
    port.postMessage({ type: "thread_ready", pid, tid } satisfies WorkerToHostMessage);
    let result = 0;
    if (hasForkInstrumentation && threadProcessContinuation) {
      for (;;) {
        let transportedForkUnwind = false;
        try {
          const raw =
            threadProcessContinuation.phaseName() === "idle"
              ? threadFn(...threadArgs)
              : resumeThreadEntry();
          result = Number(raw);
        } catch (e) {
          if (isForkUnwindException(e, threadForkUnwindTag)) {
            transportedForkUnwind = true;
          } else {
            throw e;
          }
        }

        const phase = threadProcessContinuation.phaseName();
        if (transportedForkUnwind && phase !== "capture") {
          throw new Error(
            `pid=${pid} tid=${tid}: private fork-unwind exception escaped ` +
              `while process continuation is ${phase}`,
          );
        }
        if (phase === "capture") {
          completeThreadCapturedFork();
          continue;
        }
        if (phase !== "idle") {
          throw new Error(
            `pid=${pid} tid=${tid}: pthread entry returned while process ` +
              `continuation is ${phase}`,
          );
        }
        break;
      }
    } else {
      const raw = threadFn(...threadArgs);
      result = Number(raw);
    }

    // A well-formed replay releases its reader token from the inherited fork
    // import above. Keep normal-return cleanup defensive so an unexpected
    // execution exit cannot strand the process-wide writer lock.
    releasePthreadForkLock();
    threadProcessContinuation?.clear();
    threadExternrefTokens?.clear();
    threadHostImportRuntime?.clear();

    // A normal return has not passed through libc's noreturn kernel_exit
    // import, so publish SYS_EXIT here. When kernel_exit already ran it sent
    // and completed SYS_EXIT before the compiler's trailing unreachable was
    // caught above. Publishing a second exit on that now-removed channel
    // parks this Worker forever; after slot reuse its stale atomic waiter can
    // steal the next pthread's first notify.
    if (kernelThreadExitStatus === null) {
      releaseThreadTls();
      sendThreadExit(memory, channelOffset, result ?? 0, grouped?.wait32);
    }

    port.postMessage({
      type: "thread_exit",
      pid,
      tid,
    } satisfies WorkerToHostMessage);
  } catch (err) {
    // First, before any cleanup: a thread that trapped while holding the
    // kernel lock died inside kernel code (see the process Worker).
    if (threadDirectKernel?.poisonIfHeld() === true) {
      port.postMessage({
        type: "error",
        pid,
        message: `Kernel fault: a direct syscall on thread ${tid} trapped inside kernel code; the kernel lock is poisoned: ${
          err instanceof Error ? `${err.message}\n${err.stack}` : String(err)
        }`,
      } satisfies WorkerToHostMessage);
      return;
    }
    const failure = importFailures.diagnostic;
    if ((failure ? failure.error : err) instanceof ProcessTeardownInterrupt) {
      threadTableReplication?.abortActiveMutations();
      releasePthreadForkLock();
      threadExternrefTokens?.clear();
      threadHostImportRuntime?.clear();
      return;
    }
    try {
      if (!failure) {
        if (grouped?.stopRequested) {
          threadExternrefTokens?.clear();
          threadHostImportRuntime?.clear();
          return;
        }
        if (isExitedWorkerRetirement(memory, channelOffset)) {
          clearWorkerRetirementMarker(memory, channelOffset);
          return;
        }
        const exited = kernelThreadExitStatus !== null;
        if (isTornDownChannelTrap(err, memory, channelOffset, exited)) {
          threadTableReplication?.abortActiveMutations();
          releasePthreadForkLock();
          threadExternrefTokens?.clear();
          threadHostImportRuntime?.clear();
          return;
        }
        if (isExecRetirementTrap(err, memory, channelOffset, exited)) {
          clearWorkerRetirementMarker(memory, channelOffset);
          port.postMessage({
            type: "exec_retired",
            pid,
            tid,
          } satisfies WorkerToHostMessage);
          return;
        }
        if (kernelThreadExitStatus !== null && isWasmUnreachableTrap(err)) {
          // The process can outlive this pthread. Release host-side replication
          // locks, but do not run guest deallocators on its closed syscall channel.
          threadTableReplication?.abortActiveMutations();
          releasePthreadForkLock();
          threadExternrefTokens?.clear();
          threadHostImportRuntime?.clear();
          port.postMessage({
            type: "thread_exit",
            pid,
            tid,
          } satisfies WorkerToHostMessage);
          return;
        }
      }
      threadTableReplication?.abortActiveMutations();
      releasePthreadForkLock();
      try {
        threadProcessContinuation?.clear();
      } catch {
        // Preserve the original worker failure after making transaction roots
        // unreachable as far as the coordinator can.
      }
      threadExternrefTokens?.clear();
      threadHostImportRuntime?.clear();
    } catch (retirementError) {
      if (!grouped?.stopRequested && !failure) throw retirementError;
      threadExternrefTokens?.clear();
      threadHostImportRuntime?.clear();
      if (!failure) return;
    }
    if (failure) err = failure.error;
    const message =
      err instanceof Error ? `${err.message}\n${err.stack ?? ""}` : String(err);
    port.postMessage({
      type: "error",
      pid,
      message: `Thread worker failed: ${message}`,
      importFailureTrap: failure ? "unreachable" : undefined,
      wasmIndirectCallTrap: failure ? undefined : observeWasmIndirectCallTrap(err),
    } satisfies WorkerToHostMessage);
  }
}
