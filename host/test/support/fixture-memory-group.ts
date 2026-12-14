import { CAPTURED_STDIO, type CentralizedKernelWorker } from '../../src/kernel-worker';
import { retryKernelEntryResult as retry } from '../../src/kernel-entry-retry';
import type { MemoryGroupAttributes } from '../../src/memory-group-launch';
import { MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION } from '../../src/generated/abi';
import { isJavaScriptCoreUserAgent } from '../../src/user-agent';

const must = (status: number, what: string): number => {
  if (status < 0) throw Error(`${what}: errno ${-status}`);
  return status;
};

/**
 * One memory group for a fixture that drives a kernel worker directly, kept
 * for the fixture's life.
 *
 * The kernel creates the group. A process that is never started holds it, as
 * an open group descriptor would, so the fixture can inspect the group
 * between and after its launches instead of seeing it end with each root.
 * Each root the fixture launches joins it by name first, as
 * `kandelo-memgroup -n NAME` does.
 */
export async function fixtureMemoryGroup(
  kernel: CentralizedKernelWorker,
  attributes: MemoryGroupAttributes & { readonly name: string },
): Promise<{ readonly group: number; join(pid: number): Promise<void> }> {
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
  // A fixture stands in for the browser host's kernel worker entry, so it
  // reports the same platform fact: on JavaScriptCore the kernel provisions
  // each backing's whole extent at construction, and no later allocation
  // grows shared storage while another member's Worker is torn down.
  const platformFlags = isJavaScriptCoreUserAgent(globalThis.navigator?.userAgent)
    ? MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION : 0;
  must(await retry(() => kernel.configureMemoryGroupMachine(attributes.memoryBytes, 1, platformFlags)),
    'configure the memory-group budget');
  const holder = await retry(() => kernel.createProcess(CAPTURED_STDIO));
  const group = must(await retry(() => kernel.launchCreateMemoryGroup(holder, attributes)), 'create the memory group');
  return {
    group,
    join: async (pid: number) => {
      must(await retry(() => kernel.launchJoinMemoryGroup(pid, attributes.name)), 'join the memory group');
    },
  };
}
