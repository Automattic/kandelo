/**
 * `BrowserInputSource` listens to a page's keyboard, pointer and wheel.
 *
 * Keyboard events go to the kernel as they happened (`host-input.ts`), and
 * Rust decides what they mean. This class keeps what the browser wants
 * answered inside the event: whether the machine's screen owns it, and whether
 * it may be the browser's paste or copy chord.
 *
 * Pointer events become Linux evdev records here:
 *   - Pointer-lock active   → REL_X / REL_Y deltas (from movementX/Y).
 *   - Pointer-lock inactive → REL_X / REL_Y deltas derived from the
 *     change in absolute viewport position (clientX/Y minus the previous
 *     clientX/Y).
 *   The absolute→delta baseline is cleared on a pointer-lock transition
 *   and when the pointer leaves the target, so re-entry never reports a
 *   phantom jump. On a lock transition we also emit a bare SYN_REPORT so
 *   SDL2 sees a re-sync point and doesn't carry a stale axis value.
 */
import type { InputSource, InputEvent } from "./input-source.js";
import { HOST_INPUT_WIRE, INPUT_CODES } from "../generated/abi.js";
import { hostInputRecord } from "./host-input.js";
import { pointerButtons } from "./pointer-buttons.js";
import type { ClipboardOfferFailure, ClipboardOfferResult } from "../clipboard.js";

const {
  EV_SYN,
  EV_KEY,
  EV_REL,
  SYN_REPORT,
  REL_X,
  REL_Y,
  REL_WHEEL,
  REL_HWHEEL,
  BTN_LEFT,
  BTN_RIGHT,
  BTN_MIDDLE,
} = INPUT_CODES;

const { kinds: KIND, keyFlags: KEY } = HOST_INPUT_WIRE;

const MODIFIER_VALUES: readonly string[] = ["Control", "Shift", "Alt", "Meta"];

/** The modifier flags of an event. A synthetic event may have none. */
function modifierFlags(e: Pick<KeyboardEvent, "ctrlKey" | "shiftKey" | "altKey" | "metaKey">): number {
  if (typeof e.ctrlKey !== "boolean") return 0;
  return KEY.modifiersKnown
    | (e.ctrlKey ? KEY.ctrl : 0) | (e.shiftKey ? KEY.shift : 0)
    | (e.altKey ? KEY.alt : 0) | (e.metaKey ? KEY.meta : 0);
}

function keyRecord(e: KeyboardEvent, flags: number): Uint8Array {
  const capsLockOff = e.key === "CapsLock" && typeof e.getModifierState === "function"
    && !e.getModifierState("CapsLock");
  return hostInputRecord(
    KIND.key,
    flags | modifierFlags(e) | (e.repeat ? KEY.repeat : 0) | (capsLockOff ? KEY.capsLockOff : 0),
    [e.code ?? "", e.key ?? ""],
  );
}

/**
 * The browser's own paste chord: V with exactly one of Cmd or Ctrl (Shift
 * allowed, Alt not). Whether it really is a paste is the browser's call —
 * Ctrl+V is not one on macOS — so this only makes a keydown a candidate.
 */
function isPasteChordCandidate(e: KeyboardEvent): boolean {
  if (e.repeat || e.altKey) return false;
  // Shift+Insert: the CUA paste chord on Linux and Windows.
  if (e.key === "Insert") return e.shiftKey && !e.ctrlKey && !e.metaKey;
  return (e.key === "v" || e.key === "V") && e.metaKey !== e.ctrlKey;
}

/**
 * Chords that may make the guest copy (or cut): Cmd+C/X on macOS;
 * Ctrl+C/X, Ctrl+Shift+C (the terminal convention) and Ctrl+Insert
 * elsewhere. Arming on one that copies nothing — Ctrl+C in a terminal is
 * SIGINT — is harmless: the guest reports no new selection, and the host
 * clipboard is left alone.
 */
function isCopyChordCandidate(e: KeyboardEvent): boolean {
  if (e.repeat || e.altKey || e.metaKey === e.ctrlKey) return false;
  const key = e.key.toLowerCase();
  if (key === "c" || key === "x") return true;
  return e.key === "Insert" && e.ctrlKey && !e.shiftKey;
}

/**
 * How long a paste-chord candidate waits for the browser's `paste` event.
 *
 * WHY not "until the next task": a real macOS key equivalent (Cmd+V) reaches
 * the page as a keydown first; only after the page leaves it unhandled does
 * the browser run its Edit > Paste menu command, which fires `paste` in a
 * later task (observed in Brave). Playwright's synthetic chord carries the
 * paste command inside the key event, so it fires in the same task and hid
 * this. A chord that is not a paste (Ctrl+V on macOS) is held this long
 * before it reaches the guest as plain keys. The kernel holds it.
 */
export const PASTE_DECISION_MS = 500;

/** Wires the browser paste gesture to the guest's clipboard. */
export interface BrowserPasteHandler {
  /** Offer pasted text to the guest's clipboard agent. */
  offer(text: string): Promise<ClipboardOfferResult>;
  /** A paste that could not reach the guest; the keys typed while it was
   *  pending were discarded. */
  onFailure?(failure: {
    reason: ClipboardOfferFailure;
    errno?: number;
    discardedKeystrokes: number;
  }): void;
  /** A paste chord the browser did not turn into a `paste` event in time;
   *  it went to the guest as ordinary keys. */
  onNoPaste?(): void;
}

/** Wires copy gestures over the desktop to the host clipboard. */
export interface BrowserCopyHandler {
  /**
   * Called synchronously from the copy chord's keydown, before the chord
   * reaches the guest (see `startHostClipboardCopyOut`). Resolves with the
   * text that reached the host clipboard.
   */
  onCopyGesture(): Promise<string>;
}

/** A paste chord awaiting the browser's verdict, then the guest's answer. */
interface PendingPaste {
  sawPaste: boolean;
  /** Keys pressed since the chord, which a failed paste discards. */
  keystrokes: number;
  timer: ReturnType<typeof setTimeout>;
}

export class BrowserInputSource implements InputSource {
  private dispatch: ((ev: InputEvent) => void) | null = null;
  private report: (record: Uint8Array) => void = () => {};
  private bindings: Array<
    [EventTarget, string, EventListener, AddEventListenerOptions | undefined]
  > = [];
  // Previous absolute pointer position (rounded clientX/Y), used to derive
  // REL deltas outside pointer lock. `null` means "no baseline yet" — the
  // next non-lock move only re-establishes it and emits no motion.
  private lastAbsX: number | null = null;
  private lastAbsY: number | null = null;
  // Buttons the guest has seen go down.
  private readonly buttonsDown = new Set<number>();
  private pointerActive = false;
  // The paste gesture (opts.paste). While one is pending, the kernel holds
  // the chord and every later key back.
  private pendingPaste: PendingPaste | null = null;
  // Text the guest accepted from the last paste. Re-pasting the same host
  // text is not offered again, so an in-desktop copy made since survives.
  // (Known gap until copy-out exists: copy X on the host, Y in the guest,
  // X on the host again, and the guest pastes Y.)
  private lastOfferedText: string | null = null;

  /**
   * @param target  Event source to bind to (defaults to `window`).
   * @param opts.pointer  When `false`, the pointer motion/button handlers
   *   are not bound. Used when another surface owns the pointer feed (e.g.
   *   the Modeset pane injects framebuffer-positioned pointer events into
   *   `/dev/input/event1` itself, and a second window feed would fight it).
   * @param opts.wheel  Overrides whether the wheel handler is bound;
   *   defaults to following `pointer`. Wheel events are REL_WHEEL and carry
   *   no absolute coordinates, so `{ pointer: false, wheel: true }` lets a
   *   pane keep the pointer while the wheel still scrolls.
   * @param opts.onResize  Invoked on window resize so the caller can
   *   re-publish the canvas dims to the kernel (EVIOCGABS maxima). Rides the
   *   `bindings` list, so stop() removes it — no leaked resize listener.
   * @param opts.paste  Turns the browser's paste gesture into an offer on
   *   the guest's clipboard (images declaring the `clipboard` feature). A
   *   Cmd/Ctrl+V keydown is left to the browser; if it fires `paste`, the
   *   text is offered and the chord — with every key typed meanwhile —
   *   reaches the guest only once the guest's agent has installed it. If
   *   no `paste` follows within PASTE_DECISION_MS, the chord is ordinary
   *   keys.
   * @param opts.copy  Copy-out: on a copy chord over the desktop, the
   *   guest's next selection is written to the host clipboard.
   * @param opts.shouldCapture  Consulted at the top of every handler. When
   *   it returns `false` new presses stay with the browser. Releases of
   *   guest-owned keys/buttons still reach the guest without `preventDefault`,
   *   so focus changes cannot leave them stuck. The surrounding app chrome
   *   (the "New" menu, dialogs, scrollable panels) stays usable while a
   *   demo runs. Bind to `window` for global reach, then scope capture to
   *   the demo stage here (see `demoSurfaceCaptureGate`). Defaults to
   *   always capturing, preserving the original global behavior.
   */
  constructor(
    private target: EventTarget = window,
    private opts: {
      pointer?: boolean;
      wheel?: boolean;
      onResize?: () => void;
      shouldCapture?: (e: Event) => boolean;
      paste?: BrowserPasteHandler;
      copy?: BrowserCopyHandler;
    } = {},
  ) {}

  /** Whether this event should be captured for the demo (vs. left to the
   *  browser so the app chrome keeps working). */
  private shouldCapture(e: Event): boolean {
    return this.opts.shouldCapture ? this.opts.shouldCapture(e) : true;
  }

  start(dispatch: (ev: InputEvent) => void, report: (record: Uint8Array) => void): void {
    this.dispatch = dispatch;
    this.report = report;
    // Keyboard in the CAPTURE phase. This source binds to `window` for
    // global reach and lets `shouldCapture` decide what the demo owns, but a
    // focused widget inside the demo stage gets the event first and can end
    // it: xterm.js calls `stopPropagation()` on every key it handles, so a
    // bubbling keydown never reaches window while the Shell pane holds focus
    // — and keyup, which xterm does not cancel, still does. That asymmetry
    // handed the guest a key release with no matching press, which
    // is worse for an evdev consumer than receiving neither. Capture phase
    // sees the event before any target handler can cancel it; the gate still
    // decides whether this demo wants it.
    this.bind("keydown", this.onKeyDown, { capture: true });
    this.bind("keyup", this.onKeyUp, { capture: true });
    // Window blur releases ownership; element blur does not bubble here.
    this.bind("blur", this.releaseInput);
    // Reconcile keyboard modifiers before the display's own pointer handler
    // runs, including when this source does not own pointer coordinates.
    this.bind("pointerdown", this.onPointerModifiers, { capture: true });
    if (this.opts.paste) this.bind("paste", this.onPaste, { capture: true });
    if (this.opts.pointer !== false) {
      this.bind("pointermove", this.onPointerMove);
      this.bind("pointerdown", this.onPointerDown);
      this.bind("pointerup", this.onPointerUp);
      this.bind("pointerleave", this.onPointerLeave);
      this.bind("pointercancel", this.onPointerCancel);
    }
    if (this.opts.onResize) this.bind("resize", this.onWindowResize);
    // `wheel` listeners default to passive on window/document, which makes
    // onWheel's e.preventDefault() a silent no-op (the page scrolls while we
    // also inject REL_WHEEL). Register it non-passive so preventDefault works.
    if (this.opts.wheel ?? this.opts.pointer !== false) {
      this.bind("wheel", this.onWheel, { passive: false });
    }
    // `pointerlockchange` only fires on document, never on window — so
    // it can't go through this.bind which is parametric over `target`.
    // Tracked in `bindings` for symmetric removal in stop().
    const lockHandler = this.onPointerLockChange.bind(this) as EventListener;
    this.bindings.push([document, "pointerlockchange", lockHandler, undefined]);
    document.addEventListener("pointerlockchange", lockHandler);
  }

  stop(): void {
    this.releaseInput();
    // `removeEventListener` matches on the capture flag as well as the
    // callback, so the options a binding was registered with have to come
    // back with it or a capture-phase listener outlives stop().
    for (const [t, n, l, o] of this.bindings) t.removeEventListener(n, l, o);
    this.bindings = [];
    this.dispatch = null;
    this.report = () => {};
  }

  private bind(
    name: string,
    handler: (e: any) => void,
    options?: AddEventListenerOptions,
  ) {
    const wrapped = handler.bind(this);
    this.target.addEventListener(name, wrapped as EventListener, options);
    this.bindings.push([this.target, name, wrapped as EventListener, options]);
  }

  private emit(ev_type: number, code: number, value: number): void {
    if (ev_type === EV_KEY) {
      if (value === 1) this.buttonsDown.add(code);
      else this.buttonsDown.delete(code);
    }
    // A DOM event already queued when stop() runs can still fire its
    // listener after dispatch was nulled and before removeEventListener
    // unwinds; drop it rather than call null.
    this.dispatch?.({ device: 1, ev_type, code, value });
  }

  private releaseInput(): void {
    if (this.pendingPaste) clearTimeout(this.pendingPaste.timer);
    this.pendingPaste = null;
    this.report(hostInputRecord(KIND.keyboardLost));
    this.onPointerCancel();
  }

  private onPointerCancel(): void {
    const buttons = [...this.buttonsDown];
    for (const button of buttons) this.emit(EV_KEY, button, 0);
    if (buttons.length) this.frame();
    this.pointerActive = false;
    this.lastAbsX = null;
    this.lastAbsY = null;
  }

  private onPointerModifiers(e: PointerEvent): void {
    if (this.shouldCapture(e)) this.report(hostInputRecord(KIND.modifiers, modifierFlags(e)));
  }

  private frame(): void {
    this.emit(EV_SYN, SYN_REPORT, 0);
  }

  private onPointerLockChange(): void {
    // The absolute→delta baseline is meaningless across a lock transition
    // (clientX/Y vs movementX/Y coordinate spaces differ), so drop it; the
    // next non-lock move re-establishes it.
    this.lastAbsX = null;
    this.lastAbsY = null;
    this.frame();
  }

  private onPointerLeave(): void {
    // Forget the baseline so a re-entry elsewhere in the viewport doesn't
    // report the gap as one large motion delta.
    this.lastAbsX = null;
    this.lastAbsY = null;
  }

  private onWindowResize(): void {
    this.opts.onResize?.();
  }

  private onKeyDown(e: KeyboardEvent): void {
    if (!this.shouldCapture(e)) return;
    if (this.opts.copy && !this.pendingPaste && isCopyChordCandidate(e)) {
      // Before the chord goes out, so the wait starts ahead of the copy it
      // is waiting for.
      this.opts.copy.onCopyGesture().then(
        // Host and guest now hold the same text, so a later paste of it is
        // not re-offered — and a host copy of anything else is.
        (text) => { this.lastOfferedText = text; },
        () => {},
      );
    }
    let flags: number = KEY.down;
    if (this.opts.paste && !this.pendingPaste && isPasteChordCandidate(e)) {
      // Leave the keydown to the browser so its paste binding can fire
      // `paste`; the kernel holds the chord until we know what it was.
      this.beginPaste();
      flags |= KEY.pasteChord;
    } else {
      e.preventDefault();
      if (this.pendingPaste && !e.repeat && !MODIFIER_VALUES.includes(e.key)) {
        this.pendingPaste.keystrokes++;
      }
    }
    this.report(keyRecord(e, flags));
  }

  private onKeyUp(e: KeyboardEvent): void {
    const captured = this.shouldCapture(e);
    if (captured) e.preventDefault();
    this.report(keyRecord(e, captured ? 0 : KEY.outside));
  }

  private beginPaste(): void {
    const pending: PendingPaste = {
      sawPaste: false,
      keystrokes: 0,
      timer: setTimeout(() => {
        if (this.pendingPaste === pending && !pending.sawPaste) {
          this.finishPaste();
          this.opts.paste?.onNoPaste?.();
        }
      }, PASTE_DECISION_MS),
    };
    this.pendingPaste = pending;
  }

  private onPaste(e: ClipboardEvent): void {
    const pending = this.pendingPaste;
    if (!pending || pending.sawPaste) return;
    pending.sawPaste = true;
    clearTimeout(pending.timer);
    // Nothing is pasted into the page: the text is for the guest.
    e.preventDefault();
    const text = e.clipboardData?.getData("text/plain") ?? "";
    // No text on the clipboard, or the same text the guest already has:
    // the chord pastes the guest's current selection.
    if (text === "" || text === this.lastOfferedText) {
      this.finishPaste();
      return;
    }
    this.opts.paste!.offer(text).then(
      (result) => {
        if (this.pendingPaste !== pending) return;   // stopped meanwhile
        if (result.ok) {
          this.lastOfferedText = text;
          this.finishPaste();
        } else {
          this.finishPaste({ reason: result.reason, errno: result.errno });
        }
      },
      () => {
        if (this.pendingPaste === pending) this.finishPaste({ reason: "agent-error" });
      },
    );
  }

  /** Let the kernel deliver the keys it holds back (no paste at all counts as
   *  a success), or drop them if the paste failed. */
  private finishPaste(failure?: { reason: ClipboardOfferFailure; errno?: number }): void {
    const pending = this.pendingPaste;
    if (!pending) return;
    clearTimeout(pending.timer);
    this.pendingPaste = null;
    this.report(hostInputRecord(KIND.pasteEnd, failure ? 0 : HOST_INPUT_WIRE.pasteDone));
    if (failure) {
      this.opts.paste?.onFailure?.({ ...failure, discardedKeystrokes: pending.keystrokes });
    }
  }

  private onPointerMove(e: PointerEvent): void {
    if (!this.shouldCapture(e)) {
      if (e.buttons === 0 && this.syncPointerButtons(e, "move", false)) this.frame();
      // Drop the absolute baseline so re-entering the stage re-derives it
      // from the first in-stage move rather than reporting a phantom jump
      // across the region the pointer traversed off-stage.
      this.lastAbsX = null;
      this.lastAbsY = null;
      return;
    }
    if (document.pointerLockElement) {
      if (e.movementX !== 0) this.emit(EV_REL, REL_X, e.movementX);
      if (e.movementY !== 0) this.emit(EV_REL, REL_Y, e.movementY);
    } else {
      // event1 is a relative device to SDL, so convert the absolute
      // viewport position (clientX/Y — the same space as the EVIOCGABS
      // maxima) into a delta from the last position. offsetX/offsetY would
      // be element-relative and unrelated to that axis range.
      const x = Math.round(e.clientX);
      const y = Math.round(e.clientY);
      if (this.lastAbsX !== null && this.lastAbsY !== null) {
        const dx = x - this.lastAbsX;
        const dy = y - this.lastAbsY;
        if (dx !== 0) this.emit(EV_REL, REL_X, dx);
        if (dy !== 0) this.emit(EV_REL, REL_Y, dy);
      }
      this.lastAbsX = x;
      this.lastAbsY = y;
    }
    this.frame();
    if (this.syncPointerButtons(e, "move", this.pointerActive)) this.frame();
  }

  private onPointerDown(e: PointerEvent): void {
    if (!this.shouldCapture(e)) return;
    // Even an unsupported side button can start a gesture whose later
    // supported-button changes arrive only through pointermove.
    this.pointerActive = true;
    if (this.syncPointerButtons(e, "down", true)) this.frame();
  }

  private onPointerUp(e: PointerEvent): void {
    if (this.syncPointerButtons(e, "up", false)) this.frame();
    this.pointerActive = false;
  }

  private syncPointerButtons(e: PointerEvent, phase: "down" | "move" | "up", allowPresses: boolean): boolean {
    const mapping = [[1, BTN_LEFT], [2, BTN_RIGHT], [4, BTN_MIDDLE]] as const;
    const current = mapping.reduce<number>((mask, [bit, key]) =>
      mask | (this.buttonsDown.has(key) ? bit : 0), 0);
    const next = pointerButtons(current, e, phase, allowPresses);
    // Recover releases before new presses when a snapshot repairs both.
    for (const value of [0, 1]) {
      for (const [bit, key] of mapping) {
        if (((current ^ next) & bit) && Number(Boolean(next & bit)) === value) {
          this.emit(EV_KEY, key, value);
        }
      }
    }
    if (e.buttons === 0) this.pointerActive = false;
    return current !== next;
  }

  private onWheel(e: WheelEvent): void {
    if (!this.shouldCapture(e)) return;
    e.preventDefault();
    // Browser deltaMode quanta, normalised to ~1 detent per physical notch:
    //   0 = PIXEL (Chromium ±100/±120, Safari ±1–10 per notch) → ÷120
    //   1 = LINE  (Firefox, ±3 lines per notch)                → ÷3
    //   2 = PAGE  (±1 page per notch)                          → ÷120 = 0,
    //             rescued by the ±1 clamp below.
    // Then clamp small-but-nonzero deltas to ±1 so a continuous-trackpad
    // scroll still emits at least one tick (otherwise Math.trunc(0.3/120)=0
    // and the entire scroll event disappears).
    const scale = e.deltaMode === 1 ? 3 : 120;
    let ticks_y = Math.trunc(e.deltaY / -scale);
    let ticks_x = Math.trunc(e.deltaX / scale);
    if (ticks_y === 0 && e.deltaY !== 0) ticks_y = e.deltaY < 0 ? 1 : -1;
    if (ticks_x === 0 && e.deltaX !== 0) ticks_x = e.deltaX > 0 ? 1 : -1;
    if (ticks_y !== 0) this.emit(EV_REL, REL_WHEEL, ticks_y);
    if (ticks_x !== 0) this.emit(EV_REL, REL_HWHEEL, ticks_x);
    if (ticks_y !== 0 || ticks_x !== 0) this.frame();
  }
}
