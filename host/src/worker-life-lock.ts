// A process or pthread Worker's life lock: a Web Lock it holds while it can
// run kernel code in its own in-thread kernel instance. The Worker supervisor
// queues a request for the same lock; the grant tells it the Worker can no
// longer hold the kernel lock, even when the Worker ended without an error
// or exit event (host/src/worker-supervisor.ts).
//
// WHY JavaScript: Web Locks are a JavaScript host facility (Implementation
// Language Contract).

/**
 * Take `lifeLock` and hold it until the returned function runs. Resolves
 * once it is held, after `held` ran (which tells the supervisor to queue its
 * request behind this hold). Without a lock name, or on a host without Web
 * Locks, nothing is held: the supervisor then learns of the Worker's end
 * from its events alone.
 */
export async function holdWorkerLifeLock(
  lifeLock: string | undefined,
  held: () => void,
): Promise<() => void> {
  const locks = (globalThis as { navigator?: { locks?: LockManager } }).navigator?.locks;
  if (lifeLock === undefined || locks === undefined) return () => {};
  let release!: () => void;
  const holding = new Promise<void>((resolve) => { release = resolve; });
  await new Promise<void>((granted, failed) => {
    locks.request(lifeLock, () => {
      granted();
      return holding;
    }).catch(failed);
  });
  held();
  return release;
}
