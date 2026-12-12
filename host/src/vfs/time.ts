import type { TimeProvider } from "./types";

/** Enough information to read the same realtime clock in a process worker. */
export type RealtimeClockBinding =
  | { readonly kind: "node"; readonly epochOffsetNs: bigint }
  | { readonly kind: "browser" };

function splitNanoseconds(ns: bigint): { sec: number; nsec: number } {
  return { sec: Number(ns / 1_000_000_000n), nsec: Number(ns % 1_000_000_000n) };
}

function browserRealtime(elapsedMs: number): { sec: number; nsec: number } {
  const wallMs = performance.timeOrigin + elapsedMs;
  const sec = Math.floor(wallMs / 1000);
  return { sec, nsec: Math.min(999_999_999, Math.floor((wallMs - sec * 1000) * 1_000_000)) };
}

export function readRealtimeClock(binding: RealtimeClockBinding): { sec: number; nsec: number } {
  if (binding.kind === "node") {
    return splitNanoseconds(binding.epochOffsetNs + process.hrtime.bigint());
  }
  return browserRealtime(performance.now());
}

export class NodeTimeProvider implements TimeProvider {
  // Offset from hrtime (monotonic) to epoch, computed once at startup.
  readonly workerRealtimeClock: Extract<RealtimeClockBinding, { kind: "node" }>;
  // hrtime at provider creation, used as process start for CPUTIME clocks.
  private readonly _startNs: bigint;

  constructor() {
    // hrtime.bigint() is monotonic from process start.
    // Compute the offset to convert it to wall-clock (epoch) time.
    const hrt = process.hrtime.bigint();
    const wallNs = BigInt(Date.now()) * 1_000_000n;
    this.workerRealtimeClock = { kind: "node", epochOffsetNs: wallNs - hrt };
    this._startNs = hrt;
  }

  clockGettime(clockId: number): { sec: number; nsec: number } {
    const ns = process.hrtime.bigint();
    if (clockId === 2 || clockId === 3) {
      // CLOCK_PROCESS_CPUTIME_ID / CLOCK_THREAD_CPUTIME_ID
      // Return time since process start (in Wasm, CPU ≈ elapsed)
      const elapsed = ns - this._startNs;
      return { sec: Number(elapsed / 1000000000n), nsec: Number(elapsed % 1000000000n) };
    }
    if (clockId === 1 || clockId === 7) {
      // CLOCK_MONOTONIC / CLOCK_BOOTTIME
      return { sec: Number(ns / 1000000000n), nsec: Number(ns % 1000000000n) };
    }
    // CLOCK_REALTIME — use hrtime + epoch offset for nanosecond resolution
    return splitNanoseconds(ns + this.workerRealtimeClock.epochOffsetNs);
  }
}

export class BrowserTimeProvider implements TimeProvider {
  readonly workerRealtimeClock = { kind: "browser" } as const;

  clockGettime(clockId: number): { sec: number; nsec: number } {
    const ms = performance.now();
    if (clockId === 1 || clockId === 2 || clockId === 3 || clockId === 7) {
      // CLOCK_MONOTONIC / CPU-time clocks / CLOCK_BOOTTIME
      return { sec: Math.floor(ms / 1000), nsec: Math.floor((ms % 1000) * 1_000_000) };
    }
    // CLOCK_REALTIME: the same high-resolution timer plus the wall-clock
    // time it started at, as NodeTimeProvider does with hrtime. Date.now()
    // counts whole milliseconds, so two readings a few microseconds apart
    // were equal while CLOCK_MONOTONIC had already moved.
    return browserRealtime(ms);
  }
}
