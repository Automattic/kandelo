// The side of `fork` that runs in the forking thread is Rust
// (crates/process-runtime), in this Worker's own instance of the kernel
// (crates/kernel/src/wasm_api/fork_core.rs). This calls it.
//
// WHY JavaScript: only the host can call the kernel's exports from this Worker
// and do the steps that need the engine, such as calling the program's exports.

import { ContinuationAllocationError } from "./fork-continuation";
import type { ForkCoreCall, ThreadKernel } from "./direct/direct-kernel-instance";
import type { ForkModuleStateRecord, ForkModuleStateRecordKind, ForkModuleStateRecordView } from "./fork-module-state";
import { FORK_CORE_FAULT, FORK_CORE_NO_FRAME, ForkCoreOperation, ForkCoreStep } from "./generated/abi";
import {
  borrowOrCopyProcessBytes, readProcessBytes, writeProcessBytes, type ProcessMemorySource,
} from "./process-memory-views";

/** A pointer or index as a program passes it to its host. */
type GuestNumber = number | bigint;

/** `References` in crates/process-runtime/src/sequence.rs, by number. */
export const ForkCoreReferences = ["begin", "save", "resume", "restore", "finish", "abort"] as const;

/** What only the engine can do during a fork. */
export interface ForkCoreSteps {
  /** Call an export that saves or restores something, and return the module's `wpk_fork_state`. */
  call(module: number, name: string, argument: number): number;
  /** The 32 bytes that identify a module's code. */
  identity(module: number): Uint8Array;
  references(phase: (typeof ForkCoreReferences)[number]): void;
  /** Add the host's own records, made from those the modules saved. */
  addRecords?(): void;
}

/** What the core knows of a module. */
export interface ForkCoreModule {
  /** Bytes at the start of its saved frames for the module's own globals. */
  readonly prefix: number;
  /**
   * The size of its largest frame, if generated code resumes its frames;
   * undefined for a module that replays them. Asked for before the first fork
   * only, since it reads the module and most programs never fork.
   */
  readonly largestFrame?: () => number;
}

/** A frame of the saved stack. */
export interface ForkCoreFrame {
  readonly activation: number;
  readonly payload: number;
  readonly ordinal: number;
  readonly call: number;
}

/** A table as one module names it. */
export interface ForkTableName {
  readonly activationId: number;
  readonly ownerId: number;
}

const IDENTITY_BYTES = 32;
/** `Report` in fork_core.rs, without the frames behind it, and one of those. */
const REPORT_BYTES = 40;
const FRAME_BYTES = 24;

export class ForkCore {
  #kernel: ThreadKernel | undefined;
  /** `Report` in fork_core.rs. */
  #report = 0;
  readonly #modules = new Map<number, ForkCoreModule>();
  /** Those of them that the kernel knows. */
  readonly #told = new Set<number>();
  /**
   * The names of each table that several modules share.
   *
   * WHY asked for only when the state is made: every library shares its
   * program's function table. Most threads never fork or change a table, and
   * telling the kernel of it made each of them hold its own state.
   */
  sharedTables: () => Iterable<readonly ForkTableName[]> = () => [];
  readonly #texts = new Map<number, string>();

  constructor(
    private readonly memory: ProcessMemorySource,
    readonly ptrWidth: 4 | 8,
    private readonly channelOffset: number,
    private readonly threadKernel: () => ThreadKernel,
    private readonly label: string,
  ) {}

  /** Make the thread's state in the kernel, which most programs never need. */
  #open(): void {
    if (this.#kernel !== undefined) return;
    const kernel = this.threadKernel();
    this.#report = Number(kernel.call("open", this.ptrWidth, BigInt(this.channelOffset), 0));
    if (this.#report === 0) throw this.#failure(12n);
    this.#kernel = kernel;
    for (const names of this.sharedTables()) this.shareTable(names);
  }

  /** The answer of a call, whose failure is thrown. */
  #call(name: ForkCoreCall, ...values: GuestNumber[]): bigint {
    this.#open();
    return this.#check(this.#kernel!.call(name, ...values) as bigint);
  }

  #failure(errno: bigint): Error {
    return new ContinuationAllocationError(Number(errno), 0, `${this.label}: fork failed errno=${errno}`);
  }

  #check(result: bigint): bigint {
    if (result >= 0n) return result;
    if (result !== FORK_CORE_FAULT) throw this.#failure(-result);
    const report = this.#view();
    throw new Error(`${this.label}: ${this.#text(report)} `
      + `(0x${report.getBigUint64(24, true).toString(16)}, 0x${report.getBigUint64(32, true).toString(16)})`);
  }

  #view(): DataView {
    return new DataView(this.#kernel!.read(this.#report, REPORT_BYTES).buffer);
  }

  #text(report: DataView): string {
    const at = report.getUint32(12, true);
    let text = this.#texts.get(at);
    if (text === undefined) {
      text = new TextDecoder().decode(this.#kernel!.read(at, report.getUint32(16, true)));
      this.#texts.set(at, text);
    }
    return text;
  }

  #pointer(value: bigint): GuestNumber {
    return this.ptrWidth === 8 ? value : Number(value);
  }

  /** WebAssembly passes a 32-bit address from 2 GiB up as a negative number. */
  #address(value: GuestNumber): bigint {
    return BigInt.asUintN(this.ptrWidth * 8, BigInt(value));
  }

  /** Tell the kernel of the modules that came since the last fork. */
  #tellModules(): void {
    for (const [id, { prefix, largestFrame }] of this.#modules) {
      if (this.#told.has(id)) continue;
      this.#call("add_module", id, prefix, BigInt(largestFrame?.() ?? -1));
      this.#told.add(id);
    }
  }

  addModule(id: number, module: ForkCoreModule): void {
    this.#modules.set(id, module);
  }

  removeModule(id: number): void {
    if (this.#kernel !== undefined) {
      // It may have changed tables, which the kernel forgets with the module.
      this.#tellModules();
      this.#call("remove_module", id);
      this.#told.delete(id);
    }
    this.#modules.delete(id);
  }

  /**
   * Room for a frame. Bit 0 is set if it is the last one there is memory for;
   * 0 means that a module that replays its frames has none for this one.
   */
  reserveFrame(id: number, bytes: GuestNumber): GuestNumber {
    return this.#pointer(this.#call("reserve_frame", id, BigInt(bytes)));
  }

  commitFrame(id: number, payload: GuestNumber): void {
    this.#call("commit_frame", id, this.#address(payload));
  }

  /** The saved stack, from the outermost frame. */
  readFrames(): ForkCoreFrame[] {
    const frames: ForkCoreFrame[] = [];
    for (let count; (count = Number(this.#call("read_frames"))) !== 0;) {
      const batch = new DataView(this.#kernel!.read(this.#report + REPORT_BYTES, count * FRAME_BYTES).buffer);
      for (let at = 0; at < batch.byteLength; at += FRAME_BYTES) {
        frames.push({
          payload: Number(batch.getBigUint64(at, true)),
          activation: batch.getUint32(at + 8, true),
          ordinal: batch.getUint32(at + 12, true),
          call: batch.getUint32(at + 16, true),
        });
      }
    }
    return frames;
  }

  /** The frame that a module replays next, if there is one. */
  nextFrame(): { readonly activationId: number; readonly functionOrdinal: number } | null {
    this.#open();
    const next = this.#kernel!.call("next_frame") as bigint;
    if (next === FORK_CORE_NO_FRAME) return null;
    this.#check(next);
    return { activationId: Number(next >> 32n), functionOrdinal: Number(next & 0xffff_ffffn) };
  }

  /** Where the frame is that a module replays next. `take` moves on to the one after it. */
  replayFrame(id: number, bytes: GuestNumber, take: boolean): GuestNumber {
    return this.#pointer(this.#call("replay_frame", id, BigInt(bytes), Number(take)));
  }

  /** The memory a `vfork` child needs of its own for the saved stack. */
  prefixBytes(): number {
    return Number(this.#call("prefix_bytes"));
  }

  /** The errno for which no more frames can be saved, or 0. */
  exhausted(): number {
    return Number(this.#call("exhausted"));
  }

  /** The address of the records of the fork that is under way. */
  recordsUnderWay(): number {
    return Number(this.#call("records"));
  }

  reserveRecord(kind: number, activationId: number, ownerId: number, bytes: GuestNumber): GuestNumber {
    return this.#pointer(this.#call("reserve_record", kind, activationId, ownerId, BigInt(bytes)));
  }

  commitRecord(payload: GuestNumber): void {
    this.#call("commit_record", this.#address(payload));
  }

  findRecord(kind: number, activationId: number, ownerId: number, ordinal: number): GuestNumber {
    return this.#pointer(this.#call("find_record", kind, activationId, ownerId, ordinal));
  }

  appendRecord({ kind, activationId, ownerId, payload }: ForkModuleStateRecord): void {
    const at = this.reserveRecord(kind, activationId, ownerId, payload.byteLength);
    writeProcessBytes(this.memory, Number(at), payload);
    this.commitRecord(at);
  }

  /** The records at `root`. A payload may be a view of the program's memory. */
  records(root: number): ForkModuleStateRecordView[] {
    const records: ForkModuleStateRecordView[] = [];
    for (let first = BigInt(root); this.#call("next_record", this.ptrWidth, first) !== 0n; first = 0n) {
      const report = this.#view();
      const [at, bytes] = [24, 32].map((offset) => Number(report.getBigUint64(offset, true))) as [number, number];
      records.push({
        kind: report.getUint32(0, true) as ForkModuleStateRecordKind,
        activationId: report.getUint32(4, true),
        ownerId: report.getUint32(8, true),
        payload: borrowOrCopyProcessBytes(this.memory, at, bytes).bytes,
      });
    }
    return records;
  }

  releaseRecords(root: number): void {
    this.#call("release_records", this.ptrWidth, BigInt(root));
  }

  markTable(activationId: number, ownerId: number, firstPage: GuestNumber, pageCount: GuestNumber): void {
    this.#call("mark_table", activationId, ownerId,
      BigInt.asUintN(64, BigInt(firstPage)), BigInt.asUintN(64, BigInt(pageCount)));
  }

  changedPages(activationId: number, ownerId: number): number {
    // Without a state in the kernel, no table has changed.
    return this.#kernel === undefined ? 0 : Number(this.#call("changed_pages", activationId, ownerId));
  }

  changedPage(activationId: number, ownerId: number, ordinal: number): bigint {
    return this.#call("changed_page", activationId, ownerId, ordinal);
  }

  savesTable(activationId: number, ownerId: number): boolean {
    if (this.#kernel === undefined) {
      // As `shareTable` will tell the kernel.
      const isIt = (name: ForkTableName): boolean => name.activationId === activationId && name.ownerId === ownerId;
      const names = [...this.sharedTables()].find((names) => names.some(isIt));
      return names === undefined || isIt(names[0]!);
    }
    return this.#call("saves_table", activationId, ownerId) !== 0n;
  }

  /** These names are one table, which the first one's module saves. */
  shareTable([first, ...others]: readonly ForkTableName[]): void {
    if (first === undefined || this.#kernel === undefined) return;
    this.#call("set_saves_table", first.activationId, first.ownerId, 1);
    for (const { activationId, ownerId } of others) {
      this.#call("share_table", activationId, ownerId, first.activationId, first.ownerId);
    }
  }

  /** Save the changed tables of every module. Returns the records' address; they are the caller's to release. */
  saveTables(steps: ForkCoreSteps): number {
    this.run(ForkCoreOperation.SaveTables, steps);
    return Number(this.#call("take_records"));
  }

  restoreTables(root: number, steps: ForkCoreSteps): void {
    this.run(ForkCoreOperation.RestoreTables, steps, root);
  }

  /**
   * Do an operation (`ForkCoreOperation`), step by step. If it fails, the
   * thread is as if it had not forked.
   */
  run(operation: number, steps: ForkCoreSteps, at = 0, own = 0, ownBytes = 0): void {
    this.#open();
    this.#tellModules();
    this.#call("begin", operation, BigInt(at), BigInt(own), BigInt(ownBytes));
    let answer = 0;
    for (;;) {
      // If this fails, the kernel has undone the operation already.
      this.#call("step", answer);
      const report = this.#view();
      if (report.getUint32(0, true) === ForkCoreStep.Done) return;
      try {
        answer = this.#perform(report, steps);
      } catch (error) {
        if (operation !== ForkCoreOperation.Cancel) this.run(ForkCoreOperation.Cancel, steps);
        throw error;
      }
    }
  }

  #perform(report: DataView, steps: ForkCoreSteps): number {
    const module = report.getUint32(4, true);
    const at = Number(report.getBigUint64(24, true));
    switch (report.getUint32(0, true)) {
      case ForkCoreStep.Call:
        return steps.call(module, this.#text(report), at);
      case ForkCoreStep.WriteIdentity:
        writeProcessBytes(this.memory, at, steps.identity(module));
        return 0;
      case ForkCoreStep.CheckIdentity: {
        const expected = steps.identity(module);
        return Number(readProcessBytes(this.memory, at, IDENTITY_BYTES).every((byte, index) => byte === expected[index]));
      }
      case ForkCoreStep.References:
        steps.references(ForkCoreReferences[report.getUint32(8, true)]!);
        return 0;
      case ForkCoreStep.AddRecords:
        steps.addRecords?.();
        return 0;
      default:
        throw new Error(`${this.label}: the kernel asks for step ${report.getUint32(0, true)} of a fork`);
    }
  }
}
