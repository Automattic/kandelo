import type { MemoryGroupAttributes, MemoryGroupLaunch } from '../../src/shared/memory-group-launch';

/** Bytes in one 64 KiB Wasm page, for tests that size a group in pages. */
export const WASM_PAGE_BYTES = 65536;

const GiB = 1024 * 1024 * 1024;

/**
 * A test computer's memory-group budget. A group whose last member has
 * exited keeps its reservation until its backing has been released, which
 * follows the exit asynchronously, so a computer that starts groups one
 * after another needs room for more than one. Node reserves nothing for the
 * declared total.
 */
export const TEST_MEMORY_GROUPS = { totalBytes: 8 * GiB, maximumGroups: 16 } as const;

/**
 * Start a root in the group called `name`, creating it with these
 * attributes if no live group has that name: what
 * `kandelo-memgroup -n NAME --create ...` does in a guest. Every launch of
 * one computer that passes the same value shares one group while it has a
 * member. Any user may join, since a test's roots do not all run as one
 * user.
 */
export function memoryGroup(
  name: string,
  attributes: Omit<MemoryGroupAttributes, 'name'>,
): MemoryGroupLaunch {
  return { create: { mode: 0o777, ...attributes, name }, joinExisting: true };
}

/** `memoryGroup` sized in Wasm pages. */
export function memoryGroupOfPages(
  pages: number,
  attributes: Omit<MemoryGroupAttributes, 'memoryBytes' | 'name'> = {},
  name = 'test',
): MemoryGroupLaunch {
  return memoryGroup(name, { ...attributes, memoryBytes: pages * WASM_PAGE_BYTES });
}

/** The display group of a kgpu test computer: 1 GiB, served by the GPU. */
export const DISPLAY_GROUP: MemoryGroupLaunch = memoryGroup('display', { memoryBytes: GiB, gpu: true });
