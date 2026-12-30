/**
 * Where a host's display frames come from. The executor decides which of them is a
 * vblank (crates/gpu-executor/src/clock.rs).
 */

import { isJavaScriptCoreUserAgent } from "../shared/user-agent.ts";

/** The global scope whose display frames a vblank clock can follow. */
export interface VblankFrameScope {
  requestAnimationFrame?: (callback: FrameRequestCallback) => number;
  cancelAnimationFrame?: (handle: number) => void;
  navigator?: { userAgent?: string };
}

/**
 * The display-frame functions of `scope`, or
 * undefined where vblanks must come from the timer: a scope without
 * `requestAnimationFrame` (Node, a worker without a display), and WebKit.
 * The functions are returned unbound; callers
 * invoke them with `scope` as the receiver.
 *
 * WHY not on WebKit: its worker animation frames come from a 15 ms timer
 * (WebCore's WorkerAnimationController) stamped with the callback time,
 * not from the display, as the HTML standard leaves the cadence to the
 * browser. Decimated to 60 Hz they still landed at random display phases
 * and gave more doubled display frames than the timer (measured on the
 * labwc desktop in Playwright WebKit), so WebKit keeps the timer.
 */
export function vblankFrameScheduler(scope: VblankFrameScope): {
  requestFrame: (callback: FrameRequestCallback) => number;
  cancelFrame: (handle: number) => void;
} | undefined {
  const { requestAnimationFrame, cancelAnimationFrame } = scope;
  if (typeof requestAnimationFrame !== "function" || typeof cancelAnimationFrame !== "function") return undefined;
  if (isJavaScriptCoreUserAgent(scope.navigator?.userAgent)) return undefined;
  return { requestFrame: requestAnimationFrame, cancelFrame: cancelAnimationFrame };
}
