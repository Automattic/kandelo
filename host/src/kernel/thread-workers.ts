/**
 * The pthread Workers of programs: starting one for `clone`, hearing from it,
 * and ending it.
 *
 * The kernel has made the thread before `launch` runs, and given it a slot in
 * the program's memory. Here the thread gets a Worker; the clone returns once
 * that can run. If anything fails before then, the kernel takes the thread back.
 *
 * WHY JavaScript: Workers, their events and compiled modules exist only in the
 * engine. The host says how sure it is that a Worker has stopped; the kernel
 * decides what becomes of its slot (`runtime_core::thread_slots`).
 */
import {
  createWorkerAbsence,
  DeferredWorkerHandle,
  type WorkerAbsence,
} from "../program/deferred-worker-handle";
import { WORKER_LEFT } from "../generated/abi";
import { formatHostErrorDiagnostic, type HostDiagnostic } from "../shared/host-diagnostic";
import { retryKernelEntryResult } from "./entry-retry";
import {
  isCurrentProcessGeneration,
  type KernelDriver,
  type ThreadLaunch,
} from "./driver";
import { addressSpaceOf } from "./process-lifecycle";
import { isProcessMemoryCreatorAdmissionClosed } from "./process-memory-creator-gate";
import type { ProcessGenerationObservations } from "../shared/process-generation-observation";
import type { ProgramDriver, ProgramImage, ProgramThreadWorker } from "./program-driver";
import type { LibraryImage } from "../program/library-image";
import { sharedProgramFacts } from "../program/program-facts";
import {
  classifiedFailureCauseOrFallback,
  hostProcessFailureExitStatus,
  observeWasmIndirectCallTrap,
  unknownFailureNote,
} from "../program/trap-signals";
import type { WorkerHandle } from "../shared/worker-adapter";
import type { WorkerFailure } from "../program/worker-failure";
import { patchWasmForThread } from "../program/main";
import type {
  CentralizedThreadInitMessage,
  WorkerToHostMessage,
} from "../program/worker-protocol";
import {
  createProcessWorkerStartupPermit,
  createThreadWorkerReadiness,
  createWorkerQuiescence,
  type WorkerQuiescence,
} from "../program/worker-quiescence";

/** One pthread Worker, from its launch until its memory may be used again. */
export interface ThreadWorker extends ProgramThreadWorker {
  readonly worker: WorkerHandle;
  readonly channelOffset: number;
  readonly startupPermit: Int32Array;
  readonly workerAbsence: WorkerAbsence;
  readonly workerQuiescence: WorkerQuiescence;
  readonly readiness: ReturnType<typeof createThreadWorkerReadiness>;
  termination?: Promise<void>;
}

/** What a thread takes over from its program's image. */
export type ThreadedImage = ProgramImage & {
  readonly memory: WebAssembly.Memory;
  readonly programBytes: SharedArrayBuffer;
  /** The module compiled from `programBytes`. */
  readonly programModule: WebAssembly.Module;
  libraries: readonly LibraryImage[];
  readonly channelOffset: number;
  readonly ptrWidth: 4 | 8;
  readonly secureExec: boolean;
};

export interface ThreadWorkersHost<Image extends ThreadedImage> {
  /** Read on every use: a host creates the kernel after this record. */
  kernel(): KernelDriver;
  /** The images that run now, by pid. */
  readonly images: ReadonlyMap<number, Image>;
  createWorker(init: CentralizedThreadInitMessage): WorkerHandle;
  /** End a Worker on purpose. Settles when the engine has let it go. */
  endWorker(worker: WorkerHandle): Promise<void>;
  /**
   * Whether a Worker that the engine ended is known to have stopped.
   *
   * On Node it is: `await worker.terminate()` joins the thread. This was
   * measured: a Worker parked in `Atomics.wait` does not resume once that
   * settles, while the same `Atomics.notify` wakes a live one. In a browser
   * `Worker.terminate()` returns nothing and reports nothing.
   */
  readonly terminationProvesQuiescence: boolean;
  /** Workers the host ended, or told to leave. Their end is not a failure. */
  readonly intentionallyTerminated: WeakSet<object>;
  readonly programs: Pick<ProgramDriver<Image>, "failed">;
  readonly observations: ProcessGenerationObservations;
  reportDiagnostic(diagnostic: HostDiagnostic): void;
}

export class ThreadWorkers<Image extends ThreadedImage> {
  readonly #host: ThreadWorkersHost<Image>;
  readonly #threads = new Map<number, ThreadWorker[]>();
  /** The thread module of the image that runs as a pid, for all its threads.
   * It also keeps the module reachable in the shared cache. */
  readonly #modules = new Map<number, WebAssembly.Module>();

  constructor(host: ThreadWorkersHost<Image>) {
    this.#host = host;
  }

  /** The threads of the image that runs as `pid`. */
  of(pid: number): readonly ThreadWorker[] {
    return this.#threads.get(pid) ?? [];
  }

  /** Every thread there is. */
  all(): ThreadWorker[] {
    return [...this.#threads.values()].flat();
  }

  /** Hand over the threads of the image that runs as `pid`, to end them. */
  take(pid: number): ThreadWorker[] {
    const threads = this.#threads.get(pid) ?? [];
    this.#threads.delete(pid);
    // Stop pending clone admissions without manufacturing a Worker fence.
    for (const thread of threads) thread.readiness.retire();
    return threads;
  }

  /** Another image runs as `pid` now, or none. */
  forgetModule(pid: number): void {
    this.#modules.delete(pid);
  }

  clear(): void {
    this.#threads.clear();
    this.#modules.clear();
  }

  /**
   * Start the Worker of a thread the kernel has just made (`onClone`), and tell
   * the kernel how that went. `admit` runs it unless the computer shuts down.
   */
  async launch(thread: ThreadLaunch, admit: (start: () => Promise<void>) => Promise<void>): Promise<void> {
    const kernel = this.#host.kernel();
    const done = (started: boolean): Promise<void> => retryKernelEntryResult(() => kernel.cloneDone(thread, started));
    let worker: ThreadWorker | undefined;
    try {
      await admit(() => this.#start(thread, (made) => { worker = made; }));
    } catch (error) {
      if (!isProcessMemoryCreatorAdmissionClosed(error)) {
        console.error(`[kernel-worker] pid=${thread.pid} tid=${thread.tid}: the thread did not start: ${
          formatHostErrorDiagnostic(error)}`);
      }
      await done(false);
      // The end of its Worker gives it back, if there is one.
      if (!worker) await kernel.giveBackThreadSlot(thread.pid, thread.slot.id, true);
      return;
    }
    await done(true);
  }

  async #start(thread: ThreadLaunch, made: (worker: ThreadWorker) => void): Promise<void> {
    const host = this.#host;
    const kernel = host.kernel();
    const { pid, tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, memory, space, slot, place } = thread;
    const image = host.images.get(pid);
    if (!image) throw new Error(`Unknown pid ${pid} for clone`);
    /** Another thread may commit an exec whenever this launch waits. The old
     * program must then not get a thread in the new one. */
    const isCurrentImage = () =>
      isCurrentProcessGeneration(host.images, pid, image, memory, kernel.isExecHandoffActive(pid));
    // WHY await what may be there already: this begins in the turn in which the
    // kernel made the thread, and that turn refuses another kernel entry. It
    // would be tried again after a timer, on Node a millisecond later.
    const threadModule = await (this.#modules.get(pid)
      // Threads of every process that runs these exact bytes share one module.
      ?? kernel.wasmModules.threadModule(image.programBytes, patchWasmForThread));
    const state = (): Promise<"runs" | "gone" | number> => retryKernelEntryResult(() => kernel.programState(pid, space));
    if (await state() !== "runs") throw new Error(`Process ${pid} changed generation during clone`);
    this.#modules.set(pid, threadModule);

    const startupPermit = createProcessWorkerStartupPermit();
    const init = {
      type: "centralized_thread_init",
      syscallSubmit: kernel.syscallSubmitModules(),
      forkResumeStatus: kernel.forkResumeStatus(),
      retirementChecks: kernel.retirementChecksModule(),
      realtimeClock: kernel.getWorkerRealtimeClock(),
      pid,
      tid,
      libraries: image.libraries,
      direct: kernel.direct.attachment(pid, tid, space),
      startupPermit,
      programBytes: image.programBytes,
      programTemplateId: kernel.wasmModules.programTemplateId(image.programBytes),
      programModule: threadModule,
      programFacts: sharedProgramFacts(image.programModule),
      // The Worker finds the memory with what it hears of its place.
      ...(place ? { grouped: place } : { memory }),
      processChannelOffset: image.channelOffset,
      channelOffset: slot.channelOffset,
      secureExec: image.secureExec,
      fnPtr,
      argPtr,
      stackPtr,
      tlsPtr,
      ctidPtr,
      tls: slot.tls,
      ptrWidth: image.ptrWidth,
    } as CentralizedThreadInitMessage;
    const worker = new DeferredWorkerHandle(() => host.createWorker(init));
    const launched: ThreadWorker = {
      tid,
      worker,
      channelOffset: slot.channelOffset,
      startupPermit,
      workerAbsence: createWorkerAbsence(worker, () =>
        host.observations.threadAbsent(image, launched)),
      workerQuiescence: createWorkerQuiescence(),
      readiness: createThreadWorkerReadiness(),
    };
    made(launched);
    const roster = this.#threads.get(pid) ?? [];
    roster.push(launched);
    this.#threads.set(pid, roster);
    host.observations.threadAdmitted(image, launched);

    const reclaim = async (): Promise<void> => {
      // The Worker is gone: free its in-thread kernel descriptors, or fail
      // the kernel if it died holding the kernel lock.
      kernel.direct.release(pid, space, tid);
      // Its memory may serve another thread only if this one provably cannot
      // touch it: its last message says so, it was never constructed, or the
      // engine's end of a Worker is itself a proof. That last one needs a
      // Worker that was returned: a constructor that threw leaves nothing to
      // join. Neither a time limit nor a browser's terminate() proves it.
      const stopped = launched.workerQuiescence.settled
        || launched.workerAbsence.proven
        || (host.terminationProvesQuiescence
          && DeferredWorkerHandle.hasCompletedBackingTermination(worker));
      if (!stopped) {
        // It stays among the program's threads, so that the program's own
        // memory is not taken for free when the program ends.
        console.warn(`[kernel-worker] pid=${pid} tid=${tid}: keeping the memory of a thread that did not prove it stopped`);
      } else {
        await kernel.retireChannels(pid, space, slot.channelOffset);
      }
      if (await kernel.giveBackThreadSlot(pid, slot.id, stopped)) {
        if (stopped) this.#remove(pid, launched);
      } else if (host.images.get(pid) === image) {
        void host.programs.failed(pid, image, "workerLost", hostProcessFailureExitStatus("workerLost"));
      }
    };
    const end = (): Promise<void> => {
      launched.readiness.retire();
      if (!launched.termination) {
        // Seal before any await: nothing may start this Worker after its
        // absence let its memory be used again.
        launched.workerAbsence.seal();
        launched.termination = host.endWorker(worker).then(reclaim);
      }
      return launched.termination;
    };
    this.#listen(pid, image, launched, isCurrentImage, end);

    try {
      const now = await state();
      if (now === "gone") throw new Error(`Process ${pid} changed generation before thread Worker launch`);
      if (now !== "runs" || !worker.start()) void end();
    } catch (error) {
      void end();
      throw error;
    }
    // A thread in a group takes twice as long to get ready, because its program
    // is a translated one. Its caller need not wait for that: a group takes a
    // program's pages back only when each of its Workers has stopped, also one
    // that is still getting ready.
    if (place) return;
    // A constructed Worker may not run yet. The clone returns when it can, or
    // fails when it ends first; no time limit stands in for either.
    await launched.readiness.promise;
  }

  #listen(
    pid: number,
    image: Image,
    thread: ThreadWorker,
    isCurrentImage: () => boolean,
    end: () => Promise<void>,
  ): void {
    const host = this.#host;
    const kernel = host.kernel();
    const { tid, worker } = thread;
    const isCurrent = () => !host.intentionallyTerminated.has(worker) && isCurrentImage();

    let reported = false;
    /** The thread is done with the program. The kernel says whether it or its
     * process had ended, or failed. */
    const left = async (failure: WorkerFailure | undefined): Promise<void> => {
      reported = true;
      if (!isCurrent()) return end();
      const { cause = "workerLost", message = "returned without an exit", trap } = failure ?? {};
      const space = addressSpaceOf(image);
      const meaning = await retryKernelEntryResult(() => kernel.workerLeft(pid, space, tid, failure?.cause));
      if (meaning !== WORKER_LEFT.expected && isCurrent()) {
        const failed = meaning === WORKER_LEFT.failed;
        host.reportDiagnostic({
          pid,
          status: failed ? hostProcessFailureExitStatus(cause) : undefined,
          source: "thread worker failure",
          message: `[kernel-worker] pid=${pid} tid=${tid}: ${message}${failed ? unknownFailureNote(cause) : ""}`,
        });
        if (failed) {
          void host.programs.failed(pid, image, cause, hostProcessFailureExitStatus(cause), trap, "signal");
        } else {
          // Its clone waits for it, and fails.
          thread.readiness.fail(new Error(message.split("\n", 1)[0]));
        }
      }
      return end();
    };

    kernel.sharedLibraries.listen(worker, (library) => {
      if (!isCurrent()) return undefined;
      if (!image.libraries.includes(library)) image.libraries = [...image.libraries, library];
      return image.programModule;
    });
    worker.on("message", (raw: unknown) => {
      const message = raw as WorkerToHostMessage;
      if (message.type === "thread_ready" && message.pid === pid && message.tid === tid) {
        thread.readiness.ready();
      } else if (message.type === "memory_quiescent" && message.tid === tid) {
        if (message.pid === pid) host.observations.threadQuiescent(image, thread);
        thread.workerQuiescence.settle();
        void left(message.failure);
      } else if (message.type === "vm_interrupt_timer") {
        if (isCurrent() && message.pid === pid) kernel.setInterruptTimer(pid, addressSpaceOf(image), message);
      } else if (message.type === "fork_resume_connect") {
        kernel.connectForkResume(message);
      }
    });
    worker.on("error", (error: Error) => void left({
      message: `worker error: ${error.message ?? error}`,
      cause: classifiedFailureCauseOrFallback(error),
      trap: observeWasmIndirectCallTrap(error),
    }));
    // The Worker exited and had sent neither its last message nor an error. One
    // that the host ends on purpose is no longer current. Browsers do not report
    // the exit of a Worker: there, its handle sends this event after an error.
    worker.on("exit", (code: number) => {
      if (!reported && isCurrent()) void left({ message: `its Worker exited unexpectedly (exit code ${code})`, cause: "workerLost" });
    });
  }

  #remove(pid: number, thread: ThreadWorker): void {
    const threads = this.#threads.get(pid);
    const at = threads?.indexOf(thread) ?? -1;
    if (threads === undefined || at < 0) return;
    threads.splice(at, 1);
    if (threads.length === 0) this.#threads.delete(pid);
  }
}
