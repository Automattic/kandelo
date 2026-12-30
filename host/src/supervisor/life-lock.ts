// A process or pthread Worker's life lock: a Web Lock it holds while it can
// run kernel code in its own in-thread kernel instance. The Worker supervisor
// queues a request for the same lock; the grant tells it the Worker can no
// longer hold the kernel lock, even when the Worker ended without an error
// or exit event (host/src/supervisor/supervisor.ts).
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

/** A Web Lock that every process and pthread Worker on JavaScriptCore shares. */
export const WORKER_EXISTS_LOCK = "kandelo-worker-exists";

/**
 * Hold `WORKER_EXISTS_LOCK` for as long as this Worker exists.
 *
 * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] There, a
 * Worker ends only once each of its instances was collected
 * (program/wasm-instance-retention.ts). One that the host's code still refers to by
 * mistake keeps the Worker, and the memory of its process, for good, and no
 * program notices. The engine releases the lock when it ends the Worker, so
 * whoever asks for it alone learns that every Worker has ended
 * (apps/browser-demos/test/ended-workers.spec.ts).
 */
export function holdWorkerExistsLock(): void {
  void globalThis.navigator?.locks?.request(WORKER_EXISTS_LOCK, { mode: "shared" }, () => new Promise(() => {}))
    .catch((error: unknown) => console.warn("[worker-life-lock]", error));
}
