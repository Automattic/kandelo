/**
 * [RUNTIME-WORKAROUND: WEBKIT-WORKER-WAITASYNC-LOST-WAKE] Bounded delivery of
 * `Atomics.waitAsync` results to an idle WebKit worker.
 *
 * WHY: a WebKit dedicated worker can miss the task that settles its
 * `Atomics.waitAsync` promise. When another thread's `Atomics.notify` wakes
 * the waiter just as the worker returns to its event loop, the worker goes to
 * sleep anyway and the promise settles only when an unrelated timer or
 * message next runs in that worker. A standalone reproduction confirms this
 * on WebKit; Chromium and Firefox do not show it (see the registry entry).
 *
 * The kernel Worker waits for every guest request with an unbounded
 * `Atomics.waitAsync` on the channel status word, and the guest blocks until
 * the kernel answers. A stranded delivery therefore hangs that syscall for as
 * long as nothing else happens in the kernel Worker, which for a machine
 * whose only activity is that guest is forever.
 *
 * A repeating no-op timer is the unrelated event. Each time it fires, the
 * worker's event loop takes a turn and delivers whatever was stranded, so a
 * lost delivery costs at most one period instead of an unbounded wait. It
 * does not make the loss rarer, and it wakes an otherwise idle kernel Worker
 * once per period, so it runs only on WebKit and only while the worker has
 * waiters to serve.
 *
 * Battery life: a machine has waiters for as long as any process exists, even
 * a shell at its prompt, so on WebKit this is 100 wakes a second on an idle
 * machine. That is far more than the turns in `worker-event-loop-turns.ts`,
 * which back off and end. This timer must not back off the same way: there a
 * late turn costs one slow launch, here it leaves a guest syscall hanging for
 * the whole delay. Fewer wakes need a way to deliver the result that does not
 * depend on a timer.
 */
import { isJavaScriptCoreUserAgent } from "./user-agent";

/**
 * Longest time a settled `Atomics.waitAsync` may stay undelivered.
 *
 * Ten milliseconds is below what a person notices in an interactive program
 * and below one 60 Hz frame, while an idle worker pays one empty timer
 * callback per period.
 */
export const WAIT_ASYNC_DELIVERY_BOUND_MS = 10;

/**
 * Whether this engine can strand a settled `Atomics.waitAsync` in an idle
 * worker. The defect is in WebKit's worker event loop, so it applies to
 * WebKit browsers and not to Bun, which shares JavaScriptCore but runs its
 * own event loop and has not been shown to have it.
 */
export function engineStrandsWaitAsyncDelivery(
  userAgent: string | undefined =
    (globalThis as { navigator?: { userAgent?: string } }).navigator?.userAgent,
): boolean {
  return isJavaScriptCoreUserAgent(userAgent);
}

/** The interval scheduler of the worker whose waiters need the bound. */
export interface WaitAsyncDeliveryTimers {
  setInterval(callback: () => void, delayMs: number): unknown;
  clearInterval(timer: unknown): void;
}

/**
 * Owns the one repeating timer that bounds delivery for a worker.
 *
 * `start` and `stop` are idempotent so the owner can call them at every point
 * where its set of waiters may have become non-empty or empty.
 */
export class WaitAsyncDeliveryBound {
  readonly #timers: WaitAsyncDeliveryTimers;
  readonly #needed: boolean;
  #timer: unknown;
  #running = false;

  constructor(
    timers: WaitAsyncDeliveryTimers,
    needed: boolean = engineStrandsWaitAsyncDelivery(),
  ) {
    this.#timers = timers;
    this.#needed = needed;
  }

  get running(): boolean {
    return this.#running;
  }

  start(): void {
    if (!this.#needed || this.#running) return;
    // The callback has nothing to do: the turn of the event loop that runs it
    // is what delivers a stranded result.
    this.#timer = this.#timers.setInterval(() => {}, WAIT_ASYNC_DELIVERY_BOUND_MS);
    this.#running = true;
  }

  stop(): void {
    if (!this.#running) return;
    this.#running = false;
    const timer = this.#timer;
    this.#timer = undefined;
    this.#timers.clearInterval(timer);
  }
}
