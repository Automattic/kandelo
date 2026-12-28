/**
 * What a program's main Worker tells its host, and what the host makes of it.
 *
 * Both kernel worker entries listen the same way. A Worker says when it can
 * no longer reach the program's memory, that the program failed or exited,
 * and passes on a few requests. An engine reports the rest: an uncaught
 * error, or a Worker that is suddenly gone. Whatever ends the program is
 * reported to the kernel, which decides what follows; without that, a parent
 * waiting for it would wait forever.
 *
 * WHY JavaScript: only the engine that runs the Workers delivers their
 * events, and its wording for a trap is what tells traps apart
 * (trap-signals.ts). What a failure means for the guest is Rust's to say
 * (`runtime_core::host_process_failure`).
 */
import { formatHostErrorDiagnostic, type HostDiagnostic } from "./host-diagnostic";
import type { CentralizedKernelWorker } from "./kernel-worker";
import type { ProcessGenerationObservations } from "./process-generation-observation";
import { addressSpaceOf, signalFromExitStatus } from "./process-lifecycle";
import type { ProgramDriver, ProgramImage, ProgramWorker } from "./program-driver";
import {
  classifiedFailureCauseOrFallback,
  classifiedTrapExitStatus,
  hostProcessFailureExitStatus,
  observeWasmIndirectCallTrap,
  unknownFailureNote,
  type HostProcessFailureCause,
  type WasmIndirectCallTrap,
} from "./trap-signals";
import type { LibraryImage } from "./library-image";
import type { WorkerHandle } from "./worker-adapter";
import type { WorkerToHostMessage } from "./worker-protocol";

type RunningImage = ProgramImage & ProgramWorker & {
  readonly programModule: WebAssembly.Module;
  libraries: readonly LibraryImage[];
  borrows?: number;
};

export interface ProgramWorkerEventsHost<Info extends RunningImage> {
  /** Read on every use: a host creates the kernel after this record. */
  kernel(): Pick<
    CentralizedKernelWorker,
    "sharedLibraries" | "connectForkResume" | "rememberForkResumeModule" | "failIfDirectWorkerHeldLock"
  >;
  /** The image that runs as `pid` now. */
  current(pid: number): Info | undefined;
  /** Workers the host ended, or told to leave. Their end is not a failure. */
  readonly intentionallyTerminated: WeakSet<object>;
  readonly programs: Pick<ProgramDriver<Info>, "failed" | "hasEnded">;
  readonly observations: ProcessGenerationObservations;
  traceVfork(event: string, fields: string): void;
  handleVmInterruptTimer(
    message: Extract<WorkerToHostMessage, { type: "vm_interrupt_timer" }>, pid: number, image: Info,
  ): void;
  reportDiagnostic(diagnostic: HostDiagnostic): void;
  /** More about a program that failed, for the person who reads about it. */
  failureContext?(pid: number): string;
}

export function programWorkerEvents<Info extends RunningImage>(host: ProgramWorkerEventsHost<Info>) {
  /** The image `worker` runs, if its events still count. */
  function running(pid: number, worker: WorkerHandle): Info | undefined {
    if (host.intentionallyTerminated.has(worker)) return undefined;
    const image = host.current(pid);
    // Exec may have replaced it. And a program that is ending already needs
    // no second reason: its Worker often closes, or reports an error of its
    // own, while the kernel's record of the same end is being worked off.
    return image?.worker === worker && !host.programs.hasEnded(image) ? image : undefined;
  }

  function fail(
    pid: number,
    worker: WorkerHandle,
    cause: HostProcessFailureCause,
    status: number,
    source: string,
    message: string,
    trap?: WasmIndirectCallTrap,
  ): void {
    const image = running(pid, worker);
    if (image === undefined) return;
    try {
      const context = host.failureContext?.(pid);
      host.reportDiagnostic({
        pid, status, source, message: context === undefined ? message : `${message}\n${context}`,
      });
    } catch {
      // A closed host port must not keep the kernel from learning of it.
    }
    // Before any kernel entry for this process: a Worker that died holding the
    // kernel lock would make that entry wait forever. Ask about this Worker
    // alone: the program's threads may still run, and hold the lock by right.
    if (host.kernel().failIfDirectWorkerHeldLock(pid, addressSpaceOf(image), pid)) return;
    void host.programs.failed(pid, image, cause, status, trap);
  }

  /**
   * End a launched process whose Worker the engine refused to construct or
   * start: the constructor threw, or the start message could not be delivered
   * (Chromium throws `DataCloneError: ... out of memory` from postMessage).
   * Only this process ends, and its parent reaps it like any process the
   * system killed.
   *
   * Returns true so that the kernel's deferred start treats the failure as
   * handled rather than as a kernel fault.
   */
  function failStart(pid: number, worker: WorkerHandle, source: string, error: unknown): true {
    fail(pid, worker, "workerStartRefused", hostProcessFailureExitStatus("workerStartRefused"), source,
      `[process-worker] pid=${pid}: Worker could not start: ${formatHostErrorDiagnostic(error)}`);
    return true;
  }

  function listen(worker: WorkerHandle, pid: number): void {
    host.kernel().sharedLibraries.listen(worker, (library) => {
      const image = running(pid, worker);
      if (image && !image.libraries.includes(library)) image.libraries = [...image.libraries, library];
      return image?.programModule;
    });

    worker.on("error", (error: Error) => {
      const image = running(pid, worker);
      if (image?.borrows !== undefined) {
        host.traceVfork("worker_crashed", `child=${pid}`);
      }
      const cause = classifiedFailureCauseOrFallback(error);
      fail(pid, worker, cause, hostProcessFailureExitStatus(cause), "worker error",
        `[process-worker] pid=${pid}: ${error?.message ?? String(error)}${unknownFailureNote(error)}`, observeWasmIndirectCallTrap(error));
    });

    // A Worker that ends normally posts `exit` first. In a browser nothing
    // reports a Worker's end; its handle makes this event up after an error.
    worker.on("exit", (code: number) =>
      fail(pid, worker, "workerLost", hostProcessFailureExitStatus("workerLost"), "worker exit event",
        `[process-worker] pid=${pid} crashed (worker exit code=${code}, no exit message from its program)`));

    worker.on("message", (raw: unknown) => {
      const image = host.current(pid);
      if (image === undefined || image.worker !== worker) return;
      const message = raw as WorkerToHostMessage;
      // The Worker is the right one; the pid and the missing tid complete the
      // proof. A foreign or malformed message must not give up this image's
      // memory. Fences count from a Worker that was told to leave, too.
      if (message.type === "memory_quiescent" && message.pid === pid && message.tid === undefined) {
        if (image.borrows !== undefined) host.traceVfork("memory_quiescent", `child=${pid}`);
        host.observations.mainQuiescent(image);
        image.workerQuiescence.settle();
        return;
      }
      if (message.type === "exec_retired" && message.pid === pid && message.tid === undefined) {
        image.execRetirement.settle();
        return;
      }
      if (host.intentionallyTerminated.has(worker)) return;
      if (message.type === "error" && message.pid === pid) {
        const reason = message.importFailureTrap ?? message.message;
        // An error that is no known trap keeps -1: the program may never
        // have started. The kernel still records a signal death.
        fail(pid, worker, classifiedFailureCauseOrFallback(reason), classifiedTrapExitStatus(reason) ?? -1,
          "worker-main error message", `[process-worker] ${message.message ?? "unknown error"}${unknownFailureNote(reason)}`,
          message.wasmIndirectCallTrap);
      } else if (message.type === "exit" && message.pid === pid) {
        // Normally the kernel recorded this exit before. One that it does not
        // know of is a lost Worker.
        const status = message.status ?? 0;
        void host.programs.failed(pid, image, "workerLost", status, undefined,
          signalFromExitStatus(status) === null ? "exit" : "signal");
      } else if (message.type === "vm_interrupt_timer" && message.pid === pid) {
        host.handleVmInterruptTimer(message, pid, image);
      } else if (message.type === "fork_resume_connect") {
        host.kernel().connectForkResume(message);
      } else if (message.type === "fork_resume_module" && message.pid === pid) {
        host.kernel().rememberForkResumeModule(image.programModule, message);
      }
    });
  }

  return { listen, failStart };
}
