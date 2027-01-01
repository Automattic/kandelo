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
 * long as nothing else happens in the kernel Worker, which for a computer
 * whose only activity is that guest is forever.
 *
 * A no-op timer is the unrelated event. Each time it fires, the worker's
 * event loop takes a turn and delivers whatever was stranded, so a lost
 * delivery costs at most one timer delay instead of an unbounded wait. It
 * does not make the loss rarer.
 *
 * Battery life: a timer that repeated every 10 ms for as long as a process
 * existed would wake an idle computer 100 times a second. Two facts make most
 * of those wakes useless:
 *
 *  - A wake is lost only if it arrives in the moment the worker goes back to
 *    sleep, so losses follow activity. A busy worker keeps the 10 ms delay;
 *    while nothing happens, each delay doubles up to
 *    `WAIT_ASYNC_DELIVERY_MAX_MS`. A lost wake is then late by no more than
 *    that, and not by more than about the quiet time before it.
 *  - Only an armed waiter can lose a wake. Once the owner reports none, the
 *    timer stops. That is the usual idle computer: a shell at its prompt has
 *    its request parked in the kernel, and no guest can send another.
 *
 * The delays must not grow without end while a waiter is armed: this hangs a
 * guest syscall for the whole delay, where the turns of
 * `program/worker-event-loop-turns.ts`, which do end, risk one slow launch.
 */
import { isJavaScriptCoreUserAgent } from "../shared/user-agent";

/**
 * Longest time a settled `Atomics.waitAsync` may stay undelivered in a busy
 * worker. Ten milliseconds is below what a person notices in an interactive
 * program and below one 60 Hz frame.
 */
export const WAIT_ASYNC_DELIVERY_BOUND_MS = 10;

/**
 * The same bound in a worker that has been quiet for a while, about twice
 * this long. WHY not longer: this timer also keeps the engine's own timers
 * from becoming a second overdue, which stalls a WebKit worker
 * (WEBKIT-WORKER-OVERDUE-TIMER-STALL).
 */
export const WAIT_ASYNC_DELIVERY_MAX_MS = 500;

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

/** The timers of the worker whose waiters need the bound. */
export interface WaitAsyncDeliveryTimers {
  setTimeout(callback: () => void, delayMs: number): unknown;
  clearTimeout(timer: unknown): void;
}

export interface WaitAsyncDeliveryOwner {
  /** Whether another thread may still have to wake a waiter of this worker. */
  hasWaiters(): boolean;
  /** The timer stopped because no waiter was left. */
  onQuiet?(): void;
}

/** Owns the one timer that bounds delivery for a worker. */
export class WaitAsyncDeliveryBound {
  readonly #timers: WaitAsyncDeliveryTimers;
  readonly #owner: WaitAsyncDeliveryOwner;
  readonly #needed: boolean;
  #timer: unknown;
  /** Delay of the pending timer, or 0 when none is pending. */
  #delayMs = 0;
  #armedSinceTurn = false;

  constructor(
    timers: WaitAsyncDeliveryTimers,
    owner: WaitAsyncDeliveryOwner,
    needed: boolean = engineStrandsWaitAsyncDelivery(),
  ) {
    this.#timers = timers;
    this.#owner = owner;
    this.#needed = needed;
  }

  get running(): boolean {
    return this.#delayMs !== 0;
  }

  /**
   * The owner armed a waiter. The kernel Worker calls this for every request
   * it waits for, so in a busy worker it only sets a flag.
   */
  waiterArmed(): void {
    if (!this.#needed) return;
    this.#armedSinceTurn = true;
    if (this.#delayMs === WAIT_ASYNC_DELIVERY_BOUND_MS) return;
    this.stop();
    this.#schedule(WAIT_ASYNC_DELIVERY_BOUND_MS);
  }

  stop(): void {
    if (this.#delayMs === 0) return;
    this.#delayMs = 0;
    const timer = this.#timer;
    this.#timer = undefined;
    this.#timers.clearTimeout(timer);
  }

  #schedule(delayMs: number): void {
    this.#delayMs = delayMs;
    this.#timer = this.#timers.setTimeout(() => {
      // The turn of the event loop that runs this is what delivers a stranded
      // result; what follows only decides when the next one comes.
      this.#delayMs = 0;
      if (this.#armedSinceTurn) {
        this.#armedSinceTurn = false;
        this.#schedule(WAIT_ASYNC_DELIVERY_BOUND_MS);
      } else if (this.#owner.hasWaiters()) {
        this.#schedule(Math.min(delayMs * 2, WAIT_ASYNC_DELIVERY_MAX_MS));
      } else {
        this.#owner.onQuiet?.();
      }
    }, delayMs);
  }
}
