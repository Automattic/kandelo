import { type CentralizedKernelWorker } from '../../src/kernel-worker';
import { retryKernelEntryResult as retry } from '../../src/kernel-entry-retry';
import type { MemoryGroupAttributes, MemoryGroupLaunch } from '../../src/memory-group-launch';
import { isJavaScriptCoreUserAgent } from '../../src/user-agent';
import { ERRNO } from '../../src/generated/abi';
import { orderTestProcess } from './test-process';

/** `KernelConfig.memoryGroups` for one group of `memoryBytes`. */
export function fixtureGroupBudget(memoryBytes: number) {
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
  // A fixture stands in for the browser host's kernel worker entry, so it
  // reports the same platform fact: on JavaScriptCore the kernel provisions
  // each backing's whole extent at construction, and no later allocation
  // grows shared storage while another member's Worker is torn down.
  const provisionAtConstruction = isJavaScriptCoreUserAgent(globalThis.navigator?.userAgent);
  return { totalBytes: memoryBytes, maximumGroups: 1, provisionAtConstruction };
}

/** Where `writeGroupHolder` puts the holder. */
export const GROUP_HOLDER_PATH = '/bin/group-holder';

/** A new memory group in a kernel that no host runs programs for. Its
 * processes have it from the moment they are ordered. */
export async function orderMemoryGroup(
  kernel: CentralizedKernelWorker,
  attributes: MemoryGroupAttributes & { readonly name: string },
): Promise<{ readonly group: number; join(): Promise<number> }> {
  const group = await madeBy(kernel, () => retry(() => orderTestProcess(kernel, { memoryGroup: { create: attributes } })));
  return {
    group,
    /** A process whose program will run in the group. */
    join: () => retry(() => orderTestProcess(kernel, { memoryGroup: { name: attributes.name } })),
  };
}

/**
 * One memory group for a fixture that runs programs, kept for the fixture's
 * life by a program that only waits in it. So the fixture can inspect the
 * group between and after its launches instead of seeing it end with each root.
 * Each root joins it by name, as `kandelo-memgroup -n NAME` does. The kernel
 * worker's configuration has the memory for it ({@link fixtureGroupBudget}).
 * The holder is one of its images.
 */
export async function fixtureMemoryGroup(
  kernel: CentralizedKernelWorker,
  programs: { launch(program: { path: string; memoryGroup: MemoryGroupLaunch }): Promise<number> },
  attributes: MemoryGroupAttributes & { readonly name: string },
): Promise<{ readonly group: number }> {
  return { group: await madeBy(kernel, () => programs.launch({ path: GROUP_HOLDER_PATH, memoryGroup: { create: attributes } })) };
}

/** How many frames of `group` a device may still touch. */
export async function pinnedFrames(kernel: CentralizedKernelWorker, group: number): Promise<number> {
  for (;;) {
    const ledger = await retry(() => kernel.memoryGroups.ledger(group));
    if (typeof ledger !== 'number') return ledger.backing?.devicePinnedFrames ?? 0;
    // Another program changes the group's memory just now.
    if (ledger !== -ERRNO.EAGAIN) throw new Error(`The group cannot be inspected: errno ${-ledger}`);
    await new Promise((resolve) => setTimeout(resolve));
  }
}

async function madeBy(kernel: CentralizedKernelWorker, start: () => Promise<unknown>): Promise<number> {
  const known = kernel.memoryGroups.list();
  await start();
  const group = kernel.memoryGroups.list().find((id) => !known.includes(id));
  if (group === undefined) throw new Error('The kernel made no memory group');
  return group;
}
