import { memoryGroupAccess, prepareMemoryGroupQueueUnlock, prepareMemoryGroupForkReplay } from './memory-group-notification';
import * as G from './generated/program-extensions';
import { MemoryGroupImportGuard } from './memory-group-import-guard';
import { MemoryGroupProtocolFault } from './memory-group-protocol';
import { decodeProcessMemoryDescriptor, type GroupReplicaMemoryExpectation, type GroupReplicaMemoryDescriptor } from './process-memory-descriptor';
import { GroupProcessAddressSpace } from './process-address-space';
import type { DirectGroupMemory } from './direct/direct-kernel-instance';
import type { ProcessImportFailures } from './process-import-failure';
import { trapProcessWorker } from './fork-worker-import-exceptions';
import { WorkerChannelIPC, type GroupedWorkerWait32 } from './worker-channel-ipc';
import type { ProgramBytes } from './program-bytes';
import { wasmModuleImports } from './wasm-module-reflection';

function fail(message: string): never { throw new MemoryGroupProtocolFault(message); }

/** Refuse implicit guest execution before thread patching can remove evidence. */
export function assertDeferredGroupedStart(programBytes: ProgramBytes): void {
    // Engines do not reflect the start section. Walk validated section lengths
    // so forged/stale metadata cannot run a start before replica binding.
    const bytes = new Uint8Array(programBytes);
    let offset = 8;
    while (offset < bytes.length) {
      const id = bytes[offset++]!; let length = 0, shift = 0, byte: number;
      do {
        if (offset >= bytes.length || shift > 28) return fail('Malformed grouped Wasm section');
        byte = bytes[offset++]!; length += (byte & 127) * 2 ** shift; shift += 7;
      } while (byte & 128);
      if (length > bytes.length - offset) return fail('Malformed grouped Wasm section extent');
      if (id === 8) return fail('Grouped program must defer its start until replica binding');
      offset += length;
    }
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
    if (!this.wait) return fail('Grouped Worker wait used before replica binding');
    return this.wait(address, expected, timeout);
  };
  get stopRequested(): boolean {
    if (!this.backing) return true;
    return Atomics.load(new Int32Array(this.backing.buffer,
      this.descriptor.replica + G.MEMORY_GROUP_REPLICA_RUN, 1), 0) === 0;
  }
  validate(module: WebAssembly.Module, programBytes: ProgramBytes, pid: number, tid: number): void {
    if (this.bound || this.validatedModule || !this.backing) return fail('Grouped Worker module cannot be rebound');
    const d = this.descriptor;
    if (d.receipt.pid !== pid || d.receipt.tid !== tid) return fail('Grouped Worker task identity disagrees with its receipt');
    const sections = WebAssembly.Module.customSections(module, G.MEMORY_GROUP_SECTION);
    if (sections.length !== 1 || sections[0]!.byteLength > 4096) return fail('Missing or oversized grouped artifact declaration');
    let metadata: Record<string, unknown>;
    try { metadata = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(sections[0]!)); }
    catch { return fail('Invalid grouped artifact declaration'); }
    if (!metadata || typeof metadata !== 'object' || Array.isArray(metadata)
        || metadata.version !== G.MEMORY_GROUP_VERSION || metadata.layout !== G.MEMORY_GROUP_LAYOUT
        || metadata.threadAttach !== 2 || metadata.cooperativeStop !== 3 || metadata.executionBarrier !== 1
        || metadata.orderedWaitQueue !== 2 || metadata.kernelGrowth !== G.MEMORY_GROUP_GROWTH_VERSION || metadata.accessProfile !== 'outlined'
        || !Number.isSafeInteger(metadata.initialPages) || (metadata.initialPages as number) < 0
        || (metadata.initialPages as number) > this.source.byteLength / G.MEMORY_GROUP_PAGE_BYTES
        || !Number.isSafeInteger(metadata.maximumPages) || (metadata.maximumPages as number) > 65536
        || (metadata.maximumPages as number) < d.maximumVirtualPages
        || typeof metadata.sourceSha256 !== 'string' || !/^[a-f0-9]{64}$/.test(metadata.sourceSha256)
        || typeof metadata.helpersSha256 !== 'string' || !/^[a-f0-9]{64}$/.test(metadata.helpersSha256)) {
      return fail('Incompatible grouped artifact layout or virtual limits');
    }
    const memories = wasmModuleImports(module).filter(entry => entry.kind === 'memory');
    if (memories.length !== 1 || memories[0]!.module !== G.MEMORY_GROUP_MODULE
        || memories[0]!.name !== G.MEMORY_GROUP_IMPORT) return fail('Grouped program must import only its versioned physical memory');
    const growth = wasmModuleImports(module).filter(entry => entry.module === G.MEMORY_GROUP_GROWTH_MODULE);
    if (growth.length !== 1 || growth[0]!.name !== G.MEMORY_GROUP_GROWTH_IMPORT || growth[0]!.kind !== 'function') {
      return fail('Grouped program must request kernel-owned private growth');
    }
    assertDeferredGroupedStart(programBytes);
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
    const guarded = this.guard.wrap({ ...imports,
      [G.MEMORY_GROUP_GROWTH_MODULE]: {
        [G.MEMORY_GROUP_GROWTH_IMPORT]: failures?.wrap(growPrivate) ?? growPrivate,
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
  waitForForkReplay(): void {
    if (!this.bound || !this.backing || prepareMemoryGroupForkReplay(this.backing)(this.descriptor.replica) !== 0) trapProcessWorker();
  }
  detach(): void {
    this.preparedProgram = undefined;
    for (const table of this.checkpointSlots) table.set(0, null);
    this.checkpointSlots.length = 0;
    this.guard.detach(); this.wait = undefined; this.validatedModule = undefined;
    this.source.detachHostAccess(); this.backing = undefined;
  }
}
