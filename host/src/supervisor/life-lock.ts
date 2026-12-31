// A process or pthread Worker's life lock: a Web Lock it holds while it can
// run kernel code in its own in-thread kernel instance. The Worker supervisor
// queues a request for the same lock; the grant tells it the Worker can no
// longer hold the kernel lock, even when the Worker ended without an error
// or exit event (host/src/supervisor/supervisor.ts).
//
// WHY JavaScript: Web Locks are a JavaScript host facility (Implementation
// Language Contract).

// Whether a Worker runs anything is settled in one shared word, by whoever is
// first. The Worker's messages cannot say it: an engine may deliver its `error`
// before a message that it sent earlier.
const UNDECIDED = 0;
const BEGAN = 1;
const GIVEN_UP = 2;

/** For one Worker. */
export function createWorkerBeginning(): Int32Array {
  return new Int32Array(new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT));
}

/** Of a Worker that failed or ended. True if it has run neither kernel nor program code, and never will. */
export function giveUpWorkerThatNeverBegan(beginning: Int32Array): boolean {
  return Atomics.compareExchange(beginning, 0, UNDECIDED, GIVEN_UP) !== BEGAN;
}

/**
 * Begin, and take `lifeLock` and hold it until the returned function runs. Resolves
 * once it is held, after `held` ran (which tells the supervisor to queue its
 * request behind this hold). Without `direct` the Worker has no kernel
 * instance, and nothing is held. On a host without Web Locks nothing is held
 * either: the supervisor then learns of the Worker's end from its events alone.
 * Undefined if the supervisor gave the Worker up: it must run nothing.
 */
export async function holdWorkerLifeLock(
  direct: { lifeLock: string; beginning: Int32Array } | undefined,
  held: () => void,
): Promise<(() => void) | undefined> {
  const locks = (globalThis as { navigator?: { locks?: LockManager } }).navigator?.locks;
  if (direct === undefined) return () => {};
  let release = (): void => {};
  if (locks !== undefined) {
    const holding = new Promise<void>((resolve) => { release = resolve; });
    await new Promise<void>((granted, failed) => {
      locks.request(direct.lifeLock, () => {
        granted();
        return holding;
      }).catch(failed);
    });
  }
  // With the lock, so that the supervisor may wait for it from here on.
  if (Atomics.compareExchange(direct.beginning, 0, UNDECIDED, BEGAN) !== UNDECIDED) {
    release();
    return undefined;
  }
  if (locks !== undefined) held();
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
