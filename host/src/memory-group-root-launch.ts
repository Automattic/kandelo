import { PreparedExecTargetError } from './exec-target';
import { ERRNO } from './generated/abi';
import { retryKernelEntryResult } from './kernel-entry-retry';
import type { MemoryGroupAttributes, MemoryGroupLaunch } from './memory-group-launch';

/** The kernel calls a root launch needs. Both hosts' kernel workers supply
 * them; a test can substitute its own. */
export interface MemoryGroupRootKernel {
  launchCreateMemoryGroup(pid: number, attributes: MemoryGroupAttributes, joinExisting: boolean): Promise<number>;
  launchJoinMemoryGroup(pid: number, name: string): number;
  memoryGroupLaunchTarget(pid: number): { readonly group: number; readonly requested: boolean } | undefined;
}

/**
 * Relay a host-launched root's memory-group request to the kernel. The
 * kernel creates the group with the root's credentials, or checks that they
 * may join the named one, and records the choice as the root's exec memory
 * group. Nothing here selects or sizes a group.
 */
export async function relayMemoryGroupLaunch(
  kernel: MemoryGroupRootKernel,
  pid: number,
  launch: MemoryGroupLaunch | undefined,
  configured: boolean,
): Promise<void> {
  if (launch === undefined) return;
  if (!configured) {
    throw new PreparedExecTargetError('Memory groups are not configured on this machine', ERRNO.EOPNOTSUPP);
  }
  const status = 'create' in launch
    ? await kernel.launchCreateMemoryGroup(pid, launch.create, launch.joinExisting === true)
    : await retryKernelEntryResult(() => kernel.launchJoinMemoryGroup(pid, launch.name));
  if (status < 0) {
    throw new PreparedExecTargetError(
      'create' in launch ? 'The kernel refused to create the memory group' : `The kernel refused to join memory group ${launch.name}`,
      -status,
    );
  }
}

/**
 * The group a root started from supplied bytes runs in, or undefined for an
 * ordinary root. The kernel names the group; this only checks that the bytes
 * are the kind of build that answer needs, so the refusal is truthful:
 * a grouped build with no group, or a group with no grouped build.
 */
export async function byteLaunchMemoryGroup(
  kernel: MemoryGroupRootKernel,
  pid: number,
  groupedBuild: boolean,
): Promise<number | undefined> {
  const target = await retryKernelEntryResult(() => kernel.memoryGroupLaunchTarget(pid));
  if (target === undefined) {
    if (groupedBuild) {
      throw new PreparedExecTargetError(
        'A program built for a memory group needs a group to run in; pass memoryGroup', ERRNO.ENOEXEC);
    }
    return undefined;
  }
  if (!groupedBuild) {
    throw new PreparedExecTargetError(
      'This program has no build for a memory group; its package must declare a shared_memory_from output', ERRNO.ENOEXEC);
  }
  return target.group;
}
