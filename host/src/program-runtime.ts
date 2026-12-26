/**
 * Everything a kernel worker entry needs to run programs: the images that run
 * now, their Workers and threads, how they start (program-launcher.ts), what
 * their Workers say (program-worker-events.ts) and how they end
 * (program-driver.ts). Node and the browser use the same; what differs between
 * them is `ProgramPlatform`.
 */
import type { WorkerHandle } from "./worker-adapter";
import type { DeferredWorkerHandle } from "./deferred-worker-handle";
import type { PreparedExecLaunchPlan, PreparedExecLaunchRequest } from "./exec-target";
import { spawnFailureMessage } from "./exec-target";
import { ForkExternrefProcessOwner } from "./fork-externref-process-owner";
import { ForkHostImportOwnerRuntime, type ForkHostImportOwnerWorker } from "./fork-host-import-runtime";
import { retireForkReplayWorker } from "./fork-replay-gate";
import { PROCESS_FORK_MODE_VFORK } from "./generated/abi";
import type { GroupedSessionRuntime } from "./grouped-session-runtime";
import type { HostDiagnostic } from "./host-diagnostic";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { retryKernelEntryResult, retryKernelEntryResultForGeneration } from "./kernel-entry-retry";
import type { CentralizedKernelWorker, ForkLaunchRequest, CentralizedKernelCallbacks } from "./kernel-worker";
import type { PtyOutputMessage } from "./kernel-protocol-shared";
import type { MemoryGroupLaunch } from "./memory-group-launch";
import { OwnedJobs } from "./owned-jobs";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "./process-generation-observation";
import {
  createProcessLifecycle, prepareProcessPty, type ProcessLifecycleOutboundMessage,
} from "./process-lifecycle";
import type { ProcessMemories } from "./process-memories";
import { ProcessMemoryCreatorGate } from "./process-memory-creator-gate";
import type { ProcessMetadataEntry } from "./process-metadata-entry";
import { ProgramDriver } from "./program-driver";
import { ProgramLauncher, type LaunchedImage } from "./program-launcher";
import { programWorkerEvents } from "./program-worker-events";
import { RootfsSnapshotGate } from "./rootfs-snapshot-gate";
import { ThreadWorkers, type ThreadWorker } from "./thread-workers";
import { VforkAddressSpaceBusyError, VforkLifetimeCoordinator } from "./vfork-lifetime";
import { VmInterruptTimerManager } from "./vm-interrupt-timer";
import type { CentralizedThreadInitMessage, CentralizedWorkerInitMessage } from "./worker-protocol";
import { prepareProcessWorkerAbsence } from "./worker-quiescence";

/** What the runtime tells the main thread. */
export type ProgramMessage =
  | ProcessLifecycleOutboundMessage
  | PtyOutputMessage
  | { type: "proc_event"; kind: "spawn"; pid: number; ppid: number }
  | { type: "proc_event"; kind: "exec"; pid: number }
  | { type: "process_generation_event"; event: ProcessGenerationEventData }
  | {
    type: "destroy_progress";
    event: { phase: "terminating" | "draining"; completed: number; total: number; totalProvisional: boolean };
  };

/** A main thread's request for a program. */
export interface SpawnRequest {
  readonly requestId: number;
  readonly programBytes?: ArrayBuffer;
  readonly programPath?: string;
  readonly argv: ProcessMetadataEntry[];
  readonly cwd?: string;
  readonly uid?: number;
  readonly gid?: number;
  readonly pty?: boolean;
  readonly ptyRows?: number;
  readonly ptyCols?: number;
  readonly stdin?: Uint8Array | ArrayBuffer;
  readonly maxAddr?: number;
  /** Fewer or more pages of memory than the machine gives a program. */
  readonly maxPages?: number;
  readonly memoryGroup?: MemoryGroupLaunch;
  readonly ownedJob?: { readonly id: string; readonly timeoutMs: number };
}

export interface ProgramPlatform<Image extends LaunchedImage> {
  /** Read on every use: a host creates these after this record. */
  kernel(): CentralizedKernelWorker;
  memories(): ProcessMemories;
  grouped(): GroupedSessionRuntime | undefined;
  createWorker(init: CentralizedWorkerInitMessage | CentralizedThreadInitMessage): WorkerHandle;
  post(message: ProgramMessage): void;
  publishExit(pid: number, image: Image | undefined, status: number): void;
  /** The fields only this host keeps with an image. */
  imageFields(): Omit<Image, keyof LaunchedImage>;
  /** Whether a Worker that the engine ended is known to have stopped. */
  readonly terminationProvesQuiescence: boolean;
  /**
   * How long to wait after ending a Worker before its memory counts as unused.
   * `thread` says that it ran a pthread, `fenced` that it said it was done.
   */
  settleMs?(image: Image | undefined, thread: boolean, fenced: boolean): number;
  /** What a program that is about to start has to wait for, if anything. */
  startDelay?(): Promise<void> | undefined;
  /** Drop what refers to the image's memory outside its Workers. */
  releaseViews?(pid: number, image: Image): Promise<boolean>;
  /** More about a program that failed, for the person who reads about it. */
  failureContext?(pid: number): string;
  /** Whether to report on vfork's mechanism. */
  tracing(): boolean;
  /** Whether a test set this variable to `once` for the whole machine. */
  wantsTestFault(variable: string): boolean;
  /** The kernel can no longer be trusted. */
  fatal(error: Error): void;
}

export class ProgramRuntime<Image extends LaunchedImage = LaunchedImage> {
  /** The images that run now, by pid. */
  readonly images = new Map<number, Image>();
  /** Workers the host ended, or told to leave. Their end is not a failure. */
  readonly intentionallyTerminated = new WeakSet<object>();
  /** The terminal of a pid that has one. */
  readonly terminals = new Map<number, number>();
  /** Workers that were ended and may not have stopped yet. */
  readonly #endingWorkers = new Set<Promise<void>>();
  /** Closes when the machine shuts down. */
  readonly creators = new ProcessMemoryCreatorGate();
  /** Keeps programs from starting while the filesystem is copied. */
  readonly snapshotGate = new RootfsSnapshotGate();
  readonly vforkLifetimes = new VforkLifetimeCoordinator<Image>();
  readonly timers = new VmInterruptTimerManager<Image>((pid) => this.images.get(pid));
  readonly observations: ProcessGenerationObservations;
  readonly lifecycle: ReturnType<typeof createProcessLifecycle<Image>>;
  readonly programs: ProgramDriver<Image>;
  readonly threads: ThreadWorkers<Image>;
  readonly jobs: OwnedJobs;
  readonly #launcher: ProgramLauncher<Image>;
  readonly #platform: ProgramPlatform<Image>;
  readonly #externrefs = new ForkExternrefProcessOwner();
  readonly #forkHostImports = new ForkHostImportOwnerRuntime(this.#externrefs);
  readonly #forkHostImportsByWorker = new WeakMap<object, ForkHostImportOwnerWorker>();
  #observing = false;

  constructor(platform: ProgramPlatform<Image>) {
    this.#platform = platform;
    const { images, intentionallyTerminated, vforkLifetimes, timers } = this;
    const kernel = () => platform.kernel();
    const observations = this.observations = new ProcessGenerationObservations(
      (event) => platform.post({ type: "process_generation_event", event }));
    const lifecycle = this.lifecycle = createProcessLifecycle<Image>({
      post: (message) => platform.post(message),
      isVforkMechanismTraceEnabled: () => platform.tracing(),
      vforkLifetimes,
      vmInterruptTimers: timers,
      kernel,
      processes: images,
      forkHostImportsByWorker: this.#forkHostImportsByWorker,
    });
    const reportDiagnostic = (diagnostic: HostDiagnostic) => lifecycle.reportHostDiagnostic(diagnostic);
    this.programs = new ProgramDriver<Image>({
      kernel,
      current: (pid) => images.get(pid),
      takeThreads: (pid) => this.threads.take(pid),
      onEnding: (pid, image, done) => {
        timers.clear(pid, image);
        if (image.worker !== undefined && retireForkReplayWorker(image.worker, done)) {
          // Replay cancellation can wake guest glue before the queued Rust
          // retirement wake sets its marker. The exit already owns this exact
          // child; its fence listeners stay without diagnosing a second crash.
          intentionallyTerminated.add(image.worker);
        }
      },
      publishExit: (pid, image, status) => platform.publishExit(pid, image, status),
      endWorker: async (_pid, image, thread, fenced) => {
        if (thread === undefined) return this.#endWorker(image.worker, platform.settleMs?.(image, false, fenced));
        const { worker, termination } = thread as ThreadWorker;
        await (termination ?? this.#endWorker(worker, platform.settleMs?.(undefined, true, fenced)));
      },
      // A launch that got no further than its memory showed nothing.
      releaseViews: (pid, image) =>
        image.worker === undefined || !platform.releaseViews || platform.releaseViews(pid, image),
      forget: (pid, image) => {
        this.#withdraw(pid, image);
        this.terminals.delete(pid);
      },
      onEnded: (pid, image, { exact, reason, retained }) => {
        if (retained === undefined && image.externrefGeneration) {
          this.#externrefs.releaseGeneration(image.externrefGeneration);
        }
        if (reason !== undefined) {
          lifecycle.completeVforkGenerationTeardown(image, exact, reason, retained?.error
            ?? new Error(`vfork child ${pid} ended without an exact Worker quiescence fence`));
        }
      },
      onDetached: (pid) => this.jobs.detached(pid),
      onShutdownProgress: (completed, total, forced) => platform.post({
        type: "destroy_progress",
        event: { phase: forced ? "terminating" : "draining", completed, total, totalProvisional: !forced },
      }),
      launch: (effect) => this.#launcher.launch(effect),
      observations,
      reportDiagnostic,
    });
    const shared = {
      kernel,
      intentionallyTerminated,
      observations,
      dispatchForkHostImport: lifecycle.dispatchForkHostImport,
      handleVmInterruptTimer: lifecycle.handleVmInterruptTimer,
      programs: this.programs,
      reportDiagnostic,
    };
    this.threads = new ThreadWorkers<Image>({
      ...shared,
      images,
      createWorker: (init) => platform.createWorker(init),
      endWorker: (worker) => this.#endWorker(worker, platform.settleMs?.(undefined, true, true)),
      terminationProvesQuiescence: platform.terminationProvesQuiescence,
      forkHostImports: () => this.#forkHostImports,
      bindForkHostImports: lifecycle.bindForkHostImports,
    });
    const events = programWorkerEvents<Image>({
      ...shared,
      current: (pid) => images.get(pid),
      vforkPhase: (image) => vforkLifetimes.phaseForChild(image),
      traceVfork: lifecycle.traceVforkMechanism,
      failureContext: platform.failureContext && ((pid) => platform.failureContext!(pid)),
    });
    this.#launcher = new ProgramLauncher<Image>({
      kernel,
      images,
      memories: () => platform.memories(),
      startDelay: () => platform.startDelay?.(),
      grouped: () => platform.grouped(),
      programs: this.programs,
      threads: this.threads,
      vforkLifetimes,
      externrefs: this.#externrefs,
      forkHostImports: this.#forkHostImports,
      timers,
      lifecycle,
      intentionallyTerminated,
      createWorker: (init) => platform.createWorker(init),
      endWorker: (worker) => this.#endWorker(worker),
      complete: (image) => ({ ...image, ...platform.imageFields() }) as Image,
      publish: (pid, image) => this.#publish(pid, image),
      withdraw: (pid, image) => { if (images.get(pid) === image) this.#withdraw(pid, image); },
      listen: events.listen,
      failStart: (pid: number, worker: DeferredWorkerHandle, source, error) => events.failStart(pid, worker, source, error),
      admit: (operation) => this.creators.acquire(operation).release,
      childStarts: (parentPid, childPid) => this.#announceChild(parentPid, childPid),
      childTakenBack: (childPid) => this.#childTakenBack(childPid),
      exited: (pid, status) => this.exited(pid, status),
      fatal: (error) => platform.fatal(error),
      wantsTestFault: (variable) => platform.wantsTestFault(variable),
      tracing: () => platform.tracing(),
    });
    this.jobs = new OwnedJobs((pid) => {
      // A committed child can still be awaiting its Worker; let launch settle first.
      if (images.has(pid) || platform.grouped()?.has(pid)) kernel().signalProcess(pid, 9);
    }, 256 * 1024, (family) => kernel().reapOwnedJobExitedProcesses(family), (error) => {
      platform.fatal(error instanceof Error ? error : new Error(String(error)));
    });
  }

  /** Report every start and end of an image to the main thread. */
  observe(): void {
    this.#observing = true;
    this.observations.enable();
  }

  /** `image` runs as `pid` from now on, and replaces what did. */
  #publish(pid: number, image: Image): void {
    this.programs.launched(pid);
    // Prepare before the Worker can start. Only this exact handle may later
    // prove that no main realm ever existed.
    prepareProcessWorkerAbsence(image, () => this.observations.mainAbsent(image));
    const replaced = this.images.get(pid);
    this.images.set(pid, image);
    const { sharedLibraries, wasmModules } = this.#platform.kernel();
    if (replaced) sharedLibraries.released(replaced.libraries);
    if (replaced && replaced.programModule !== image.programModule) wasmModules.released(replaced.programModule);
    if (!this.#observing) return;
    // Correlation is never lifecycle authority. An unauthenticated observation
    // stays absent; it must not change the existing admission.
    try {
      this.observations.admit(pid, image, this.#externrefs.generationId(image.externrefGeneration));
    } catch { /* no authenticated observation */ }
  }

  #withdraw(pid: number, image: Image): void {
    this.images.delete(pid);
    const { sharedLibraries, wasmModules } = this.#platform.kernel();
    // Restarts the module's retention window from here.
    wasmModules.released(image.programModule);
    sharedLibraries.released(image.libraries);
    this.threads.forgetModule(pid);
  }

  async #endWorker(worker: WorkerHandle, settleMs = 0): Promise<void> {
    this.intentionallyTerminated.add(worker);
    this.#forkHostImportsByWorker.get(worker)?.close();
    // The Worker supervisor owns the Worker and terminates it only once it
    // holds no in-thread kernel lock (host/src/worker-supervisor.ts).
    const ending = (async () => {
      await worker.terminate().catch((error) => {
        console.warn(`[kernel-worker] Worker termination failed: ${String(error)}`);
      });
      if (settleMs > 0) await new Promise((resolve) => setTimeout(resolve, settleMs));
    })();
    this.#endingWorkers.add(ending);
    void ending.finally(() => this.#endingWorkers.delete(ending));
    await ending;
  }

  /** Whether no program runs and nothing of an ended one is left. */
  get idle(): boolean {
    return this.images.size === 0 && this.programs.endingCount === 0 && this.#endingWorkers.size === 0;
  }

  /** End every program. Resolves to whether nothing is left of any. */
  async shutdown(): Promise<boolean> {
    const { programs, threads, images } = this;
    const retained = await programs.shutdown(images);
    // A thread can outlive its program.
    await Promise.all(threads.all().map(({ worker, termination }) =>
      termination ?? this.#endWorker(worker, this.#platform.settleMs?.(undefined, true, false))));
    while (programs.endingCount > 0 || this.#endingWorkers.size > 0) {
      await Promise.allSettled([programs.settled(), ...this.#endingWorkers]);
    }
    this.timers.clearAll();
    threads.clear();
    this.terminals.clear();
    return retained === 0 && images.size === 0;
  }

  /** End every Worker without asking a kernel that can no longer be trusted. */
  terminateAll(): void {
    for (const { worker } of [...this.images.values(), ...this.threads.all()]) {
      this.intentionallyTerminated.add(worker);
      void worker.terminate().catch(() => {});
    }
  }

  /** The kernel recorded that `pid` ended. */
  exited(pid: number, status: number): void {
    if (this.#platform.grouped()?.exit(pid, status)) return;
    void this.programs.exited(pid, status);
  }

  /** Start a program for the main thread, and answer it. */
  async spawn(request: SpawnRequest, env: ProcessMetadataEntry[]): Promise<void> {
    try {
      await this.creators.run("a host-spawned process Worker", () => this.#spawn(request, env));
    } catch (error) {
      this.lifecycle.respondError(request.requestId, formatHostErrorDiagnostic(error));
    }
  }

  async #spawn(request: SpawnRequest, env: ProcessMetadataEntry[]): Promise<void> {
    const { lifecycle, jobs } = this;
    const { ownedJob, stdin, maxPages } = request;
    let created: number | undefined;
    let endMutation: (() => void) | undefined;
    try {
      endMutation = this.snapshotGate.beginMutation("spawn a process");
      const { processLimits } = this.#platform.kernel();
      const pid = await this.#launcher.first({
        ...request,
        env,
        limits: maxPages === undefined ? processLimits : { ...processLimits, maximumPages: maxPages },
        terminal: request.pty === true,
        created: (pid) => {
          created = pid;
          if (ownedJob) jobs.create(ownedJob.id, pid, ownedJob.timeoutMs);
        },
        connect: async (pid) => {
          const kernel = this.#platform.kernel();
          if (request.pty) {
            this.terminals.set(pid, await prepareProcessPty(kernel, pid, request, (message) => this.#platform.post(message)));
            return;
          }
          // Descriptor 0 becomes a kernel pipe the host writes into, so
          // children that inherit it share the stream (and read offset) as
          // POSIX requires.
          await retryKernelEntryResult(() => kernel.installHostStdinPipe(pid));
          if (stdin) kernel.setStdinData(pid, stdin instanceof Uint8Array ? stdin : new Uint8Array(stdin));
        },
      });
      lifecycle.respond(request.requestId, pid);
    } catch (error) {
      if (created !== undefined && !this.images.has(created)) jobs.abandon(created);
      lifecycle.respondError(request.requestId, spawnFailureMessage(error, request.programPath));
    } finally {
      endMutation?.();
    }
  }

  /** End `pid` for the main thread, and answer it. */
  async terminate({ requestId, pid, status }: { requestId: number; pid: number; status: number }): Promise<void> {
    const { lifecycle } = this;
    const kernel = this.#platform.kernel();
    if (this.#platform.grouped()?.has(pid)) {
      await retryKernelEntryResult(() => kernel.signalProcess(pid, 9));
      return lifecycle.respond(requestId, true);
    }
    const result = await this.programs.terminate(pid, status);
    if (result?.retained) {
      return lifecycle.respondError(requestId, `failed to detach exact process generation for pid ${pid}`);
    }
    if (result === undefined) {
      try {
        kernel.unregisterProcess(pid);
      } catch (error) {
        return lifecycle.respondError(
          requestId, `failed to unregister unknown pid ${pid}: ${formatHostErrorDiagnostic(error)}`);
      }
      this.threads.forgetModule(pid);
      this.terminals.delete(pid);
    }
    lifecycle.respond(requestId, true);
  }

  /** What the kernel worker asks its host to start and end. */
  callbacks(): Pick<
    CentralizedKernelCallbacks,
    | "onFork" | "onExec" | "onGroupedExec" | "onGroupedFork" | "onGroupedClone" | "onLaunch"
    | "onChildLaunchRolledBack" | "onClone" | "onThreadExit" | "onExit"
  > {
    const { creators } = this;
    const grouped = () => this.#platform.grouped()!;
    const exec = (request: PreparedExecLaunchRequest) => this.#exec(request);
    return {
      onFork: (request) => this.#fork(request),
      onExec: exec,
      onGroupedExec: exec,
      onGroupedFork: (request) => creators.run("a grouped fork Worker", () => {
        this.#announceChild(request.parentPid, request.childPid);
        return grouped().fork(request);
      }),
      onGroupedClone: (request) => creators.run("a grouped pthread Worker", () => grouped().clone(request)),
      onLaunch: () => this.programs.poll(),
      onChildLaunchRolledBack: (childPid) => this.#childTakenBack(childPid),
      onClone: (attachment) => creators.run("a pthread Worker", () => this.threads.launch(attachment)),
      onThreadExit: (pid, tid) => this.#platform.grouped()?.threadExit(pid, tid) ?? false,
      onExit: (pid, status) => this.exited(pid, status),
    };
  }

  /** The kernel has removed a child that did not start. */
  #childTakenBack(childPid: number): void {
    this.programs.launched(childPid);
    // A retained Worker still blocks completion until its exact generation
    // has detached.
    if (this.images.has(childPid)) return;
    this.jobs.exited(childPid, 127);
    this.jobs.detached(childPid);
  }

  /** Tell the job of `parentPid` and the main thread about its child. */
  #announceChild(parentPid: number, childPid: number): void {
    this.jobs.inherit(parentPid, childPid);
    this.#platform.post({ type: "proc_event", kind: "spawn", pid: childPid, ppid: parentPid });
  }

  #fork(request: ForkLaunchRequest): Promise<number[]> {
    const { parentPid, childPid, mode, parentMemory, continuation, borrowedReplay } = request;
    const { lifecycle } = this;
    // Announce the child only once it may be made: a terminal refusal has no
    // child to publish or to report as exited.
    const announce = () => {
      this.#announceChild(parentPid, childPid);
      lifecycle.traceVforkMechanism("dispatch", `mode=${mode} parent=${parentPid} child=${childPid}`);
    };
    if (mode === PROCESS_FORK_MODE_VFORK) {
      return this.creators.runUntilCommitted("a vfork process Worker", (commit) => {
        announce();
        if (!borrowedReplay) throw new VforkAddressSpaceBusyError("vfork launch is missing its admitted replay workspace");
        return this.#launcher.vfork(parentPid, childPid, parentMemory, continuation, borrowedReplay, commit);
      });
    }
    return this.creators.run("a fork process Worker", () => {
      announce();
      if (borrowedReplay) throw new Error("ordinary fork cannot borrow replay workspace");
      return this.#launcher.fork(parentPid, childPid, mode, parentMemory, continuation);
    });
  }

  async #exec(request: PreparedExecLaunchRequest): Promise<number | PreparedExecLaunchPlan> {
    const { pid } = request;
    const { images } = this;
    const { release } = this.creators.acquire("an exec process Worker");
    const previousWorker = images.get(pid)?.worker;
    let plan: number | PreparedExecLaunchPlan;
    try {
      plan = await this.#launcher.exec(request);
    } catch (error) {
      release();
      throw error;
    }
    if (typeof plan === "number") {
      release();
      return plan;
    }
    const { onCommitFailure, startAfterCommit } = plan;
    return {
      onCommitFailure: async (result) => {
        try { await onCommitFailure(result); } finally { release(); }
      },
      startAfterCommit: async () => {
        try {
          const result = await startAfterCommit();
          // The kernel has the new argv by now, so whoever lists processes
          // reads the new command. A signal death after the commit also gives
          // 0; only say `exec` when a new image runs.
          const worker = images.get(pid)?.worker;
          const kernel = this.#platform.kernel();
          const replaced = worker !== undefined && worker !== previousWorker
            && await retryKernelEntryResultForGeneration(
              () => images.get(pid)?.worker === worker && !kernel.isExecHandoffActive(pid),
              () => kernel.isProcessExecutionActive(pid),
            ).then((state) => state.status === "current" && state.value);
          if (replaced || this.#platform.grouped()?.has(pid)) {
            this.#platform.post({ type: "proc_event", kind: "exec", pid });
          }
          return result;
        } finally {
          release();
        }
      },
    };
  }
}
