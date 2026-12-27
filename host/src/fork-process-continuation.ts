// One Worker's forks: what the Rust core (host/src/fork-core.ts) needs from the
// host around it. The core keeps the saved stack, its order, the records of
// the modules' state and the sequence of steps.

import type { ForkActivationRegistration, ForkActivationRegistry } from "./fork-activation-registry";
import type { ForkCore, ForkCoreFrame, ForkCoreModule, ForkCoreSteps } from "./fork-core";
import type { DecodedSegmentedForkReferenceTransaction } from "./fork-reference-segments";
import { type ForkReplayEvent, type ForkResumeSource, ForkResumeTable } from "./fork-replay-events";
import {
  ForkCoreOperation,
  WPK_FORK_FRAME_IMPORT_PEEK,
  WPK_FORK_RESUME_IMPORT_PEEK,
  WPK_FORK_RESUME_IMPORT_TABLE,
} from "./generated/abi";
import {
  CONTINUATION_RESUME2_MODULE,
  CONTINUATION_RESUME2_SITES,
  CONTINUATION_RESUME3_MODULE,
  CONTINUATION_RESUME3_SITES,
  FORK_RESUME_CONTINUATION_SITES,
  FORK_RESUME_FRAME_COMMIT,
  FORK_RESUME_FRAME_RESERVE,
  FORK_RESUME_IN_PLACE,
  FORK_RESUME_MODULE,
  FORK_TABLES_MODULE,
  FORK_TABLES_RESUME_PEEK,
  FORK_TABLES_RESUME_TABLE_EXPORT,
} from "./generated/program-extensions";
import type { WasmGuestPointer } from "./wasm-guest-pointer";

const FRAME_RESERVE = "__wpk_fork_frame_reserve";
const FRAME_COMMIT = "__wpk_fork_frame_commit";
const FRAME_NEXT = "__wpk_fork_frame_next";

/**
 * `kandelo.continuation-resume.v3`'s import: resume code for `count` call
 * sites, at `sites`, of module instance `activation` of the process.
 */
export type ContinuationSitesImport = (activation: number, sites: number, count: number) => number;

/** The same import of the earlier versions, whose sites are the program's. */
export function programContinuationSites(
  resolve: ContinuationSitesImport,
): (sites: number, count: number) => number {
  return (sites, count) => resolve(0, sites, count);
}

/** Where a Worker's fork is. */
export type ForkPhase = "idle" | "capture" | "sealed-parent" | "parent-replay" | "child-replay" | "abort-replay";

export class ForkProcessContinuationCoordinator {
  readonly resumeTable = new ForkResumeTable();
  /** Modules whose imports exist and whose instance does not yet. */
  private readonly prepared = new Set<number>();
  private readonly replayed = new Set<number>();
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

  /**
   * `resumeSource` is the replay resume catalog of an instance whose own code
   * resumes its frames. Generated code resumes those of others.
   */
  registerActivation(
    registration: ForkActivationRegistration,
    module: ForkCoreModule,
    resumeSource: ForkResumeSource | undefined,
  ): void {
    this.requirePhase("idle", "register a module activation");
    const { activationId, instance } = registration;
    if (!this.prepared.has(activationId)) {
      throw new Error(`${this.label}: fork activation ${activationId} was not prepared`);
    }
    this.registry.registerActivation(registration, module);
    if (resumeSource !== undefined) {
      const table = instance.exports[FORK_TABLES_RESUME_TABLE_EXPORT];
      try {
        this.resumeTable.registerActivation(
          activationId, resumeSource, table instanceof WebAssembly.Table ? table : undefined);
      } catch (error) {
        this.registry.unregisterActivation(activationId);
        throw error;
      }
      this.replayed.add(activationId);
    }
    this.prepared.delete(activationId);
  }

  unregisterActivation(activationId: number): void {
    this.requirePhase("idle", "unregister a module activation");
    if (this.replayed.delete(activationId)) this.resumeTable.unregisterActivation(activationId);
    this.registry.unregisterActivation(activationId);
  }

  discardPreparedActivation(activationId: number): void {
    if (!this.prepared.delete(activationId)) {
      throw new Error(`${this.label}: fork activation ${activationId} is not prepared`);
    }
  }

  private frameStorage(activationId: number): {
    readonly reserve: (size: number | bigint) => WasmGuestPointer;
    readonly commit: (payload: WasmGuestPointer) => void;
  } {
    return {
      reserve: (size) => {
        const payload = this.core.reserveFrame(activationId, size);
        // A module that replays its frames goes back through them at once.
        if (payload === 0 || payload === 0n) this.beginCaptureAbort();
        return payload;
      },
      commit: (payload) => this.core.commitFrame(activationId, payload),
    };
  }

  private readonly resumePeek = (_typeDiagnostic: number): number => this.resumeTable.slotFor(this.core.nextFrame());

  /** The `env` imports of a module whose own code replays its frames. */
  continuationImports(activationId: number): Record<string, WebAssembly.ImportValue> {
    const { reserve, commit } = this.frameStorage(activationId);
    return {
      [FRAME_RESERVE]: reserve,
      [FRAME_COMMIT]: commit,
      [WPK_FORK_FRAME_IMPORT_PEEK]: (size: number | bigint) => this.core.replayFrame(activationId, size, false),
      [FRAME_NEXT]: (size: number | bigint) => this.core.replayFrame(activationId, size, true),
      [WPK_FORK_RESUME_IMPORT_PEEK]: this.resumePeek,
      [WPK_FORK_RESUME_IMPORT_TABLE]: this.resumeTable.table as unknown as WebAssembly.ImportValue,
    };
  }

  /**
   * The `kandelo.fork-resume.v1` namespace for one activation: the same
   * frame storage as the `env` imports, for an on-demand program, whose
   * frames generated code resumes. It has no replay imports. With it, the
   * `kandelo.continuation-resume` namespaces, which such a program declares
   * beside it for its guest-local continuations.
   */
  forkResumeImports(
    activationId: number,
    resumeInPlace?: () => void,
    continuationSites?: ContinuationSitesImport,
  ): WebAssembly.Imports {
    const { reserve, commit } = this.frameStorage(activationId);
    return {
      [FORK_RESUME_MODULE]: {
        [FORK_RESUME_FRAME_RESERVE]: reserve,
        [FORK_RESUME_FRAME_COMMIT]: commit,
        ...(resumeInPlace ? { [FORK_RESUME_IN_PLACE]: resumeInPlace } : {}),
        ...(continuationSites
          ? { [FORK_RESUME_CONTINUATION_SITES]: programContinuationSites(continuationSites) }
          : {}),
      },
      ...(continuationSites
        ? {
            [CONTINUATION_RESUME2_MODULE]: {
              [CONTINUATION_RESUME2_SITES]: programContinuationSites(continuationSites),
            },
            [CONTINUATION_RESUME3_MODULE]: { [CONTINUATION_RESUME3_SITES]: continuationSites },
          }
        : {}),
    };
  }

  /**
   * The `kandelo.fork-tables.v1` namespace, shared by every activation in
   * this Worker. The resume slot indexes the caller's own exported table,
   * which `ForkResumeTable` keeps identical to every other activation's.
   */
  forkTablesImports(): WebAssembly.Imports {
    return {
      [FORK_TABLES_MODULE]: {
        [FORK_TABLES_RESUME_PEEK]: this.resumePeek,
        ...this.registry.gcTransitAccessors(),
      },
    };
  }

  private run(operation: number, next: ForkPhase, at = 0, own = 0, ownBytes = 0): void {
    try {
      this.core.run(operation, this.steps, at, own, ownBytes);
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

  beginParentReplay(): void {
    this.requirePhase("sealed-parent", "go on after a fork");
    this.run(ForkCoreOperation.Resume, "parent-replay");
  }

  /** The kernel made no child. */
  beginAbortReplay(errno: number): void {
    this.requirePhase("sealed-parent", "go on after a failed fork");
    this.run(ForkCoreOperation.Resume, "abort-replay", 1);
    this.errno = errno;
  }

  /** There is no memory for the next frame, or none after the last one: go on from those that were saved. */
  beginCaptureAbort(): void {
    this.requirePhase("capture", "give up saving a stack");
    const errno = this.core.exhausted();
    this.run(ForkCoreOperation.ResumeExhausted, "abort-replay");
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
    this.requirePhase("abort-replay", "read why a fork failed");
    return this.errno;
  }

  /**
   * Go on in a child from the stack its parent saved at `stack`. A `vfork`
   * child has `own` memory for the globals and leaves the rest to its parent.
   */
  attachChild(options: {
    readonly stack: number;
    readonly records: number;
    readonly own?: { readonly address: number; readonly bytes: number };
    readonly decoded?: DecodedSegmentedForkReferenceTransaction;
    readonly adopt?: () => void;
  }): void {
    this.requirePhase("idle", "begin a child");
    if (this.prepared.size !== 0) {
      throw new Error(`${this.label}: child has ${this.prepared.size} incomplete activation(s)`);
    }
    const { stack, own, records, decoded, adopt } = options;
    this.steps = this.registry.steps({ records, decoded, adopt });
    this.run(ForkCoreOperation.ResumeChild, "child-replay", stack, own?.address, own?.bytes);
  }

  /** The program reached the call that forked, in all its frames. */
  finishReplay(): void {
    if (this.phase !== "parent-replay" && this.phase !== "child-replay" && this.phase !== "abort-replay") {
      throw new Error(`${this.label}: cannot finish a fork that is ${this.phase}`);
    }
    this.run(ForkCoreOperation.Finish, "idle");
  }

  phaseName(): ForkPhase {
    return this.phase;
  }

  private savedFrames(): ForkCoreFrame[] {
    this.frames ??= this.core.readFrames();
    if (this.frames.length === 0) throw new Error(`${this.label}: a saved stack has no frames`);
    return this.frames;
  }

  /**
   * The saved stack for the generator of its code, from the outermost frame,
   * before the kernel makes the child: the code is made while the child
   * starts. Undefined if the stack's modules replay their frames themselves.
   */
  capturedOnDemandSites(): readonly ForkCoreFrame[] | undefined {
    this.requirePhase("sealed-parent", "read the saved stack");
    const frames = this.savedFrames();
    return frames.some(({ activation }) => this.replayed.has(activation)) ? undefined : frames;
  }

  /** The saved stack for generated code to resume, from the outermost frame. */
  takeOnDemandFrames(): readonly ForkCoreFrame[] {
    return this.savedFrames();
  }

  /**
   * The outermost frame of a child's stack. A stack that begins at a fork
   * sink starts there, not at `_start` or a thread's function.
   */
  peekReplayRoot(): ForkReplayEvent | null {
    this.requirePhase("child-replay", "read a child's outermost frame");
    return this.core.nextFrame();
  }

  /** What a `vfork` child needs of its own: for the globals, and for references while they are restored. */
  borrowedReplayWorkspaceRequirements(): { readonly prefixBytes: number; readonly scratchBytes: number } {
    this.requirePhase("sealed-parent", "measure what a vfork child needs");
    return { prefixBytes: this.core.prefixBytes(), scratchBytes: this.registry.borrowedReplayScratchCapacity() };
  }

  abort(): void {
    this.run(ForkCoreOperation.Cancel, "idle");
  }

  clear(): void {
    if (this.phase !== "idle") this.abort();
    this.resumeTable.clear();
    this.replayed.clear();
    this.prepared.clear();
    this.registry.clear();
  }

  private requirePhase(expected: ForkPhase, operation: string): void {
    if (this.phase !== expected) {
      throw new Error(`${this.label}: cannot ${operation} while the fork is ${this.phase}; expected ${expected}`);
    }
  }
}
