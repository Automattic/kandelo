/**
 * A program's place in the memory of its memory group
 * (`runtime_core::group_place`).
 *
 * A program starts and ends in one as any program does in a memory of its own
 * (process-memories.ts). The kernel hands it out and takes it back; this keeps
 * what the host needs to find it again.
 */
import { MEMORY_GROUP_PROTOCOL } from "./generated/abi";
import type { GroupMemoryTransport, GroupReplicaLaunch, PreparedGroupReplica } from "./group-memory-transport";
import { decodeProcessLayout, type ProcessLayout } from "./process-layout";
import type { GroupProcessAddressSpace } from "./process-address-space";
import type { ProcessMemoryLease } from "./process-memories";

/** A program that has its own address space in the memory of its group. */
export interface PlacedProgram {
  readonly handle: PreparedGroupReplica;
  readonly space: GroupProcessAddressSpace;
}

/** One whose Worker is still to be made. */
export interface OpenGroupPlace extends PlacedProgram {
  /** What the program's Worker needs to find its pages. */
  readonly launch: GroupReplicaLaunch;
}

export interface GroupPlaceKernel {
  openGroupPlace(place: GroupPlace): OpenGroupPlace;
  releaseGroupPlace(place: GroupPlace, surely: boolean): Promise<void>;
}

/** The place of program `generation` of `pid`. It is its image's memory lease. */
export class GroupPlace implements ProcessMemoryLease {
  readonly #kernel: GroupPlaceKernel;
  #open?: OpenGroupPlace;
  #released?: Promise<void>;

  constructor(
    kernel: GroupPlaceKernel,
    readonly pid: number,
    readonly generation: bigint,
    readonly store: GroupMemoryTransport,
    readonly memory: WebAssembly.Memory,
    readonly layout: ProcessLayout,
    /** The program of a restored machine has its place open in the copy. */
    opened?: OpenGroupPlace,
  ) {
    this.#kernel = kernel;
    this.#open = opened;
  }

  get opened(): PlacedProgram | undefined {
    return this.#open;
  }

  /** The program's Worker is about to be made. */
  open(): OpenGroupPlace {
    return this.#open ??= this.#kernel.openGroupPlace(this);
  }

  /** The place of child `pid`, which got a copy of these pages when the kernel
   * forked it. */
  ofChild(pid: number): GroupPlace {
    return new GroupPlace(this.#kernel, pid, 0n, this.store, this.memory, this.layout);
  }

  retainAlias(): ProcessMemoryLease {
    throw new Error("a memory group's program does not lend its pages");
  }

  /** Give the pages back. `surely` says that no Worker is left that could use
   * them; otherwise nobody can use them again. */
  release(surely = true): Promise<void> {
    return this.#released ??= this.#kernel.releaseGroupPlace(this, surely);
  }
}

const { reserved_bytes: RESERVED_BYTES, layout_offset: LAYOUT_OFFSET } = MEMORY_GROUP_PROTOCOL.place;

/** What `kernel_group_place_reserve` wrote. */
export function decodeReservedPlace(record: Uint8Array): { generation: bigint; resource: bigint; layout: ProcessLayout } {
  if (record.byteLength !== RESERVED_BYTES) throw new Error("malformed place in a memory group");
  const words = new DataView(record.buffer, record.byteOffset, record.byteLength);
  return {
    generation: words.getBigUint64(0, true),
    resource: words.getBigUint64(8, true),
    layout: decodeProcessLayout(record.subarray(LAYOUT_OFFSET)),
  };
}
