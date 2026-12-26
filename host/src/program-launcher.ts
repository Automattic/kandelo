/**
 * Starts the programs of a machine: the ones an embedder asks for,
 * `posix_spawn`, `exec`, `fork` and `vfork`. Both kernel worker entries use it.
 *
 * Every start does the same: get a memory, register the process with the
 * kernel, make a Worker with all that it needs, and let it run once the kernel
 * says the process may. The kinds differ in where the program and its memory
 * come from, and in what a failure means.
 */
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { byteLaunchMemoryGroup, relayMemoryGroupLaunch } from "./memory-group-root-launch";
import { GroupedLaunchRefusal, type GroupedSessionRuntime } from "./grouped-session-runtime";
import { isWasmModuleBytes, WASM_PAGE_SIZE } from "./constants";
import { DeferredWorkerHandle, type WorkerAbsence } from "./deferred-worker-handle";
import {
  PreparedExecTargetError, ProgramRefusedError, type PreparedExecBackend, type PreparedProgram,
} from "./exec-target";
import type { ForkExternrefProcessOwner } from "./fork-externref-process-owner";
import type { ForkHostImportOwnerRuntime, ForkHostImportOwnerWorker } from "./fork-host-import-runtime";
import type { ForkExternrefGeneration } from "./fork-reference-broker";
import { ForkReplayGateCoordinator, ForkReplayWorkerStartupError, observeForkReplayWorker, waitForForkReplayRetirement } from "./fork-replay-gate";
import {
  PROCESS_FORK_MODE_FORK, PROCESS_FORK_MODE_VFORK, PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE, PROGRAM_CONTROL,
} from "./generated/abi";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import {
  CAPTURED_STDIO, TERMINAL_STDIO,
  type CentralizedKernelWorker, type ForkLaunch,
} from "./kernel-worker";
import type { LibraryImage } from "./library-image";
import type { MemoryGroupLaunch } from "./memory-group-launch";
import { createFreshProcessMemory, ProcessMemoryRefusedError, type FreshProcessMemory, type ProcessMemories } from "./process-memories";
import { FORK_SAVE_BUFFER_SIZE } from "./process-memory";
import { isProcessMemoryCreatorAdmissionClosed } from "./process-memory-creator-gate";
import { prepareChannel } from "./process-memory-views";
import type { ProcessLayout, ProcessMemoryLimits } from "./process-layout";
import type { createProcessLifecycle, ProcessGenerationOwnership } from "./process-lifecycle";
import { processMetadataText, type ProcessMetadataEntry } from "./process-metadata-entry";
import type { ProgramDriver } from "./program-driver";
import type { ProgramRecord } from "./program-records";
import type { ThreadWorkers } from "./thread-workers";
import { hostProcessFailureExitStatus, signalExitStatus } from "./trap-signals";
import type { VmInterruptTimerManager } from "./vm-interrupt-timer";
import type { WorkerHandle } from "./worker-adapter";
import type { CentralizedWorkerInitMessage } from "./worker-protocol";
import { createProcessWorkerStartupPermit, createWorkerQuiescence, type WorkerQuiescence } from "./worker-quiescence";

const EIO = 5;
const EAGAIN = 11;
const ENOMEM = 12;

/** One image of a process and the Worker that runs it. */
export interface LaunchedImage extends ProcessGenerationOwnership {
  startupPermit?: Int32Array;
  workerAbsence?: WorkerAbsence;
  workerQuiescence: WorkerQuiescence;
  execRetirement: WorkerQuiescence;
  programBytes: SharedArrayBuffer;
  /** Fork children inherit it, so a fork never compiles. */
  programModule: WebAssembly.Module;
  /** The compiled libraries its Worker received (shared-libraries.ts). */
  libraries: readonly LibraryImage[];
  worker: WorkerHandle;
  argv: ProcessMetadataEntry[];
  channelOffset: number;
  ptrWidth: 4 | 8;
  /** Kernel-owned sticky secure-execution state for this exact image. */
  secureExec: boolean;
  layout: ProcessLayout;
  /** Exact broker authority for this PID's current Wasm image. */
  externrefGeneration: ForkExternrefGeneration;
  /** Whether this image ever started a thread. */
  threaded?: boolean;
  /** The launch by which this `vfork` child runs on its parent's memory, until
   * it execs or ends. */
  borrows?: number;
}

/** A program that an embedder asks for: a file of the machine, or bytes. */
export interface FirstProgram {
  readonly programBytes?: ArrayBuffer;
  readonly programPath?: string;
  readonly argv: ProcessMetadataEntry[];
  readonly env: ProcessMetadataEntry[];
  readonly cwd?: string;
  readonly uid?: number;
  readonly gid?: number;
  /** Whether descriptors 0 to 2 are a terminal, not pipes to the host. */
  readonly terminal: boolean;
  readonly limits: ProcessMemoryLimits;
  readonly maxAddr?: number;
  readonly memoryGroup?: MemoryGroupLaunch;
  /** The kernel made process `pid` for it. */
  created(pid: number): void;
  /** Connect descriptors 0 to 2, just before the program can run. */
  connect(pid: number): Promise<void>;
}

export interface ProgramLauncherHost<Image extends LaunchedImage> {
  /** Read on every use: a host creates the kernel after this record. */
  kernel(): CentralizedKernelWorker;
  /** The images that run now, by pid. */
  readonly images: ReadonlyMap<number, Image>;
  memories(): ProcessMemories;
  /** What a new process has to wait for before it gets a memory. */
  startDelay(): Promise<void> | undefined;
  grouped(): GroupedSessionRuntime | undefined;
  readonly programs: ProgramDriver<Image>;
  readonly threads: ThreadWorkers<Image>;
  readonly externrefs: ForkExternrefProcessOwner;
  readonly forkHostImports: ForkHostImportOwnerRuntime;
  readonly timers: VmInterruptTimerManager<Image>;
  readonly lifecycle: ReturnType<typeof createProcessLifecycle<Image>>;
  /** Workers the host ended, or told to leave. Their end is not a failure. */
  readonly intentionallyTerminated: WeakSet<object>;
  createWorker(init: CentralizedWorkerInitMessage): WorkerHandle;
  /** End a Worker on purpose. Settles when the engine has let it go. */
  endWorker(worker: WorkerHandle): Promise<void>;
  /** Add what only this host keeps with an image. */
  complete(image: LaunchedImage): Image;
  /** `image` runs as `pid` from now on. */
  publish(pid: number, image: Image): void;
  /** `image` is no longer what runs as `pid`, and nothing replaces it here. */
  withdraw(pid: number, image: Image): void;
  listen(worker: WorkerHandle, pid: number): void;
  failStart(pid: number, worker: DeferredWorkerHandle, source: string, error: unknown): boolean;
  /** Keep the machine from shutting down until the result is called. Throws
   * once it does. */
  admit(operation: string): () => void;
  /** A child whose program the kernel committed. */
  childStarts(parentPid: number, childPid: number): void;
  /** The kernel has removed a child that did not start. */
  childTakenBack(childPid: number): void;
  /** `pid` execed, and gave up `old` if that was an ordinary image. */
  execed(pid: number, old: Image | undefined): Promise<void>;
  /** `pid` ended with `status`. */
  exited(pid: number, status: number): void;
  /** The kernel can no longer be trusted. */
  fatal(error: Error): void;
  /** Whether a test set this variable to `once` for the whole machine. */
  wantsTestFault(variable: string): boolean;
  /** Whether to report on vfork's mechanism. */
  tracing(): boolean;
}

type StartKind = "first" | "spawn" | "exec" | "fork" | "vfork";

/** What a test sets to `once`, for the machine or for one program, to have the
 * engine refuse a Worker, and the refusal's text. */
const START_FAULTS: Partial<Record<StartKind, readonly [variable: string, message: string]>> = {
  spawn: ["KANDELO_TEST_SPAWN_WORKER_START_FAILURE", "injected posix_spawn Worker start failure"],
  exec: ["KANDELO_TEST_EXEC_WORKER_CONSTRUCTION_FAILURE", "injected exec Worker construction failure"],
  vfork: ["KANDELO_TEST_VFORK_WORKER_START_FAILURE", "injected vfork Worker constructor failure"],
};

/** The errno of a step that failed. Only an unexpected failure is news. */
function launchErrno(error: unknown, unexpected = EIO): number {
  if (error instanceof PreparedExecTargetError || error instanceof ProcessMemoryRefusedError) return error.errno;
  if (error instanceof GroupedLaunchRefusal) return error.errno;
  if (!isProcessMemoryCreatorAdmissionClosed(error)) {
    console.error(`[kernel-worker] a launch failed: ${formatHostErrorDiagnostic(error)}`);
  }
  return error instanceof ForkReplayWorkerStartupError ? EAGAIN : unexpected;
}

/** What a new Worker runs, and where. */
interface Start {
  readonly kind: StartKind;
  readonly pid: number;
  readonly programBytes: SharedArrayBuffer;
  readonly programModule: WebAssembly.Module;
  readonly libraries: readonly LibraryImage[];
  readonly memoryLease: ProcessGenerationOwnership["memoryLease"];
  readonly layout: ProcessLayout;
  readonly channelOffset: number;
  readonly secureExec: boolean;
  readonly argv: ProcessMetadataEntry[];
  readonly externrefs: ForkExternrefGeneration;
  /** What only this kind of start tells its Worker. */
  readonly init: Partial<CentralizedWorkerInitMessage>;
  /** What only this kind of start keeps. */
  readonly keep?: Pick<LaunchedImage, "startupPermit" | "borrows">;
}

type Child<Image> = Prepared<Image> & { readonly externrefs: ForkExternrefGeneration };

/** What happens around the start of a Worker. */
interface StartHooks {
  starting?: () => void;
  started?: () => void;
  /** The engine refused the Worker. Called before `canceled`. */
  refused?: (error: unknown) => void;
  canceled?: () => void;
  /** What a refusal means for the process. Returns false to have the kernel
   * end it. */
  failed: (error: unknown) => boolean;
}

/** A Worker that is ready to be made, with the image it will run. */
interface Prepared<Image> {
  readonly image: Image;
  readonly worker: DeferredWorkerHandle;
  readonly hostImports: ForkHostImportOwnerWorker;
}

/** The first program of a process, once it is its program. */
interface FirstLaunch {
  readonly program: PreparedProgram;
  /** Its memory, unless it will run in memory group `group`. */
  readonly fresh?: FreshProcessMemory;
  readonly group: number;
  readonly secureExec: boolean;
}

/** Who waits for the kernel to launch the first program of a process. */
interface FirstWaiter {
  readonly limits: ProcessMemoryLimits;
  resolve(launch: FirstLaunch): void;
  /** `error` is the errno, unless a step here failed. */
  reject(error: unknown): void;
}

/** A program that the kernel launches. */
interface KernelLaunch<Image> {
  readonly pid: number;
  /** The parent, if a new process gets the program. */
  readonly parentPid?: number;
  /** For the first program of a process that the host made. */
  readonly first?: FirstWaiter;
  /** Why a step here failed. */
  error?: unknown;
  /** The image that it replaces, if any. */
  readonly old?: Image;
  /** Whether it replaces one that runs in a memory group. */
  readonly leaves?: boolean;
  /** Its place in the memory group of the image that it replaces. */
  place?: PreparedExecBackend;
  program?: PreparedProgram;
  /** Its memory, unless it runs in a memory group. */
  fresh?: FreshProcessMemory;
  /** Lets the machine shut down again. */
  release?: () => void;
  forked?: Forked<Image>;
}

/** A `fork` or `vfork` child, which goes on in its parent's program. */
interface Forked<Image> {
  readonly parent: Image;
  /** Holds the child in the call that it returns from. */
  readonly replay: ForkReplayGateCoordinator;
  child?: Child<Image>;
  /** Whether the child can have used the memory of its parent, as far as it is
   * not its own. */
  touched?: boolean;
  /** Why nobody knows whether it still does. */
  unproven?: unknown;
}

export class ProgramLauncher<Image extends LaunchedImage> {
  readonly #host: ProgramLauncherHost<Image>;
  /** By the number the kernel gave the program. */
  readonly #launches = new Map<number, KernelLaunch<Image>>();
  /** By process. */
  readonly #firsts = new Map<number, FirstWaiter>();
  readonly #failedStarts = new Set<string>();

  constructor(host: ProgramLauncherHost<Image>) {
    this.#host = host;
  }

  get #kernel(): CentralizedKernelWorker {
    return this.#host.kernel();
  }

  // ── What every start shares ───────────────────────────────────────────────

  /** Make the memory of a new image, and tell the console what else there was
   * when that fails. */
  async #makeMemory(
    pid: number, operation: string, layout: ProcessLayout | undefined, argv: ProcessMetadataEntry[],
  ): Promise<FreshProcessMemory> {
    const { images, programs } = this.#host;
    try {
      return await createFreshProcessMemory(this.#host.memories(), layout);
    } catch (error) {
      // Only a shutdown's own cancellation is expected.
      if (!isProcessMemoryCreatorAdmissionClosed(error)) {
        console.error("[kernel-worker] process memory allocation failed", JSON.stringify({
          operation, pid, argv, requestedLayout: layout, error: formatHostErrorDiagnostic(error),
          endingPrograms: programs.endingCount,
          programs: [...images].map(([pid, { memory, argv, ptrWidth, layout: { maximumPages } }]) => ({
            pid, argv: argv.slice(0, 8), ptrWidth, maximumPages,
            currentPages: Math.ceil(memory.buffer.byteLength / WASM_PAGE_SIZE),
          })),
        }));
      }
      throw error;
    }
  }

  /** Describe the image and its Worker, and make neither run yet. */
  #prepare(start: Start): Prepared<Image> {
    const host = this.#host, kernel = this.#kernel;
    const { kind, pid, programBytes, programModule, libraries, memoryLease, layout, channelOffset, secureExec } = start;
    const { memory } = memoryLease;
    const { ptrWidth } = layout;
    let worker: DeferredWorkerHandle;
    const hostImports = host.forkHostImports.createWorker({
      pid,
      generationId: start.externrefs.id,
      authorizeSender: () => {
        const current = host.images.get(pid);
        if (!current || current.worker !== worker || current.externrefGeneration !== start.externrefs) {
          throw new Error(`stale fork host-import sender for pid=${pid}`);
        }
      },
    });
    const init: CentralizedWorkerInitMessage = {
      type: "centralized_init",
      syscallSubmit: kernel.syscallSubmitModules(),
      forkResumeStatus: kernel.forkResumeStatus(),
      retirementChecks: kernel.retirementChecksModule(),
      forkResumeModules: kernel.forkResumeModules(programModule),
      libraries,
      realtimeClock: kernel.getWorkerRealtimeClock(),
      direct: kernel.directAttachment(pid, pid, memory),
      pid,
      programBytes,
      programTemplateId: kernel.wasmModules.programTemplateId(programBytes),
      programModule,
      memory,
      channelOffset,
      secureExec,
      externrefGenerationId: start.externrefs.id,
      forkHostImports: hostImports.init,
      ptrWidth,
      kernelAbiVersion: kernel.getKernelAbiVersion(),
      kernelAbiContractDigest: kernel.getKernelAbiContractDigest() ?? undefined,
      programArtifactPolicy: kernel.programArtifactPolicy(programModule, programBytes),
      ...(start.init.isForkChild ? {} : { statLeaseBinding: kernel.createStatLeaseBinding(pid, memory, ptrWidth, programModule) }),
      ...start.init,
    };
    worker = new DeferredWorkerHandle(() => {
      return host.createWorker(this.#withStartFault(kind, init));
    });
    host.lifecycle.bindForkHostImports(worker, hostImports);
    const image = host.complete({
      memory,
      memoryLease,
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      programBytes,
      programModule,
      libraries,
      worker,
      argv: start.argv,
      channelOffset,
      ptrWidth,
      secureExec,
      layout,
      externrefGeneration: start.externrefs,
      ...start.keep,
    });
    return { image, worker, hostImports };
  }

  /**
   * Test-only: make the first start that a test asked to fail fail as an
   * engine that is out of memory does, while it copies the message for a new
   * Worker.
   */
  #withStartFault(kind: StartKind, init: CentralizedWorkerInitMessage): CentralizedWorkerInitMessage {
    const [variable, message] = START_FAULTS[kind] ?? [];
    if (variable === undefined || this.#failedStarts.has(variable)) return init;
    if (!this.#host.wantsTestFault(variable)
      && !init.env?.some((entry) => processMetadataText(entry) === `${variable}=once`)) return init;
    this.#failedStarts.add(variable);
    return Object.defineProperty({ ...init }, "__kandeloTestStartFault", {
      enumerable: true,
      get() { throw new Error(message); },
    });
  }

  /**
   * Let the Worker run once the kernel says that the process may: a stopped
   * process waits for its continue. `dead` when the process ended first.
   */
  async #run(
    pid: number,
    { image, worker, hostImports }: Prepared<Image>,
    { starting, started, refused, canceled, failed }: StartHooks,
  ): Promise<"running" | "dead"> {
    const disposition = await retryKernelEntryResult(() => this.#kernel.startProcessWorkerWhenRunnable(
      pid,
      image.memory,
      () => {
        try {
          starting?.();
          if (!worker.start()) throw new Error(`The Worker for pid ${pid} was cancelled`);
          started?.();
        } catch (error) {
          refused?.(error);
          throw error;
        }
      },
      () => {
        canceled?.();
        hostImports.close();
        void worker.terminate();
      },
      failed,
    ));
    if (disposition === "stale") throw new Error(`Pid ${pid} changed generation before its Worker started`);
    if (disposition === "dead") {
      hostImports.close();
      return "dead";
    }
    return "running";
  }

  /** A child ended before its Worker started. Its parent still waits for it. */
  async #endedUnstarted(pid: number, image: Image): Promise<void> {
    const signal = await retryKernelEntryResult(() => this.#kernel.finalizePendingChildTermination(pid));
    await this.#host.programs.exited(
      pid, signal > 0 ? signalExitStatus(signal) : 0, signal > 0 ? "signal" : "exit", image);
  }

  // ── The first program ─────────────────────────────────────────────────────

  /** Start a program that the embedder asked for, and return its pid. Takes
   * everything back before it rejects. */
  async first(program: FirstProgram): Promise<number> {
    const host = this.#host, kernel = this.#kernel;
    const { programBytes, programPath } = program;
    if ((programBytes === undefined) === (programPath === undefined)) {
      throw new ProgramRefusedError("spawn requires exactly one of programBytes or programPath");
    }
    const supplied = programBytes && await this.#compile(programBytes);
    await host.startDelay();
    const pid = await retryKernelEntryResult(
      () => kernel.createProcess(program.terminal ? TERMINAL_STDIO : CAPTURED_STDIO));
    let ready: FirstLaunch | undefined;
    let started: Partial<Prepared<Image>> & { externrefs?: ForkExternrefGeneration } = {};
    let registered = false;
    try {
      program.created(pid);
      await retryKernelEntryResult(() => kernel.setCredentials(pid, { uid: program.uid, gid: program.gid }));
      if (program.cwd) await retryKernelEntryResult(() => kernel.setCwd(pid, program.cwd!));
      // A root has no guest parent to ask for its group, so the host relays
      // the request with the root's own credentials. The kernel decides.
      await relayMemoryGroupLaunch(kernel, pid, program.memoryGroup, host.grouped() !== undefined);
      ready = await (supplied ? this.#readyBytes(pid, supplied, program) : this.#launchFile(pid, programPath!, program));
      const { targetBytes: programBytes, targetModule: programModule, argv } = ready.program;
      if (ready.group !== 0) {
        await program.connect(pid);
        await host.grouped()!.launch(pid, ready.group, programBytes, programModule, argv, program.env,
          program.limits, ready.secureExec, !supplied);
        return pid;
      }
      const { memory, memoryLease, layout } = ready.fresh!;
      const { ptrWidth, channelOffset } = layout;
      await retryKernelEntryResult(() =>
        kernel.registerProcess(pid, memory, [channelOffset], { ptrWidth, argv, env: program.env }));
      registered = true;
      if (program.maxAddr != null) kernel.setMaxAddr(pid, program.maxAddr);
      await program.connect(pid);
      const externrefs = started.externrefs = host.externrefs.startGeneration(pid);
      const prepared = this.#prepare({
        kind: "first", pid, programBytes, programModule, memoryLease, layout, channelOffset,
        secureExec: ready.secureExec, argv, externrefs,
        libraries: kernel.sharedLibraries.forProgram(programModule),
        init: { argv, env: program.env, cwd: program.cwd },
      });
      started = { ...started, ...prepared };
      host.publish(pid, prepared.image);
      host.listen(prepared.worker, pid);
      let refusal: { error: unknown } | undefined;
      const outcome = await this.#run(pid, prepared, { failed: (error) => { refusal = { error }; return true; } });
      if (refusal) throw refusal.error;
      started = {};
      if (outcome === "dead") await this.#endedUnstarted(pid, prepared.image);
      return pid;
    } catch (error) {
      started.hostImports?.close();
      if (started.externrefs) host.externrefs.releaseGeneration(started.externrefs);
      const memoryLease = ready?.fresh?.memoryLease;
      const image = started.image ?? (memoryLease && { memory: memoryLease.memory, memoryLease });
      if (image) await host.programs.abandoned(pid, image, true);
      if (!registered) {
        // Preserve the original failure.
        try { kernel.removeProcessFromKernelTable(pid); } catch { /* it is gone */ }
      }
      throw error;
    }
  }

  /** Have the kernel find, judge and commit the program in the machine's file
   * `path`. */
  async #launchFile(pid: number, path: string, { argv, env, limits }: FirstProgram): Promise<FirstLaunch> {
    const kernel = this.#kernel;
    const launch = Promise.withResolvers<FirstLaunch>();
    this.#firsts.set(pid, { limits, resolve: launch.resolve, reject: launch.reject });
    try {
      const request = await retryKernelEntryResult(() => kernel.launchFirst(pid, path, argv, env));
      if (request < 0) throw new PreparedExecTargetError("the kernel refused the program's arguments", -request);
      this.#host.programs.poll();
      return await launch.promise.catch(async (error: unknown) => {
        if (typeof error !== "number") throw error;
        const reason = await retryKernelEntryResult(() => kernel.execRequestRefusal(pid, request));
        throw new PreparedExecTargetError(reason === ""
          ? "the kernel could not start the program"
          : `the program is not runnable: ${reason}`, error);
      });
    } finally {
      this.#firsts.delete(pid);
    }
  }

  /** Give `pid` a program that the host has as bytes. There is no file for the
   * kernel to judge. The group still comes from the kernel, which admits no
   * other. */
  async #readyBytes(
    pid: number, { bytes, module }: { bytes: SharedArrayBuffer; module: WebAssembly.Module }, { argv, env, limits }: FirstProgram,
  ): Promise<FirstLaunch> {
    const host = this.#host, kernel = this.#kernel;
    const group = await byteLaunchMemoryGroup(kernel, pid, host.grouped()?.accepts(module) ?? false) ?? 0;
    const layout = group === 0 ? await this.#attach(pid, bytes, argv, limits) : undefined;
    const secureExec = await retryKernelEntryResult(() => kernel.processSecureExec(pid));
    return {
      program: { diagnosticPath: "", argv, envp: env, targetBytes: bytes, targetModule: module },
      group,
      secureExec,
      ...(layout ? { fresh: await this.#makeMemory(pid, "spawn", layout, argv) } : {}),
    };
  }

  /** Compile through the kernel worker's shared cache, so that the process and
   * all its fork children and threads share one module. */
  async #compile(program: ArrayBuffer): Promise<{ bytes: SharedArrayBuffer; module: WebAssembly.Module }> {
    if (!isWasmModuleBytes(program)) throw new ProgramRefusedError("ENOEXEC: program is not a WebAssembly module");
    const { wasmModules } = this.#kernel;
    try {
      const module = await wasmModules.programModule(program);
      return { bytes: wasmModules.sharedProgramImage(program), module };
    } catch (error) {
      if (!(error instanceof WebAssembly.CompileError)) throw error;
      throw new ProgramRefusedError(`ENOEXEC: program failed WebAssembly compilation: ${error.message}`);
    }
  }

  /**
   * Tell the kernel what `pid` runs, before it runs: it keeps the program open
   * as `/proc/<pid>/exe`, and says how its memory is laid out. A program that
   * the host has as bytes is a handle onto those, never a kernel copy.
   */
  async #attach(
    pid: number, programBytes: SharedArrayBuffer, argv: ProcessMetadataEntry[], limits: ProcessMemoryLimits,
  ): Promise<ProcessLayout> {
    const kernel = this.#kernel;
    const attached = await retryKernelEntryResult(() => kernel.attachProgram(
      pid, { bytes: new Uint8Array(programBytes), name: processMetadataText(argv[0] ?? "") || "program" }));
    if (attached < 0) throw new Error(`spawn: the kernel refused pid ${pid}'s executable (errno ${-attached})`);
    const layout = await retryKernelEntryResult(() => kernel.hostProgramLayout(pid, limits));
    if (typeof layout === "number") throw new PreparedExecTargetError("the program does not fit in a process", -layout);
    return layout;
  }

  // ── Programs that the kernel launches ─────────────────────────────────────

  /**
   * Do one step of a launch that the kernel makes: `posix_spawn`, `execve`, or
   * a program the kernel starts by itself (`shared::program_control`). The
   * kernel decides what comes next.
   */
  launch({ kind, program: id, task: pid, a, b, c }: ProgramRecord): void {
    const { effects: EFFECT, facts: FACT, drops: DROP } = PROGRAM_CONTROL;
    const { programs } = this.#host;
    /** Do `step` once the kernel is free, and report the errno it fails with. */
    const answer = (fact: number, step: () => Promise<void>): void => {
      void programs.answered().then(step).then(() => 0, launchErrno).then((a) => programs.launchFact({ kind: fact, program: id, a }));
    };
    if (kind === EFFECT.awaitContent) {
      void programs.answered().then(() => this.#kernel.awaitContent())
        .catch((error) => ({ onTheWay: true, errno: launchErrno(error) }))
        .then(({ onTheWay, errno }) =>
          programs.launchFact({ kind: FACT.content, program: id, a: onTheWay ? 1 : 0, b: errno }));
      return;
    }
    if (kind === EFFECT.child) {
      this.#launches.set(id, { pid, parentPid: a });
      programs.launching(pid);
      return;
    }
    if (kind === EFFECT.contain) {
      const { forked } = this.#launches.get(id)!;
      this.#launches.delete(id);
      void this.#contain(forked!, pid, a);
      return;
    }
    if (kind === EFFECT.tryImage) {
      return answer(FACT.imageTried, () => this.#kernel.bindMemoryGroupProgram(pid, b, a));
    }
    let launch = this.#launches.get(id);
    if (launch === undefined && kind === EFFECT.prepare) {
      // No child was made for it.
      const { images } = this.#host;
      const first = this.#firsts.get(pid);
      launch = first ? { pid, first }
        : { pid, old: images.get(pid), leaves: this.#host.grouped()?.has(pid) === true };
      this.#launches.set(id, launch);
    }
    if (launch === undefined) {
      // The kernel found nothing to prepare.
      if (kind === EFFECT.drop && a === DROP.stays) {
        this.#firsts.get(pid)?.reject(b);
        return;
      }
      throw new Error(`Effect ${kind} for unknown launch ${id}`);
    }
    if (kind === EFFECT.fork) {
      const forking = launch;
      void programs.answered().then(() => a === PROCESS_FORK_MODE_VFORK ? this.#vfork(id, forking) : this.#fork(id, forking))
        .then((stands) => stands ? 0 : undefined, (error) => launchErrno(error, ENOMEM))
        // A `vfork` child that ran and did not get there gives the memory
        // back when it is gone. That says it all.
        .then((errno) => { if (errno !== undefined) programs.launchFact({ kind: FACT.prepared, program: id, a: errno }); });
    } else if (kind === EFFECT.prepare) {
      const preparing = launch;
      answer(FACT.prepared, () => this.#prepareLaunch(preparing, b, a, c !== 0).catch((error) => {
        preparing.error = error;
        throw error;
      }));
    } else if (kind === EFFECT.start && launch.forked) {
      // Only this lets the child leave the call. One that ended in the
      // meantime has no use for it.
      const { replay, child } = launch.forked;
      if (replay.currentPhase === "ready") replay.commit();
      if (child!.image.borrows === undefined) this.#launches.delete(id);
      launch.release?.();
    } else if (kind === EFFECT.start && c === 1) {
      this.#launches.delete(id);
      void this.#startReplacement(launch, a, b === 1);
    } else if (kind === EFFECT.start && launch.first) {
      this.#launches.delete(id);
      launch.first.resolve({ program: launch.program!, fresh: launch.fresh, group: a, secureExec: b === 1 });
    } else if (kind === EFFECT.start && a !== 0) {
      const joining = launch;
      answer(FACT.started, async () => {
        await this.#joinLaunch(joining, a, b === 1);
        this.#launches.delete(id);
      });
    } else if (kind === EFFECT.start) {
      this.#launches.delete(id);
      void this.#startLaunch(launch, b === 1);
    } else if (kind === EFFECT.drop) {
      this.#launches.delete(id);
      if (launch.first) {
        launch.fresh?.memoryLease.release();
        launch.first.reject(launch.error ?? b);
      } else if (a === DROP.stays) void this.#dropReplacement(launch);
      else void this.#dropLaunch(launch, a === DROP.removed);
    } else {
      throw new Error(`Unknown effect ${kind} for launch ${id}`);
    }
  }

  async #prepareLaunch(launch: KernelLaunch<Image>, request: number, target: number, grouped: boolean): Promise<void> {
    const host = this.#host, kernel = this.#kernel;
    const { pid, parentPid, first, leaves } = launch;
    if (first) {
      // The embedder's request keeps the machine up, and `first` connects
      // what a group needs before it starts anything there.
      const program = launch.program = await kernel.prepareProgram(pid, request, target, grouped, first.limits);
      if (!grouped) launch.fresh = await this.#makeMemory(pid, "spawn", program.layout, program.argv);
      return;
    }
    launch.release = host.admit("a process that the kernel launches");
    const program = launch.program = await kernel.prepareProgram(pid, request, target, grouped);
    if (parentPid !== undefined) {
      if (grouped) return;
      await host.startDelay();
      launch.fresh = await this.#makeMemory(pid, "posix_spawn", program.layout, program.argv);
      return;
    }
    if (grouped && leaves) {
      launch.place = await kernel.prepareGroupedExec(pid, request, target);
      return;
    }
    if (!grouped) launch.fresh = await this.#makeMemory(pid, "exec", program.layout, program.argv);
    if (leaves) return;
    // Last, because the other threads of the old image run on.
    const published = await retryKernelEntryResult(() => kernel.prepareAddressSpaceForExec(pid));
    if (published < 0) throw new PreparedExecTargetError("the old image cannot give up its memory", -published);
  }

  /** The kernel committed the program, and its parent knows of it. What goes
   * wrong from here on ends the process. */
  async #startLaunch(launch: KernelLaunch<Image>, secureExec: boolean): Promise<void> {
    const host = this.#host, kernel = this.#kernel;
    const { pid, parentPid } = launch;
    const { targetBytes: programBytes, targetModule: programModule, argv, envp: env } = launch.program!;
    const { memory, memoryLease, layout } = launch.fresh!;
    const { ptrWidth, channelOffset } = layout;
    let externrefs: ForkExternrefGeneration | undefined;
    let prepared: Prepared<Image> | undefined;
    let ended = false;
    try {
      host.childStarts(parentPid!, pid);
      await host.programs.enterKernel(() => kernel.registerProcess(pid, memory, [channelOffset], { ptrWidth }));
      externrefs = host.externrefs.startGeneration(pid);
      const { image, worker } = prepared = this.#prepare({
        kind: "spawn", pid, programBytes, programModule, memoryLease, layout, channelOffset, secureExec, argv, externrefs,
        libraries: kernel.sharedLibraries.forProgram(programModule),
        init: { argv, env },
      });
      host.publish(pid, image);
      host.listen(worker, pid);
      const outcome = await this.#run(pid, prepared, {
        failed: (error) => host.failStart(pid, worker, "posix_spawn Worker start", error),
      });
      ended = outcome === "dead";
      if (ended) await this.#endedUnstarted(pid, image);
    } catch (error) {
      console.error(`[kernel-worker] starting pid ${pid} failed: ${formatHostErrorDiagnostic(error)}`);
      if (ended) return;
      prepared?.hostImports.close();
      await host.programs.abandoned(pid, prepared?.image ?? { memory, memoryLease });
      if (externrefs) host.externrefs.releaseGeneration(externrefs);
      host.programs.launching(pid);
      kernel.processCouldNotStart(pid);
    } finally {
      launch.release?.();
    }
  }

  /** Put a committed program into its memory group, which can refuse it. */
  async #joinLaunch(launch: KernelLaunch<Image>, group: number, secureExec: boolean): Promise<void> {
    const host = this.#host;
    const { pid, parentPid } = launch;
    const { targetBytes, targetModule, argv, envp } = launch.program!;
    // The grouped session owns this child's launch and its exit.
    host.programs.launched(pid);
    host.childStarts(parentPid!, pid);
    await host.grouped()!.launch(
      pid, group, targetBytes, targetModule, argv, envp, this.#kernel.processLimits, secureExec, true);
    launch.release?.();
  }

  /** The program will not start. Its process is gone if `removed`; otherwise it
   * ended, and its parent waits for it. */
  async #dropLaunch({ pid, parentPid, fresh, release, forked }: KernelLaunch<Image>, removed: boolean): Promise<void> {
    const host = this.#host, kernel = this.#kernel;
    try {
      fresh?.memoryLease.release();
      if (removed) {
        await host.programs.enterKernel(() => kernel.deactivateProcess(pid));
        host.childTakenBack(pid);
      } else if (forked?.child) {
        await this.#endedUnstarted(pid, forked.child.image);
      } else {
        if (!forked) host.childStarts(parentPid!, pid);
        await host.programs.enterKernel(() => kernel.finalizePendingChildTermination(pid));
      }
    } catch (error) {
      console.error(`[kernel-worker] giving up pid ${pid} failed: ${formatHostErrorDiagnostic(error)}`);
    } finally {
      release?.();
    }
  }

  // ── exec ──────────────────────────────────────────────────────────────────

  /** The program will not replace the one that runs. */
  async #dropReplacement({ pid, fresh, place, release }: KernelLaunch<Image>): Promise<void> {
    try {
      fresh?.memoryLease.release();
      await place?.rollback();
    } catch (error) {
      console.error(`[kernel-worker] giving up an exec of pid ${pid} failed: ${formatHostErrorDiagnostic(error)}`);
    } finally {
      release?.();
    }
  }

  /** The kernel committed the program in the place of what `pid` ran. Must not
   * yield before the old Workers are marked. */
  async #startReplacement(launch: KernelLaunch<Image>, group: number, secureExec: boolean): Promise<void> {
    const { pid, old, leaves } = launch;
    try {
      if (group === 0) await (leaves ? this.#leaveGroup(launch) : this.#replace(launch));
      else if (!leaves) await this.#joinGroup(launch, group);
      else {
        const { reservation: groupedExec } = launch.place!;
        await this.#host.grouped()!.exec({ ...launch.program!, pid, groupedExec, memoryGroup: group });
      }
      await this.#host.execed(pid, old);
    } catch (error) {
      this.#execFailed(pid, error);
    } finally {
      launch.release?.();
    }
  }

  /**
   * The kernel committed the exec and has told the old Workers to leave. No
   * message of theirs can arrive before this runs, so it must not yield before
   * they are marked.
   */
  #retireOldImage(pid: number, old: Image): { secureExec: boolean; mainLeaves: boolean; detached: boolean } {
    const host = this.#host, kernel = this.#kernel;
    host.timers.clear(pid, old);
    // An error of the discarded image must not end its replacement.
    this.#ignoreWorkersOf(pid, old);
    old.threaded = false;
    const { secureExec, retiredChannelOffsets, addressSpaceResult } =
      kernel.takeCommittedExecTransition(pid, old.memory);
    if (!kernel.prepareProcessForExec(pid, old.memory)) throw new Error(`Exec pid ${pid} changed generation during commit`);
    return { secureExec, mainLeaves: retiredChannelOffsets.has(old.channelOffset), detached: addressSpaceResult >= 0 };
  }

  #ignoreWorkersOf(pid: number, image: Image): void {
    const { intentionallyTerminated, threads } = this.#host;
    intentionallyTerminated.add(image.worker);
    for (const thread of threads.of(pid)) intentionallyTerminated.add(thread.worker);
  }

  /** The old image is gone and the new one cannot run: the process ends. */
  #execFailed(pid: number, error: unknown, detail = ""): void {
    const host = this.#host;
    const status = hostProcessFailureExitStatus("execTransitionFailed");
    try {
      host.lifecycle.reportHostDiagnostic({
        pid, status, source: "exec post-commit transition",
        message: `[exec] post-commit transition${detail} failed: ${formatHostErrorDiagnostic(error)}`,
      });
    } catch { /* a closed port must not keep the kernel from ending it */ }
    try { this.#kernel.notifyHostProcessCrashed(pid, "execTransitionFailed"); } catch { /* best effort */ }
    host.exited(pid, status);
  }

  /** Finish the exec of an image whose Worker the kernel may have refused. */
  async #handOver(pid: number, prepared: Prepared<Image>, hooks: StartHooks): Promise<"running" | "dead"> {
    const outcome = await this.#run(pid, prepared, hooks);
    this.#kernel.finishProcessExecHandoff(pid);
    return outcome;
  }

  /** Exec of an ordinary program by an ordinary program. */
  async #replace({ pid, old: oldImage, program, fresh }: KernelLaunch<Image>): Promise<void> {
    const host = this.#host, kernel = this.#kernel;
    const old = oldImage!;
    const { targetBytes: programBytes, targetModule: programModule, argv, envp } = program!;
    const { memory, memoryLease, layout } = fresh!;
    const { ptrWidth, channelOffset } = layout;
    let externrefs: ForkExternrefGeneration | undefined;
    let prepared: Prepared<Image> | undefined;
    let registered = false, published = false, released = false;
    try {
      const { secureExec, mainLeaves, detached } = this.#retireOldImage(pid, old);
      externrefs = host.externrefs.replaceGeneration(old.externrefGeneration);
      if (!detached) throw new Error("failed to detach the discarded address space");
      await host.programs.replaced(pid, old, mainLeaves);
      const signal = await retryKernelEntryResult(() => {
        const signal = kernel.finalizeExecHandoffTermination(pid);
        if (signal <= 0) {
          kernel.registerProcess(pid, memory, [channelOffset], { preserveProcessState: true, ptrWidth });
        }
        return signal;
      });
      if (signal > 0) {
        memoryLease.release();
        released = true;
        host.externrefs.releaseGeneration(externrefs);
        externrefs = undefined;
        await host.programs.exited(pid, signalExitStatus(signal), "signal", old);
        return;
      }
      registered = true;
      const startupPermit = createProcessWorkerStartupPermit();
      const { image, worker } = prepared = this.#prepare({
        kind: "exec", pid, programBytes, programModule, memoryLease, layout, channelOffset, secureExec, argv, externrefs,
        libraries: kernel.sharedLibraries.forProgram(programModule),
        init: { argv, env: envp, startupPermit },
        keep: { startupPermit },
      });
      host.threads.forgetModule(pid);
      host.publish(pid, image);
      published = true;
      await host.programs.succeeded(pid, old);
      // The Worker of the old image had its own listeners.
      host.listen(worker, pid);
      const outcome = await this.#handOver(pid, prepared, {
        failed: (error) => host.failStart(pid, worker, "exec post-commit transition", error),
      });
      if (outcome === "dead") {
        const signal = await retryKernelEntryResult(() => kernel.finalizeExecHandoffTermination(pid));
        await host.programs.exited(
          pid, signal > 0 ? signalExitStatus(signal) : 0, signal > 0 ? "signal" : "exit", image);
      }
    } catch (error) {
      prepared?.hostImports.close();
      if (externrefs) host.externrefs.releaseGeneration(externrefs);
      // A kernel trap can leave the commit point uncertain. Never return to
      // the caller: invalidate the old image and report a signal death.
      host.intentionallyTerminated.add(old.worker);
      try {
        kernel.prepareProcessForExec(pid, registered ? memory : old.memory);
      } catch { /* go on to end the process */ }
      if (prepared && !published) await host.endWorker(prepared.worker);
      // Its Worker was never started.
      if (!published && !released) await host.programs.abandoned(pid, { memory, memoryLease });
      if (published) await host.programs.succeeded(pid, old);
      this.#execFailed(pid, error);
    }
  }

  /**
   * Exec of an ordinary process into a memory group. The outgoing image
   * retires as for any exec. The incoming one then starts as a root of the
   * group with its executable already committed, as a spawned grouped child
   * does.
   */
  async #joinGroup({ pid, old: oldImage, program }: KernelLaunch<Image>, memoryGroup: number): Promise<void> {
    const host = this.#host, kernel = this.#kernel;
    const old = oldImage!;
    const { targetBytes, targetModule, argv, envp } = program!;
    let retired = false;
    const retire = async (): Promise<void> => {
      if (retired) return;
      retired = true;
      // Before its memory is released, so that nothing takes the pid for an
      // ordinary image any more.
      host.withdraw(pid, old);
      host.externrefs.releaseGeneration(old.externrefGeneration);
      await host.programs.succeeded(pid, old);
    };
    try {
      const { secureExec, mainLeaves, detached } = this.#retireOldImage(pid, old);
      if (!detached) throw new Error("failed to detach the discarded address space");
      await host.programs.replaced(pid, old, mainLeaves);
      const signal = await retryKernelEntryResult(() => kernel.finalizeExecHandoffTermination(pid));
      if (signal > 0) {
        await host.programs.exited(pid, signalExitStatus(signal), "signal", old);
        return;
      }
      // The group admits this exact committed image, constructs its backing
      // if this is its first launch, and starts the root Worker.
      await host.grouped()!.launch(pid, memoryGroup, targetBytes, targetModule, argv, envp, kernel.processLimits, secureExec, true, true);
      kernel.finishProcessExecHandoff(pid);
      await retire();
    } catch (error) {
      // The group filled or was sealed after the decision, or the host
      // failed.
      host.intentionallyTerminated.add(old.worker);
      try { kernel.prepareProcessForExec(pid, old.memory); } catch { /* go on to end the process */ }
      try { await retire(); } catch { /* the end below still reports */ }
      this.#execFailed(pid, error, " into a memory group");
    }
  }

  /**
   * Exec of a program that has no grouped build, by a member of a group. The
   * kernel stops the grouped image's Workers, the new image starts as an
   * ordinary one in the same process, and the old one leaves its group.
   */
  async #leaveGroup({ pid, program, fresh }: KernelLaunch<Image>): Promise<void> {
    const host = this.#host, kernel = this.#kernel;
    const { targetBytes: programBytes, targetModule: programModule, argv, envp } = program!;
    const { memory, memoryLease, layout } = fresh!;
    const { ptrWidth, channelOffset } = layout;
    const session = host.grouped()!;
    let superseded: ReturnType<GroupedSessionRuntime["supersede"]>;
    let externrefs: ForkExternrefGeneration | undefined;
    let prepared: Prepared<Image> | undefined;
    let published = false;
    try {
      // Before any message of an old Worker is delivered.
      superseded = session.supersede(pid);
      if (!superseded) throw new Error(`Exec pid ${pid} lost its grouped image during commit`);
      const { secureExec } = await kernel.supersedeMemoryGroupImageForExec(pid);
      const signal = await retryKernelEntryResult(() => kernel.finalizeExecHandoffTermination(pid));
      if (signal > 0) {
        // The grouped image retires, and its exit is published, as a group's.
        memoryLease.release();
        superseded.restore();
        host.exited(pid, signalExitStatus(signal));
        return;
      }
      await retryKernelEntryResult(() => kernel.registerProcess(
        pid, memory, [channelOffset], { preserveProcessState: true, ptrWidth }));
      externrefs = host.externrefs.startGeneration(pid);
      const { image, worker } = prepared = this.#prepare({
        kind: "exec", pid, programBytes, programModule, memoryLease, layout, channelOffset, secureExec, argv, externrefs,
        libraries: kernel.sharedLibraries.forProgram(programModule),
        init: { argv, env: envp },
      });
      host.threads.forgetModule(pid);
      host.publish(pid, image);
      published = true;
      // The ordinary image owns the pid now, so the grouped one can leave
      // its group without touching that.
      await superseded.retire();
      host.listen(worker, pid);
      const outcome = await this.#handOver(pid, prepared, {
        failed: (error) => host.failStart(pid, worker, "exec post-commit transition", error),
      });
      if (outcome === "dead") {
        const signal = await retryKernelEntryResult(() => kernel.finalizeExecHandoffTermination(pid));
        await host.programs.exited(
          pid, signal > 0 ? signalExitStatus(signal) : 0, signal > 0 ? "signal" : "exit", image);
      }
    } catch (error) {
      prepared?.hostImports.close();
      if (externrefs) host.externrefs.releaseGeneration(externrefs);
      if (!published) await host.programs.abandoned(pid, { memory, memoryLease });
      if (session.has(pid)) superseded?.restore();
      this.#execFailed(pid, error, " out of a memory group");
    }
  }

  // ── fork and vfork ────────────────────────────────────────────────────────

  /**
   * What the child of `parent` takes over, and where it goes on. The parent's
   * calling thread waits meanwhile.
   */
  #child(
    kind: "fork" | "vfork", pid: number, parent: Image, { continuation, root }: ForkLaunch,
    place: Pick<Start, "memoryLease" | "channelOffset" | "secureExec">,
    replay: ForkReplayGateCoordinator, init: Partial<CentralizedWorkerInitMessage>, keep: Start["keep"] = {},
  ): Child<Image> {
    const host = this.#host;
    const { programBytes, programModule, layout, argv } = parent;
    const { generation: externrefs } = host.externrefs.forkGenerationFromContinuation(
      parent.externrefGeneration, pid, parent.memory, parent.ptrWidth, continuation);
    const prepared = this.#prepare({
      kind, pid, programBytes, programModule, layout, argv, externrefs, ...place,
      libraries: kind === "vfork"
        // It runs on the parent's memory and loader state.
        ? parent.libraries
        : this.#kernel.sharedLibraries.forFork(programModule, parent.libraries),
      init: {
        isForkChild: true,
        forkBufAddr: continuation,
        forkReplayGate: replay.gate,
        forkChildThreadFnPtr: root?.function,
        forkChildThreadArgPtr: root?.argument,
        ...init,
      },
      keep,
    });
    return { ...prepared, externrefs };
  }

  /** The program that waits in `fork`, unless another thread of it execed. */
  #forkingParent({ pid, parentPid }: KernelLaunch<Image>, mode: number): Image {
    const host = this.#host;
    host.childStarts(parentPid!, pid);
    host.lifecycle.traceVforkMechanism("dispatch", `mode=${mode} parent=${parentPid} child=${pid}`);
    const parent = host.images.get(parentPid!);
    if (parent === undefined) throw new Error(`Pid ${parentPid} ended while it forked`);
    return parent;
  }

  /** Register a child's memory, and share with it what the parent shares. */
  async #registerChild(
    { pid, parentPid }: KernelLaunch<Image>, memory: WebAssembly.Memory, channelOffset: number,
    options: Parameters<CentralizedKernelWorker["registerProcess"]>[3],
  ): Promise<{ secureExec: boolean }> {
    const kernel = this.#kernel;
    await retryKernelEntryResult(() => kernel.registerProcess(pid, memory, [channelOffset], options));
    await retryKernelEntryResult(() => kernel.inheritProcessSharedMappings(parentPid!, pid));
    return { secureExec: await retryKernelEntryResult(() => kernel.processSecureExec(pid)) };
  }

  /** Whether the child ended while its Worker could not run yet, as a stopped
   * one can. Its parent then waits for it. */
  async #endedOnTheWay({ pid, forked }: KernelLaunch<Image>): Promise<boolean> {
    if (!forked!.child || await retryKernelEntryResult(() => this.#kernel.isProcessExecutionActive(pid))) return false;
    await this.#endedUnstarted(pid, forked!.child.image);
    return true;
  }

  /** Give back what the launch of a child made. */
  async #abandonForked({ pid, forked }: KernelLaunch<Image>, made: ProcessGenerationOwnership, error: unknown): Promise<void> {
    const host = this.#host;
    const { replay, child } = forked!;
    replay.cancel(error);
    child?.hostImports.close();
    if (child) child.image.borrows = undefined;
    await host.programs.abandoned(pid, child?.image ?? made);
    if (child) host.externrefs.releaseGeneration(child.externrefs);
  }

  /** Make the child of a `fork`. Resolves once it stands where its parent
   * forked, or has ended. */
  async #fork(id: number, launch: KernelLaunch<Image>): Promise<boolean> {
    const host = this.#host, kernel = this.#kernel;
    const { pid, parentPid } = launch;
    launch.release = host.admit("a fork process Worker");
    const parent = this.#forkingParent(launch, PROCESS_FORK_MODE_FORK);
    const details = await retryKernelEntryResult(() => kernel.forkLaunch(id));
    await host.startDelay();
    const before = host.tracing() ? host.memories().live : undefined;
    // The calling thread stays parked in fork while this waits for room. The
    // child owns its copy before the next yield: an exec by another thread can
    // replace the parent's image from then on.
    const memoryLease = await host.memories().forkClone(parent.memory, parent.ptrWidth, parent.layout.maximumPages, () => {
      if (host.images.get(parentPid!) !== parent) throw new Error(`Pid ${parentPid} replaced its image while it forked`);
    });
    const { memory } = memoryLease;
    if (before) {
      host.lifecycle.traceVforkMechanism("fork_prepared",
        `mode=${PROCESS_FORK_MODE_FORK} parent=${parentPid} child=${pid} memory_identity=${
          memory === parent.memory ? "same" : "distinct"} live_memory_delta=${host.memories().live.memories - before.memories}`);
    }
    const { channelOffset } = parent.layout;
    const replay = new ForkReplayGateCoordinator(`fork child pid=${pid}`);
    const forked: Forked<Image> = launch.forked = { parent, replay };
    try {
      prepareChannel(memory, channelOffset);
      const { secureExec } = await this.#registerChild(launch, memory, channelOffset, { ptrWidth: parent.ptrWidth });
      if (!await retryKernelEntryResult(() => kernel.isProcessExecutionActive(pid))) {
        await this.#abandonForked(launch, { memory, memoryLease }, new Error(`Fork child ${pid} ended`));
        return true;
      }
      const { image, worker } = forked.child = this.#child("fork", pid, parent, details,
        { memoryLease, channelOffset, secureExec }, replay, {
          forkMode: PROCESS_FORK_MODE_FORK,
          // A vfork child's capture root lives in its own slot, not the copied
          // process anchor (which still names the parked parent's root).
          forkLaunchRootFromCaller: parent.borrows !== undefined,
        });
      host.publish(pid, image);
      observeForkReplayWorker(replay, worker, pid, () => host.images.get(pid) === image, true);
      host.listen(worker, pid);
      const outcome = await this.#run(pid, forked.child, {
        // The parent is still parked in fork(): fail the fork itself rather
        // than return a child that never ran.
        refused: (error) => replay.cancel(new ForkReplayWorkerStartupError(
          `Fork child ${pid} Worker could not start: ${formatHostErrorDiagnostic(error)}`, { cause: error })),
        canceled: () => replay.cancel(new Error(`Fork child ${pid} launch was cancelled before replay readiness`)),
        failed: () => true,
      });
      if (outcome === "dead") {
        replay.cancel(new Error(`Fork child ${pid} exited before Worker launch`));
        await this.#endedUnstarted(pid, image);
        return true;
      }
      await replay.waitUntilReady();
      return true;
    } catch (error) {
      if (await waitForForkReplayRetirement(replay, error) || await this.#endedOnTheWay(launch)) return true;
      await this.#abandonForked(launch, { memory, memoryLease }, error);
      throw error;
    }
  }

  /**
   * Start the child of a `vfork` in its parent's memory. Resolves once it
   * stands where its parent called, or to false if it ran but did not get
   * there. Rejects only while the child cannot have touched the memory.
   */
  async #vfork(id: number, launch: KernelLaunch<Image>): Promise<boolean> {
    const host = this.#host, kernel = this.#kernel;
    const { lifecycle } = host;
    const { pid, parentPid } = launch;
    launch.release = host.admit("a vfork process Worker");
    const parent = this.#forkingParent(launch, PROCESS_FORK_MODE_VFORK);
    const details = await retryKernelEntryResult(() => kernel.forkLaunch(id));
    const slot = details.slot!;
    // The kernel lent the slot to the program that asked.
    if (host.images.get(parentPid!) !== parent) throw new Error(`Pid ${parentPid} replaced its image while it forked`);
    const { memory, ptrWidth } = parent;
    const before = host.tracing() ? host.memories().live : undefined;
    const memoryLease = parent.memoryLease.retainAlias();
    const after = before && host.memories().live;
    // Its save buffer lies where any thread's does, before its channel.
    const channelOffset = slot.address + PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE * WASM_PAGE_SIZE;
    const ownPrefix = channelOffset - FORK_SAVE_BUFFER_SIZE, parentControl = parent.channelOffset - FORK_SAVE_BUFFER_SIZE;
    const replay = new ForkReplayGateCoordinator(`vfork child pid=${pid}`);
    const forked: Forked<Image> = launch.forked = { parent, replay };
    try {
      const { secureExec } = await this.#registerChild(
        launch, memory, channelOffset, { ptrWidth, borrowedAddressSpace: true });
      if (!await retryKernelEntryResult(() => kernel.isProcessExecutionActive(pid))) {
        await this.#abandonForked(launch, { memory, memoryLease }, new Error(`Vfork child ${pid} ended`));
        await retryKernelEntryResult(() => kernel.finalizePendingChildTermination(pid));
        this.#launches.delete(id);
        host.programs.launchFact({ kind: PROGRAM_CONTROL.facts.returned, program: id, a: 1 });
        return false;
      }
      const { image, worker } = forked.child = this.#child("vfork", pid, parent, details,
        { memoryLease, channelOffset, secureExec }, replay, {
          forkMode: PROCESS_FORK_MODE_VFORK,
          forkMemoryOwnership: "borrowed",
          forkOwnerControlAddr: parentControl,
          forkPrivatePrefixAddr: ownPrefix,
          forkPrivatePrefixBytes: slot.prefixBytes,
          forkScratchAddr: slot.address,
          forkScratchBytes: slot.scratchBytes,
        }, { borrows: id });
      if (before && after) {
        lifecycle.traceVforkMechanism("vfork_prepared",
          `mode=1 parent=${parentPid} child=${pid} memory_identity=${image.memory === memory ? "same" : "distinct"
          } live_memory_delta=${after.memories - before.memories} alias_delta=${after.users - before.users
          } parent_channel=${parent.channelOffset} child_channel=${channelOffset} owner_control=${parentControl} `
          + `child_prefix=${ownPrefix} scratch=${slot.address} `
          + `externref_parent=${parent.externrefGeneration.id} externref_child=${image.externrefGeneration.id}`);
      }
      host.publish(pid, image);
      observeForkReplayWorker(replay, worker, pid, () => host.images.get(pid) === image);
      host.listen(worker, pid);
      // A shutdown can end the child from here on, although the parent's call
      // goes on waiting for it.
      launch.release();
      const outcome = await this.#run(pid, forked.child, {
        starting: () => {
          forked.touched = true;
          lifecycle.traceVforkMechanism("child_may_access_memory", `parent=${parentPid} child=${pid}`);
        },
        // A Worker can come to life before its constructor throws, and then it
        // uses the memory.
        refused: (error) => {
          forked.unproven = error;
          replay.cancel(error);
          lifecycle.traceVforkMechanism("worker_start_failed", `parent=${parentPid} child=${pid}`);
        },
        canceled: () => replay.cancel(new Error(`Vfork child ${pid} launch was cancelled`)),
        failed: () => true,
      });
      if (outcome === "dead") {
        replay.cancel(new Error(`Vfork child ${pid} exited before Worker launch`));
        await this.#endedUnstarted(pid, image);
        return false;
      }
      await replay.waitUntilReady();
      return true;
    } catch (error) {
      if (!forked.touched) {
        if (await this.#endedOnTheWay(launch)) return false;
        await this.#abandonForked(launch, { memory, memoryLease }, error);
        throw error;
      }
      const { image } = forked.child!;
      if (forked.unproven !== undefined) this.memoryReturned(image, false);
      else await host.programs.failed(pid, image, "workerStartupFailed", hostProcessFailureExitStatus("workerStartupFailed"));
      return false;
    }
  }

  /** `image` is gone. If it was a `vfork` child on its parent's memory, the
   * kernel now lets the parent go on, unless it is not `exact`: then nobody
   * knows whether something of the child still uses that memory. */
  memoryReturned(image: Image, exact: boolean, cause?: unknown): void {
    const id = image.borrows;
    if (id === undefined) return;
    image.borrows = undefined;
    const { pid, parentPid, forked } = this.#launches.get(id)!;
    if (exact) {
      this.#launches.delete(id);
      const { traceVforkMechanism } = this.#host.lifecycle;
      traceVforkMechanism("exact_teardown", `child_channel=${image.channelOffset}`);
      traceVforkMechanism("parent_released", `parent=${parentPid} child=${pid}`);
    } else {
      forked!.unproven ??= cause ?? new Error(`vfork child ${pid} ended without an exact Worker quiescence fence`);
    }
    this.#host.programs.launchFact({ kind: PROGRAM_CONTROL.facts.returned, program: id, a: exact ? 1 : 0 });
  }

  /** Nobody knows whether `vfork` child `childPid` still uses the memory of its
   * parent: end both. `parentPid` is 0 if that runs on other memory by now. */
  async #contain({ parent, child, unproven }: Forked<Image>, childPid: number, parentPid: number): Promise<void> {
    const host = this.#host;
    const status = hostProcessFailureExitStatus("addressSpaceContained");
    host.lifecycle.reportHostDiagnostic({
      pid: parentPid || childPid, status, source: "vfork address-space containment",
      message: `[vfork] containing shared address space after ambiguous child teardown for pid=${childPid}: ${
        formatHostErrorDiagnostic(unproven)}`,
    });
    const both = [[childPid, child!.image], [parentPid, parent]] as const;
    for (const [pid, image] of both) {
      if (host.images.get(pid) === image) await host.programs.failed(pid, image, "addressSpaceContained", status);
    }
    if (both.some(([pid, image]) => host.images.get(pid) === image)) {
      host.fatal(new Error(
        `could not contain ambiguous vfork address space for parent=${parentPid} child=${childPid}`, { cause: unproven }));
    }
  }
}
