/**
 * Performs what the kernel decides about programs that end and the memories
 * of all programs, and hands on what it decides about those that start.
 *
 * The kernel owns every decision: what to stop first, how long to wait, when
 * a program's memory may be given up (`runtime_core::program_control`). This
 * driver tells it what the host saw and performs the effects it answers
 * with, in order and without yielding between them. Both kernel worker
 * entries use it; what an engine does differently is in
 * `ProgramDriverHost`.
 *
 * WHY JavaScript: Workers, memories, timers and their promises are engine
 * objects that only the JavaScript hosts can reach (Implementation Language
 * Contract).
 */
import { formatHostErrorDiagnostic, type HostDiagnostic } from "./host-diagnostic";
import { PROGRAM_CONTROL } from "./generated/abi";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import type { CentralizedKernelWorker } from "./kernel-worker";
import { ProcessMemories, type ProcessMemoriesOptions } from "./process-memories";
import { addressSpaceOf, type ProcessGenerationOwnership } from "./process-lifecycle";
import { encodeProgramRecords, type ProgramRecord } from "./program-records";
import type { ProcessGenerationObservations } from "./process-generation-observation";
import {
  hostProcessFailureCause, hostProcessFailureCode, type HostProcessFailureCause, type WasmIndirectCallTrap,
} from "./trap-signals";
import {
  cancelProcessWorkerStartup,
  eitherWorkerQuiescence,
  sealProcessWorkerAbsence,
  type ProcessWorkerRetirement,
} from "./worker-quiescence";

const { facts: FACT, effects: EFFECT, reasons: REASON, fences: FENCE, detached: DETACHED } =
  PROGRAM_CONTROL;

/** Why the process of an image ended. */
export type EndReason = "exec" | "exit" | "signal" | "trap";

/** A Worker of a program, as far as ending it goes. */
export type ProgramWorker = ProcessWorkerRetirement & { startupPermit?: Int32Array };

/** One pthread Worker. */
export interface ProgramThreadWorker extends ProgramWorker {
  readonly tid: number;
}

/** One image of a process. A launch that failed early has no Worker yet. */
export type ProgramImage = ProcessGenerationOwnership
  & Partial<ProgramWorker> & { readonly channelOffset?: number };

export interface EndedProgram {
  /** Every Worker proved that it was done with the memory. */
  readonly exact: boolean;
  /** Another image has taken over the pid. */
  readonly superseded: boolean;
  /** The kernel could not detach it, so it keeps its memory. */
  readonly retained?: { readonly error: unknown };
  /** Why it ended, or `undefined` if it never ran or exec replaced it. */
  readonly reason?: EndReason;
}

/** The kernel calls that carry out an effect. */
export type ProgramDriverKernel = Pick<
  CentralizedKernelWorker,
  | "programReport"
  | "canReportPrograms"
  | "notifyHostProcessCrashed"
  | "failIfDirectWorkerHeldLock"
  | "killBlockedProcessForTeardown"
  | "beginKernelTeardown"
  | "deactivateProcess"
  | "unregisterProcess"
  | "settleRetiredChannelListeners"
  | "releaseDirectGeneration"
  | "reapHostOwnedExitedProcess"
>;

/** What differs between the hosts, and the records their launches keep. */
export interface ProgramDriverHost<Info extends ProgramImage> {
  /** Read on every use: a host creates the kernel after the driver. */
  kernel(): ProgramDriverKernel;
  /** The image that runs as `pid` now. */
  current(pid: number): Info | undefined;
  /** Take the pthread Workers of the image that runs as `pid`. */
  takeThreads(pid: number): readonly ProgramThreadWorker[];
  /** `image` began to end. `done` settles when it is gone. */
  onEnding(pid: number, image: Info, done: Promise<void>): void;
  publishExit(pid: number, image: Info | undefined, status: number): void;
  /** End one Worker. `thread` is undefined for the main one. Resolves to
   * whether its thread is known to have ended. */
  endWorker(
    pid: number,
    image: Info,
    thread: ProgramThreadWorker | undefined,
    fenced: boolean,
  ): Promise<boolean>;
  /**
   * Drop what refers to the image's memory outside its Workers. Resolves to
   * whether nothing can reach it any more.
   */
  releaseViews(pid: number, image: Info): boolean | Promise<boolean>;
  /** Drop what the host keeps for `pid` while `image` runs as it. */
  forget(pid: number, image: Info): void;
  /** `image` is gone. */
  onEnded(pid: number, image: Info, result: EndedProgram): void;
  /** Nothing of `pid` is left in this host. */
  onDetached(pid: number): void;
  onShutdownProgress(gone: number, total: number, forced: boolean): void;
  /** Do one step of a launch; see program-launcher.ts. */
  launch(effect: ProgramRecord): void;
  readonly observations: ProcessGenerationObservations;
  reportDiagnostic(diagnostic: HostDiagnostic): void;
}

interface Ending<Info> {
  readonly id: number;
  readonly pid: number;
  readonly image: Info;
  readonly threads: Map<number, ProgramThreadWorker>;
  /** The first end that was reported, if any was. */
  reason?: EndReason;
  /** Settles when the image is gone, or is known to be retained. */
  readonly done: Promise<EndedProgram>;
  readonly settle: (result: EndedProgram) => void;
  /** Settles when a replaced image's Workers are gone. */
  readonly stopped: Promise<void>;
  readonly settleStopped: () => void;
  exact: boolean;
  /** The kernel's answer to the first detach that got one. */
  superseded?: boolean;
  detachError?: unknown;
  releaseFailed?: boolean;
  reaped?: Promise<void>;
  released?: Promise<void>;
}

export class ProgramDriver<Info extends ProgramImage> {
  readonly #host: ProgramDriverHost<Info>;
  readonly #endings = new Map<number, Ending<Info>>();
  /** Also remembers images that are gone, so that none ends twice. */
  readonly #byImage = new WeakMap<Info, Ending<Info>>();
  /** Children the kernel has created whose image is not registered yet, with
   * their exit status if they ended. */
  readonly #launching = new Map<number, { status?: number; unstarted?: boolean }>();
  readonly #timers = new Map<number, ReturnType<typeof setTimeout>>();
  /** Reports made while effects are being performed. */
  readonly #reports: Uint8Array[] = [];
  /** Reports that the kernel has not answered. */
  #unanswered = 0;
  readonly #whenAnswered: (() => void)[] = [];
  #performing = false;
  #nextId = 1;
  #shutdown?: (retained: number) => void;
  #memories?: ProcessMemories;

  constructor(host: ProgramDriverHost<Info>) {
    this.#host = host;
  }

  /** Tell the kernel what the machine has for programs, and serve them. */
  openMemories(options: ProcessMemoriesOptions): ProcessMemories {
    const alive = (): boolean => this.#host.kernel().canReportPrograms;
    return this.#memories = new ProcessMemories({
      get alive() { return alive(); },
      nextId: () => this.#nextId++,
      tell: (fact) => this.#report([fact]),
      told: () => this.answered(),
    }, options);
  }

  /** The kernel goes next. Throws if a memory is still in use. */
  closeMemories(): void {
    this.#memories?.close();
    for (const id of [...this.#timers.keys()]) this.#clearTimer(id);
  }

  /** Tell the kernel how a step of a launch went. */
  launchFact(fact: Partial<ProgramRecord>): void {
    this.#report([fact]);
  }

  /** The kernel has something to do about its programs. */
  poll(): void {
    this.#report([]);
  }

  /** The images whose processes are ending; not those that exec replaced. */
  #ending(): Ending<Info>[] {
    return [...this.#endings.values()].filter(({ reason, detachError }) =>
      reason !== undefined && detachError === undefined);
  }

  /** How many processes are ending. */
  get endingCount(): number {
    return this.#ending().length;
  }

  /** Resolves when every process that is ending now is gone. */
  async settled(): Promise<void> {
    await Promise.all(this.#ending().map(({ done }) => done));
  }

  /** Whether `image` is ending or gone. */
  hasEnded(image: Info): boolean {
    return this.#byImage.has(image);
  }

  /**
   * The kernel created child `pid`, whose image will be registered later. A
   * signal can end it before that. Its launch then finds out, and either ends
   * the image or calls `unstarted`.
   */
  launching(pid: number): void {
    this.#launching.set(pid, {});
  }

  /** Child `pid` gets no image. Its exit is published all the same, now or
   * when it comes, or whoever waits for it waits forever. */
  unstarted(pid: number): void {
    const launching = this.#launching.get(pid);
    if (launching === undefined) return;
    launching.unstarted = true;
    if (launching.status !== undefined) void this.exited(pid, launching.status);
  }

  launched(pid: number): void {
    this.#launching.delete(pid);
  }

  /** The kernel recorded that `pid` ended. */
  async exited(
    pid: number,
    status: number,
    reason: EndReason = status >= 128 ? "signal" : "exit",
    image: Info | undefined = this.#host.current(pid),
  ): Promise<void> {
    if (image === undefined) {
      const launching = this.#launching.get(pid);
      if (launching?.unstarted) {
        this.#launching.delete(pid);
        this.#host.publishExit(pid, undefined, status);
        this.#host.onDetached(pid);
      } else if (launching) launching.status = status;
      return;
    }
    await this.#end(pid, image, reason, { a: REASON.exited, b: status });
  }

  /**
   * The host saw a Worker of `image` fail, or has to end it. The kernel
   * decides which signal the process died of. It keeps an exit that it
   * recorded before.
   */
  async failed(
    pid: number,
    image: Info,
    cause: HostProcessFailureCause,
    status: number,
    trap?: WasmIndirectCallTrap,
    reason: EndReason = "trap",
  ): Promise<void> {
    if (
      !this.hasEnded(image)
      // Before any kernel entry for this process: a Worker that died holding
      // the kernel lock would make that entry wait forever.
      && this.#host.kernel().failIfDirectWorkerHeldLock(pid, addressSpaceOf(image))
    ) return;
    const failure = hostProcessFailureCode(cause) | (trap ?? 0) << 8;
    await this.#end(pid, image, reason, { a: REASON.failed, b: status, c: failure });
  }

  /**
   * The launch of `image` failed. The caller takes the process itself back,
   * unless `removeProcess`. A launch that got no further than its memory
   * has only that to give up.
   */
  async abandoned(
    pid: number,
    image: Info | ProcessGenerationOwnership,
    removeProcess = false,
  ): Promise<EndedProgram> {
    const { keepProcess, removeProcess: remove } = PROGRAM_CONTROL.detach;
    return this.#begin(pid, image as Info, {
      kind: FACT.ended, a: REASON.abandoned, b: removeProcess ? remove : keepProcess,
    }).done;
  }

  /**
   * Exec committed another image, which told the Workers of `image` to
   * leave. Resolves when they are gone, and the new image may start.
   * `succeeded`, `exited` or `failed` must follow. `mainLeaves` is false if
   * the main Worker could not be told.
   */
  async replaced(pid: number, image: Info, mainLeaves: boolean): Promise<void> {
    await this.#begin(pid, image, { kind: FACT.ended, a: REASON.replaced }, mainLeaves).stopped;
    // The new image's channel is often at the same address. Threads settled
    // their own listeners when they ended.
    if (image.space) {
      // Those of the threads keep pages in use as well.
      await this.#host.kernel().settleRetiredChannelListeners(pid, image.space);
    } else if (image.workerAbsence?.proven || (image.workerQuiescence?.settled && image.execRetirement?.settled)) {
      await this.#host.kernel().settleRetiredChannelListeners(pid, image.memory, image.channelOffset);
    }
  }

  /** Another image was registered as `pid`, so exec is done with `image`. */
  async succeeded(pid: number, image: Info): Promise<EndedProgram> {
    // An exec can fail before it got to stopping the old image.
    if (!this.hasEnded(image)) await this.replaced(pid, image, false);
    const ending = this.#byImage.get(image)!;
    if (this.#endings.has(ending.id)) this.#report([{ kind: FACT.succeeded, program: ending.id }]);
    return ending.done;
  }

  /**
   * The embedder ends `pid` as `kill -KILL` would, and wants it reported with
   * this exit status.
   */
  async terminate(pid: number, status: number): Promise<EndedProgram | undefined> {
    for (;;) {
      const image = this.#host.current(pid);
      if (image === undefined) return undefined;
      await this.failed(pid, image, "hostTeardown", status, undefined, "signal");
      const ending = this.#byImage.get(image);
      // Its kernel failed instead.
      if (ending === undefined) return undefined;
      const result = await ending.done;
      // An exec that was already under way goes on as its successor.
      if (!result.superseded) return result;
    }
  }

  /**
   * End every image that is left. No launch may be under way. Resolves to
   * how many could not be detached.
   */
  async shutdown(images: Iterable<readonly [number, Info]>): Promise<number> {
    const live = [...images];
    if (live.length === 0 && this.#endings.size === 0) return 0;
    if (!this.#host.kernel().canReportPrograms) {
      // No kernel is left to ask. Its realm ends next and takes the memories
      // along; what must not outlive it are the Workers.
      await Promise.all(live.flatMap(([pid, image]) =>
        [undefined, ...this.#host.takeThreads(pid)].map((thread) =>
          this.#host.endWorker(pid, image, thread, false).catch(() => false))));
      return live.length;
    }
    const done = new Promise<number>((resolve) => { this.#shutdown = resolve; });
    for (const [pid, image] of live) {
      if (!this.hasEnded(image)) this.#begin(pid, image, { kind: FACT.live });
    }
    this.#report([{ kind: FACT.shutdown }]);
    return done;
  }

  async #end(
    pid: number,
    image: Info,
    reason: EndReason,
    end: Partial<ProgramRecord>,
  ): Promise<void> {
    let ending = this.#byImage.get(image);
    // An image that exec replaced can still be the one its process dies with.
    if (ending === undefined || ending.reason === undefined) {
      if (ending === undefined && this.#host.current(pid) !== image) return;
      this.#host.observations.exited(image, end.b!);
      ending = this.#begin(pid, image, { kind: FACT.ended, ...end });
      ending.reason = reason;
    }
    await ending.done;
  }

  /** Report `fact` about `image`, with its Workers the first time. */
  #begin(pid: number, image: Info, fact: Partial<ProgramRecord>, mainLeaves = true): Ending<Info> {
    const known = this.#byImage.get(image);
    if (known !== undefined) {
      if (this.#endings.has(known.id)) this.#report([{ ...fact, program: known.id, task: pid }]);
      return known;
    }
    let settle!: (result: EndedProgram) => void;
    let settleStopped!: () => void;
    const id = this.#nextId++;
    const ending: Ending<Info> = {
      id,
      pid,
      image,
      // Only the image that runs as `pid` has threads.
      threads: new Map(this.#host.current(pid) !== image ? []
        : this.#host.takeThreads(pid).map((thread) => [thread.tid, thread])),
      done: new Promise((resolve) => { settle = resolve; }),
      settle: (result) => { settle(result); settleStopped(); },
      stopped: new Promise((resolve) => { settleStopped = resolve; }),
      settleStopped: () => settleStopped(),
      exact: false,
    };
    this.#endings.set(id, ending);
    this.#byImage.set(image, ending);
    this.#host.onEnding(pid, image, ending.done.then(() => {}));
    const replaced = fact.a === REASON.replaced && fact.kind === FACT.ended;
    const workers: Partial<ProgramRecord>[] = [];
    const add = (task: number, worker: ProgramWorker, leaves: boolean): void => {
      workers.push({
        kind: FACT.worker, program: id, task, a: this.#watchFence(id, task, worker, replaced, leaves),
      });
    };
    if (image.worker !== undefined) add(pid, image as Info & ProgramWorker, mainLeaves);
    for (const thread of ending.threads.values()) add(thread.tid, thread, true);
    this.#report([{ ...fact, program: id, task: pid }, ...workers]);
    return ending;
  }

  /** What is known of the Worker's fence. Reports it when it comes later. */
  #watchFence(
    program: number,
    task: number,
    worker: ProgramWorker,
    replaced: boolean,
    leaves: boolean,
  ): number {
    // From here on no Worker of the image may start any more. One that was
    // never constructed, or that the engine refused, cannot reach the memory
    // either.
    if (sealProcessWorkerAbsence(worker)) return FENCE.proven;
    if (!leaves) return FENCE.never;
    let left = [worker.workerQuiescence];
    // The Workers of a memory group's program leave when their group says so,
    // and nothing else makes them.
    if (replaced && !this.#endings.get(program)!.image.space) {
      // It must also say that it left because of the exec, or because its
      // thread had just exited: a Worker that crashed proves neither.
      left = [worker.workerQuiescence, worker.threadExit === undefined
        ? worker.execRetirement
        : eitherWorkerQuiescence(worker.execRetirement, worker.threadExit)];
    }
    if (left.every(({ settled }) => settled)) return FENCE.proven;
    void Promise.all(left.map(({ promise }) => promise)).then(() => {
      if (this.#endings.has(program)) {
        this.#report([{ kind: FACT.fence, program, task, a: FENCE.proven }]);
      }
    });
    return FENCE.noneYet;
  }

  #report(facts: readonly Partial<ProgramRecord>[]): void {
    this.#reports.push(encodeProgramRecords(facts));
    this.#deliver();
  }

  #deliver(): void {
    if (this.#performing) return;
    for (let report = this.#reports.shift(); report !== undefined; report = this.#reports.shift()) {
      // Nothing answers any more, and nothing may wait for it.
      if (!this.#host.kernel().canReportPrograms) continue;
      // The kernel answers at once, or once whoever is using it is done. It
      // takes reports in the order they were made either way.
      this.#unanswered += 1;
      this.#host.kernel().programReport(report, (effects) => {
        this.#unanswered -= 1;
        this.#performing = true;
        try {
          for (const effect of effects) this.#perform(effect);
        } finally {
          this.#performing = false;
        }
        this.#deliver();
        if (this.#unanswered === 0) for (const answered of this.#whenAnswered.splice(0)) answered();
      });
    }
  }

  /**
   * Resolves once the kernel has answered every report, so that nothing of
   * this driver keeps it busy.
   */
  answered(): Promise<void> {
    if (this.#unanswered === 0 && !this.#performing) return Promise.resolve();
    return new Promise((resolve) => { this.#whenAnswered.push(resolve); });
  }

  #perform(effect: ProgramRecord): void {
    const { kind, program, task, a, b, c } = effect;
    if (program >= PROGRAM_CONTROL.kernel_programs) return this.#host.launch(effect);
    // The machine as a whole.
    if (program === 0) {
      if (kind === EFFECT.wake) this.#wake(program, a, this.#host.kernel().beginKernelTeardown());
      else if (kind === EFFECT.setTimer) this.#setTimer(program, a, b);
      else if (kind === EFFECT.clearTimer) this.#clearTimer(program);
      else if (kind === EFFECT.shutdownProgress) this.#host.onShutdownProgress(a, b, c === 1);
      else if (kind === EFFECT.shutdownDone) this.#shutdown?.(a);
      else throw new Error(`Unknown effect ${kind} for the machine`);
      return;
    }
    if (kind === EFFECT.setTimer) return this.#setTimer(program, a, b);
    if (this.#memories?.perform(kind, program, a)) return this.#clearTimer(program);
    const ending = this.#endings.get(program);
    if (ending === undefined) throw new Error(`Effect ${kind} for unknown program ${program}`);
    const { pid, image } = ending;
    switch (kind) {
      case EFFECT.recordFailure:
        this.#try(pid, "recording the process failure", () =>
          this.#host.kernel().notifyHostProcessCrashed(
            pid, hostProcessFailureCause(c & 0xff), (c >>> 8 || undefined) as WasmIndirectCallTrap | undefined));
        break;
      case EFFECT.publishExit:
        this.#host.publishExit(pid, image, b);
        break;
      case EFFECT.cancelStartup:
        if (cancelProcessWorkerStartup(this.#worker(ending, task)?.startupPermit)) {
          this.#report([{ kind: FACT.startupCanceled, program, task }]);
        }
        break;
      case EFFECT.wake:
        this.#wake(program, a, this.#host.kernel().killBlockedProcessForTeardown(pid, addressSpaceOf(image)));
        break;
      case EFFECT.clearTimer:
        this.#clearTimer(program);
        break;
      case EFFECT.endWorker:
        void this.#host.endWorker(pid, image, ending.threads.get(task), a === 1)
          .catch((error) => {
            console.warn(
              `[kernel-worker] pid=${pid} task=${task}: ending the Worker failed: ${formatHostErrorDiagnostic(error)}`);
            return false;
          })
          .then((joined) => this.#report([{ kind: FACT.workerGone, program, task, a: joined ? 1 : 0 }]));
        break;
      case EFFECT.stopped:
        ending.settleStopped();
        break;
      case EFFECT.detach:
        void this.#detach(ending, a === PROGRAM_CONTROL.detach.keepProcess);
        break;
      case EFFECT.releaseViews:
        void (async () => this.#host.releaseViews(pid, image))()
          .catch((error) => { this.#diagnose(pid, "process memory views", error); return false; })
          .then((unreachable) =>
            this.#report([{ kind: FACT.viewsReleased, program, a: unreachable ? 1 : 0 }]));
        break;
      case EFFECT.releaseMemory:
        ending.exact = a === 1;
        ending.releaseFailed = !this.#try(pid, "process memory retirement", () => {
          ending.released = Promise.resolve(image.memoryLease.release(a === 1)).catch((error) => {
            this.#diagnose(pid, "process memory retirement", error);
          });
        });
        break;
      case EFFECT.reap:
        ending.reaped = this.enterKernel(() =>
          this.#host.kernel().reapHostOwnedExitedProcess(pid),
        ).then(() => {}, (error) => this.#diagnose(pid, "host-owned process reap", error));
        break;
      case EFFECT.finished:
        this.#finished(ending, a, b === 1);
        break;
      default:
        throw new Error(`Unknown effect ${kind} for program ${program}`);
    }
  }

  #worker(ending: Ending<Info>, task: number): Partial<ProgramWorker> | undefined {
    return task === ending.pid ? ending.image : ending.threads.get(task);
  }

  #wake(program: number, sequence: number, wake: Promise<unknown>): void {
    void wake
      .catch((error) => console.warn(
        `[kernel-worker] waking the threads of ending programs failed: ${formatHostErrorDiagnostic(error)}`,
      ))
      .then(() => this.#report([{ kind: FACT.woken, program, a: sequence }]));
  }

  #setTimer(program: number, sequence: number, milliseconds: number): void {
    this.#clearTimer(program);
    this.#timers.set(program, setTimeout(() => {
      this.#timers.delete(program);
      this.#report([{ kind: FACT.timer, program, a: sequence }]);
    }, milliseconds));
  }

  #clearTimer(program: number): void {
    clearTimeout(this.#timers.get(program));
    this.#timers.delete(program);
  }

  async #detach(ending: Ending<Info>, keepProcess: boolean): Promise<void> {
    const { id: program, pid, image } = ending, space = addressSpaceOf(image);
    const kernel = this.#host.kernel();
    let a: number = DETACHED.failed;
    try {
      // Another entry may own the kernel on this turn (an HTTP pump, a
      // process Worker holding the in-thread kernel's lock). The address
      // space keeps the call about this image, whichever runs as `pid` by
      // then.
      ending.superseded ??= !await this.enterKernel(() =>
        keepProcess ? kernel.deactivateProcess(pid, space) : kernel.unregisterProcess(pid, space));
      await kernel.settleRetiredChannelListeners(pid, space);
      a = ending.superseded ? DETACHED.superseded : DETACHED.done;
    } catch (error) {
      ending.detachError = error;
    }
    this.#report([{ kind: FACT.detached, program, a }]);
  }

  #finished(ending: Ending<Info>, outcome: number, superseded: boolean): void {
    const { pid, image, reason, detachError } = ending;
    const { retained } = PROGRAM_CONTROL.outcomes;
    const result: EndedProgram = {
      exact: outcome === PROGRAM_CONTROL.outcomes.exact,
      superseded,
      reason,
      ...(outcome === retained ? { retained: { error: detachError } } : {}),
    };
    if (outcome === retained) {
      this.#diagnose(pid, "process channel teardown", detachError);
      this.#try(pid, "process end", () => this.#host.onEnded(pid, image, result));
      ending.settle(result);
      return;
    }
    this.#endings.delete(ending.id);
    if (this.#host.current(pid) === image) this.#host.forget(pid, image);
    this.#try(pid, "process end", () => {
      // The image's Workers are gone: free their in-thread kernel
      // descriptors. An exec's old image never had a kernel detach do it.
      this.#host.kernel().releaseDirectGeneration(pid, addressSpaceOf(image));
      this.#host.observations.retired(image, {
        leaseDisposition: result.exact ? "quiescent" : "forced",
        postCommitFailed: ending.releaseFailed === true,
        detachDisposition: superseded ? "superseded" : "removed-or-absent",
      });
      this.#host.onEnded(pid, image, result);
    });
    void Promise.all([ending.reaped, ending.released]).then(() => {
      if (!superseded && reason !== undefined) this.#host.onDetached(pid);
      ending.settle(result);
    });
  }

  /**
   * Make an immediate kernel entry that an effect asks for. Effects run
   * before the entry that answered with them is over, and what they report
   * comes next. Until then it would be refused and lose a turn.
   */
  async enterKernel<T>(operation: () => T): Promise<T> {
    await this.answered();
    return retryKernelEntryResult(operation);
  }

  /** One failed step must not keep the kernel from finishing the rest. */
  #try(pid: number, source: string, step: () => void): boolean {
    try {
      step();
      return true;
    } catch (error) {
      this.#diagnose(pid, source, error);
      return false;
    }
  }

  #diagnose(pid: number, source: string, error: unknown): void {
    try {
      this.#host.reportDiagnostic({
        pid,
        source,
        message: `[kernel-worker] pid=${pid}: ${source} failed: ${formatHostErrorDiagnostic(error)}`,
      });
    } catch {
      // A closed diagnostic port must not replace the lifecycle's own error.
    }
  }
}
