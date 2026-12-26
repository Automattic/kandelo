import type { GroupReplicaLaunch } from "./group-memory-transport";
import type { WasmArtifactPolicyInspection, WasmFunctionImportType } from "./constants";
import type { ProcessMetadataEntry } from "./process-metadata-entry";
import type { StatLeaseBinding } from "./stat-lease";
import type { SyscallSubmitModules } from "./syscall-submit";
import type { LibraryImage } from "./library-image";
import type { ForkResumeModuleEntry } from "./fork-on-demand-resume";
import type { ForkResumeConnectMessage } from "./fork-resume-service";
import type { RealtimeClockBinding } from "./vfs/time";
import type { DirectKernelAttachment, DirectKernelPreparation } from "./kernel-worker";
import type { MemoryGroupTaskReceipt } from "./memory-group-protocol";
import type { ThreadTlsAllocation } from "./thread-slots";
import type { WasmIndirectCallTrap } from "./trap-signals";
import type {
  ForkHostImportWorkerInit,
} from "./fork-host-import-runtime";
import type {
  ForkExternrefImportWake,
} from "./fork-externref-import-mailbox";
import { MEMORY_GROUP_PROTOCOL, type ProcessForkMode } from "./generated/abi";

export type ForkMemoryOwnership = "copied" | "borrowed";

// --- Host → Worker messages ---

/**
 * Host-internal channel marker for retiring an exec-discarded process Worker
 * without issuing SYS_EXIT for the persistent process.
 *
 * WHY: both the kernel worker that publishes the marker and worker-main that
 * consumes it must share one token. A duplicated literal would fail as a
 * silent timeout and lose the exact ownership fence for that old generation.
 */
export const EXEC_RETIRE_SIGNAL_CODE = MEMORY_GROUP_PROTOCOL.completion.retirement_codes.exec;
/** Host-only unwind after Rust already committed exit; never issue SYS_EXIT. */
export const EXIT_RETIRE_SIGNAL_CODE = MEMORY_GROUP_PROTOCOL.completion.retirement_codes.exit;

/**
 * In-thread kernel: sent to a spare Worker as soon as it starts, before any
 * init message, so it can instantiate its kernel instance while it waits
 * (`prepareDirectKernel`). A Worker may receive at most one, and the init
 * that follows does not depend on it.
 */
export interface DirectPrepareMessage {
  type: "direct_prepare";
  preparation: DirectKernelPreparation;
}

export function isDirectPrepareMessage(value: unknown): value is DirectPrepareMessage {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === "direct_prepare";
}

export type HostToWorkerMessage =
  | DirectPrepareMessage
  | CentralizedWorkerInitMessage
  | CentralizedThreadInitMessage
  | WorkerTerminateMessage
  | ExecReplyMessage;

/**
 * Init message for centralized-mode Workers.
 * These Workers don't instantiate a kernel — they use channel IPC
 * to communicate with the CentralizedKernelWorker.
 */
export interface CentralizedWorkerInitMessage {
  statLeaseBinding?: StatLeaseBinding;
  /**
   * In-thread kernel: the kernel module, its shared memory and
   * this Worker's thread descriptor. Present only with a `direct-entry`
   * kernel.
   */
  direct?: DirectKernelAttachment;
  /**
   * The kernel's compiled syscall submit modules (host/src/syscall-submit.ts).
   * Every Worker receives both and instantiates the one of its program's
   * width. Grouped address spaces submit in JavaScript and leave them unused.
   */
  syscallSubmit: SyscallSubmitModules;
  /**
   * The kernel worker's status buffer for its fork resume generator Worker
   * (`ForkResumeServiceHost.status`). A Worker running an on-demand fork
   * program connects to the generator at its first need
   * (`fork_resume_connect`) and reads here whether the generator failed
   * while it waits; other Workers leave it unused.
   */
  forkResumeStatus: SharedArrayBuffer;
  /**
   * [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
   * The retirement checks rewriter, on an engine that needs it
   * (`CentralizedKernelWorker.retirementChecksModule`): the Worker adds
   * checks to the modules it compiles itself (`retirement-checks.ts`).
   */
  retirementChecks?: WebAssembly.Module;
  /**
   * Resume modules other Workers running this program compiled, by stack
   * shape, from the kernel worker's cache (`CentralizedKernelWorker
   * #forkResumeModules`). A fork child resuming its parent's stack finds the
   * module here and need not ask the generator.
   */
  forkResumeModules?: readonly ForkResumeModuleEntry[];
  /** Compiled libraries the process may map. Its threads get the same ones,
   * because the loader state they share names a library by its image. */
  libraries?: readonly LibraryImage[];
  type: "centralized_init";
  /** The program's place in the memory of its memory group, which comes with
   * it instead of `memory`. */
  grouped?: GroupReplicaLaunch;
  realtimeClock?: RealtimeClockBinding;
  pid: number;
  /** Per-image startup arbitration for ordinary exec replacements. */
  startupPermit?: Int32Array;
  /** User program bytes (compiled with channel_syscall.c — no kernel imports).
   * Shared, not copied, for kernel-admitted images; see program-bytes.ts. */
  programBytes: SharedArrayBuffer;
  /** Template key for the original program from the owning kernel worker's cache. */
  programTemplateId?: Uint8Array;
  /** Pre-compiled WebAssembly module (avoids recompilation in web workers) */
  programModule?: WebAssembly.Module;
  /** Shared Memory for this process (also shared with CentralizedKernelWorker) */
  memory: WebAssembly.Memory;
  /** Channel offset within the shared Memory for this thread's syscall channel */
  channelOffset: number;
  /** Kernel-owned sticky secure-execution state for this exact image. */
  secureExec: boolean;
  /**
   * Exact process-image generation issued by the kernel-side externref owner.
   * Workers use this scalar only when routing token-bearing host imports; the
   * broker capability and real JavaScript values never cross the Worker edge.
   * Optional only for direct non-fork harnesses; an instrumented artifact must
   * reject launch unless this and `forkHostImports` are both present.
   */
  externrefGenerationId?: number;
  /**
   * One fixed owner-import mailbox for this Worker. Side modules reuse it.
   * Optional only for direct non-fork test harnesses that do not create a
   * durable process owner; production Node/browser launch paths always set it.
   */
  forkHostImports?: ForkHostImportWorkerInit;
  /** Optional env vars to set up in the program */
  env?: ProcessMetadataEntry[];
  /** Optional argv */
  argv?: ProcessMetadataEntry[];
  /** Optional cwd */
  cwd?: string;
  /** If true, this is a fork child — drive wpk_fork_rewind_begin instead of normal _start */
  isForkChild?: boolean;
  /** Exact ordinary/vfork mode captured by the inherited fork import. */
  forkMode?: ProcessForkMode;
  /**
   * Whether this child owns an independent copy or temporarily borrows its
   * parent's exact Memory. Borrowed ownership is valid only for vfork.
   */
  forkMemoryOwnership?: ForkMemoryOwnership;
  /** Address of the fork save-buffer in memory (used for fork child rewind) */
  forkBufAddr?: number;
  /** Parent process-wide archive/control anchor used read-only by a borrower. */
  forkOwnerControlAddr?: number;
  /** First byte of the child-private activation-prefix region. */
  forkPrivatePrefixAddr?: number;
  /** Exact admitted activation-prefix bytes. */
  forkPrivatePrefixBytes?: number;
  /** First byte of child-private reference/exception codec scratch. */
  forkScratchAddr?: number;
  /** Exact admitted scratch capacity. */
  forkScratchBytes?: number;
  /**
   * Two-phase launch gate for a fork child. The child announces that all
   * reconstruction and activation frames reached the inherited fork import,
   * then waits here until the kernel host commits the launch.
   */
  forkReplayGate?: SharedArrayBuffer;
  /**
   * Entry-point override for fork children created by a non-main thread.
   *
   * A pthread worker that calls fork() unwinds through its pthread entry
   * function, not `_start`. The fork child must therefore enter that function
   * directly before `wpk_fork_rewind_begin` can replay back to the saved fork
   * site.
   */
  forkChildThreadFnPtr?: number;
  forkChildThreadArgPtr?: number;
  /**
   * The fork caller was a vfork child, which publishes its launch root in its
   * own borrowed control slot. The copied process anchor still holds the
   * parked vfork parent's root, so the child adopts `forkBufAddr` instead of
   * reading that word (as a thread fork does).
   */
  forkLaunchRootFromCaller?: boolean;
  /** Pointer width: 4 for wasm32, 8 for wasm64. Defaults to 4. */
  ptrWidth?: 4 | 8;
  /**
   * Kernel's advertised ABI version (read from its `__abi_version`
   * export at kernel startup). Worker compares against the program's
   * own `__abi_version` export and refuses mismatches.
   */
  kernelAbiVersion?: number;
  /**
   * Kernel's ABI-contract digest (32 bytes, read from the kernel wasm's own
   * `kandelo.abi.contract` custom section at startup). The worker compares
   * this against the program's own stamp and refuses a mismatch even when the
   * ABI version NUMBERS coincide. Uint8Array clones fine across postMessage.
   * Absent when the kernel build predates the stamp.
   */
  kernelAbiContractDigest?: Uint8Array;
  /**
   * The kernel host's policy check of `programBytes`, made with this
   * message's `kernelAbiVersion` and `kernelAbiContractDigest`, which the
   * Worker uses instead of checking the same bytes again. Absent when the
   * message carries no `programModule` the check is cached for.
   */
  programArtifactPolicy?: WasmArtifactPolicyInspection;
}

/**
 * Init message for thread Workers.
 * Threads share the parent process's Memory and run a function pointer.
 */
export interface CentralizedThreadInitMessage {
  type: "centralized_thread_init";
  /** As in `CentralizedWorkerInitMessage`. */
  libraries?: readonly LibraryImage[];
  realtimeClock?: RealtimeClockBinding;
  pid: number;
  tid: number;
  /**
   * In-thread kernel: what this thread's Worker needs to run its
   * own kernel instance, under an owner id of its own. Present only with a
   * `direct-entry` kernel.
   */
  direct?: DirectKernelAttachment;
  /**
   * The kernel's compiled syscall submit modules (host/src/syscall-submit.ts).
   * Every Worker receives both and instantiates the one of its program's
   * width. Grouped address spaces submit in JavaScript and leave them unused.
   */
  syscallSubmit: SyscallSubmitModules;
  /**
   * The kernel worker's fork resume generator status buffer. A pthread of an
   * on-demand fork program that forks resumes through the kernel's
   * generator, as the process's main Worker does; other threads leave it
   * unused.
   */
  forkResumeStatus: SharedArrayBuffer;
  /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] As in
   * {@link CentralizedWorkerInitMessage}. */
  retirementChecks?: WebAssembly.Module;
  /** Per-thread startup arbitration when its process exits during loading. */
  startupPermit?: Int32Array;
  programBytes: SharedArrayBuffer;
  /** Template key for the original program before any thread-specific patch. */
  programTemplateId?: Uint8Array;
  programModule?: WebAssembly.Module;
  /**
   * The function imports of `programBytes`, from the kernel host's policy
   * check of them, which runs once per module, when the process starts.
   * Undefined for a program with no fork support or other extension: the check
   * reads no list for it, so the thread does.
   *
   * WHY: reading them parses the whole program and leaves about 50 MB of
   * garbage for a 36 MB one. A thread soon blocks in a syscall, and an engine
   * collects no garbage in a blocked Worker, so every thread kept that memory
   * for as long as it lived.
   */
  programFunctionImports: readonly WasmFunctionImportType[] | undefined;
  /** Absent for a program in a memory group, whose memory is in `grouped`. */
  memory: WebAssembly.Memory;
  /** As in `CentralizedWorkerInitMessage`. */
  grouped?: GroupReplicaLaunch;
  /** Main process channel offset. The thread reads the process-wide dlopen
   * archive head relative to this live shared-memory anchor before fork. */
  processChannelOffset: number;
  channelOffset: number;
  /** Same sticky image marker as the process worker. */
  secureExec: boolean;
  /**
   * Same process-image externref generation as the process's main Worker.
   * Optional only for direct non-fork harnesses.
   */
  externrefGenerationId?: number;
  /** Distinct pthread mailbox; side modules in this pthread reuse it. */
  forkHostImports?: ForkHostImportWorkerInit;
  fnPtr: number;
  argPtr: number;
  stackPtr: number;
  tlsPtr: number;
  ctidPtr: number;
  /** Pre-allocated executable TLS range in shared process memory. */
  tls: ThreadTlsAllocation;
  /** Pointer width: 4 for wasm32, 8 for wasm64. Defaults to 4. */
  ptrWidth?: 4 | 8;
  /** See [`CentralizedWorkerInitMessage#kernelAbiVersion`]. */
  kernelAbiVersion?: number;
  /** See [`CentralizedWorkerInitMessage#kernelAbiContractDigest`]. */
  kernelAbiContractDigest?: Uint8Array;
}

export interface WorkerTerminateMessage {
  type: "terminate";
}

/**
 * Ends a spare Worker that no launch took. It is the spare's first and only
 * message; the entry answers with {@link SpareWorkerRetiredMessage} from its
 * event loop and closes. Only the browser adapter and entry exchange these,
 * before any launch owns the Worker, so neither belongs to the launch
 * message unions above and below (worker-adapter-browser.ts).
 */
export interface SpareWorkerRetireMessage {
  type: "spare_retire";
}

/** A retiring spare's answer: its entry has loaded and it is closing. */
export interface SpareWorkerRetiredMessage {
  type: "spare_retired";
}

export const SPARE_WORKER_RETIRE: SpareWorkerRetireMessage = Object.freeze({ type: "spare_retire" });
export const SPARE_WORKER_RETIRED: SpareWorkerRetiredMessage = Object.freeze({ type: "spare_retired" });

export function isSpareWorkerRetireMessage(value: unknown): value is SpareWorkerRetireMessage {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === SPARE_WORKER_RETIRE.type;
}

export function isSpareWorkerRetiredMessage(value: unknown): value is SpareWorkerRetiredMessage {
  return typeof value === "object" && value !== null
    && (value as { type?: unknown }).type === SPARE_WORKER_RETIRED.type;
}

// --- Worker → Host messages ---

export type WorkerToHostMessage =
  | WorkerReadyMessage
  | ForkReplayReadyMessage
  | WorkerExitMessage
  | ThreadExitMessage
  | ThreadReadyMessage
  | WorkerMemoryQuiescentMessage
  | WorkerExecRetiredMessage
  | WorkerErrorMessage
  | ExecRequestMessage
  | ExecCompleteMessage
  | VmInterruptTimerMessage
  | ForkHostImportWakeMessage
  | ForkResumeModuleMessage
  | LibraryCompiledMessage
  | LibraryRequestedMessage
  | ForkResumeConnectMessage;

export interface WorkerReadyMessage {
  type: "ready";
  pid: number;
}

export interface ForkReplayReadyMessage {
  type: "fork_replay_ready";
  pid: number;
}

export interface WorkerExitMessage {
  type: "exit";
  pid: number;
  status: number;
}

/** Internal startup acknowledgement; never a memory-retirement fence. */
export interface ThreadReadyMessage {
  type: "thread_ready";
  pid: number;
  tid: number;
}

export interface ThreadExitMessage {
  type: "thread_exit";
  pid: number;
  tid: number;
}

/**
 * Process-worker ownership fence emitted only after worker-main has returned
 * and can no longer access its Shared WebAssembly.Memory.
 */
export interface WorkerMemoryQuiescentMessage {
  type: "memory_quiescent";
  pid: number;
  tid?: number;
  /** Exact grouped admission; ordinary fences omit it. */
  memoryGroup?: MemoryGroupTaskReceipt;
}

/** Internal acknowledgement that an exec-discarded process Worker unwound. */
export interface WorkerExecRetiredMessage {
  type: "exec_retired";
  pid: number;
  tid?: number;
}

export interface WorkerErrorMessage {
  type: "error";
  pid: number;
  message: string;
  /** A native trap whose message has been replaced with the platform diagnostic. */
  importFailureTrap?: "unreachable";
  wasmIndirectCallTrap?: WasmIndirectCallTrap;
}

export interface ExecRequestMessage {
  type: "exec_request";
  pid: number;
  path: string;
}

export interface ExecCompleteMessage {
  type: "exec_complete";
  pid: number;
}

export interface VmInterruptTimerMessage {
  type: "vm_interrupt_timer";
  pid: number;
  timedOutPtr: number;
  vmInterruptPtr: number;
  seconds: number;
}

/**
 * A resume module this Worker compiled for its program, which the kernel
 * worker keeps for the program's later launches (fork children first).
 */
export interface ForkResumeModuleMessage {
  type: "fork_resume_module";
  pid: number;
  shape: string;
  module: WebAssembly.Module;
}

/** A library a program in a memory group opened. The kernel worker compiles
 * its translation for later programs. */
export interface LibraryRequestedMessage {
  type: "library_requested";
  path: string;
}

/** A library this Worker compiled, for the kernel worker to share. */
export interface LibraryCompiledMessage {
  type: "library_compiled";
  /** The file libc read, in the machine's namespace. */
  path: string;
  image: LibraryImage;
}

export interface ForkHostImportWakeMessage {
  type: "fork_host_import";
  /** Contains scalar identity/sequence fields only; the SAB moved at init. */
  wake: ForkExternrefImportWake;
}

export interface ExecReplyMessage {
  type: "exec_reply";
  wasmBytes: ArrayBuffer;
  programBytes?: ArrayBuffer;
}
