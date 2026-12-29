// One Worker's forks: what the Rust core (host/src/program/fork-core.ts) needs from the
// host around it. The core keeps the saved stack, its order, the records of
// the modules' state and the sequence of steps.
//
// WHY JavaScript: the program's fork import and the loop that runs its stack
// are calls into and out of the engine.

import type { ForkActivationRegistration, ForkActivationRegistry } from "./fork-activation-registry";
import {
  ContinuationAllocationError, type ForkCore, type ForkCoreFrame, type ForkCoreModule, type ForkCoreSteps,
} from "./fork-core";
import {
  ForkCoreOperation, PROCESS_FORK_MODE_FORK, PROCESS_FORK_MODE_VFORK, type ProcessForkMode,
} from "../generated/abi";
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

/** What a Worker does around the forks of its thread. */
export interface ForkWorker {
  /** Keep the process's libraries as they are until `release`. */
  hold(): void;
  release(): void;
  /** Add the host's own records to those of the modules. */
  addRecords(): void;
  /** A head start for the code that resumes this stack. */
  prepare(frames: readonly ForkCoreFrame[]): void;
  /** Make the system call: the child's pid, or a negative errno. */
  ask(mode: ProcessForkMode, scratchBytes: number): number;
  /** Go on from the saved stack, whose innermost call is `fork`. */
  resume(frames: readonly ForkCoreFrame[], fork: () => number): unknown;
}

const EAGAIN = 11;
const EINVAL = 22;

export class ForkProcessContinuationCoordinator {
  /** Modules whose imports exist and whose instance does not yet. */
  private readonly prepared = new Set<number>();
  /** What the thread does: run, save its stack, or go on from it. */
  private phase: "idle" | "saving" | "resuming" = "idle";
  private mode: ProcessForkMode = PROCESS_FORK_MODE_FORK;
  /** What the program's call answers once its stack has been resumed. */
  private result = 0;
  /** In a child until it reaches its parent's call: tell the host, and wait
   * until the kernel lets the child go on. */
  private arrive: (() => void) | undefined;
  /** The memory is a `vfork` parent's. */
  private borrows = false;
  /** The saved stack, once read. A fork reads it once: it stays where it is. */
  private frames: ForkCoreFrame[] | null = null;
  private steps: ForkCoreSteps;

  constructor(
    private readonly core: ForkCore,
    private readonly registry: ForkActivationRegistry,
    private readonly worker: ForkWorker,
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

  private run(operation: number, next: "idle" | "saving" | "resuming", at = 0): void {
    try {
      this.core.run(operation, this.steps, at, this.borrows);
    } catch (error) {
      this.reset();
      throw error;
    }
    if (next === "idle") this.reset();
    else this.phase = next;
  }

  private reset(): void {
    this.phase = "idle";
    this.frames = null;
    this.steps = this.registry.steps({});
  }

  /** The program called `fork`, or its resumed stack reached that call. */
  called(mode: number): number {
    if (mode !== PROCESS_FORK_MODE_FORK && mode !== PROCESS_FORK_MODE_VFORK) return -EINVAL;
    if (this.phase === "resuming") return this.reached(mode);
    this.requirePhase("idle", "fork");
    // A second borrower of the parked parent's memory is refused; an ordinary
    // fork copies it (the kernel enforces the same split).
    if (this.borrows && mode === PROCESS_FORK_MODE_VFORK) return -EAGAIN;
    this.requireComplete();
    this.mode = mode;
    this.steps = this.registry.steps({ addRecords: () => this.worker.addRecords() });
    // Every record and the first room for frames is there before any user
    // frame is saved. If that fails, nothing of it is left.
    try {
      this.worker.hold();
      this.run(ForkCoreOperation.Save, "saving");
    } catch (error) {
      this.worker.release();
      if (error instanceof ContinuationAllocationError) return -error.errno;
      throw error;
    }
    return 0; // The program unwinds, and does not see this.
  }

  /** The program reached the call that forked, in all its frames. */
  private reached(mode: ProcessForkMode): number {
    if (mode !== this.mode) throw new Error(`${this.label}: a fork of mode ${this.mode} goes on in one of mode ${mode}`);
    try {
      this.run(ForkCoreOperation.Finish, "idle");
    } finally {
      this.worker.release();
    }
    const { arrive } = this;
    this.arrive = undefined;
    arrive?.();
    return this.result;
  }

  /** The program has saved its frames: fork, and go on from them. */
  private fork(): void {
    this.run(ForkCoreOperation.Seal, "saving");
    this.worker.prepare(this.savedFrames());
    this.result = this.worker.ask(this.mode, this.mode === PROCESS_FORK_MODE_VFORK ? this.core.scratchBytes() : 0);
    this.run(ForkCoreOperation.Resume, "resuming");
  }

  /**
   * The frame that was just saved is the last one: there is no memory for
   * another, and the fork fails, or it is a sink
   * (docs/plans/2026-10-02-fork-sinks.md), whose callers never unwind.
   */
  endInPlace(): void {
    this.requirePhase("saving", "end a saved stack");
    const errno = this.core.exhausted();
    if (errno === 0) return this.fork();
    this.result = -errno;
    this.run(ForkCoreOperation.ResumeExhausted, "resuming");
  }

  /**
   * Go on in a child from the stack its parent saved at `stack`. A `vfork`
   * child has `borrowed` it, and leaves it to its parent as it was.
   */
  attachChild(options: {
    readonly stack: number; readonly borrowed: boolean; readonly mode: ProcessForkMode; readonly arrive: () => void;
  }): void {
    this.requirePhase("idle", "begin a child");
    this.requireComplete();
    this.borrows = options.borrowed;
    this.mode = options.mode;
    this.result = 0;
    this.arrive = options.arrive;
    this.run(ForkCoreOperation.ResumeChild, "resuming", options.stack);
  }

  /** Resume the saved stack. Returns what its outermost function returns. */
  private resume(): unknown {
    return this.worker.resume(this.savedFrames(), this.leaf);
  }

  /** The innermost call of a resumed stack. */
  readonly leaf = (): number => this.called(this.mode);

  /**
   * Run `start`, or what is left of a child's stack, to its end, with all its
   * forks. `unwound` knows the exception with which a program unwinds.
   */
  runToEnd(start: () => unknown, unwound: (error: unknown) => boolean): unknown {
    for (;;) {
      let result: unknown;
      try {
        // Only a program that is no fork child has nothing to resume, once.
        result = this.phase === "idle" ? start() : this.resume();
      } catch (error) {
        if (!unwound(error)) throw error;
        this.requirePhase("saving", "unwind");
      }
      if (this.phase === "idle") return result;
      this.requirePhase("saving", "return from the program");
      this.fork();
    }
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

  clear(): void {
    if (this.phase !== "idle") this.run(ForkCoreOperation.Cancel, "idle");
    this.prepared.clear();
    this.registry.clear();
  }

  private requireComplete(): void {
    if (this.prepared.size !== 0) {
      throw new Error(`${this.label}: cannot fork with ${this.prepared.size} incomplete activation(s)`);
    }
  }

  private requirePhase(expected: "idle" | "saving", operation: string): void {
    if (this.phase !== expected) {
      throw new Error(`${this.label}: cannot ${operation} while the thread is ${this.phase}; expected ${expected}`);
    }
  }
}
