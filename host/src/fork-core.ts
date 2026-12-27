// The side of `fork` that runs in the forking thread is Rust
// (crates/process-runtime), in this Worker's own instance of the kernel
// (crates/kernel/src/wasm_api/fork_core.rs). This calls it.
//
// WHY JavaScript: only the host can call the kernel's exports from this Worker
// and do the steps that need the engine, such as calling the program's exports.

import { ContinuationAllocationError } from "./fork-continuation";
import type { ForkCoreCall, ThreadKernel } from "./direct/direct-kernel-instance";
import type { ForkModuleStateRecord, ForkModuleStateRecordKind, ForkModuleStateRecordView } from "./fork-module-state";
import { FORK_CORE_FAULT, ForkCoreOperation, ForkCoreStep } from "./generated/abi";
import {
  borrowOrCopyProcessBytes, readProcessBytes, writeProcessBytes, type ProcessMemorySource,
} from "./process-memory-views";

/** A pointer or index as a program passes it to its host. */
type GuestNumber = number | bigint;

/** `References` in crates/process-runtime/src/sequence.rs, by number. */
export const ForkCoreReferences = ["begin", "save", "resume", "restore", "finish", "abort"] as const;

/** What only the engine can do during a fork. */
export interface ForkCoreSteps {
  /** Call an export of a module that saves or restores its state. */
  call(module: number, name: string, argument: number): void;
  /** The 32 bytes that identify a module's code. */
  identity(module: number): Uint8Array;
  references(phase: (typeof ForkCoreReferences)[number]): void;
}

/** Where the program's exports put their records and find them again. */
export interface ForkRecords {
  reserveRecord(kind: number, activationId: number, ownerId: number, bytes: GuestNumber): GuestNumber;
  commitRecord(payload: GuestNumber): void;
  findRecord(kind: number, activationId: number, ownerId: number, ordinal: number): GuestNumber;
}

/** A table as one module names it. */
export interface ForkTableName {
  readonly activationId: number;
  readonly ownerId: number;
}

const IDENTITY_BYTES = 32;

export class ForkCore implements ForkRecords {
  #kernel: ThreadKernel | undefined;
  /** `Report` in fork_core.rs. */
  #report = 0;
  readonly #modules = new Set<number>();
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
    private readonly ptrWidth: 4 | 8,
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
    for (const module of this.#modules) this.#tellModule(module);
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
    return new DataView(this.#kernel!.read(this.#report, 40).buffer);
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

  #tellModule(module: number): void {
    // Its frames are still saved by fork-continuation.ts.
    this.#call("add_module", module, 2 * this.ptrWidth, -1n);
  }

  addModule(module: number): void {
    this.#modules.add(module);
    if (this.#kernel !== undefined) this.#tellModule(module);
  }

  removeModule(module: number): void {
    this.#modules.delete(module);
    if (this.#kernel !== undefined) this.#call("remove_module", module);
  }

  reserveRecord(kind: number, activationId: number, ownerId: number, bytes: GuestNumber): GuestNumber {
    return this.#pointer(this.#call("reserve_record", kind, activationId, ownerId, BigInt(bytes)));
  }

  commitRecord(payload: GuestNumber): void {
    this.#call("commit_record", BigInt(payload));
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
    this.#run(ForkCoreOperation.SaveTables, 0, steps);
    return Number(this.#call("take_records"));
  }

  restoreTables(root: number, steps: ForkCoreSteps): void {
    this.#run(ForkCoreOperation.RestoreTables, root, steps);
  }

  #run(operation: number, at: number, steps: ForkCoreSteps): void {
    this.#call("begin", operation, BigInt(at));
    let answer = 0;
    for (;;) {
      // If this fails, the kernel has undone the operation already.
      this.#call("step", answer);
      const report = this.#view();
      if (report.getUint32(0, true) === ForkCoreStep.Done) return;
      try {
        answer = this.#perform(report, steps);
      } catch (error) {
        if (operation !== ForkCoreOperation.Cancel) this.#run(ForkCoreOperation.Cancel, 0, steps);
        throw error;
      }
    }
  }

  #perform(report: DataView, steps: ForkCoreSteps): number {
    const module = report.getUint32(4, true);
    const at = Number(report.getBigUint64(24, true));
    switch (report.getUint32(0, true)) {
      case ForkCoreStep.Call:
        steps.call(module, this.#text(report), at);
        return 0;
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
      default:
        throw new Error(`${this.label}: the kernel asks for step ${report.getUint32(0, true)} of a fork`);
    }
  }
}
