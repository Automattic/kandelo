/**
 * `BrowserInputSource` listens to a page's keyboard, pointer and wheel.
 *
 * Events go to the kernel as they happened (`host-input.ts`), and Rust decides
 * what they mean. This class keeps what the browser wants answered inside the
 * event: whether the computer's screen owns it, and whether it may be the
 * browser's paste or copy chord.
 */
import type { InputSource } from "./input-source.js";
import { HOST_INPUT_WIRE } from "../generated/abi.js";
import {
  hostInputRecord,
  hostKeyRecord,
  hostPointerLost,
  hostPointerRecord,
  hostWheelRecord,
} from "./host-input.js";
import type { ClipboardOfferFailure, ClipboardOfferResult } from "../owner/clipboard.js";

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
  return hostKeyRecord(
    flags | modifierFlags(e) | (e.repeat ? KEY.repeat : 0) | (capsLockOff ? KEY.capsLockOff : 0),
    e.code ?? "",
    e.key ?? "",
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
 * Cmd+C, Cmd+X and Cmd+V on a Mac. Programs in the computer know other keys
 * for these, and the kernel gives them those. Elsewhere Super with a letter is
 * the desktop's own.
 */
function isMacClipboardChord(e: KeyboardEvent): boolean {
  return e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && ["c", "x", "v"].includes(e.key.toLowerCase());
}

/** Whether the page runs on a Mac, or on an iPad or iPhone with a keyboard. */
function isApple(): boolean {
  return /^(Mac|iPad|iPhone)/.test(globalThis.navigator?.platform ?? "");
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
  // A DOM event already queued when stop() runs can still fire its listener.
  private report: (record: Uint8Array) => void = () => {};
  private bindings: Array<
    [EventTarget, string, EventListener, AddEventListenerOptions | undefined]
  > = [];
  // The paste gesture (opts.paste). While one is pending, the kernel holds
  // the chord and every later key back.
  private pendingPaste: PendingPaste | null = null;
  // Text the guest accepted from the last paste. Re-pasting the same host
  // text is not offered again, so an in-desktop copy made since survives.
  // (A copy in the guest that never reached the host clipboard stays a gap:
  // copy X on the host, Y in the guest, X on the host again, and the guest
  // pastes Y.)
  private lastOfferedText: string | null = null;

  /**
   * @param target  Event source to bind to (defaults to `window`).
   * @param opts.pointer  When `false`, the pointer motion/button handlers
   *   are not bound. Used when another surface owns the pointer feed (e.g.
   *   the Modeset pane reports where the pointer is on its picture, and a
   *   second window feed would fight it).
   * @param opts.wheel  Overrides whether the wheel handler is bound;
   *   defaults to following `pointer`. Wheel events carry no position, so `{ pointer: false, wheel: true }` lets a
   *   pane keep the pointer while the wheel still scrolls.
   * @param opts.paste  Turns the browser's paste gesture into an offer on
   *   the guest's clipboard (images declaring the `clipboard` feature). A
   *   Cmd/Ctrl+V keydown is left to the browser; if it fires `paste`, the
   *   text is offered and the chord — with every key typed meanwhile —
   *   reaches the guest only once the guest's agent has installed it. If
   *   no `paste` follows within PASTE_DECISION_MS, the chord is ordinary
   *   keys.
   * @param opts.copy  Copy-out: on a copy chord over the desktop, the
   *   guest's next selection is written to the host clipboard.
   * @param opts.sharesClipboard  Whether an agent shares the clipboard with the
   *   guest now. While it does not, `paste` and `copy` are left alone and their
   *   chords are ordinary keys. Defaults to always.
   * @param opts.mac  Whether the host is a Mac, which copies and pastes with
   *   Cmd. Defaults to what the browser says.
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
      shouldCapture?: (e: Event) => boolean;
      paste?: BrowserPasteHandler;
      copy?: BrowserCopyHandler;
      sharesClipboard?: () => boolean;
      mac?: boolean;
    } = {},
  ) {}

  /** Whether this event should be captured for the demo (vs. left to the
   *  browser so the app chrome keeps working). */
  private shouldCapture(e: Event): boolean {
    return this.opts.shouldCapture ? this.opts.shouldCapture(e) : true;
  }

  start(report: (record: Uint8Array) => void): void {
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
      this.bind("pointermove", this.onPointer);
      this.bind("pointerdown", this.onPointer);
      this.bind("pointerup", this.onPointer);
      this.bind("pointercancel", () => this.report(hostPointerLost()));
    }
    // `wheel` listeners default to passive on window/document, which makes
    // onWheel's e.preventDefault() a silent no-op (the page scrolls while the
    // computer's screen scrolls too). Register it non-passive so preventDefault works.
    if (this.opts.wheel ?? this.opts.pointer !== false) {
      this.bind("wheel", this.onWheel, { passive: false });
    }
  }

  stop(): void {
    this.releaseInput();
    // `removeEventListener` matches on the capture flag as well as the
    // callback, so the options a binding was registered with have to come
    // back with it or a capture-phase listener outlives stop().
    for (const [t, n, l, o] of this.bindings) t.removeEventListener(n, l, o);
    this.bindings = [];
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

  private releaseInput(): void {
    if (this.pendingPaste) clearTimeout(this.pendingPaste.timer);
    this.pendingPaste = null;
    this.report(hostInputRecord(KIND.keyboardLost));
    if (this.opts.pointer !== false) this.report(hostPointerLost());
  }

  private onPointerModifiers(e: PointerEvent): void {
    if (this.shouldCapture(e)) this.report(hostInputRecord(KIND.modifiers, modifierFlags(e)));
  }

  private onKeyDown(e: KeyboardEvent): void {
    if (!this.shouldCapture(e)) return;
    const shares = (this.opts.paste || this.opts.copy) && (this.opts.sharesClipboard?.() ?? true);
    if (shares && this.opts.copy && !this.pendingPaste && isCopyChordCandidate(e)) {
      // Before the chord goes out, so the wait starts ahead of the copy it
      // is waiting for.
      this.opts.copy.onCopyGesture().then((text) => this.copiedToHost(text), () => {});
    }
    let flags: number = KEY.down;
    if (shares && (this.opts.mac ?? isApple()) && isMacClipboardChord(e)) {
      flags |= KEY.clipboardChord;
    }
    if (shares && this.opts.paste && !this.pendingPaste && isPasteChordCandidate(e)) {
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

  /** Host and guest hold the same text now, so a later paste of it is not
   *  offered again, and a host copy of anything else is. */
  copiedToHost(text: string): void {
    this.lastOfferedText = text;
  }

  /** The guest's clipboard is gone, and the next one is empty. */
  forgetClipboard(): void {
    this.lastOfferedText = null;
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

  private onPointer(e: PointerEvent): void {
    const relative = document.pointerLockElement !== null;
    this.report(hostPointerRecord(e, {
      x: relative ? e.movementX : e.clientX,
      y: relative ? e.movementY : e.clientY,
      width: window.innerWidth,
      height: window.innerHeight,
      relative,
      outside: !this.shouldCapture(e),
    }));
  }

  private onWheel(e: WheelEvent): void {
    if (!this.shouldCapture(e)) return;
    e.preventDefault();
    this.report(hostWheelRecord(e));
  }
}
