import type { DirectKernelPreparation } from "./kernel-worker";
import type { DirectPrepareMessage } from "./worker-protocol";

/** Spares each Worker adapter keeps: a fork child and its exec replacement. */
export const SPARE_WORKERS = 2;

/**
 * Process and thread Workers started before a launch needs them.
 *
 * Starting a Worker realm and evaluating the worker entry is a fixed cost of
 * every fork, exec and posix_spawn: a fork child and its exec replacement
 * each pay it on the launch path. A spare has evaluated the
 * entry and waits in its event loop for the one init message, so taking it
 * leaves only the init post on the launch path.
 *
 * A spare owns no process state: no Memory, program, channel or pid until
 * the adapter posts its init message. Terminating an unused spare therefore
 * reclaims it on every engine, including JavaScriptCore, whose
 * terminate cannot reclaim a Worker parked in Atomics.wait.
 */
export class SpareWorkerPool<W> {
  private readonly spares: { worker: W; failed: boolean }[] = [];
  private refill: ReturnType<typeof setTimeout> | undefined;
  private disposed = false;

  /**
   * `start` constructs one spare and reports, through its callback, a spare
   * that failed before any launch took it. `discard` terminates a spare.
   */
  constructor(
    private readonly size: number,
    private readonly start: (failed: () => void) => W,
    private readonly discard: (worker: W) => void,
  ) {}

  /**
   * Keep a Worker whose process ended idle (see NodeWorkerHandle.terminate)
   * as a spare. It goes first: its realm has evaluated the entry and run
   * its code, which the engine has since optimized, so the next launch
   * starts warmest on it.
   * `watch` reports, through its callback, a Worker that failed while it
   * waited. The pool keeps at most twice its size, so a burst of exits
   * leaves a bounded number of idle realms; past that it returns false and
   * the caller terminates the Worker.
   */
  give(worker: W, watch: (failed: () => void) => void): boolean {
    if (this.disposed || this.spares.length >= this.size * 2) return false;
    const spare = { worker, failed: false };
    watch(() => { spare.failed = true; });
    this.spares.unshift(spare);
    return true;
  }

  /** Take a started spare, or `undefined` when none is ready. */
  take(): W | undefined {
    this.scheduleRefill();
    for (let spare = this.spares.shift(); spare; spare = this.spares.shift()) {
      if (!spare.failed) return spare.worker;
      this.discard(spare.worker);
    }
    return undefined;
  }

  /** Terminate every spare and start no more. */
  dispose(): void {
    this.disposed = true;
    clearTimeout(this.refill);
    for (const spare of this.spares.splice(0)) this.discard(spare.worker);
  }

  // The refill runs on a later task, after the taking launch has posted its
  // init message, so constructing the next spare never delays that launch.
  private scheduleRefill(): void {
    if (this.disposed || this.refill !== undefined) return;
    this.refill = setTimeout(() => {
      this.refill = undefined;
      while (!this.disposed && this.spares.length < this.size) {
        const spare = { worker: undefined as W, failed: false };
        // A constructor failure leaves the pool short. The next launch then
        // constructs its own Worker and reports the failure itself.
        try {
          spare.worker = this.start(() => { spare.failed = true; });
        } catch {
          return;
        }
        this.spares.push(spare);
      }
    }, 0);
  }
}

/**
 * Send a new spare Worker its direct-kernel preparation, if there is one.
 * A failed post is not rethrown: the preparation only takes time off the
 * spare's first syscall. Without it the Worker instantiates when it
 * attaches, and the init message, which carries the same kernel module and
 * memory, reports any real failure.
 */
export function postSparePreparation(
  worker: { postMessage(message: unknown): void },
  preparation: (() => DirectKernelPreparation | undefined) | undefined,
): void {
  const value = preparation?.();
  if (value === undefined) return;
  const message: DirectPrepareMessage = { type: "direct_prepare", preparation: value };
  try {
    worker.postMessage(message);
  } catch {
    // See above.
  }
}
