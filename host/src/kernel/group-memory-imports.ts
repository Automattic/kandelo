/** The kernel's imports for the memories of memory groups. The kernel says what
 * is done with one, by its number; the host has the memory. */
import { ERRNO } from "../generated/abi";
import { GroupMemoryResourceError, type GroupMemoryResources } from "./group-memory-resources";
import type { KernelPointer, LentMemory } from "./lent-memory";

const { EFAULT, EINVAL, EIO } = ERRNO;
/** The most that the kernel reads or writes at once. */
const MOST_BYTES = 65_536;

export interface GroupMemoryEvents {
  /** The kernel gave up memory `resource`. */
  dropped(resource: bigint, bytes: number): void;
  /** A wait of the kernel is over. */
  woken(resource: bigint, token: bigint): void;
}

export function groupMemoryImports(kernel: LentMemory, resources: GroupMemoryResources, events: GroupMemoryEvents) {
  const attempt = <Result extends number | bigint>(run: () => Result): Result | number => {
    try { return run(); } catch (error) { return error instanceof GroupMemoryResourceError ? -error.errno : -EIO; }
  };
  const int = (run: () => number): number => attempt(run);
  const long = (run: () => number | bigint): bigint => BigInt(attempt(run));
  /** The kernel's numbers have no sign. */
  const id = (value: bigint): bigint => BigInt.asUintN(64, value);
  return {
    host_group_memory_create: (resource: bigint, initial: number, maximum: number): number =>
      int(() => (resources.create(id(resource), initial, maximum), 0)),
    host_group_memory_drop: (resource: bigint): number => int(() => {
      const bytes = resources.memory(id(resource)).buffer.byteLength;
      resources.drop(id(resource));
      events.dropped(id(resource), bytes);
      return 0;
    }),
    host_group_memory_pages: (resource: bigint): number => int(() => resources.pages(id(resource))),
    host_group_memory_grow: (resource: bigint, additional: number): number =>
      int(() => resources.grow(id(resource), additional)),
    host_group_memory_fill: (resource: bigint, address: number, length: number, byte: number): number =>
      int(() => (resources.fill(id(resource), address >>> 0, length >>> 0, byte >>> 0), 0)),
    host_group_memory_copy: (resource: bigint, to: number, from: number, length: number): number =>
      int(() => (resources.copy(id(resource), to >>> 0, from >>> 0, length >>> 0), 0)),
    host_group_memory_atomic_store: (resource: bigint, address: number, value: number): number =>
      int(() => (resources.store(id(resource), address >>> 0, value >>> 0), 0)),
    host_group_memory_atomic_notify: (resource: bigint, address: number, count: number): number =>
      int(() => resources.notify(id(resource), address >>> 0, count >>> 0)),
    host_group_memory_wait: (resource: bigint, address: number, expected: number, ms: number, token: bigint): number =>
      int(() => Number(resources.wait(id(resource), address >>> 0, expected >>> 0, ms >>> 0,
        () => events.woken(id(resource), id(token))))),
    host_group_memory_next_nonzero: (resource: bigint, address: number, words: number): bigint =>
      long(() => resources.nextNonzero(id(resource), address >>> 0, words >>> 0)),
    host_group_memory_atomic_load: (resource: bigint, address: number): bigint =>
      long(() => resources.load(id(resource), address >>> 0)),
    host_group_memory_atomic_compare_exchange: (
      resource: bigint, address: number, expected: number, replacement: number,
    ): bigint => long(() => resources.compareExchange(id(resource), address >>> 0, expected >>> 0, replacement >>> 0)),
    host_group_memory_read: (resource: bigint, address: number, to: KernelPointer, length: number): number => int(() => {
      if (length < 0 || length > MOST_BYTES) return -EINVAL;
      if (!kernel.holds(to, length)) return -EFAULT;
      const bytes = new Uint8Array(length);
      resources.read(id(resource), address >>> 0, bytes);
      return kernel.write(to, bytes) ? 0 : -EFAULT;
    }),
    host_group_memory_write: (resource: bigint, address: number, from: KernelPointer, length: number): number => int(() => {
      if (length < 0 || length > MOST_BYTES) return -EINVAL;
      const bytes = kernel.read(from, length);
      if (bytes === undefined) return -EFAULT;
      resources.write(id(resource), address >>> 0, bytes);
      return 0;
    }),
  };
}
