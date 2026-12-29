import type { TimeProvider } from "./types";

/**
 * Enough information to read this machine's realtime clock in any Worker.
 *
 * `offset` holds one signed 64-bit count of nanoseconds, shared by every
 * Worker: what to add to the high-resolution timer to get the time of day.
 * Readers keep it right as the system clock is corrected, so all of them
 * agree on the time.
 */
export interface RealtimeClockBinding {
  readonly kind: "node" | "browser";
  readonly offset: ArrayBufferLike;
}

const NS_PER_MS = 1_000_000n;

function splitNanoseconds(ns: bigint): { sec: number; nsec: number } {
  return { sec: Number(ns / 1_000_000_000n), nsec: Number(ns % 1_000_000_000n) };
}

/** The host's high-resolution timer, on a base every Worker shares. */
function timerNs(kind: RealtimeClockBinding["kind"]): bigint {
  if (kind === "node") return process.hrtime.bigint();
  // Convert the two parts separately: their sum in nanoseconds needs more
  // bits than a double has.
  return BigInt(Math.round(performance.timeOrigin * 1000)) * 1000n
    + BigInt(Math.floor(performance.now() * 1_000_000));
}

function createRealtimeClock(kind: RealtimeClockBinding["kind"]): RealtimeClockBinding {
  const offset = typeof SharedArrayBuffer === "undefined" ? new ArrayBuffer(8) : new SharedArrayBuffer(8);
  new BigInt64Array(offset)[0] = BigInt(Date.now()) * NS_PER_MS - timerNs(kind);
  return { kind, offset };
}

/**
 * Make a function that reads the realtime clock, in nanoseconds since 1970.
 *
 * The system clock, `Date.now()`, counts whole milliseconds, so two readings
 * a few microseconds apart would be equal. The high-resolution timer has the
 * resolution but never sees the system clock being corrected, by time
 * synchronization, by hand or after sleep. So each reading is the timer plus
 * the shared offset, and the offset moves only when that reading is outside
 * the millisecond the system clock says it is. Readings therefore go
 * backwards only when the system clock does.
 */
export function realtimeClockReader(binding: RealtimeClockBinding): () => bigint {
  const { kind } = binding;
  const cell = new BigInt64Array(binding.offset);
  return () => {
    const timer = timerNs(kind);
    const msStart = BigInt(Date.now()) * NS_PER_MS;
    const offset = Atomics.load(cell, 0);
    const now = timer + offset;
    // The timer was read first, so a reading past this millisecond is ahead
    // of the system clock.
    if (now >= msStart + NS_PER_MS) {
      const corrected = msStart + NS_PER_MS - 1n;
      Atomics.compareExchange(cell, 0, offset, corrected - timer);
      return corrected;
    }
    if (now >= msStart) return now;
    // This millisecond began after the first read of the timer. Its start is
    // the reading: past every earlier one, and not ahead of the system clock,
    // however long this thread was paused. The offset is only wrong if the
    // timer, read again, is still behind.
    const later = timerNs(kind);
    if (later + offset < msStart) Atomics.compareExchange(cell, 0, offset, msStart - later);
    return msStart;
  };
}

export class NodeTimeProvider implements TimeProvider {
  readonly workerRealtimeClock: RealtimeClockBinding = createRealtimeClock("node");
  private readonly _realtimeNs = realtimeClockReader(this.workerRealtimeClock);
  // hrtime at provider creation, used as process start for CPUTIME clocks.
  private readonly _startNs = process.hrtime.bigint();

  clockGettime(clockId: number): { sec: number; nsec: number } {
    if (clockId === 2 || clockId === 3) {
      // CLOCK_PROCESS_CPUTIME_ID / CLOCK_THREAD_CPUTIME_ID
      // Return time since process start (in Wasm, CPU ≈ elapsed)
      return splitNanoseconds(process.hrtime.bigint() - this._startNs);
    }
    if (clockId === 1) {
      // CLOCK_MONOTONIC
      return splitNanoseconds(process.hrtime.bigint());
    }
    return splitNanoseconds(this._realtimeNs());
  }
}

export class BrowserTimeProvider implements TimeProvider {
  readonly workerRealtimeClock: RealtimeClockBinding = createRealtimeClock("browser");
  private readonly _realtimeNs = realtimeClockReader(this.workerRealtimeClock);

  clockGettime(clockId: number): { sec: number; nsec: number } {
    if (clockId === 1 || clockId === 2 || clockId === 3) {
      // CLOCK_MONOTONIC / CPU-time clocks
      const ms = performance.now();
      return { sec: Math.floor(ms / 1000), nsec: Math.floor((ms % 1000) * 1_000_000) };
    }
    return splitNanoseconds(this._realtimeNs());
  }
}
