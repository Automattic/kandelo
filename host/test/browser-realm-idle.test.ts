import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { trackRealmIdle, type TimerScope } from "../src/browser-realm-idle";

describe("trackRealmIdle", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  function realm(): { scope: TimerScope; idle: () => boolean } {
    const scope = {
      onmessage: null,
      setTimeout: (...args: unknown[]) => (globalThis.setTimeout as any)(...args),
      clearTimeout: (timer: unknown) => globalThis.clearTimeout(timer as any),
      setInterval: (...args: unknown[]) => (globalThis.setInterval as any)(...args),
      clearInterval: (timer: unknown) => globalThis.clearInterval(timer as any),
    } as unknown as TimerScope;
    return { scope, idle: trackRealmIdle(scope) };
  }

  it("is idle with no message handler and no timer", () => {
    const { scope, idle } = realm();
    expect(idle()).toBe(true);
    scope.onmessage = () => {};
    expect(idle()).toBe(false);
    scope.onmessage = null;
    expect(idle()).toBe(true);
  });

  it("is busy until a timeout has run or is cleared, by either call", () => {
    const { scope, idle } = realm();
    const seen: unknown[] = [];
    scope.setTimeout((...args) => { seen.push(args, idle()); }, 10, "a", 1);
    expect(idle()).toBe(false);
    vi.advanceTimersByTime(10);
    expect(seen).toEqual([["a", 1], true]);
    for (const clear of ["clearTimeout", "clearInterval"] as const) {
      const timer = scope.setTimeout(() => { seen.push("cleared"); }, 10);
      expect(idle()).toBe(false);
      scope[clear](timer);
      expect(idle()).toBe(true);
    }
    vi.advanceTimersByTime(100);
    expect(seen).toHaveLength(2);
  });

  it("is busy while an interval repeats", () => {
    const { scope, idle } = realm();
    let ticks = 0;
    const timer = scope.setInterval(() => { ticks++; }, 5);
    vi.advanceTimersByTime(20);
    expect(ticks).toBe(4);
    expect(idle()).toBe(false);
    scope.clearInterval(timer);
    expect(idle()).toBe(true);
  });
});
