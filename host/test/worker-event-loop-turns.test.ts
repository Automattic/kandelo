/*
 * The turns a WebKit worker's event loop takes after each activity
 * (WEBKIT-WORKER-OVERDUE-TIMER-STALL). The defect has a standalone
 * reproduction under tests/runtime-workarounds, and
 * apps/browser-demos/test/launch-after-idle.spec.ts shows its effect on
 * launches. These cover which engines take turns, when, and that they end.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FIRST_TURN_DELAY_MS, LAST_TURN_DELAY_MS, WorkerEventLoopTurns } from "../src/program/worker-event-loop-turns";

const WEBKIT = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 "
  + "(KHTML, like Gecko) Version/27.0.1 Safari/605.1.15";

function turnsOn(userAgent: string | undefined) {
  const delays: number[] = [];
  const turns = new WorkerEventLoopTurns({
    navigator: userAgent === undefined ? undefined : { userAgent },
    setTimeout: (callback, delayMs) => { delays.push(delayMs); return setTimeout(callback, delayMs); },
    clearTimeout: (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
  });
  return { turns, delays };
}

describe("worker event-loop turns", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("takes turns at doubling delays after an activity, then keeps no timer", () => {
    const { turns, delays } = turnsOn(WEBKIT);
    turns.noteActivity();
    // Battery life: an idle computer must stop waking for this.
    vi.advanceTimersByTime(24 * 3600 * 1000);
    expect(delays).toEqual(Array.from({ length: 11 }, (_, turn) => FIRST_TURN_DELAY_MS * 2 ** turn));
    expect(delays.at(-1)).toBe(LAST_TURN_DELAY_MS);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("starts again at the shortest delay on activity, whether waiting or finished", () => {
    const { turns, delays } = turnsOn(WEBKIT);
    turns.noteActivity();
    vi.advanceTimersByTime(FIRST_TURN_DELAY_MS * 3);
    expect(delays).toEqual([1, 2, 4].map(n => n * FIRST_TURN_DELAY_MS));
    turns.noteActivity();
    expect(delays.at(-1)).toBe(FIRST_TURN_DELAY_MS);
    expect(vi.getTimerCount()).toBe(1);
    vi.runAllTimers();
    expect(vi.getTimerCount()).toBe(0);
    turns.noteActivity();
    expect(delays.at(-1)).toBe(FIRST_TURN_DELAY_MS);
    expect(vi.getTimerCount()).toBe(1);
  });

  it("schedules one turn for many messages in a row", () => {
    const { turns, delays } = turnsOn(WEBKIT);
    const source = new EventTarget();
    turns.noteMessagesFrom(source as never);
    expect(delays).toEqual([]);
    for (let i = 0; i < 100; i++) source.dispatchEvent(new Event("message"));
    expect(delays).toEqual([FIRST_TURN_DELAY_MS]);
  });

  it("leaves WebKit room before its one-second stall", () => {
    // A turn may run late on a busy host system and must still beat a second.
    // The third turn, too: it would start the stall itself.
    expect(4 * FIRST_TURN_DELAY_MS).toBeLessThanOrEqual(800);
  });

  it.each([
    ["Chromium", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 "
      + "(KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36"],
    ["Firefox", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:144.0) Gecko/20100101 Firefox/144.0"],
    ["Node.js", "Node.js/24"],
    ["Bun", "Bun/1.3.3"],
    ["a host without navigator", undefined],
  ])("does nothing on %s", (_engine, userAgent) => {
    const { turns, delays } = turnsOn(userAgent);
    const addEventListener = vi.fn();
    turns.noteMessagesFrom({ addEventListener });
    turns.noteActivity();
    expect(addEventListener).not.toHaveBeenCalled();
    expect(delays).toEqual([]);
  });
});
