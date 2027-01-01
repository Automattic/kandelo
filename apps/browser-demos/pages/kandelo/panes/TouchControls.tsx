// Touch control overlay for keyboard-driven framebuffer demos: arrow cluster
// bottom-left, fire (LeftCtrl) bottom-right, Esc top-left. Each button is a key
// of the computer's keyboard, named by its position (`KeyboardEvent.code`).

import * as React from "react";
import { countUsageOnce } from "../app/usage-events";

// Hold a press at least ~2 fbDOOM tics before its release; clients that latch
// key state once per tic would otherwise drain the press and release together
// and never see the key.
const KEY_HOLD_MS = 50;

export const TOUCH_TAP_SLOP_PX = 10;

export interface TouchKeySink {
  sendKey(code: string, down: boolean): void;
}

export interface TouchKeySender {
  press(code: string): void;
  release(code: string): void;
  tap(code: string): void;
  releaseAll(): void;
}

export function createTouchKeySender(sink: TouchKeySink): TouchKeySender {
  const pressedAt = new Map<string, number>();
  const releaseTimers = new Map<string, ReturnType<typeof globalThis.setTimeout>>();

  const press = (code: string) => {
    const timer = releaseTimers.get(code);
    if (timer !== undefined) {
      globalThis.clearTimeout(timer);
      releaseTimers.delete(code);
      sink.sendKey(code, false);
    }
    if (pressedAt.has(code)) return;
    pressedAt.set(code, performance.now());
    sink.sendKey(code, true);
  };

  const release = (code: string) => {
    const at = pressedAt.get(code);
    if (at === undefined) return;
    pressedAt.delete(code);
    const heldMs = performance.now() - at;
    if (heldMs >= KEY_HOLD_MS) {
      sink.sendKey(code, false);
      return;
    }
    const timer = globalThis.setTimeout(() => {
      releaseTimers.delete(code);
      sink.sendKey(code, false);
    }, KEY_HOLD_MS - heldMs);
    releaseTimers.set(code, timer);
  };

  const tap = (code: string) => {
    press(code);
    release(code);
  };

  const releaseAll = () => {
    for (const timer of releaseTimers.values()) globalThis.clearTimeout(timer);
    for (const code of releaseTimers.keys()) sink.sendKey(code, false);
    releaseTimers.clear();
    for (const code of pressedAt.keys()) sink.sendKey(code, false);
    pressedAt.clear();
  };

  return { press, release, tap, releaseAll };
}

export function useCoarsePointer(): boolean {
  const [coarse, setCoarse] = React.useState(
    () => window.matchMedia("(pointer: coarse)").matches,
  );
  React.useEffect(() => {
    const query = window.matchMedia("(pointer: coarse)");
    const onChange = () => setCoarse(query.matches);
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, []);
  return coarse;
}

export interface TouchControlsProps {
  sender: TouchKeySender;
}

export const TouchControls: React.FC<TouchControlsProps> = ({ sender }) => {
  React.useEffect(() => () => sender.releaseAll(), [sender]);

  const button = (code: string, label: string, className: string) => (
    <div
      className={`ktouch-btn ${className}`}
      onPointerDown={(e) => {
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        countUsageOnce("touch_controls.used", "touch_controls.used");
        sender.press(code);
      }}
      onPointerUp={() => sender.release(code)}
      onPointerCancel={() => sender.release(code)}
      onContextMenu={(e) => e.preventDefault()}
    >
      {label}
    </div>
  );

  return (
    <div className="ktouch-controls">
      {button("Escape", "MENU", "ktouch-menu")}
      <div className="ktouch-dpad">
        {button("ArrowUp", "▲", "ktouch-up")}
        {button("ArrowLeft", "◀", "ktouch-left")}
        {button("ArrowDown", "▼", "ktouch-down")}
        {button("ArrowRight", "▶", "ktouch-right")}
      </div>
      {button("ControlLeft", "FIRE", "ktouch-fire")}
    </div>
  );
};
