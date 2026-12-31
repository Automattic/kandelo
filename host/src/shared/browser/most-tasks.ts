/**
 * Firefox runs 512 Workers for all pages of one site together
 * (`dom.workers.maxPerDomain`). One more waits until another ends, without an
 * error, and whoever waits for it waits, too. Every process and
 * thread has a Worker, so the kernel refuses more before that.
 *
 * The rest is for Workers that no process or thread has: spares, those of
 * programs that are just ending, the kernel's and its helpers. A page cannot
 * know how many another page of the site has, so several computers can still
 * reach the limit together.
 */
const FIREFOX_MOST_TASKS = 448;

/** The most processes and threads at once. Undefined if the browser has no limit that we know of. */
export function mostTasksOf(userAgent: string): number | undefined {
  return /\bFirefox\//.test(userAgent) ? FIREFOX_MOST_TASKS : undefined;
}
