/*
 * Bounded delivery of Atomics.waitAsync results on WebKit.
 *
 * A WebKit worker can leave a settled waitAsync undelivered until an
 * unrelated event runs in it; a no-op timer is that event. The defect itself is reproduced by the standalone page under
 * tests/runtime-workarounds/WEBKIT-WORKER-WAITASYNC-LOST-WAKE. These tests
 * cover which engines get the timer and that its owner holds exactly one.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  WAIT_ASYNC_DELIVERY_BOUND_MS,
  WAIT_ASYNC_DELIVERY_MAX_MS,
  WaitAsyncDeliveryBound,
  engineStrandsWaitAsyncDelivery,
} from "../src/program/wait-async-delivery-bound";

const USER_AGENTS = {
  safariMac:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 "
    + "(KHTML, like Gecko) Version/27.0.1 Safari/605.1.15",
  safariIos:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 27_0 like Mac OS X) AppleWebKit/605.1.15 "
    + "(KHTML, like Gecko) Version/27.0 Mobile/15E148 Safari/604.1",
  chromeIos:
    "Mozilla/5.0 (iPhone; CPU iPhone OS 27_0 like Mac OS X) AppleWebKit/605.1.15 "
    + "(KHTML, like Gecko) CriOS/141.0.0.0 Mobile/15E148 Safari/604.1",
  bun: "Bun/1.3.3",
  chrome:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 "
    + "(KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36",
  firefox:
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:144.0) Gecko/20100101 Firefox/144.0",
  node: "Node.js/24",
} as const;

/** A bound on fake time whose owner has `state.waiters` armed waiters. */
function boundOn(needed?: boolean) {
  const delays: number[] = [];
  const state = { waiters: 0, quiet: 0 };
  const bound = new WaitAsyncDeliveryBound({
    setTimeout: (callback, delayMs) => { delays.push(delayMs); return setTimeout(callback, delayMs); },
    clearTimeout: (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
  }, { hasWaiters: () => state.waiters > 0, onQuiet: () => { state.quiet++; } }, needed);
  return { bound, delays, state };
}

describe("waitAsync delivery bound", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("applies to WebKit browsers only", () => {
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.safariMac)).toBe(true);
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.safariIos)).toBe(true);
    // Every iOS browser runs on WebKit, whatever its name.
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.chromeIos)).toBe(true);
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.bun)).toBe(false);
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.chrome)).toBe(false);
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.firefox)).toBe(false);
    expect(engineStrandsWaitAsyncDelivery(USER_AGENTS.node)).toBe(false);
    expect(engineStrandsWaitAsyncDelivery(undefined)).toBe(false);
  });

  it("keeps the shortest delay while waiters keep being armed", () => {
    const { bound, delays, state } = boundOn(true);
    state.waiters = 1;
    for (let ms = 0; ms < 1000; ms++) {
      bound.waiterArmed();
      expect(vi.getTimerCount()).toBe(1);
      vi.advanceTimersByTime(1);
    }
    expect(new Set(delays)).toEqual(new Set([WAIT_ASYNC_DELIVERY_BOUND_MS]));
    // One timer for each ten requests, not one for each.
    expect(delays).toHaveLength(1000 / WAIT_ASYNC_DELIVERY_BOUND_MS + 1);
  });

  it("backs off while a waiter stays armed, and never stops", () => {
    // A stranded wake hangs a guest syscall until the next turn, so there
    // must always be a next one.
    const { bound, delays, state } = boundOn(true);
    state.waiters = 1;
    bound.waiterArmed();
    vi.advanceTimersByTime(3600 * 1000);
    expect(delays.slice(0, 9)).toEqual([10, 10, 20, 40, 80, 160, 320, 500, 500]);
    expect(Math.max(...delays)).toBe(WAIT_ASYNC_DELIVERY_MAX_MS);
    expect(bound.running).toBe(true);
    expect(vi.getTimerCount()).toBe(1);
    expect(state.quiet).toBe(0);

    // Activity brings back the short delay at once.
    bound.waiterArmed();
    expect(delays.at(-1)).toBe(WAIT_ASYNC_DELIVERY_BOUND_MS);
    expect(vi.getTimerCount()).toBe(1);
  });

  it("stops once no waiter is left, and starts again with the next one", () => {
    // Battery life: a shell at its prompt must not keep the worker awake.
    const { bound, delays, state } = boundOn(true);
    state.waiters = 1;
    bound.waiterArmed();
    state.waiters = 0;
    vi.advanceTimersByTime(3600 * 1000);
    expect(delays).toEqual([10, 10]);
    expect(bound.running).toBe(false);
    expect(vi.getTimerCount()).toBe(0);
    expect(state.quiet).toBe(1);

    state.waiters = 1;
    bound.waiterArmed();
    expect(bound.running).toBe(true);
    expect(vi.getTimerCount()).toBe(1);
    bound.stop();
    bound.stop();
    expect(bound.running).toBe(false);
    expect(vi.getTimerCount()).toBe(0);
    expect(state.quiet).toBe(1);
  });

  it("stays under the second after which an overdue engine timer stalls WebKit", () => {
    // WEBKIT-WORKER-OVERDUE-TIMER-STALL, with room for a turn that runs late.
    expect(WAIT_ASYNC_DELIVERY_MAX_MS).toBeLessThanOrEqual(500);
  });

  it("schedules nothing on an engine without the defect", () => {
    const { bound, delays, state } = boundOn(false);
    state.waiters = 1;
    bound.waiterArmed();
    bound.stop();
    expect(bound.running).toBe(false);
    expect(delays).toEqual([]);
  });

  it("reads the engine from the worker's user agent by default", () => {
    vi.stubGlobal("navigator", { userAgent: USER_AGENTS.safariMac });
    try {
      const { bound, delays } = boundOn();
      bound.waiterArmed();
      expect(delays).toEqual([WAIT_ASYNC_DELIVERY_BOUND_MS]);
    } finally {
      vi.unstubAllGlobals();
    }
    const { bound, delays } = boundOn();
    bound.waiterArmed();
    expect(delays).toEqual([]);
  });
});
