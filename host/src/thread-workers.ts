/**
 * The pthread Workers of ordinary programs: starting one for `clone`, hearing
 * from it, and ending it.
 *
 * The kernel has made the thread before `launch` runs, and given it a slot in
 * the program's memory. Here the slot is made ready (thread-slots.ts) and the
 * thread gets a channel and a Worker; the clone returns once that Worker can
 * run. If anything fails before then, `launch` rejects and the kernel worker
 * takes the thread back.
 *
 * WHY JavaScript: Workers, their events and compiled modules exist only in the
 * engine. When a slot may be used again is still decided here, and moves to
 * Rust with step 4 of
 * docs/plans/2026-12-24-rust-program-control-design.md.
 */
import {
  createWorkerAbsence,
  DeferredWorkerHandle,
  type WorkerAbsence,
} from "./deferred-worker-handle";
import type { ForkExternrefImportWake } from "./fork-externref-import-mailbox";
import type { ForkHostImportOwnerRuntime, ForkHostImportOwnerWorker } from "./fork-host-import-runtime";
import { formatHostErrorDiagnostic, type HostDiagnostic } from "./host-diagnostic";
import { retryKernelEntryResult, retryKernelEntryResultForGeneration } from "./kernel-entry-retry";
import {
  isCurrentProcessGeneration,
  type CentralizedKernelWorker,
  type ThreadChannelAttachment,
} from "./kernel-worker";
import type { ProcessGenerationObservations } from "./process-generation-observation";
import type { ProgramDriver, ProgramImage, ProgramThreadWorker } from "./program-driver";
import type { LibraryImage } from "./library-image";
import { prepareThreadSlot } from "./thread-slots";
import { threadWorkerFailureDisposition } from "./thread-worker-disposition";
import { observeWasmIndirectCallTrap, type WasmIndirectCallTrap } from "./trap-signals";
import type { WorkerHandle } from "./worker-adapter";
import { patchWasmForThread } from "./worker-main";
import type {
  CentralizedThreadInitMessage,
  WorkerErrorMessage,
  WorkerToHostMessage,
} from "./worker-protocol";
import {
  createProcessWorkerStartupPermit,
  createThreadWorkerReadiness,
  createWorkerQuiescence,
  type WorkerQuiescence,
} from "./worker-quiescence";

/** One pthread Worker, from its launch until its memory may be used again. */
export interface ThreadWorker extends ProgramThreadWorker {
  readonly worker: WorkerHandle;
  readonly channelOffset: number;
  readonly startupPermit: Int32Array;
  readonly workerAbsence: WorkerAbsence;
  readonly workerQuiescence: WorkerQuiescence;
  readonly execRetirement: WorkerQuiescence;
  /** Settled when worker-main reports the thread left the guest by exiting. */
  readonly threadExit: WorkerQuiescence;
  readonly readiness: ReturnType<typeof createThreadWorkerReadiness>;
  termination?: Promise<void>;
}

/** What a thread takes over from its program's image. */
export type ThreadedImage = ProgramImage & {
  readonly memory: WebAssembly.Memory;
  readonly programBytes: SharedArrayBuffer;
  /** The module compiled from `programBytes`. */
  readonly programModule: WebAssembly.Module;
  readonly libraries: readonly LibraryImage[];
  readonly channelOffset: number;
  readonly ptrWidth: 4 | 8;
  readonly secureExec: boolean;
  readonly externrefGeneration: { readonly id: number };
  /** Whether this image ever started a thread. */
  threaded?: boolean;
};

export interface ThreadWorkersHost<Image extends ThreadedImage> {
  /** Read on every use: a host creates the kernel after this record. */
  kernel(): CentralizedKernelWorker;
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
  readonly forkHostImports: () => Pick<ForkHostImportOwnerRuntime, "createWorker">;
  bindForkHostImports(worker: WorkerHandle, imports: ForkHostImportOwnerWorker): void;
  dispatchForkHostImport(worker: WorkerHandle, message: { wake: ForkExternrefImportWake }): void;
  handleVmInterruptTimer(
    message: Extract<WorkerToHostMessage, { type: "vm_interrupt_timer" }>, pid: number, image: Image,
  ): void;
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

  /** Start the Worker of a thread the kernel has just made (`onClone`). */
  readonly launch = async (attachment: ThreadChannelAttachment): Promise<void> => {
    const host = this.#host;
    const kernel = host.kernel();
    const { pid, tid, fnPtr, argPtr, stackPtr, tlsPtr, ctidPtr, memory, slot } = attachment;
    const image = host.images.get(pid);
    if (!image) throw new Error(`Unknown pid ${pid} for clone`);
    image.threaded = true;
    /** Another thread may commit an exec whenever this launch waits. The old
     * program must then not get a thread in the new one. */
    const isCurrentImage = () =>
      isCurrentProcessGeneration(host.images, pid, image, memory, kernel.isExecHandoffActive(pid));
    const whileCurrent = async <T>(operation: () => T, during: string): Promise<T> => {
      const state = await retryKernelEntryResultForGeneration(isCurrentImage, operation);
      if (state.status === "stale") throw new Error(`Process ${pid} changed generation during ${during}`);
      return state.value;
    };

    const threadModule = this.#modules.get(pid)
      // Threads of every process that runs these exact bytes share one module.
      ?? await kernel.wasmModules.threadModule(image.programBytes, patchWasmForThread);
    if (!await whileCurrent(() => kernel.isProcessExecutionActive(pid), "clone")) {
      throw new Error(`Process ${pid} changed generation during clone`);
    }
    this.#modules.set(pid, threadModule);

    try {
      await whileCurrent(() => prepareThreadSlot(memory, slot, image.ptrWidth), "clone allocation");
    } catch (error) {
      host.reportDiagnostic({
        pid,
        source: "clone allocation",
        message: `[kernel-worker] pid=${pid}: ${formatHostErrorDiagnostic(error)}`,
      });
      throw error;
    }
    // Until the channel is attached, the kernel worker takes the slot back
    // when this fails. From then on it is ours to give back.
    await whileCurrent(
      () => kernel.attachThreadChannel(attachment, slot.channelOffset, slot.byteLength),
      "clone attachment",
    );

    let thread: ThreadWorker | undefined;
    const forkHostImports = host.forkHostImports().createWorker({
      pid,
      generationId: image.externrefGeneration.id,
      authorizeSender: () => {
        if (!thread || !isCurrentImage() || !this.of(pid).includes(thread)) {
          throw new Error(`stale fork host-import sender for pid=${pid} tid=${tid}`);
        }
      },
    });
    const startupPermit = createProcessWorkerStartupPermit();
    const init: CentralizedThreadInitMessage = {
      type: "centralized_thread_init",
      syscallSubmit: kernel.syscallSubmitModules(),
      forkResumeStatus: kernel.forkResumeStatus(),
      retirementChecks: kernel.retirementChecksModule(),
      realtimeClock: kernel.getWorkerRealtimeClock(),
      pid,
      tid,
      libraries: image.libraries,
      direct: kernel.directAttachment(pid, tid, memory),
      startupPermit,
      programBytes: image.programBytes,
      programTemplateId: kernel.wasmModules.programTemplateId(image.programBytes),
      programModule: threadModule,
      programFunctionImports: kernel.programArtifactPolicy(image.programModule, image.programBytes)?.functionImports,
      memory,
      processChannelOffset: image.channelOffset,
      channelOffset: slot.channelOffset,
      secureExec: image.secureExec,
      externrefGenerationId: image.externrefGeneration.id,
      forkHostImports: forkHostImports.init,
      fnPtr,
      argPtr,
      stackPtr,
      tlsPtr,
      ctidPtr,
      tls: slot.tls,
      ptrWidth: image.ptrWidth,
      kernelAbiVersion: kernel.getKernelAbiVersion(),
      kernelAbiContractDigest: kernel.getKernelAbiContractDigest() ?? undefined,
    };
    const worker = new DeferredWorkerHandle(() => host.createWorker(init));
    host.bindForkHostImports(worker, forkHostImports);
    const launched: ThreadWorker = thread = {
      tid,
      worker,
      channelOffset: slot.channelOffset,
      startupPermit,
      workerAbsence: createWorkerAbsence(worker, () =>
        host.observations.threadAbsent(image, launched)),
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      threadExit: createWorkerQuiescence(),
      readiness: createThreadWorkerReadiness(),
    };
    const roster = this.#threads.get(pid) ?? [];
    roster.push(launched);
    this.#threads.set(pid, roster);
    host.observations.threadAdmitted(image, launched);

    const reclaim = async (): Promise<void> => {
      // The Worker is gone: free its in-thread kernel descriptors, or fail
      // the kernel if it died holding the kernel lock.
      kernel.releaseDirectThread(pid, tid, memory);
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
        return;
      }
      await kernel.settleRetiredChannelListeners(pid, memory, slot.channelOffset);
      kernel.giveBackThreadSlot(pid, slot.id);
      this.#remove(pid, launched);
    };
    const end = (): Promise<void> => {
      launched.readiness.retire();
      if (!launched.termination) {
        // Seal before any await: a delayed SIGCONT must never start this
        // Worker after its absence let its memory be used again.
        launched.workerAbsence.seal();
        launched.termination = host.endWorker(worker).then(reclaim);
      }
      return launched.termination;
    };
    this.#listen(pid, image, launched, isCurrentImage, end);

    let start: ReturnType<CentralizedKernelWorker["startProcessWorkerWhenRunnable"]>;
    try {
      start = await retryKernelEntryResult(() =>
        kernel.startProcessWorkerWhenRunnable(
          pid,
          memory,
          () => { worker.start(); },
          () => {
            forkHostImports.close();
            void end();
          },
          () => {
            kernel.finalizeThreadExit(pid, tid, slot.channelOffset);
            const failedClone = kernel.failDeferredCloneLaunch(pid, tid, 12);
            void end();
            return failedClone;
          },
        ),
      );
    } catch (error) {
      kernel.finalizeThreadExit(pid, tid, slot.channelOffset);
      void end();
      throw error;
    }
    if (start === "stale") {
      void end();
      throw new Error(`Process ${pid} changed generation before thread Worker launch`);
    }
    // A constructed Worker may not run yet. The clone returns when it can, or
    // fails when it ends first; no time limit stands in for either.
    await launched.readiness.promise;
  };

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

    const fail = (
      reason: string,
      awaitQuiescence: boolean,
      trap?: WasmIndirectCallTrap,
      importFailureTrap?: WorkerErrorMessage["importFailureTrap"],
    ): void => {
      if (!isCurrent()) {
        void end();
        return;
      }
      const disposition = threadWorkerFailureDisposition(reason, importFailureTrap);
      const fatal = disposition.kind === "guest-fatal-trap" ? disposition : undefined;
      host.reportDiagnostic({
        pid,
        status: fatal?.exitStatus,
        source: "thread worker failure",
        message: `[kernel-worker] pid=${pid} tid=${tid}: ${reason}`,
      });
      // Before any kernel entry for this thread: a Worker that died holding
      // the kernel lock would make that entry wait forever.
      if (kernel.failIfDirectWorkerHeldLock(pid, image.memory, tid)) {
        void end();
        return;
      }
      // Without this a pthread_join of the thread would wait forever.
      kernel.finalizeThreadExit(pid, tid, thread.channelOffset);
      if (!awaitQuiescence) void end();
      if (fatal) void host.programs.failed(pid, image, fatal.cause, fatal.exitStatus, trap, "signal");
    };

    kernel.sharedLibraries.listen(worker);
    worker.on("message", (raw: unknown) => {
      const message = raw as WorkerToHostMessage;
      if (message.type === "thread_ready" && message.pid === pid && message.tid === tid) {
        thread.readiness.ready();
      } else if (message.type === "exec_retired" && message.tid === tid) {
        thread.execRetirement.settle();
      } else if (message.type === "thread_exit") {
        thread.threadExit.settle();
        // `memory_quiescent` follows once worker-main has returned. Ending the
        // Worker here would lose that proof.
        if (!isCurrent()) void end();
      } else if (message.type === "memory_quiescent" && message.tid === tid) {
        if (message.pid === pid) host.observations.threadQuiescent(image, thread);
        thread.workerQuiescence.settle();
        void end();
      } else if (message.type === "error") {
        fail(message.message ?? "thread error", true, message.wasmIndirectCallTrap, message.importFailureTrap);
      } else if (message.type === "vm_interrupt_timer") {
        if (isCurrent() && message.pid === pid) host.handleVmInterruptTimer(message, pid, image);
      } else if (message.type === "fork_host_import") {
        host.dispatchForkHostImport(worker, message);
      } else if (message.type === "fork_resume_connect") {
        kernel.connectForkResume(message);
      }
    });
    worker.on("error", (error: Error) =>
      fail(`worker error: ${error.message ?? error}`, false, observeWasmIndirectCallTrap(error)));
  }

  #remove(pid: number, thread: ThreadWorker): void {
    const threads = this.#threads.get(pid);
    const at = threads?.indexOf(thread) ?? -1;
    if (threads === undefined || at < 0) return;
    threads.splice(at, 1);
    if (threads.length === 0) this.#threads.delete(pid);
  }
}
