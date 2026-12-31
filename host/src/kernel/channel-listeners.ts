/**
 * Waits for the requests of programs.
 *
 * Each thread of a program has a channel in the program's memory. Its status
 * word says when there is a request, and this waits for that with
 * `Atomics.waitAsync`. There is at most one wait for each channel: a second one
 * could take the wake that is meant for the program.
 *
 * WHY this is not in the kernel: only the engine can wait on a word of a
 * program's memory without blocking the Worker.
 */
import { CH_STATUS, CHANNEL_STATUS_PENDING } from "../generated/abi";
import { MemoryGroupProtocolFault } from "../shared/memory-group-protocol";
import { GroupProcessAddressSpace, type NativeI32Observation } from "../program/process-address-space";
import { prepareProcessNativeObservationI32, type ProcessMemorySource } from "../program/process-memory-views";
import { WaitAsyncDeliveryBound } from "../program/wait-async-delivery-bound";
import { workerEventLoopTurns } from "../program/worker-event-loop-turns";

export interface ListenedChannel {
  readonly pid: number;
  readonly source: ProcessMemorySource;
  readonly channelOffset: number;
}

/** What this needs of the kernel worker. */
export interface ChannelListenersHost<Channel extends ListenedChannel> {
  /** The kernel failed, and serves nothing any more. */
  failed(): boolean;
  fail(error: Error): void;
  /** Whether `channel` is not retired and belongs to the program that its process
   * runs now. One that `exec` started often has its channel at the same place. */
  isOpen(channel: Channel): boolean;
  serve(channel: Channel): void;
  /** Have the kernel keep the page of a channel in a memory group for as long as
   * something waits on it. Gives `then` what to wait on, or nothing if the
   * program has no such page any more. */
  observe(channel: Channel, then: (observation?: NativeI32Observation) => void): void;
}

interface Listener {
  /** Set while there is a wait, and until the engine has let go of it. */
  waits: boolean;
  observation?: NativeI32Observation;
  /** The channel is closed. Its wait may still be there. */
  retired: boolean;
  /** Whoever waits for the end of a retired one. */
  end?: { readonly promise: Promise<void>; readonly resolve: () => void };
  woken: boolean;
}

export function channelStatus({ source, channelOffset }: ListenedChannel): number {
  return source instanceof GroupProcessAddressSpace
    ? source.atomicLoadI32(channelOffset + CH_STATUS)
    : Atomics.load(new Int32Array(source.buffer, channelOffset + CH_STATUS, 1), 0);
}

export class ChannelListeners<Channel extends ListenedChannel> {
  readonly #host: ChannelListenersHost<Channel>;
  readonly #listeners = new Map<Channel, Listener>();
  /**
   * How many channels are looked at again in microtasks before one waits for
   * its turn in the event loop, so that messages and timers get theirs. 64 is
   * tuned for Node.js. A browser's Worker sets 1: there, the results of
   * `Atomics.waitAsync` can follow each other as microtasks without end.
   */
  batch = 64;
  #inBatch = 0;
  /**
   * [RUNTIME-WORKAROUND: WEBKIT-WORKER-WAITASYNC-LOST-WAKE] Every wait here has
   * no time limit, and WebKit can strand its result in an idle worker until an
   * unrelated event runs there; this timer is that event.
   *
   * It runs while a channel is waited for. That also covers the direct syscall
   * doorbell: only a thread that runs guest or kernel code rings it, and such a
   * thread's channel is idle, so it is waited for. The PCM wake observer needs
   * no bound: in a browser its notify comes from this same Worker
   * (`BrowserPcmMirror`).
   */
  readonly #deliveryBound = new WaitAsyncDeliveryBound({
    setTimeout: (callback, delayMs) => setTimeout(callback, delayMs),
    clearTimeout: (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
  }, {
    hasWaiters: () => [...this.#listeners.values()].some(({ waits }) => waits),
    // [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] The timer kept
    // this Worker's event loop turning; syscalls are no messages, so nothing
    // else has counted them as activity.
    onQuiet: () => { workerEventLoopTurns().noteActivity(); },
  });

  constructor(host: ChannelListenersHost<Channel>) {
    this.#host = host;
  }

  isWaiting(channel: Channel): boolean {
    return this.#listeners.get(channel)?.waits ?? false;
  }

  isRetired(channel: Channel): boolean {
    return this.#listeners.get(channel)?.retired ?? false;
  }

  /** Serve the request in `channel`, or wait for one. `inTurn` says that this
   * already runs in a turn of the event loop of its own. */
  listen(channel: Channel, inTurn = false): void {
    if (this.#host.failed() || !this.#host.isOpen(channel)) return;
    // Its wait may be over without anybody having been told yet. It looks again
    // then.
    if (this.#listeners.has(channel)) return;
    const status = channelStatus(channel);
    if (status === CHANNEL_STATUS_PENDING) {
      if (this.batch > 1 || inTurn) this.#host.serve(channel);
      else this.#inTurn(channel, "serve", () => { if (this.#host.isOpen(channel)) this.#host.serve(channel); });
      return;
    }
    const listener: Listener = { waits: true, retired: false, woken: false };
    this.#listeners.set(channel, listener);
    this.#deliveryBound.waiterArmed();
    if (channel.source instanceof GroupProcessAddressSpace) {
      this.#host.observe(channel, (observation) => {
        if (observation) this.#wait(channel, listener, observation, status);
        else this.#over(channel, listener);
      });
    } else {
      this.#wait(channel, listener, prepareProcessNativeObservationI32(channel.source, channel.channelOffset + CH_STATUS), status);
    }
  }

  /** Look at `channel` again soon. */
  relisten(channel: Channel): void {
    if (this.#host.failed() || !this.#host.isOpen(channel)) return;
    if (++this.#inBatch >= this.batch) {
      this.#inBatch = 0;
      this.#inTurn(channel, "listen", () => this.listen(channel, true));
    } else {
      queueMicrotask(() => this.#run(channel, "listen", () => this.listen(channel)));
    }
  }

  /** `channel` is closed. This wakes nobody: its program may still run, and may
   * wait on the same word. */
  retire(channel: Channel): void {
    const listener = this.#listeners.get(channel);
    if (listener) listener.retired = true;
    else this.#listeners.set(channel, { waits: false, retired: true, woken: false });
  }

  /**
   * End the waits for the closed channels of `pid`, or of its program in
   * `space`, or for the one at `offset`. Comes after the Workers that used them
   * have stopped. Once it resolves, the memory can be used for something else.
   *
   * `Atomics.waitAsync` cannot be canceled, and the engine keeps the whole
   * memory for as long as something waits on it.
   */
  async settle(pid: number, space?: ProcessMemorySource, offset?: number): Promise<void> {
    const ends: Promise<void>[] = [];
    for (const [channel, listener] of [...this.#listeners]) {
      if (!listener.retired || channel.pid !== pid || (space && channel.source !== space)
        || (offset !== undefined && channel.channelOffset !== offset)) continue;
      if (!listener.waits) {
        this.#listeners.delete(channel);
        continue;
      }
      if (!listener.end) {
        let resolve!: () => void;
        const promise = new Promise<void>((done) => { resolve = done; });
        listener.end = { promise, resolve };
      }
      ends.push(listener.end.promise);
      if (listener.woken) continue;
      if (!listener.observation) throw new MemoryGroupProtocolFault("Pending channel listener lost its native observation");
      // If this throws, the wait is still there, and so is its memory.
      listener.observation.wake();
      listener.woken = true;
    }
    await Promise.all(ends);
  }

  /** The kernel failed: nothing is served any more. */
  stop(): void {
    this.#deliveryBound.stop();
  }

  /** Wait until the status is not `status` any more, whatever it is then: a
   * thread goes from an answer to idle, and only then to its next request. */
  #wait(channel: Channel, listener: Listener, observation: NativeI32Observation, status: number): void {
    listener.observation = observation;
    let result;
    try {
      result = observation.arm(status);
    } catch (cause) {
      this.#fail(channel, "wait", cause);
      return;
    }
    if (!result.async) {
      this.#over(channel, listener);
      this.relisten(channel);
      return;
    }
    result.value.then(() => {
      if (!observation.settled) {
        // Something may still wait on the memory, so nobody gets it.
        this.#fail(channel, "wait", new MemoryGroupProtocolFault("Native channel wait has not actually settled"));
        return;
      }
      this.#over(channel, listener);
      if (!listener.retired) this.#run(channel, "listen", () => this.listen(channel));
    }, (cause: unknown) => {
      this.#over(channel, listener);
      this.#fail(channel, "wait", cause);
    });
  }

  /** The engine has let go of the wait. */
  #over(channel: Channel, listener: Listener): void {
    listener.waits = false;
    this.#listeners.delete(channel);
    listener.end?.resolve();
  }

  #inTurn(channel: Channel, what: string, operation: () => void): void {
    setImmediate(() => this.#run(channel, what, operation));
  }

  #run(channel: Channel, what: string, operation: () => void): void {
    if (this.#host.failed()) return;
    try {
      operation();
    } catch (cause) {
      this.#fail(channel, what, cause);
    }
  }

  #fail({ pid }: Channel, what: string, cause: unknown): void {
    this.#host.fail(new Error(`channel ${what} failed for pid=${pid}`, { cause }));
  }
}
