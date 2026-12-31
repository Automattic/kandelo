/** What stopped a guest thread, for a person to read and the kernel to judge. */
import type { DirectKernel } from "../direct/direct-kernel-instance";
import type { ProcessImportFailures } from "./process-import-failure";
import {
  classifiedFailureCauseOrFallback, importFailureCause, observeWasmIndirectCallTrap,
  type HostProcessFailureCause, type WasmIndirectCallTrap,
} from "./trap-signals";

/**
 * How a thread left its program without returning. The Worker does not look
 * for the reason: a thread that was told to leave stops with the same trap as
 * one that crashed. The kernel knows which it was
 * (`runtime_core::worker_left`).
 */
export interface WorkerFailure {
  readonly message: string;
  readonly cause: HostProcessFailureCause;
  readonly trap?: WasmIndirectCallTrap;
}

/** Describe `error`, which ended the thread that `thread` names. */
export function workerFailure(
  thread: string, error: unknown, imports: ProcessImportFailures, kernel: DirectKernel | null,
): WorkerFailure {
  // First: a thread that trapped while it held the kernel lock died inside
  // kernel code. Poisoning the lock makes every other entry, the kernel
  // Worker's included, fail truthfully instead of waiting forever.
  if (kernel?.poisonIfHeld() === true) {
    return {
      message: `Kernel fault: ${thread} trapped inside kernel code; the kernel lock is poisoned: ${describe(error)}`,
      cause: "protocolFailure",
    };
  }
  // The trap that keeps a program from catching a failed import says nothing.
  const failed = imports.diagnostic;
  if (failed) return { message: `${thread}: ${describe(failed.error)}`, cause: importFailureCause(failed.error) };
  const trap = observeWasmIndirectCallTrap(error);
  return {
    message: `${thread}: ${describe(error)}`,
    cause: classifiedFailureCauseOrFallback(error),
    ...(trap === undefined ? {} : { trap }),
  };
}

function describe(error: unknown): string {
  // V8's WebAssembly.Exception is no Error, but can have a stack, too.
  const { stack } = Object(error) as { readonly stack?: string };
  const text = error instanceof Error ? error.message : String(error);
  return stack === undefined ? text : `${text}\n${stack}`;
}
