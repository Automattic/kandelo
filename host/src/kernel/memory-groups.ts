/**
 * The memory groups of a computer, as the host sees them.
 *
 * The kernel makes groups, sizes them, and decides which program has which
 * pages (`runtime_core::memory_group`). The host asks it for a program's place,
 * gives that back, and keeps the way to each group's memory
 * (kernel/group-memory-transport.ts).
 */
import { ERRNO, MEMORY_GROUP_PROTOCOL } from "../generated/abi";
import { PreparedExecTargetError } from "./exec-target";
import { GroupMemoryTransport, type GroupMemoryEntry } from "./group-memory-transport";
import type { KernelEntries, KernelWorkerEntryContext } from "./entries";
import { decodeReservedPlace, GroupPlace, type OpenGroupPlace } from "./group-place";
import { retryKernelEntryResult } from "./entry-retry";
import { validateKernelScratchRegionOwnership, type KernelScratchRegion } from "./scratch";
import { decodeMemoryGroupSnapshot, MemoryGroupProtocolFault, type MemoryGroupSnapshot } from "../shared/memory-group-protocol";
import {
  memoryGroupUsageInBytes, validateMemoryGroupLedgerUsage, type MemoryGroupLedgerUsage, type MemoryGroupUsage,
} from "../shared/memory-group-usage";
import type { ProcessMemoryLimits } from "./process-layout";

/** How long the kernel gets to take a program out of its group's memory while
 * something still uses it. A place is worth a wait: nobody else gets it. */
const PATIENCE_MS = 5000;

/** What this needs of the kernel worker. */
export interface MemoryGroupsHost {
  readonly entries: KernelEntries;
  /** Do what a call left behind for others. */
  settle(entry: KernelWorkerEntryContext): void;
  /** The kernel failed, and answers nothing any more. */
  failed(): boolean;
  after(operation: () => void, milliseconds: number): void;
  /** The memory of a group, by the name that the kernel gave it. */
  memory(resource: bigint): WebAssembly.Memory;
}

export class MemoryGroups {
  readonly #host: MemoryGroupsHost;
  readonly #stores = new Map<number, { readonly resource: bigint; readonly store: GroupMemoryTransport }>();

  #scratchRegion: KernelScratchRegion | null = null;

  constructor(host: MemoryGroupsHost) {
    this.#host = host;
  }

  #scratch(): KernelScratchRegion {
    if (!this.#scratchRegion) {
      const { scratch, instance } = this.#host.entries.memory();
      this.#scratchRegion = validateKernelScratchRegionOwnership(scratch, instance, "memory groups").region;
    }
    return this.#scratchRegion;
  }

  /** The groups there are, by number. */
  list(): number[] {
    return this.#host.entries.ask("list memory groups", (entry: GroupMemoryEntry) => {
      const next = entry.instance.exports.kernel_memory_group_next as (after: number) => number;
      const groups: number[] = [];
      for (let group = next(0); group !== 0; group = next(group)) {
        if (group <= (groups.at(-1) ?? 0)) throw new MemoryGroupProtocolFault("Invalid memory-group enumeration");
        groups.push(group);
      }
      return groups;
    });
  }

  /** What `group` is and who is in it, or a negated errno. */
  snapshot(group: number): MemoryGroupSnapshot | number {
    return this.#host.entries.ask("inspect memory group", (entry: GroupMemoryEntry) => this.#snapshot(group, entry));
  }

  #snapshot(group: number, entry: GroupMemoryEntry): MemoryGroupSnapshot | number {
    return this.#scratch().withLease((lease) => {
      const { snapshot_bytes: bytes } = MEMORY_GROUP_PROTOCOL;
      const status = lease.invokeKernelExportScoped(
        entry.scope, "kernel_memory_group_snapshot", [group, lease.exportPointer(0, bytes), bytes]);
      return status < 0 ? status : decodeMemoryGroupSnapshot(lease.copyOut(0, bytes), group);
    });
  }

  /** The same with what its memory holds, both at one moment. */
  ledger(group: number): MemoryGroupLedgerUsage | number {
    return this.#host.entries.ask("inspect memory-group usage", (entry: GroupMemoryEntry) => {
      const admission = this.#snapshot(group, entry);
      if (typeof admission === "number") return admission;
      const snapshot = this.#stores.get(group)?.store.trySnapshot(entry) ?? null;
      if (snapshot === "busy") return -ERRNO.EAGAIN;
      // Frames that a device may still touch. The kernel counts over every
      // group; only the group that has the GPU pins any.
      const pinned = entry.instance.exports.kernel_device_pinned_frames as () => number;
      // WHY: what reaches a browser's persistent realms are chosen numbers. A
      // field that the snapshot gets later must not take a view along.
      return validateMemoryGroupLedgerUsage({
        admission, backing: snapshot && { ...snapshot, devicePinnedFrames: pinned() >>> 0 },
      });
    });
  }

  /** What each group uses, with sizes in bytes. */
  async usage(): Promise<MemoryGroupUsage[]> {
    const usage: MemoryGroupUsage[] = [];
    for (const group of await retryKernelEntryResult(() => this.list())) {
      const ledger = await retryKernelEntryResult(() => this.ledger(group));
      if (ledger === -ERRNO.EAGAIN) throw Error("inspect memory-group usage: allocator busy (EAGAIN); retry later");
      // A group can end between the list and this.
      if (ledger === -ERRNO.ENOENT) continue;
      if (typeof ledger === "number") throw Error(`inspect memory-group usage: errno ${-ledger}`);
      usage.push(memoryGroupUsageInBytes(ledger));
    }
    return usage;
  }

  /** Let no program into any group any more, and end those in one. */
  async stop(): Promise<void> {
    const status = await retryKernelEntryResult(() => this.#host.entries.ask("stop the memory groups", (entry) => {
      const status = this.#stop(entry);
      this.#host.settle(entry);
      return status;
    }));
    if (status < 0) throw Error(`stop the memory groups: errno ${-status}`);
  }

  #stop(entry: GroupMemoryEntry): number {
    return (entry.instance.exports.kernel_memory_groups_stop as () => number)();
  }

  /** `ask` the kernel something, and again while a program is just changing
   * what that needs, or is about to leave a group that is full (`-EINTR`).
   * `patience` limits how long. Returns what the kernel answered last. */
  async #persist(ask: () => number, patience = Infinity): Promise<number> {
    for (let delay = 1, waited = 0;; waited += delay, delay = Math.min(delay * 2, 16)) {
      const status = await retryKernelEntryResult(ask);
      if (status !== -ERRNO.EINTR || waited >= patience) return status;
      await new Promise<void>((resolve) => { this.#host.after(resolve, delay); });
    }
  }

  /** Give pages back to a group with `release`. If something still uses them
   * after a while, they are lost to the group, and `lost` says whose they are. */
  async giveBack(release: (surely: boolean) => number, surely: boolean, lost: string): Promise<number> {
    const status = await this.#persist(() => release(surely), PATIENCE_MS);
    if (status !== -ERRNO.EINTR) return status;
    console.warn(`[kernel-worker] ${lost}: something still uses its pages, so its memory group loses them`);
    return this.#persist(() => release(false));
  }

  /** Reserve a place in `group` for exec target `target` of `pid`, or for the
   * program attached to it if `target` is 0. */
  async reserve(pid: number, target: number, group: number, limits: ProcessMemoryLimits): Promise<GroupPlace> {
    const { reserved_bytes: bytes } = MEMORY_GROUP_PROTOCOL.place;
    let place: GroupPlace | undefined;
    const status = await this.#persist(() => this.#host.entries.ask(`memory group place pid=${pid}`, (entry: GroupMemoryEntry) =>
      this.#scratch().withLease((lease) => {
        const status = lease.invokeKernelExportScoped(entry.scope, "kernel_group_place_reserve", [
          pid, target, group, limits.maximumPages, limits.threads, lease.exportPointer(0, bytes), bytes,
        ]);
        if (status < 0) return status;
        const { generation, resource, layout } = decodeReservedPlace(lease.copyOut(0, bytes));
        place = new GroupPlace(this, pid, generation, this.#store(group, resource), this.#host.memory(resource), layout);
        return status;
      })));
    if (place === undefined) throw new PreparedExecTargetError("the memory group has no place for the program", -status);
    return place;
  }

  #store(group: number, resource: bigint): GroupMemoryTransport {
    const known = this.#stores.get(group);
    if (known) return known.store;
    const host = this.#host;
    const store = new GroupMemoryTransport(group, {
      memory: (resource) => host.memory(resource),
      settleNative: (receipt, token) => {
        // A kernel that failed keeps what it has counted.
        if (host.failed()) return;
        host.entries.run("settle exact grouped native observation", (entry: GroupMemoryEntry) => {
          const settled = this.#stores.get(receipt.group)?.store
            .action(receipt, MEMORY_GROUP_PROTOCOL.storage.actions.settleNative, entry, token);
          if (settled?.status !== 0) throw new MemoryGroupProtocolFault("Cannot settle exact Rust native observation");
          return undefined;
        });
      },
    }, this.#scratch(), host.entries.memory().instance);
    this.#stores.set(group, { resource, store });
    return store;
  }

  openGroupPlace({ pid, generation, store }: GroupPlace): OpenGroupPlace {
    const { reply_bytes: bytes } = MEMORY_GROUP_PROTOCOL.storage;
    const opened = this.#host.entries.ask(`memory group place opening pid=${pid}`, (entry: GroupMemoryEntry) =>
      this.#scratch().withLease((lease) => {
        const status = lease.invokeKernelExportScoped(
          entry.scope, "kernel_group_place_open", [pid, lease.exportPointer(0, bytes), bytes]);
        if (status < 0) return status;
        const descriptor = lease.copyOut(0, bytes), task = { group: store.group, pid, tid: pid, generation };
        const handle = store.adoptProgram(descriptor, task);
        return { handle, launch: store.workerLaunch(descriptor, task), space: store.imageSource(handle) };
      }));
    if (typeof opened === "number") {
      throw new PreparedExecTargetError("the memory group has given up the program's place", -opened);
    }
    return opened;
  }

  async releaseGroupPlace({ pid, generation, store, opened }: GroupPlace, surely: boolean): Promise<void> {
    if (this.#host.failed()) return;
    if (opened) {
      await retryKernelEntryResult(() => this.#host.entries.ask(
        "memory group place detachment", () => store.detachRetiringImage(opened.handle)));
    }
    const status = await this.giveBack((surely) => this.#host.entries.ask(`memory group place release pid=${pid}`, (entry: GroupMemoryEntry) => {
      const release = entry.instance.exports.kernel_group_place_release as (pid: number, generation: bigint, surely: number) => number;
      return release(pid, generation, surely ? 1 : 0);
    }), surely, `pid=${pid}`);
    if (status < 0) throw new Error(`The kernel did not take back the place of pid ${pid}: errno ${-status}`);
    if (opened) store.forgetProgram(opened.handle);
  }

  /** Tell every Worker of the program `generation` of `pid` to leave. */
  async stopProgram(pid: number, generation: bigint): Promise<void> {
    const status = await this.#persist(() => this.#host.entries.ask(`memory group program stop pid=${pid}`, (entry: GroupMemoryEntry) => {
      const stop = entry.instance.exports.kernel_group_place_stop as (pid: number, generation: bigint) => number;
      return stop(pid, generation);
    }), PATIENCE_MS);
    if (status < 0) console.warn(`[kernel-worker] pid=${pid}: its Workers were not all told to leave: errno ${-status}`);
  }

  /** The kernel has dropped a memory that it owned: its group ended. */
  dropped(resource: bigint): void {
    for (const [group, known] of this.#stores) {
      if (known.resource !== resource) continue;
      known.store.close();
      this.#stores.delete(group);
    }
  }

  /** The kernel failed. */
  close(): void {
    for (const { store } of this.#stores.values()) store.close();
  }
}
