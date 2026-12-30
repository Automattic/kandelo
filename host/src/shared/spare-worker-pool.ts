import type { DirectKernelPreparation } from "../direct/direct-workers";
import type { DirectPrepareMessage } from "../program/worker-protocol";

/**
 * Spares each Worker adapter keeps. A command takes one for its fork child
 * and one for its exec replacement, and with two, launches in a row can find
 * the pool empty. On Node, eight and sixteen gave no further gain.
 */
export const SPARE_WORKERS = 4;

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
 *
 * `dispose` resolves once every spare has ended. A browser spare may still
 * be loading its entry then, so its adapter ends it only after that load
 * settles (shared/browser/worker-adapter.ts).
 */
export class SpareWorkerPool<W> {
  private readonly spares: { worker: W; failed: boolean }[] = [];
  private refill: ReturnType<typeof setTimeout> | undefined;
  private disposed = false;

  /**
   * `start` constructs one spare and reports, through its callback, a spare
   * that failed before any launch took it. `discard` ends a spare; `failed`
   * says the spare already reported a failure. Its promise settles once the
   * spare has ended and must not reject.
   */
  constructor(
    private readonly size: number,
    private readonly start: (failed: () => void) => W,
    private readonly discard: (worker: W, failed: boolean) => void | Promise<unknown>,
  ) {}

  /** Take a started spare, or `undefined` when none is ready. */
  take(): W | undefined {
    this.scheduleRefill();
    for (let spare = this.spares.shift(); spare; spare = this.spares.shift()) {
      if (!spare.failed) return spare.worker;
      void this.discard(spare.worker, true);
    }
    return undefined;
  }

  /** End every spare and start no more; resolves once each has ended. */
  async dispose(): Promise<void> {
    this.disposed = true;
    clearTimeout(this.refill);
    await Promise.all(
      this.spares.splice(0).map((spare) => this.discard(spare.worker, spare.failed)),
    );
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
