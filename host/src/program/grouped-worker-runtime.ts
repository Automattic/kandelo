import { memoryGroupAccess, prepareMemoryGroupQueueUnlock } from './memory-group-notification';
import * as G from '../generated/program-extensions';
import { MemoryGroupImportGuard } from './memory-group-import-guard';
import { MemoryGroupProtocolFault } from '../shared/memory-group-protocol';
import { decodeProcessMemoryDescriptor, type GroupReplicaMemoryExpectation, type GroupReplicaMemoryDescriptor } from './process-memory-descriptor';
import { GroupProcessAddressSpace, ProcessAddressFault } from './process-address-space';
import type { DirectGroupMemory } from '../direct/direct-kernel-instance';
import type { ProcessImportFailures } from './process-import-failure';
import { trapProcessWorker } from './process-trap';
import { WorkerChannelIPC, type GroupedWorkerWait32 } from './worker-channel-ipc';
import type { ProgramBytes } from '../shared/program-bytes';
import type { ProgramFacts } from './program-facts';

function fail(message: string): never { throw new MemoryGroupProtocolFault(message); }

/** The import through which translated code of `channel`'s thread gets a page
 * of its own where it is about to write a shared one. -1 makes the program trap
 * at its store: there is no memory, or no right to write there any more. */
export function privatePageImport(channel: WorkerChannelIPC): (address: number) => number {
  return (address) => {
    try { return channel.makePrivate(address >>> 0) | 0; }
    catch (error) {
      if (error instanceof ProcessAddressFault && (error.reason === 'memory' || error.reason === 'protection')) return -1;
      throw error;
    }
  };
}

/** Worker-local execution binding reconstructed only from the launch owner's
 * authenticated parent transport. This object neither admits tasks nor
 * authorizes published-page reclamation. Ordinary entry messages cannot mint it.
 */
export class GroupedWorkerRuntime {
  readonly source: GroupProcessAddressSpace;
  readonly descriptor: GroupReplicaMemoryDescriptor;
  private backing: WebAssembly.Memory | undefined;
  private readonly guard = new MemoryGroupImportGuard();
  private readonly checkpointSlots: WebAssembly.Table[] = [];
  private wait: GroupedWorkerWait32 | undefined;
  private bound = false;
  private validatedModule: WebAssembly.Module | undefined;

  constructor(envelope: unknown, expected: GroupReplicaMemoryExpectation,
    private preparedProgram?: { bytes: ProgramBytes; module: WebAssembly.Module }) {
    // Refresh the received memory32 backing before the decoder creates views.
    const memoryField = envelope && typeof envelope === 'object'
      ? Object.getOwnPropertyDescriptor(envelope, 'memory') : undefined;
    if (!memoryField || !Object.hasOwn(memoryField, 'value')) fail('Grouped Worker requires owned memory transport');
    try { Reflect.apply(WebAssembly.Memory.prototype.grow, memoryField.value, [0]); }
    catch { fail('Grouped Worker requires genuine shared memory32 storage'); }
    const backing = memoryField.value as WebAssembly.Memory, task = { ...expected.receipt };
    const decoded = decodeProcessMemoryDescriptor(envelope, { ...expected, assertLive: () => {
      expected.assertLive();
      const run = Atomics.load(new Int32Array(backing.buffer, expected.replica + G.MEMORY_GROUP_REPLICA_RUN, 1), 0);
      // RUN=0 is Rust's cooperative stop of this replica (process exit, exec
      // or kill). It can land at any instant of a host import, for example
      // while a sibling thread follows its exit-retirement marker into
      // kernel_exit. Unwind exactly as vm_checkpoint does on the same word:
      // the stop is the kernel's answer, not a protocol fault, and nothing
      // may read this address space after it. Storage stays reserved until
      // this Worker's quiescence fence. Identity mismatches still fail.
      if (run === 0) return trapProcessWorker();
      const control = new DataView(backing.buffer, expected.replica, G.MEMORY_GROUP_REPLICA_BYTES);
      if (run !== 1
          || control.getBigUint64(G.MEMORY_GROUP_REPLICA_SERIAL, true) !== task.serial
          || control.getBigUint64(G.MEMORY_GROUP_REPLICA_GENERATION, true) !== task.generation
          || control.getUint32(G.MEMORY_GROUP_REPLICA_ROOT, true) !== expected.root) {
        fail('Grouped Worker source belongs to a different image');
      }
    } });
    if (!(decoded.source instanceof GroupProcessAddressSpace) || decoded.descriptor.kind === 'linear') {
      fail('Grouped Worker requires an admitted virtual source');
    }
    this.source = decoded.source; this.descriptor = decoded.descriptor; this.backing = decoded.memory;
  }
  /** Consume the parent transport's compiled program or thread variant only
   * with its paired original bytes. */
  takePreparedProgram(bytes: ProgramBytes): WebAssembly.Module | undefined {
    const program = this.preparedProgram;
    this.preparedProgram = undefined;
    return program?.bytes === bytes ? program.module : undefined;
  }
  get memory(): WebAssembly.Memory {
    if (!this.backing) return fail('Grouped Worker storage is retired');
    return this.backing;
  }
  /** What this Worker's in-thread kernel copies through: the same page table,
   * image identity and access checks as `source`, reached without JavaScript. */
  get directMemory(): DirectGroupMemory {
    const { receipt, root, replica, maximumVirtualPages: maximumPages } = this.descriptor, memory = this.memory;
    return { memory, root, replica, maximumPages, serial: receipt.serial, generation: receipt.generation,
      access: memoryGroupAccess(memory) };
  }
  /** Keep slot 0 of `table` this replica's native checkpoint while it is
   * bound: a Wasm import that polls it itself needs no JavaScript guard. The
   * slot is empty, and calling it traps, before `bind` and after `detach`. */
  readonly bindCheckpointSlot = (table: WebAssembly.Table): void => {
    if (this.bound || !this.backing) return fail('Grouped checkpoint slot requires an unbound live replica');
    this.checkpointSlots.push(table);
  };
  readonly guardHostFunctions = (functions: Record<string, Function>): WebAssembly.ModuleImports =>
    this.guard.wrap({ host: functions as WebAssembly.ModuleImports }).host!;
  readonly wait32: GroupedWorkerWait32 = (address, expected, timeout) => {
    if (!this.backing) return trapProcessWorker();
    return this.wait ? this.wait(address, expected, timeout) : this.waitWithoutProgram(address, expected, timeout);
  };
  /**
   * A `fork` child writes to memory it still shares, and so asks the kernel for
   * a page, before the program exists that exports the real wait.
   *
   * WHY it needs no place in the group's wait queue: the kernel also notifies
   * the channel's own word (`wait_queue::publish`), whose page is never shared
   * and never moves. The child has no other thread, so nobody waits for this
   * one to reach a checkpoint. A kill is seen when the caller waits again,
   * which it does several times a second (`waitForGroupedChannelCompletion`).
   */
  private waitWithoutProgram(address: number, expected: number, timeout: bigint): number {
    if (this.descriptor.receipt.pid !== this.descriptor.receipt.tid) return fail('Grouped Worker wait used before replica binding');
    return ['ok', 'not-equal', 'timed-out'].indexOf(this.source.waitNativelyI32(address, expected, Number(timeout) / 1e6));
  }
  get stopRequested(): boolean {
    if (!this.backing) return true;
    return Atomics.load(new Int32Array(this.backing.buffer,
      this.descriptor.replica + G.MEMORY_GROUP_REPLICA_RUN, 1), 0) === 0;
  }
  /** The kernel has judged the program and its layout before the launch. */
  validate(module: WebAssembly.Module, facts: ProgramFacts, pid: number, tid: number): void {
    if (this.bound || this.validatedModule || !this.backing) return fail('Grouped Worker module cannot be rebound');
    const { receipt } = this.descriptor;
    if (receipt.pid !== pid || receipt.tid !== tid) return fail('Grouped Worker task identity disagrees with its receipt');
    if (!facts.grouped) return fail('The program was not built for a memory group');
    this.validatedModule = module;
  }
  imports(
    imports: WebAssembly.Imports,
    channelOffset: number,
    failures?: ProcessImportFailures,
  ): WebAssembly.Imports {
    if (!this.validatedModule) return fail('Grouped imports require validated program metadata');
    const channel = new WorkerChannelIPC(this.source, channelOffset, this.wait32);
    // Guard the SDK request too: a stop while blocked must escape guest
    // handlers before any source continuation can touch the old address space.
    const growPrivate = (delta: number) => channel.growPrivate(delta);
    this.source.bindMakePrivate((address) => { channel.makePrivate(address); });
    const makePrivate = privatePageImport(channel);
    const guarded = this.guard.wrap({ ...imports,
      [G.MEMORY_GROUP_GROWTH_MODULE]: {
        [G.MEMORY_GROUP_GROWTH_IMPORT]: failures?.wrap(growPrivate) ?? growPrivate,
      },
      [G.MEMORY_GROUP_COW_MODULE]: {
        [G.MEMORY_GROUP_COW_IMPORT]: failures?.wrap(makePrivate) ?? makePrivate,
      },
    }, failures?.trap);
    if (guarded.env) delete (guarded.env as Record<string, unknown>).memory;
    guarded[G.MEMORY_GROUP_MODULE] = { [G.MEMORY_GROUP_IMPORT]: this.memory };
    return guarded;
  }
  bind(instance: WebAssembly.Instance, mode: 0 | 1 | 2): void {
    if (this.bound || !this.validatedModule || !this.backing) return fail('Grouped replica cannot be bound');
    const e = instance.exports, d = this.descriptor;
    const globals = ['__vm_root', '__vm_scratch', '__vm_replica'].map(name => e[name]);
    if (globals.some(value => !(value instanceof WebAssembly.Global) || typeof value.value !== 'number')
        || typeof e.__vm_checkpoint !== 'function' || typeof e.__vm_worker_wait32 !== 'function'
        || typeof e.__vm_initialize !== 'function') return fail('Grouped program lacks its native replica binding exports');
    for (const [index, value] of [d.root, d.scratch, d.replica].entries()) {
      (globals[index] as WebAssembly.Global).value = value;
    }
    const checkpoint = e.__vm_checkpoint as (root: number, replica: number) => void;
    const wait = e.__vm_worker_wait32 as (address: number, expected: number, timeout: bigint, root: number, replica: number) => number;
    for (const table of this.checkpointSlots) table.set(0, e.__vm_checkpoint);
    this.guard.bindCheckpoint(() => checkpoint(d.root, d.replica));
    this.wait = (address, expected, timeout) => wait(address, expected, timeout, d.root, d.replica);
    // [RUNTIME-WORKAROUND: JSC-GROUP-MUTEX-STORE-STALL] Suspected release
    // latency also affects process-Worker notifications of loader locks. Bind
    // before guest execution, in this already admitted disposable owner realm.
    prepareMemoryGroupQueueUnlock(this.memory);
    this.bound = true;
    (e.__vm_initialize as (mode: number) => void)(mode);
  }
  detach(): void {
    this.preparedProgram = undefined;
    for (const table of this.checkpointSlots) table.set(0, null);
    this.checkpointSlots.length = 0;
    this.guard.detach(); this.wait = undefined; this.validatedModule = undefined;
    this.source.detachHostAccess(); this.backing = undefined;
  }
}
