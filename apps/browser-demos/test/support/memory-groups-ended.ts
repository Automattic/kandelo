import type { Page } from "../../playwright-test";

export type GroupsEnded = { groupsEnded(host: { getMemoryGroupUsage(): Promise<readonly unknown[]> }): Promise<void> };

/**
 * Give the page `groupsEnded(host)`, to call after a program's `exit`.
 *
 * A program's exit is reported a moment before its memory group ends: the GPU
 * worker may still have its last job, and the pages of a job stay pinned until
 * it is done. A group ends only when nothing pins its pages any more. So this
 * waits for the end, and fails with the usage of a group that stays.
 */
export const installGroupsEnded = (page: Page) => page.addInitScript(() => {
  (window as unknown as GroupsEnded).groupsEnded = async host => {
    for (const deadline = Date.now() + 30_000; ;) {
      // EAGAIN: the kernel is busy, so ask again.
      const groups = await host.getMemoryGroupUsage().catch((error: unknown) => {
        if (!/EAGAIN/.test(String(error))) throw error;
        return null;
      });
      if (groups?.length === 0) return;
      if (Date.now() > deadline) throw new Error(`memory groups: ${JSON.stringify(groups)}`);
      await new Promise(resolve => setTimeout(resolve, 10));
    }
  };
});
