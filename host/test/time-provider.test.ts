import { afterEach, describe, expect, it, vi } from "vitest";
import { BrowserTimeProvider, NodeTimeProvider, realtimeClockReader } from "../src/vfs/time";

afterEach(() => {
  vi.restoreAllMocks();
});

function asNanoseconds(value: { sec: number; nsec: number }): bigint {
  return BigInt(value.sec) * 1_000_000_000n + BigInt(value.nsec);
}

describe.each([
  ["NodeTimeProvider", () => new NodeTimeProvider()],
  ["BrowserTimeProvider", () => new BrowserTimeProvider()],
] as const)("%s CLOCK_REALTIME", (_name, createProvider) => {
  it("tracks the wall clock at the monotonic clock's resolution", () => {
    const provider = createProvider();
    const before = BigInt(Date.now()) * 1_000_000n;
    const first = asNanoseconds(provider.clockGettime(0));
    // Wait until the monotonic clock has moved by well under a millisecond.
    const start = asNanoseconds(provider.clockGettime(1));
    while (asNanoseconds(provider.clockGettime(1)) - start < 200_000n) { /* spin */ }
    const second = asNanoseconds(provider.clockGettime(0));
    const after = BigInt(Date.now()) * 1_000_000n;

    // A millisecond clock (Date.now()) would return the same reading here.
    expect(second).toBeGreaterThan(first);
    expect(first).toBeGreaterThanOrEqual(before - 1_000_000n);
    expect(second).toBeLessThanOrEqual(after + 1_000_000n);
  });

  it.each([
    ["forward", 40],
    ["back", -40],
  ])("follows the system clock when it is set %s", (_direction, stepMs) => {
    const provider = createProvider();
    provider.clockGettime(0);
    const systemClock = Date.now.bind(Date);
    vi.spyOn(Date, "now").mockImplementation(() => systemClock() + stepMs);

    const before = BigInt(Date.now()) * 1_000_000n;
    const reading = asNanoseconds(provider.clockGettime(0));
    const after = BigInt(Date.now()) * 1_000_000n;

    expect(reading).toBeGreaterThanOrEqual(before);
    expect(reading).toBeLessThan(after + 1_000_000n);
  });

  it("gives a process Worker the corrected time too", () => {
    const provider = createProvider();
    const readInWorker = realtimeClockReader(provider.workerRealtimeClock);
    const systemClock = Date.now.bind(Date);
    const step = vi.spyOn(Date, "now").mockImplementation(() => systemClock() + 40);

    // Whichever side reads first corrects the clock for both.
    const first = asNanoseconds(provider.clockGettime(0));
    const second = readInWorker();
    expect(second).toBeGreaterThanOrEqual(first);

    step.mockImplementation(() => systemClock() + 80);
    const third = readInWorker();
    const fourth = asNanoseconds(provider.clockGettime(0));
    expect(third - second).toBeGreaterThan(30_000_000n);
    expect(fourth).toBeGreaterThanOrEqual(third);
  });

  it("never goes backwards when the thread is paused between its two clocks", () => {
    const provider = createProvider();
    const start = performance.now();
    const base = Date.now() + 100;
    // A system clock that runs 10 percent slower than the timer, and is read after a pause.
    let pauseMs = 0;
    vi.spyOn(Date, "now").mockImplementation(() => {
      const until = performance.now() + pauseMs;
      while (performance.now() < until) { /* spin */ }
      return Math.floor(base + (performance.now() - start) * 0.9);
    });
    let last = asNanoseconds(provider.clockGettime(0));
    for (let round = 0; round < 40; round++) {
      pauseMs = round % 2 === 0 ? 3 : 0;
      const next = asNanoseconds(provider.clockGettime(0));
      expect(next).toBeGreaterThanOrEqual(last);
      last = next;
    }
  });

  it("never goes backwards while the system clock goes forwards", () => {
    const provider = createProvider();
    // A system clock that runs 10 percent slower, then faster, than the timer.
    for (const rate of [0.9, 1.1]) {
      const start = performance.now();
      const base = Date.now() + 100;
      const clock = vi.spyOn(Date, "now")
        .mockImplementation(() => Math.floor(base + (performance.now() - start) * rate));
      let last = asNanoseconds(provider.clockGettime(0));
      while (performance.now() - start < 20) {
        const next = asNanoseconds(provider.clockGettime(0));
        expect(next >= last).toBe(true);
        last = next;
      }
      clock.mockRestore();
    }
  });
});
