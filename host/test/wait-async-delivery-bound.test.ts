/*
 * Bounded delivery of Atomics.waitAsync results on WebKit.
 *
 * A WebKit worker can leave a settled waitAsync undelivered until an
 * unrelated event runs in it; a repeating no-op timer is that event. The
 * defect itself is reproduced by the standalone page under
 * tests/runtime-workarounds/WEBKIT-WORKER-WAITASYNC-LOST-WAKE. These tests
 * cover which engines get the timer and that its owner holds exactly one.
 */
import { describe, expect, it, vi } from "vitest";
import {
  WAIT_ASYNC_DELIVERY_BOUND_MS,
  WaitAsyncDeliveryBound,
  engineStrandsWaitAsyncDelivery,
} from "../src/wait-async-delivery-bound";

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

function fakeTimers() {
  let next = 1;
  const live = new Map<number, { callback: () => void; delayMs: number }>();
  return {
    live,
    setInterval: vi.fn((callback: () => void, delayMs: number) => {
      live.set(next, { callback, delayMs });
      return next++;
    }),
    clearInterval: vi.fn((timer: unknown) => { live.delete(timer as number); }),
  };
}

describe("waitAsync delivery bound", () => {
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

  it("holds one repeating timer between start and stop", () => {
    const timers = fakeTimers();
    const bound = new WaitAsyncDeliveryBound(timers, true);
    expect(bound.running).toBe(false);

    bound.start();
    bound.start();
    expect(bound.running).toBe(true);
    expect(timers.setInterval).toHaveBeenCalledOnce();
    expect([...timers.live.values()].map(timer => timer.delayMs))
      .toEqual([WAIT_ASYNC_DELIVERY_BOUND_MS]);
    // The turn of the event loop is the effect; the callback itself is empty.
    expect(() => [...timers.live.values()][0]!.callback()).not.toThrow();

    bound.stop();
    bound.stop();
    expect(bound.running).toBe(false);
    expect(timers.clearInterval).toHaveBeenCalledOnce();
    expect(timers.live.size).toBe(0);

    bound.start();
    expect(timers.setInterval).toHaveBeenCalledTimes(2);
    expect(timers.live.size).toBe(1);
  });

  it("schedules nothing on an engine without the defect", () => {
    const timers = fakeTimers();
    const bound = new WaitAsyncDeliveryBound(timers, false);
    bound.start();
    bound.stop();
    expect(bound.running).toBe(false);
    expect(timers.setInterval).not.toHaveBeenCalled();
    expect(timers.clearInterval).not.toHaveBeenCalled();
  });

  it("reads the engine from the worker's user agent by default", () => {
    vi.stubGlobal("navigator", { userAgent: USER_AGENTS.safariMac });
    try {
      const timers = fakeTimers();
      new WaitAsyncDeliveryBound(timers).start();
      expect(timers.setInterval).toHaveBeenCalledOnce();
    } finally {
      vi.unstubAllGlobals();
    }
    const timers = fakeTimers();
    new WaitAsyncDeliveryBound(timers).start();
    expect(timers.setInterval).not.toHaveBeenCalled();
  });
});
