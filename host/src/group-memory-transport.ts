import { MEMORY_GROUP_PROTOCOL as P, ERRNO } from './generated/abi';
import * as G from './generated/program-extensions';
import { encodeMemoryGroupReceipt, decodeMemoryGroupReceipt, MemoryGroupProtocolFault,
  type MemoryGroupTaskReceipt } from './memory-group-protocol';
import { GroupProcessAddressSpace, ProcessAddressFault, NativeI32Observation } from './process-address-space';
import { encodeProcessMemoryDescriptor, type GroupReplicaMemoryExpectation, type ProcessMemoryEnvelope } from './process-memory-descriptor';
import type { KernelVoidIngressScope } from './kernel-entry-gate';
import { validateKernelScratchRegionOwnership, type KernelScratchRegion } from './kernel-scratch';

declare const replicaBrand: unique symbol;
export interface PreparedGroupReplica { readonly [replicaBrand]: true }
export interface GroupReplicaLaunch {
  readonly envelope: ProcessMemoryEnvelope;
  readonly expectation: Omit<GroupReplicaMemoryExpectation, 'assertLive'>;
}
export interface GroupMemoryEntry { readonly scope: KernelVoidIngressScope; readonly instance: WebAssembly.Instance }
export interface GroupMemoryTransportHost {
  readonly memory: (resource: bigint) => WebAssembly.Memory;
  /** Queue a fresh kernel entry after the actual native observation settles. */
  readonly settleNative: (receipt: MemoryGroupTaskReceipt, token: bigint) => void;
}
interface Descriptor {
  readonly receipt: MemoryGroupTaskReceipt; readonly resource: bigint;
  readonly root: number; readonly replica: number; readonly scratch: number;
  readonly maximumPhysicalPages: number; readonly maximumVirtualPages: number; readonly scratchBytes: number;
}
export class GroupMemoryStorageRefusal extends Error {
  constructor(readonly errno: number, options?: ErrorOptions) { super(`Kernel group storage refused: errno ${errno}`, options); }
}
interface ImageTransport {
  readonly live: { value: boolean };
  source?: GroupProcessAddressSpace;
}
export type GroupMemoryBackingSnapshot = Readonly<Record<typeof P.storage.snapshot_fields[number], number>>;

/** Disposable-kernel platform transport. Every allocation, PTE transaction,
 * barrier, status and release decision is made by ProcessTable's Rust owner.
 * These maps retain JS sources, envelopes and completion Promises only; they
 * contain no page pool, shared-object table or physical lifetime decisions. */
export class GroupMemoryTransport {
  /** The main threads of the programs in the group. */
  readonly #replicas = new Map<PreparedGroupReplica, Descriptor>();
  readonly #images = new Map<number, ImageTransport>();
  readonly #scratch: KernelScratchRegion;
  #closed = false;
  constructor(readonly group: number, private readonly host: GroupMemoryTransportHost,
    scratch: KernelScratchRegion, instance: WebAssembly.Instance) {
    this.#scratch = validateKernelScratchRegionOwnership(scratch, instance, 'group physical transport').region;
  }

  #fault(message: string): never { throw new MemoryGroupProtocolFault(message); }
  #descriptor(handle: PreparedGroupReplica): Descriptor { return this.#replicas.get(handle) ?? this.#fault('Unknown grouped platform handle'); }
  receipt(handle: PreparedGroupReplica): MemoryGroupTaskReceipt { return this.#descriptor(handle).receipt; }
  #reply(bytes: Uint8Array, receipt: Parameters<typeof decodeMemoryGroupReceipt>[1]): Descriptor {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength), fields = P.storage.reply_fields;
    return Object.freeze({ receipt: decodeMemoryGroupReceipt(bytes.slice(0, P.receipt_bytes), receipt),
      resource: view.getBigUint64(fields.resource, true), root: view.getUint32(fields.root, true),
      replica: view.getUint32(fields.replica, true), scratch: view.getUint32(fields.scratch, true),
      maximumPhysicalPages: view.getUint32(fields.maximumPhysicalPages, true),
      maximumVirtualPages: view.getUint32(fields.maximumVirtualPages, true), scratchBytes: view.getUint32(fields.scratchBytes, true) });
  }
  action(receipt: MemoryGroupTaskReceipt, action: number, entry: GroupMemoryEntry, token = 0n, argument = 0):
    { readonly status: number; readonly value: bigint; readonly bytes: Uint8Array } {
    return this.#scratch.withLease(lease => {
      lease.copyFrom(encodeMemoryGroupReceipt(receipt));
      const status = lease.invokeKernelExportScoped(entry.scope, 'kernel_memory_group_storage_action', [
        lease.exportPointer(0, P.receipt_bytes), P.receipt_bytes, action, token, argument,
        lease.exportPointer(P.receipt_bytes, P.storage.reply_bytes), P.storage.reply_bytes,
      ]);
      if (status < 0) return { status, value: 0n, bytes: new Uint8Array() };
      if (status !== P.storage.reply_bytes) this.#fault('Invalid kernel storage reply');
      const bytes = lease.copyOut(P.receipt_bytes, status);
      return { status: 0, bytes, value: new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getBigUint64(P.storage.reply_fields.value, true) };
    });
  }
  detachRetiringImage(handle: PreparedGroupReplica): void { this.#detachImage(handle); }
  /** The kernel took back everything the program had here. */
  forgetProgram(handle: PreparedGroupReplica): void {
    this.#images.delete(this.#descriptor(handle).root);
    this.#replicas.delete(handle);
  }

  #checked(handle: PreparedGroupReplica, action: number, entry: GroupMemoryEntry, token = 0n, argument = 0): bigint {
    const result = this.action(this.receipt(handle), action, entry, token, argument);
    if (result.status !== 0) this.#fault(`Kernel storage action ${action} refused: errno ${-result.status}`);
    return result.value;
  }
  #status(handle: PreparedGroupReplica, entry: GroupMemoryEntry): number { return Number(this.#checked(handle, P.storage.actions.status, entry)); }
  isUnexposed(handle: PreparedGroupReplica, entry: GroupMemoryEntry): boolean { return !!(this.#status(handle, entry) & P.storage.status.prepared); }
  /** Take over the main thread of a program that `bytes` describes. */
  adoptProgram(bytes: Uint8Array, receipt: Parameters<typeof decodeMemoryGroupReceipt>[1]): PreparedGroupReplica {
    if (this.#closed) this.#fault('Grouped platform transport is closed');
    const descriptor = this.#reply(bytes, receipt), handle = Object.freeze(Object.create(null)) as PreparedGroupReplica;
    this.#replicas.set(handle, descriptor);
    this.#images.set(descriptor.root, { live: { value: true } });
    return handle;
  }
  /** What the Worker of the thread that `bytes` describes needs to find its
   * program's pages, and its own. */
  workerLaunch(bytes: Uint8Array, receipt: Parameters<typeof decodeMemoryGroupReceipt>[1]): GroupReplicaLaunch {
    const descriptor = this.#reply(bytes, receipt), memory = this.host.memory(descriptor.resource);
    const { resource: _resource, ...identity } = descriptor;
    const expectation = Object.freeze(identity);
    const envelope = encodeProcessMemoryDescriptor(memory, { kind: G.MEMORY_GROUP_MODULE,
      receipt: descriptor.receipt, root: descriptor.root, replica: descriptor.replica, scratch: descriptor.scratch,
      maximumVirtualPages: descriptor.maximumVirtualPages, scratchBytes: descriptor.scratchBytes }, {
      ...expectation, memory,
      assertLive: () => { if (this.#closed) throw new ProcessAddressFault('retired'); },
    });
    return Object.freeze({ envelope, expectation });
  }
  imageSource(handle: PreparedGroupReplica): GroupProcessAddressSpace {
    const descriptor = this.#descriptor(handle), image = this.#images.get(descriptor.root)!;
    if (this.#closed || !image.live.value) throw new ProcessAddressFault('retired');
    if (!image.source) {
      const live = image.live;
      image.source = new GroupProcessAddressSpace({ memory: this.host.memory(descriptor.resource), root: descriptor.root,
        maximumPages: descriptor.maximumVirtualPages, assertLive: () => { if (!live.value) throw new ProcessAddressFault('retired'); } });
    }
    return image.source;
  }
  processRegistration(handle: PreparedGroupReplica): { readonly receipt: MemoryGroupTaskReceipt; readonly memory: WebAssembly.Memory; readonly source: GroupProcessAddressSpace; readonly maximumVirtualPages: number } {
    const descriptor = this.#descriptor(handle);
    return Object.freeze({ receipt: descriptor.receipt, memory: this.host.memory(descriptor.resource), source: this.imageSource(handle), maximumVirtualPages: descriptor.maximumVirtualPages });
  }
  #detachImage(handle: PreparedGroupReplica): void {
    const image = this.#images.get(this.#descriptor(handle).root)!;
    image.live.value = false; image.source?.detachHostAccess(); image.source = undefined;
  }
  prepareChannelObservation(handle: PreparedGroupReplica, receipt: MemoryGroupTaskReceipt, address: number, entry: GroupMemoryEntry): NativeI32Observation {
    const result = this.action(receipt, P.storage.actions.pinChannel, entry, 0n, address);
    // A scheduled relisten can arrive after Rust revoked the exact source.
    // No pin was issued; retain the refusal as a result, not a host fault.
    if (result.status === -ERRNO.ESRCH) throw new GroupMemoryStorageRefusal(ERRNO.ESRCH);
    if (result.status !== 0) this.#fault(`Kernel channel observation refused: ${result.status}`);
    // The handle identifies the actual backing object; the exact task receipt
    // identifies whose Rust pin must survive until native settlement.
    return this.#nativeObservation(handle, result, receipt);
  }
  #nativeObservation(handle: PreparedGroupReplica, result: { bytes: Uint8Array; value: bigint }, receipt = this.receipt(handle)): NativeI32Observation {
    const view = new DataView(result.bytes.buffer, result.bytes.byteOffset, result.bytes.byteLength);
    const address = view.getUint32(P.storage.reply_fields.waitAddress, true);
    const memory = this.host.memory(this.#descriptor(handle).resource);
    return new NativeI32Observation(new Int32Array(memory.buffer, address, 1), () => { this.host.settleNative(receipt, result.value); });
  }
  trySnapshot(entry: GroupMemoryEntry): GroupMemoryBackingSnapshot | 'busy' {
    return this.#scratch.withLease(lease => {
      const count = lease.invokeKernelExportScoped(entry.scope, 'kernel_memory_group_storage_snapshot', [this.group,
        lease.exportPointer(0, P.storage.snapshot_bytes), P.storage.snapshot_bytes]);
      if (count === -ERRNO.EAGAIN) return 'busy';
      if (count !== P.storage.snapshot_bytes) this.#fault(`Kernel group storage snapshot refused: ${count}`);
      const bytes = lease.copyOut(0, count), view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      return Object.freeze(Object.fromEntries(P.storage.snapshot_fields.map((field, at) => [field, view.getUint32(at * 4, true)]))) as unknown as GroupMemoryBackingSnapshot;
    });
  }
  close(): void {
    this.#closed = true;
    // Emergency JS detachment proves no physical release. The Rust group
    // and all of its uncertain Worker/native-wait charges remain retained.
    for (const image of this.#images.values()) { image.live.value = false; image.source?.detachHostAccess(); image.source = undefined; }
  }
}
