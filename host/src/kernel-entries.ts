/**
 * How a part of the kernel Worker calls the kernel. `CentralizedKernelWorker`
 * has the kernel and lets in one call at a time.
 */
import type { KernelVoidIngressScope } from "./kernel-entry-gate";
import type { KernelScratchRegion } from "./kernel-scratch";

/** What an operation may use as long as it is in the kernel. */
export interface KernelWorkerEntryContext {
  readonly instance: WebAssembly.Instance;
  readonly scope: KernelVoidIngressScope;
  /**
   * Schedule protocol work that must complete before any observer or later
   * ingress can run. A throw or non-undefined return poisons this kernel
   * generation, and the remainder of the detached batch is discarded.
   */
  readonly deferProtocolEffect:
    (operation: () => undefined) => undefined;
  /**
   * Start host-owned asynchronous work only after this scope is revoked.
   * Continuations receive no retained entry authority and must validate their
   * exact channel/generation through a fresh ingress before touching Wasm.
   */
  readonly deferProtocolTransactionStart:
    (operation: () => undefined) => undefined;
  /**
   * Schedule an observer-only host effect in exact registration order. An
   * observer failure is reported and later records continue; a protocol
   * failure latches the generation fatal and discards the remainder. The
   * callback must not retain kernel scratch or attempt to use this context.
   */
  readonly deferObserverEffect:
    (operation: () => undefined) => undefined;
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
