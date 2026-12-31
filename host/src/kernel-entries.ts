/**
 * How a part of the kernel Worker calls the kernel. `CentralizedKernelWorker`
 * has the kernel and lets in one call at a time.
 */
import type { KernelEntryEffectRegistrar, KernelVoidIngressScope } from "./kernel-entry-gate";
import type { KernelScratchRegion } from "./kernel-scratch";

/** What an operation may use as long as it is in the kernel. */
export interface KernelWorkerEntryContext extends KernelEntryEffectRegistrar {
  /** The kernel, for this operation only. */
  readonly instance: WebAssembly.Instance;
  readonly scope: KernelVoidIngressScope;
}

export interface KernelEntries {
  /** Run `operation` now, or as soon as nobody else is in the kernel. */
  run(label: string, operation: (entry: KernelWorkerEntryContext) => undefined): void;
  /** The answer to `ask`, now. An error in it stops the kernel. Throws
   * `KernelReentrantEntryError` if somebody is in the kernel. */
  ask<T>(label: string, ask: (entry: KernelWorkerEntryContext) => T): T;
  /** The kernel memory for the arguments and results of a call, and the kernel
   * whose memory it is. */
  memory(): { readonly scratch: KernelScratchRegion; readonly instance: WebAssembly.Instance };
}
