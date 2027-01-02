/**
 * [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] Give an idle WebKit
 * worker a few turns of its event loop after each activity.
 *
 * WHY: an idle WebKit worker can sleep past one of its engine's own timers
 * (the garbage collector arms them after allocations). Once such a timer is
 * more than a second overdue, the worker runs the first message that arrives
 * and then stops looking at its messages for one second. Anything that takes
 * two messages to an idle worker then takes a second longer. Starting a
 * process or a thread does: the Worker supervisor hands a spare Worker its
 * channel from the kernel Worker, and the Worker reads its init from that
 * channel, so fork, exec, posix_spawn and pthread_create each took one extra
 * second on an idle computer. A standalone reproduction confirms the defect on
 * WebKit; Chromium and Firefox do not show it (see the registry entry).
 *
 * A turn of the event loop runs the engine's overdue timers, so no-op timers
 * prevent the stall. The worker arms its engine timers while it is active, so
 * turns are needed only for a while after activity. Their delays double, and
 * after the last one the worker has no timer from this until the next
 * activity.
 *
 * WHY the delays double instead of staying short and ending sooner: the
 * engine may set its timer for many seconds later (the less was allocated,
 * the later). Half a second or two seconds of turns prevented the stall after
 * a 16 MB allocation and not after smaller ones.
 *
 * WHY the first delays add up to gaps well under a second: a turn is a turn
 * like any other, so it starts the stall itself if it finds a timer that fell
 * due more than a second ago. With turns 250, 750 and 1,750 ms after a Worker
 * had loaded, the third one did in most computers: the first launch on a new one
 * took up to a second longer if it came within a second after it. The longer
 * gaps that follow were not seen to.
 *
 * Battery life is why the turns end. A repeating 250 ms timer is simpler and
 * also prevents the stall, but it would wake every Worker four times a second
 * for as long as the page is open, and a computer left at a shell prompt must
 * be able to go quiet. Accepted instead: up to eleven wakes per Worker after
 * an activity, never more than five a second however busy the Worker is, and
 * one slow launch if an engine timer falls due after the last turn. Keep that
 * trade if this changes: do not make the turns repeat without end. Energy use
 * itself has not been measured; the registry entry has the wake counts.
 *
 * Every long-lived browser Worker that waits in its event loop uses this, not
 * only those that start processes, because the defect is in how any of them
 * receives messages. A Worker blocked in guest code or in an atomic wait
 * takes no turns, so this cannot help it: the first messages it reads
 * afterwards can still wait a second.
 *
 * This is separate from `WaitAsyncDeliveryBound`, whose timer bounds a
 * different WebKit defect and runs while there are waiters to serve.
 *
 * WHY JavaScript: the worker event loop is a JavaScript host facility
 * (Implementation Language Contract). WHY the `.ts` specifier: Node loads the
 * GPU worker, which imports this, through type stripping.
 */
import { isJavaScriptCoreUserAgent } from "../shared/user-agent.ts";

/**
 * Delay from an activity to the first turn. Four times that, the delay of the
 * third, must stay well under the second after which WebKit stalls, with room
 * for a turn that runs late on a busy host system.
 */
export const FIRST_TURN_DELAY_MS = 200;

/**
 * The longest delay between two turns: eleven turns in the seven minutes
 * after an activity, then none. An engine timer due later than that
 * can still cause one stall; none was seen in idle times up to 90 s.
 */
export const LAST_TURN_DELAY_MS = FIRST_TURN_DELAY_MS * 2 ** 10;

/** The part of a worker's global scope this uses. */
export interface EventLoopTurnScope {
  setTimeout(callback: () => void, delayMs: number): unknown;
  clearTimeout(timer: unknown): void;
  readonly navigator?: { readonly userAgent?: string };
}

/** Where a worker receives messages: its global scope or a MessagePort. */
export interface MessageSource {
  addEventListener(type: "message", listener: () => void): void;
}

/** The turns of one worker. It holds at most one timer. */
export class WorkerEventLoopTurns {
  readonly #scope: EventLoopTurnScope;
  readonly #needed: boolean;
  #timer: unknown;
  /** Delay of the pending turn, or 0 when none is pending. */
  #delayMs = 0;

  constructor(scope: EventLoopTurnScope) {
    this.#scope = scope;
    this.#needed = isJavaScriptCoreUserAgent(scope.navigator?.userAgent);
  }

  /** The worker did something: take turns from the shortest delay again. */
  noteActivity(): void {
    // A busy worker calls this for every message; one pending first turn
    // serves them all.
    if (!this.#needed || this.#delayMs === FIRST_TURN_DELAY_MS) return;
    if (this.#delayMs !== 0) this.#scope.clearTimeout(this.#timer);
    this.#schedule(FIRST_TURN_DELAY_MS);
  }

  /** Count every message `source` delivers as activity. */
  noteMessagesFrom(source: MessageSource): void {
    if (this.#needed) source.addEventListener("message", () => this.noteActivity());
  }

  #schedule(delayMs: number): void {
    this.#delayMs = delayMs;
    this.#timer = this.#scope.setTimeout(() => {
      this.#delayMs = 0;
      if (delayMs < LAST_TURN_DELAY_MS) this.#schedule(delayMs * 2);
    }, delayMs);
  }
}

let turns: WorkerEventLoopTurns | undefined;

/**
 * This Worker's turns. The first call, which each Worker entry makes as it
 * loads, counts the load as activity, and from then on every message to the
 * Worker's global scope. A Worker that reads a MessagePort passes it to
 * `noteMessagesFrom`.
 */
export function workerEventLoopTurns(): WorkerEventLoopTurns {
  if (turns === undefined) {
    const scope = globalThis as unknown as EventLoopTurnScope & MessageSource;
    turns = new WorkerEventLoopTurns(scope);
    turns.noteMessagesFrom(scope);
    turns.noteActivity();
  }
  return turns;
}
