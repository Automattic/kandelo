// One Worker's forks: what the Rust core (host/src/program/fork-core.ts) needs from the
// host around it. The core keeps the saved stack, its order, the records of
// the modules' state and the sequence of steps.

import type { ForkActivationRegistration, ForkActivationRegistry } from "./fork-activation-registry";
import type { ForkCore, ForkCoreFrame, ForkCoreModule, ForkCoreSteps } from "./fork-core";
import { ForkCoreOperation } from "../generated/abi";
import {
  CONTINUATION_RESUME_MODULE,
  CONTINUATION_RESUME_SITES,
  FORK_RESUME_FRAME_COMMIT,
  FORK_RESUME_FRAME_RESERVE,
  FORK_RESUME_IN_PLACE,
  FORK_RESUME_MODULE,
  FORK_TABLES_MODULE,
} from "../generated/program-extensions";
import type { WasmGuestPointer } from "./wasm-guest-pointer";

/**
 * `kandelo.continuation-resume.v3`'s import: resume code for `count` call
 * sites, at `sites`, of module instance `activation` of the process.
 */
export type ContinuationSitesImport = (activation: number, sites: number, count: number) => number;

/** Where a Worker's fork is. */
export type ForkPhase = "idle" | "capture" | "sealed-parent" | "parent-resume" | "child-resume" | "failed-resume";

export class ForkProcessContinuationCoordinator {
  /** Modules whose imports exist and whose instance does not yet. */
  private readonly prepared = new Set<number>();
  private phase: ForkPhase = "idle";
  /** Why the fork that is under way failed. */
  private errno = 0;
  /** The saved stack, once read. A fork reads it once: it stays where it is. */
  private frames: ForkCoreFrame[] | null = null;
  private steps: ForkCoreSteps;

  constructor(
    private readonly core: ForkCore,
    private readonly registry: ForkActivationRegistry,
    private readonly label: string,
  ) {
    this.steps = registry.steps({});
  }

  /** A module's imports are bound before its instance exists. */
  prepareActivation(activationId: number): void {
    this.requirePhase("idle", "prepare a module activation");
    if (this.prepared.has(activationId)) {
      throw new Error(`${this.label}: fork activation ${activationId} is already prepared`);
    }
    this.prepared.add(activationId);
  }

  registerActivation(registration: ForkActivationRegistration, module: ForkCoreModule): void {
    this.requirePhase("idle", "register a module activation");
    const { activationId } = registration;
    if (!this.prepared.has(activationId)) {
      throw new Error(`${this.label}: fork activation ${activationId} was not prepared`);
    }
    this.registry.registerActivation(registration, module);
    this.prepared.delete(activationId);
  }

  unregisterActivation(activationId: number): void {
    this.requirePhase("idle", "unregister a module activation");
    this.registry.unregisterActivation(activationId);
  }

  discardPreparedActivation(activationId: number): void {
    if (!this.prepared.delete(activationId)) {
      throw new Error(`${this.label}: fork activation ${activationId} is not prepared`);
    }
  }

  /**
   * The `kandelo.fork-resume.v1` namespace for one activation: where it saves
   * its frames, which generated code resumes. With it, the
   * `kandelo.continuation-resume.v3` namespace, which such a program declares
   * beside it for its guest-local continuations.
   */
  forkResumeImports(
    activationId: number,
    resumeInPlace?: () => void,
    continuationSites?: ContinuationSitesImport,
  ): WebAssembly.Imports {
    return {
      [FORK_RESUME_MODULE]: {
        [FORK_RESUME_FRAME_RESERVE]: (size: number | bigint): WasmGuestPointer =>
          this.core.reserveFrame(activationId, size),
        [FORK_RESUME_FRAME_COMMIT]: (payload: WasmGuestPointer): void =>
          this.core.commitFrame(activationId, payload),
        ...(resumeInPlace ? { [FORK_RESUME_IN_PLACE]: resumeInPlace } : {}),
      },
      ...(continuationSites
        ? { [CONTINUATION_RESUME_MODULE]: { [CONTINUATION_RESUME_SITES]: continuationSites } }
        : {}),
    };
  }

  /** The `kandelo.fork-tables.v1` namespace, shared by every activation in this Worker. */
  forkTablesImports(): WebAssembly.Imports {
    return { [FORK_TABLES_MODULE]: { ...this.registry.gcTransitAccessors() } };
  }

  private run(operation: number, next: ForkPhase, at = 0, borrowed = false): void {
    try {
      this.core.run(operation, this.steps, at, borrowed);
    } catch (error) {
      this.reset();
      throw error;
    }
    if (next === "idle") this.reset();
    else this.phase = next;
  }

  private reset(): void {
    this.phase = "idle";
    this.errno = 0;
    this.frames = null;
    this.steps = this.registry.steps({});
  }

  /**
   * Save the state of every module, and have the program save its frames once
   * its `fork` import returns. `addRecords` adds the host's own.
   */
  beginCapture(addRecords?: () => void): void {
    this.requirePhase("idle", "begin a fork");
    if (this.prepared.size !== 0) {
      throw new Error(`${this.label}: cannot fork with ${this.prepared.size} incomplete activation(s)`);
    }
    this.steps = this.registry.steps({ addRecords });
    this.run(ForkCoreOperation.Save, "capture");
  }

  /** The program has saved its frames: complete what the child will find. */
  sealCapture(): void {
    this.requirePhase("capture", "complete a saved stack");
    this.run(ForkCoreOperation.Seal, "sealed-parent");
  }

  beginParentResume(): void {
    this.requirePhase("sealed-parent", "go on after a fork");
    this.run(ForkCoreOperation.Resume, "parent-resume");
  }

  /** The kernel made no child. */
  beginFailedResume(errno: number): void {
    this.requirePhase("sealed-parent", "go on after a failed fork");
    this.run(ForkCoreOperation.Resume, "failed-resume");
    this.errno = errno;
  }

  /** There is no memory for the next frame, or none after the last one: go on from those that were saved. */
  beginExhaustedResume(): void {
    this.requirePhase("capture", "give up saving a stack");
    const errno = this.core.exhausted();
    this.run(ForkCoreOperation.ResumeExhausted, "failed-resume");
    this.errno = errno;
  }

  /**
   * Whether the frame that was just saved ends the stack for want of memory.
   * If not, it is a sink (docs/plans/2026-10-02-fork-sinks.md).
   */
  captureStorageExhausted(): boolean {
    this.requirePhase("capture", "check the room for frames");
    return this.core.exhausted() !== 0;
  }

  /** The errno with which the fork that is resumed failed. */
  abortErrno(): number {
    this.requirePhase("failed-resume", "read why a fork failed");
    return this.errno;
  }

  /**
   * Go on in a child from the stack its parent saved at `stack`. A `vfork`
   * child has `borrowed` it, and leaves it to its parent as it was.
   */
  attachChild(options: { readonly stack: number; readonly borrowed: boolean }): void {
    this.requirePhase("idle", "begin a child");
    if (this.prepared.size !== 0) {
      throw new Error(`${this.label}: child has ${this.prepared.size} incomplete activation(s)`);
    }
    this.run(ForkCoreOperation.ResumeChild, "child-resume", options.stack, options.borrowed);
  }

  /** The program reached the call that forked, in all its frames. */
  finishResume(): void {
    if (this.phase !== "parent-resume" && this.phase !== "child-resume" && this.phase !== "failed-resume") {
      throw new Error(`${this.label}: cannot finish a fork that is ${this.phase}`);
    }
    this.run(ForkCoreOperation.Finish, "idle");
  }

  phaseName(): ForkPhase {
    return this.phase;
  }

  /**
   * The saved stack for the generator of its code, from the outermost frame.
   * The parent reads it before the kernel makes the child too: the code is
   * made while the child starts.
   */
  savedFrames(): readonly ForkCoreFrame[] {
    this.frames ??= this.core.readFrames();
    if (this.frames.length === 0) throw new Error(`${this.label}: a saved stack has no frames`);
    return this.frames;
  }

  /** The scratch memory that a `vfork` child needs of its own for the code that makes references. */
  borrowedScratchBytes(): number {
    this.requirePhase("sealed-parent", "measure what a vfork child needs");
    return this.core.scratchBytes();
  }

  abort(): void {
    this.run(ForkCoreOperation.Cancel, "idle");
  }

  clear(): void {
    if (this.phase !== "idle") this.abort();
    this.prepared.clear();
    this.registry.clear();
  }

  private requirePhase(expected: ForkPhase, operation: string): void {
    if (this.phase !== expected) {
      throw new Error(`${this.label}: cannot ${operation} while the fork is ${this.phase}; expected ${expected}`);
    }
  }
}
