/**
 * The memory groups of a machine: what is in use, and how all of them end. A
 * program in one is as any other (program-runtime.ts); only its memory is a
 * place in the group's (group-place.ts).
 *
 * The kernel creates groups, sizes them and decides who is a member. This
 * holds no group of its own.
 */
import { ERRNO } from './generated/abi';
import * as G from './generated/program-extensions';
import { retryKernelEntryResult as retry } from './kernel-entry-retry';
import type { CentralizedKernelWorker } from './kernel-worker';
import { memoryGroupUsageInBytes, type MemoryGroupUsage } from './memory-group-usage';

export class GroupedSessionRuntime {
  readonly #kernel: () => CentralizedKernelWorker;

  constructor(kernel: () => CentralizedKernelWorker) {
    this.#kernel = kernel;
  }

  accepts(module: WebAssembly.Module): boolean {
    return WebAssembly.Module.customSections(module, G.MEMORY_GROUP_SECTION).length > 0;
  }

  /** One copied record per live group, in the kernel's id order, with its
   * sizes in bytes. A read creates nothing: it is never admission or a
   * shared-memory reservation. */
  async usage(): Promise<MemoryGroupUsage[]> {
    const kernel = this.#kernel();
    const usage: MemoryGroupUsage[] = [];
    for (const group of await retry(() => kernel.listMemoryGroups())) {
      const result = await retry(() => kernel.inspectMemoryGroupUsage(group));
      if (result === -ERRNO.EAGAIN) throw Error('inspect memory-group usage: allocator busy (EAGAIN); retry later');
      // A group can end between the listing and its inspection.
      if (result === -ERRNO.ENOENT) continue;
      if (typeof result === 'number') throw Error(`inspect memory-group usage: errno ${-result}`);
      usage.push(memoryGroupUsageInBytes(result));
    }
    return usage;
  }

  /** Close every group and end its programs. */
  async stop(): Promise<void> {
    const kernel = this.#kernel();
    for (const group of await retry(() => kernel.listMemoryGroups())) {
      const status = await retry(() => kernel.stopMemoryGroup(group));
      // One that ended since then has nothing left to stop.
      if (status < 0 && status !== -ERRNO.ENOENT) throw Error(`stop memory group ${group}: errno ${-status}`);
    }
  }
}
