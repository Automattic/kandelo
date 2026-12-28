/**
 * Everything a kernel worker entry needs to run programs: the images that run
 * now, their Workers and threads, how they start (program-launcher.ts), what
 * their Workers say (program-worker-events.ts) and how they end
 * (program-driver.ts). Node and the browser use the same; what differs between
 * them is `ProgramPlatform`.
 */
import type { WorkerHandle } from "./worker-adapter";
import { DeferredWorkerHandle } from "./deferred-worker-handle";
import { PreparedExecTargetError, spawnFailureMessage } from "./exec-target";
import { retireForkReplayWorker } from "./fork-replay-gate";
import { GroupedSessionRuntime } from "./grouped-session-runtime";
import type { HostDiagnostic } from "./host-diagnostic";
import { formatHostErrorDiagnostic } from "./host-diagnostic";
import { retryKernelEntryResult, retryKernelEntryResultForGeneration } from "./kernel-entry-retry";
import type { CentralizedKernelWorker, CentralizedKernelCallbacks } from "./kernel-worker";
import type { PtyOutputMessage } from "./kernel-protocol-shared";
import { isGone, MACHINE_REQUEST } from "./machine-request";
import type { MemoryGroupLaunch } from "./memory-group-launch";
import type { MachineCheckpoint, ProcessCheckpoint } from "./migration/checkpoint";
import { OwnedJobs } from "./owned-jobs";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "./process-generation-observation";
import {
  createProcessLifecycle, prepareProcessPty, type ProcessLifecycleOutboundMessage,
} from "./process-lifecycle";
import type { ProcessMemories } from "./process-memories";
import { ProcessMemoryCreatorGate } from "./process-memory-creator-gate";
import type { ProcessMetadataEntry } from "./process-metadata-entry";
import { privateProgramBytes } from "./program-bytes";
import { ProgramDriver } from "./program-driver";
import { ProgramLauncher, type LaunchedImage } from "./program-launcher";
import { programWorkerEvents } from "./program-worker-events";
import { RootfsSnapshotGate } from "./rootfs-snapshot-gate";
import { ThreadWorkers, type ThreadWorker } from "./thread-workers";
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
  /** Whether the machine has memory groups. */
  hasMemoryGroups(): boolean;
  createWorker(init: CentralizedWorkerInitMessage | CentralizedThreadInitMessage): WorkerHandle;
  post(message: ProgramMessage): void;
  publishExit(pid: number, image: Image | undefined, status: number): void;
  /** The fields only this host keeps with an image. */
  imageFields(): Omit<Image, keyof LaunchedImage>;
  /** Whether a Worker that the engine ended is known to have stopped. */
  readonly terminationProvesQuiescence: boolean;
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
  /** Workers that were ended and may not have stopped yet. */
  readonly #endingWorkers = new Set<Promise<void>>();
  /** Closes when the machine shuts down. */
  readonly creators = new ProcessMemoryCreatorGate();
  /** Keeps programs from starting while the filesystem is copied. */
  readonly snapshotGate = new RootfsSnapshotGate();
  readonly timers = new VmInterruptTimerManager<Image>((pid) => this.images.get(pid));
  readonly observations: ProcessGenerationObservations;
  readonly lifecycle: ReturnType<typeof createProcessLifecycle<Image>>;
  readonly programs: ProgramDriver<Image>;
  readonly threads: ThreadWorkers<Image>;
  readonly jobs: OwnedJobs;
  readonly #launcher: ProgramLauncher<Image>;
  readonly #groups: GroupedSessionRuntime;
  readonly #platform: ProgramPlatform<Image>;
  #observing = false;

  constructor(platform: ProgramPlatform<Image>) {
    this.#platform = platform;
    const { images, intentionallyTerminated, timers } = this;
    const kernel = () => platform.kernel();
    const observations = this.observations = new ProcessGenerationObservations(
      (event) => platform.post({ type: "process_generation_event", event }));
    const lifecycle = this.lifecycle = createProcessLifecycle<Image>({
      post: (message) => platform.post(message),
      isVforkMechanismTraceEnabled: () => platform.tracing(),
      vmInterruptTimers: timers,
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
      endWorker: async (_pid, image, thread) => {
        const { worker, termination } = (thread ?? image) as Partial<ThreadWorker> & { readonly worker: WorkerHandle };
        await (termination ?? this.#endWorker(worker));
        return platform.terminationProvesQuiescence && DeferredWorkerHandle.hasCompletedBackingTermination(worker);
      },
      // A launch that got no further than its memory showed nothing.
      releaseViews: (pid, image) =>
        image.worker === undefined || !platform.releaseViews || platform.releaseViews(pid, image),
      forget: (pid, image) => {
        this.#withdraw(pid, image);
      },
      onEnded: (_pid, image, { exact, retained }) => {
        this.#launcher.memoryReturned(image, exact, retained?.error);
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
      handleVmInterruptTimer: lifecycle.handleVmInterruptTimer,
      programs: this.programs,
      reportDiagnostic,
    };
    this.threads = new ThreadWorkers<Image>({
      ...shared,
      images,
      createWorker: (init) => platform.createWorker(init),
      endWorker: (worker) => this.#endWorker(worker),
      terminationProvesQuiescence: platform.terminationProvesQuiescence,
    });
    const events = programWorkerEvents<Image>({
      ...shared,
      current: (pid) => images.get(pid),
      traceVfork: lifecycle.traceVforkMechanism,
      failureContext: platform.failureContext && ((pid) => platform.failureContext!(pid)),
    });
    this.#groups = new GroupedSessionRuntime(kernel);
    this.#launcher = new ProgramLauncher<Image>({
      kernel,
      images,
      memories: () => platform.memories(),
      grouped: () => platform.hasMemoryGroups() ? this.#groups : undefined,
      programs: this.programs,
      threads: this.threads,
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
      execed: (pid, old) => this.#execed(pid, old),
      exited: (pid, status) => this.exited(pid, status),
      fatal: (error) => platform.fatal(error),
      wantsTestFault: (variable) => platform.wantsTestFault(variable),
      tracing: () => platform.tracing(),
    });
    this.jobs = new OwnedJobs((pid) => {
      // A committed child can still be awaiting its Worker; let launch settle first.
      if (images.has(pid)) {
        void kernel().askMachine(MACHINE_REQUEST.signal, "", [pid, 9]).catch((error: unknown) => {
          // It has ended by itself.
          if (!isGone(error)) platform.fatal(error instanceof Error ? error : new Error(String(error)));
        });
      }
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
    this.observations.admit(pid, image);
  }

  #withdraw(pid: number, image: Image): void {
    this.images.delete(pid);
    const { sharedLibraries, wasmModules } = this.#platform.kernel();
    // Restarts the module's retention window from here.
    wasmModules.released(image.programModule);
    sharedLibraries.released(image.libraries);
    this.threads.forgetModule(pid);
  }

  /**
   * End one Worker. Resolves when `terminate()` was called on it.
   *
   * WHY nothing waits longer: no engine says when a terminated Worker has
   * stopped, and nothing here needs to know. What such a Worker could still
   * write to is its program's memory, and only the Worker's own fence makes
   * that memory, or a thread's slot in it, available again.
   */
  async #endWorker(worker: WorkerHandle): Promise<void> {
    this.intentionallyTerminated.add(worker);
    // The Worker supervisor owns the Worker and terminates it only once it
    // holds no in-thread kernel lock (host/src/worker-supervisor.ts).
    const ending = worker.terminate().then(() => {}, (error) => {
      console.warn(`[kernel-worker] Worker termination failed: ${String(error)}`);
    });
    this.#endingWorkers.add(ending);
    void ending.finally(() => this.#endingWorkers.delete(ending));
    await ending;
  }

  /** Whether no program runs and nothing of an ended one is left. */
  get idle(): boolean {
    return this.images.size === 0 && this.programs.endingCount === 0 && this.#endingWorkers.size === 0;
  }

  /** An image is a copy of files that nothing changes meanwhile. */
  assertIdle(): void {
    if (!this.idle) {
      throw new Error("rootfs export requires a quiescent kernel with no live or tearing-down processes");
    }
  }

  /**
   * Copy the memory and the program of each process of a frozen machine.
   * Every thread is parked, so no guest code changes a memory during the
   * copy.
   */
  checkpoint(): ProcessCheckpoint[] {
    return [...this.images].map(([pid, { space, memory, programBytes, argv, layout }]) => {
      if (space !== undefined) {
        throw new Error(`a checkpoint of a process in a memory group is not supported (pid ${pid})`);
      }
      return {
        pid, argv, layout,
        threads: this.threads.of(pid).map((thread) => thread.checkpoint),
        programBytes: privateProgramBytes(programBytes),
        programTemplateId: this.#platform.kernel().wasmModules.programTemplateId(programBytes)!,
        memory: new Uint8Array(memory.buffer).slice(),
      };
    });
  }

  /** Route input as the frozen host did, then rebuild the Worker of each
   * process of a restored machine, then of each of its other threads. */
  async restore({ hostInput, processes }: MachineCheckpoint): Promise<void> {
    this.#platform.kernel().restoreHostInput(hostInput, (pid, data) => this.#platform.post({ type: "pty_output", pid, data }));
    for (const process of processes) {
      await this.creators.run("a restored process Worker", () => this.#launcher.restore(process));
      for (const thread of process.threads) {
        await this.creators.run("a restored thread Worker", () => this.threads.restore(process.pid, thread));
      }
    }
  }

  /** What the memory groups of the machine use. */
  memoryGroupUsage(): ReturnType<GroupedSessionRuntime["usage"]> {
    return this.#platform.hasMemoryGroups() ? this.#groups.usage() : Promise.resolve([]);
  }

  /** Let no program into a memory group any more, and end those in one. Comes
   * before `shutdown`, so that no launch goes on waiting for a place. */
  async closeMemoryGroups(): Promise<void> {
    if (this.#platform.hasMemoryGroups()) await this.#groups.stop();
  }

  /** End every program. Resolves to whether nothing is left of any. */
  async shutdown(): Promise<boolean> {
    const { programs, threads, images } = this;
    const retained = await programs.shutdown(images);
    // A thread can outlive its program.
    await Promise.all(threads.all().map(({ worker, termination }) =>
      termination ?? this.#endWorker(worker)));
    await Promise.all(this.#endingWorkers);
    this.timers.clearAll();
    threads.clear();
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
            await prepareProcessPty(kernel, pid, request, (message) => this.#platform.post(message));
            return;
          }
          // Descriptor 0 becomes a kernel pipe the host writes into, so
          // children that inherit it share the stream (and read offset) as
          // POSIX requires.
          await retryKernelEntryResult(() => kernel.installHostStdinPipe(pid));
          if (stdin) {
            // The answer comes when the program has read enough. If it ends
            // before that, nobody misses the rest.
            const input = stdin instanceof Uint8Array ? stdin : new Uint8Array(stdin);
            kernel.askMachine(MACHINE_REQUEST.giveInput, "", [pid, input.byteLength, 1], input).catch(() => {});
          }
        },
      });
      lifecycle.respond(request.requestId, pid);
    } catch (error) {
      if (created !== undefined && !this.images.has(created)) jobs.abandon(created);
      lifecycle.respondError(request.requestId, spawnFailureMessage(error, request.programPath),
        error instanceof PreparedExecTargetError ? error.errno : undefined);
    } finally {
      endMutation?.();
    }
  }

  /** End `pid` for the main thread, and answer it. */
  async terminate({ requestId, pid, status }: { requestId: number; pid: number; status: number }): Promise<void> {
    const { lifecycle } = this;
    const kernel = this.#platform.kernel();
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
    }
    lifecycle.respond(requestId, true);
  }

  /** What the kernel worker asks its host to start and end. */
  callbacks(): Pick<
    CentralizedKernelCallbacks,
    "onLaunch" | "onClone" | "onExit" | "onGroupMemoryDropped"
  > {
    const { creators } = this;
    return {
      onLaunch: () => this.programs.poll(),
      onClone: (attachment) => creators.run("a pthread Worker", () => this.threads.launch(attachment)),
      onExit: (pid, status) => this.exited(pid, status),
      onGroupMemoryDropped: (bytes) => this.#platform.memories().pressCollector(bytes),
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

  /** `pid` execed. The kernel has the new argv by now, so whoever lists
   * processes reads the new command. */
  async #execed(pid: number, old: Image | undefined): Promise<void> {
    // A signal can end the process with the commit; only say `exec` when a new
    // image runs.
    const { images } = this;
    const kernel = this.#platform.kernel();
    const image = images.get(pid);
    const replaced = image !== undefined && image !== old
      && await retryKernelEntryResultForGeneration(
        () => images.get(pid) === image && !kernel.isExecHandoffActive(pid),
        () => kernel.isProcessExecutionActive(pid),
      ).then((state) => state.status === "current" && state.value);
    if (replaced) {
      this.#platform.post({ type: "proc_event", kind: "exec", pid });
    }
  }
}
