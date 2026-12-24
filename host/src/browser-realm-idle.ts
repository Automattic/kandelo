/**
 * Whether a browser Worker's realm is idle after its process ended, so that
 * it can run another one.
 *
 * WHY: a browser cannot list what keeps a realm active, as Node's
 * `process.getActiveResourcesInfo()` does for `realmIsIdle` in
 * worker-entry.ts. Two things can still call into a finished process here:
 * a message handler on the Worker's global scope, and a timer. This counts
 * the timers, which any code in the realm may have started. The Worker's
 * channel from the kernel Worker is closed before the process runs, and the
 * fork-resume client never listens on its port.
 *
 * WHY JavaScript: Worker realms and their timers, which only the JavaScript
 * hosts have (Implementation Language Contract).
 */

/** The parts of a Worker's global scope this reads and replaces. */
export interface TimerScope {
  onmessage: unknown;
  setTimeout: (callback: (...args: any[]) => void, delayMs?: number, ...args: any[]) => number;
  clearTimeout: (timer?: number) => void;
  setInterval: (callback: (...args: any[]) => void, delayMs?: number, ...args: any[]) => number;
  clearInterval: (timer?: number) => void;
}

/**
 * Count `scope`'s timers from here on. Returns whether the scope has no
 * message handler and no timer that has yet to run.
 */
export function trackRealmIdle(scope: TimerScope): () => boolean {
  const pending = new Set<number>();
  const { setTimeout, clearTimeout, setInterval, clearInterval } = scope;
  scope.setTimeout = (callback, delayMs, ...args) => {
    const timer = setTimeout.call(scope, () => {
      pending.delete(timer);
      callback(...args);
    }, delayMs);
    pending.add(timer);
    return timer;
  };
  scope.setInterval = (callback, delayMs, ...args) => {
    const timer = setInterval.call(scope, callback, delayMs, ...args);
    pending.add(timer);
    return timer;
  };
  // Timeouts and intervals share one set of ids, and either call ends both.
  scope.clearTimeout = (timer) => {
    if (timer !== undefined) pending.delete(timer);
    clearTimeout.call(scope, timer);
  };
  scope.clearInterval = (timer) => {
    if (timer !== undefined) pending.delete(timer);
    clearInterval.call(scope, timer);
  };
  return () => (scope.onmessage ?? null) === null && pending.size === 0;
}
