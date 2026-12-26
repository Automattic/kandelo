import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BrowserInputSource, PASTE_DECISION_MS } from "../src/input/browser-input-source.js";
import type { InputEvent } from "../src/input/input-source.js";
import { HOST_INPUT_WIRE } from "../src/generated/abi.js";

/** One keyboard record in words: its kind, texts and flags. */
function words(record: Uint8Array): string {
  const { kinds, keyFlags, headerBytes, pasteDone } = HOST_INPUT_WIRE;
  const header = new DataView(record.buffer, record.byteOffset);
  const [kind, flags, first, second] = [0, 4, 8, 12].map((at) => header.getUint32(at, true));
  const text = (at: number, length: number) =>
    new TextDecoder().decode(record.subarray(headerBytes + at, headerBytes + at + length));
  const name = Object.entries(kinds).find(([, value]) => value === kind)![0];
  if (kind === kinds.pasteEnd) return `${name} ${flags === pasteDone ? "done" : "failed"}`;
  const names = Object.entries(keyFlags)
    .filter(([flag, bit]) => flags & bit && flag !== "modifiersKnown")
    .sort(([, a], [, b]) => a - b).map(([flag]) => flag);
  return [name, text(0, first), text(first, second), ...names].filter(Boolean).join(" ");
}

/**
 * Minimal EventTarget stub. We don't pull in jsdom/happy-dom — these
 * tests cover translation logic, not DOM semantics. `fire(name, ev)`
 * synchronously invokes every listener bound for that event name.
 */
class FakeTarget implements EventTarget {
  private listeners = new Map<string, EventListener[]>();
  addEventListener(name: string, l: EventListenerOrEventListenerObject | null) {
    if (typeof l !== "function") return;
    const arr = this.listeners.get(name) ?? [];
    arr.push(l);
    this.listeners.set(name, arr);
  }
  removeEventListener(name: string, l: EventListenerOrEventListenerObject | null) {
    if (typeof l !== "function") return;
    const arr = (this.listeners.get(name) ?? []).filter((x) => x !== l);
    this.listeners.set(name, arr);
  }
  dispatchEvent(_e: Event): boolean {
    return true;
  }
  fire(name: string, ev: object): void {
    for (const l of this.listeners.get(name) ?? []) l(ev as Event);
  }
  count(name: string): number {
    return (this.listeners.get(name) ?? []).length;
  }
}

describe("BrowserInputSource", () => {
  let target: FakeTarget;
  let doc: FakeTarget & { pointerLockElement: Element | null };
  let recorded: InputEvent[];
  let reported: string[];
  let src: BrowserInputSource;

  beforeEach(() => {
    target = new FakeTarget();
    doc = Object.assign(new FakeTarget(), {
      pointerLockElement: null as Element | null,
    });
    vi.stubGlobal("document", doc);
    recorded = [];
    reported = [];
    start({});
  });

  function start(opts: ConstructorParameters<typeof BrowserInputSource>[1]): void {
    src = new BrowserInputSource(target, opts);
    src.start((ev) => recorded.push(ev), (record) => reported.push(words(record)));
  }

  afterEach(() => {
    src.stop();
    vi.unstubAllGlobals();
  });

  it("reports a key as the browser named it, and keeps it from the page", () => {
    let prevented = 0;
    const flags = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
    const preventDefault = () => { prevented++; };
    target.fire("keydown", { ...flags, code: "KeyZ", key: "w", ctrlKey: true, preventDefault });
    target.fire("keydown", { ...flags, code: "Digit7", key: "è", shiftKey: true, repeat: true, preventDefault });
    target.fire("keyup", { ...flags, code: "KeyZ", key: "w", preventDefault });
    target.fire("keydown", {
      ...flags, code: "CapsLock", key: "CapsLock", preventDefault, getModifierState: () => false,
    });
    expect(reported).toEqual([
      "key KeyZ w down ctrl", "key Digit7 è down repeat shift", "key KeyZ w",
      "key CapsLock CapsLock down capsLockOff",
    ]);
    expect(prevented).toBe(4);
    expect(recorded).toEqual([]);
  });

  it("says that a synthetic event's modifiers are unknown", () => {
    const flags: number[] = [];
    src.stop();
    src = new BrowserInputSource(target);
    src.start(() => {}, (record) => flags.push(new DataView(record.buffer).getUint32(4, true)));
    target.fire("keydown", { code: "KeyA", preventDefault() {} });
    expect(flags).toEqual([HOST_INPUT_WIRE.keyFlags.down]);
  });

  it("leaves keys outside the screen to the page, and marks their releases", () => {
    src.stop();
    reported = [];
    start({ shouldCapture: () => false });
    const preventDefault = () => { throw new Error("outside the screen"); };
    target.fire("keydown", { code: "KeyZ", key: "z", preventDefault });
    target.fire("keyup", { code: "KeyZ", key: "z", preventDefault });
    expect(reported).toEqual(["key KeyZ z outside"]);
  });

  it("reports the modifiers of a pointer press it does not own", () => {
    src.stop();
    reported = [];
    start({ pointer: false });
    target.fire("pointerdown", { button: 0, shiftKey: true, ctrlKey: false, altKey: false, metaKey: false });
    expect(reported).toEqual(["modifiers shift"]);
    expect(recorded).toEqual([]);
  });

  it("releases pointer buttons on cancellation, and the keyboard only when it is lost", () => {
    target.fire("pointerdown", { button: 0 });
    recorded = [];
    reported = [];
    target.fire("pointercancel", {});
    expect(recorded).toEqual([
      { device: 1, ev_type: 1, code: 272, value: 0 },
      { device: 1, ev_type: 0, code: 0, value: 0 },
    ]);
    expect(reported).toEqual([]);
    target.fire("blur", {});
    expect(reported).toEqual(["keyboardLost"]);
    target.fire("pointerdown", { button: 2 });
    recorded = [];
    src.stop();
    expect(reported).toEqual(["keyboardLost", "modifiers", "keyboardLost"]);
    expect(recorded).toEqual([
      { device: 1, ev_type: 1, code: 273, value: 0 },
      { device: 1, ev_type: 0, code: 0, value: 0 },
    ]);
  });

  it("pointermove without pointer lock emits REL deltas from the previous clientX/Y", () => {
    // event1 advertises REL_X/REL_Y, so SDL's evdev backend treats it as a
    // relative mouse and drops EV_ABS. The first move only establishes the
    // baseline (a relative device has no absolute origin); the second
    // reports the delta. clientX/Y (viewport) is the source, not offsetX/Y.
    target.fire("pointermove", {
      clientX: 100,
      clientY: 50,
      offsetX: 9,
      offsetY: 9,
      movementX: 0,
      movementY: 0,
    });
    expect(recorded).toEqual([{ device: 1, ev_type: 0x00, code: 0, value: 0 }]);
    recorded.length = 0;
    target.fire("pointermove", {
      clientX: 123.7,
      clientY: 45,
      offsetX: 9,
      offsetY: 9,
      movementX: 0,
      movementY: 0,
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x00, value: 24 }, // round(123.7)-100
      { device: 1, ev_type: 0x02, code: 0x01, value: -5 }, // 45-50
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("pointermove without lock skips an axis whose delta is zero", () => {
    target.fire("pointermove", {
      clientX: 10,
      clientY: 10,
      movementX: 0,
      movementY: 0,
    });
    recorded.length = 0;
    target.fire("pointermove", {
      clientX: 15,
      clientY: 10,
      movementX: 0,
      movementY: 0,
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x00, value: 5 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("pointerleave resets the baseline so re-entry emits no phantom jump", () => {
    target.fire("pointermove", {
      clientX: 10,
      clientY: 10,
      movementX: 0,
      movementY: 0,
    });
    target.fire("pointerleave", {});
    recorded.length = 0;
    target.fire("pointermove", {
      clientX: 500,
      clientY: 500,
      movementX: 0,
      movementY: 0,
    });
    expect(recorded).toEqual([{ device: 1, ev_type: 0x00, code: 0, value: 0 }]);
  });

  it("pointerlockchange clears the absolute baseline", () => {
    target.fire("pointermove", {
      clientX: 10,
      clientY: 10,
      movementX: 0,
      movementY: 0,
    });
    doc.fire("pointerlockchange", {}); // resets baseline + frames
    recorded.length = 0;
    target.fire("pointermove", {
      clientX: 300,
      clientY: 300,
      movementX: 0,
      movementY: 0,
    });
    expect(recorded).toEqual([{ device: 1, ev_type: 0x00, code: 0, value: 0 }]);
  });

  it("pointermove with pointer lock active emits REL_X/REL_Y deltas", () => {
    doc.pointerLockElement = {} as Element;
    target.fire("pointermove", {
      offsetX: 0,
      offsetY: 0,
      movementX: -3,
      movementY: 7,
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x00, value: -3 },
      { device: 1, ev_type: 0x02, code: 0x01, value: 7 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("pointermove in lock with zero movement on one axis skips that axis", () => {
    doc.pointerLockElement = {} as Element;
    target.fire("pointermove", {
      offsetX: 0,
      offsetY: 0,
      movementX: 5,
      movementY: 0,
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x00, value: 5 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("pointerdown emits BTN_LEFT/MIDDLE/RIGHT for each mouse button", () => {
    target.fire("pointerdown", { button: 0 });
    target.fire("pointerdown", { button: 1 });
    target.fire("pointerdown", { button: 2 });
    const codes = recorded.filter((e) => e.ev_type === 0x01).map((e) => e.code);
    expect(codes).toEqual([0x110, 0x112, 0x111]);
  });

  it("pointerup emits BTN_LEFT release", () => {
    target.fire("pointerdown", { button: 0 });
    recorded.length = 0;
    target.fire("pointerup", { button: 0 });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x01, code: 0x110, value: 0 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("preserves overlapping button changes reported as pointermove", () => {
    target.fire("pointerdown", { button: 0, buttons: 1 });
    target.fire("pointermove", { button: 2, buttons: 3, clientX: 10, clientY: 10 });
    target.fire("pointermove", { button: 0, buttons: 2, clientX: 10, clientY: 10 });
    target.fire("pointerup", { button: 2, buttons: 0 });
    expect(recorded.filter(e => e.ev_type === 1).map(e => [e.code, e.value]))
      .toEqual([[0x110, 1], [0x111, 1], [0x110, 0], [0x111, 0]]);
  });

  it("uses motion snapshots to recover a missed release", () => {
    target.fire("pointerdown", { button: 0, buttons: 1 });
    target.fire("pointermove", { button: -1, buttons: 0, clientX: 10, clientY: 10 });
    target.fire("pointerdown", { button: 0, buttons: 1 });
    target.fire("pointerup", { button: 0, buttons: 0 });
    expect(recorded.filter(e => e.ev_type === 1).map(e => [e.code, e.value]))
      .toEqual([[0x110, 1], [0x110, 0], [0x110, 1], [0x110, 0]]);
  });

  it("keeps supported clicks working while an unsupported side button is held", () => {
    target.fire("pointerdown", { button: 3, buttons: 8 });
    target.fire("pointermove", { button: 0, buttons: 9, clientX: 10, clientY: 10 });
    target.fire("pointermove", { button: 0, buttons: 8, clientX: 10, clientY: 10 });
    target.fire("pointerup", { button: 3, buttons: 0 });
    expect(recorded.filter(e => e.ev_type === 1).map(e => [e.code, e.value]))
      .toEqual([[0x110, 1], [0x110, 0]]);
  });

  it("does not invent presses when a held button moves into the surface", () => {
    target.fire("pointermove", { button: -1, buttons: 1, clientX: 10, clientY: 10 });
    expect(recorded.filter(e => e.ev_type === 1)).toEqual([]);
  });

  it("pointerdown for unknown button (e.g. side button) drops the event", () => {
    target.fire("pointerdown", { button: 3 });
    expect(recorded).toEqual([]);
  });

  it("wheel deltaMode=PIXEL with ±120 chunks normalises to ±1 tick", () => {
    target.fire("wheel", {
      deltaMode: 0,
      deltaX: 0,
      deltaY: 120,
      preventDefault() {},
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x08, value: -1 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("wheel deltaMode=LINE with -3 lines (one Firefox notch) normalises to +1 tick", () => {
    target.fire("wheel", {
      deltaMode: 1,
      deltaX: 0,
      deltaY: -3,
      preventDefault() {},
    });
    // One physical notch is ±3 lines in LINE mode, so it must yield a single
    // REL_WHEEL detent — the same as one ±120px notch in PIXEL mode — not 3.
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x08, value: 1 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("wheel small-but-nonzero pixel delta clamps to ±1 tick (trackpad)", () => {
    target.fire("wheel", {
      deltaMode: 0,
      deltaX: 0,
      deltaY: 1,
      preventDefault() {},
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x08, value: -1 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("wheel horizontal-only emits REL_HWHEEL and frames", () => {
    target.fire("wheel", {
      deltaMode: 0,
      deltaX: 240,
      deltaY: 0,
      preventDefault() {},
    });
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x02, code: 0x06, value: 2 },
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("wheel with zero delta emits no records", () => {
    target.fire("wheel", {
      deltaMode: 0,
      deltaX: 0,
      deltaY: 0,
      preventDefault() {},
    });
    expect(recorded).toEqual([]);
  });

  it("pointerlockchange emits a bare SYN_REPORT on the pointer device", () => {
    doc.fire("pointerlockchange", {});
    expect(recorded).toEqual([
      { device: 1, ev_type: 0x00, code: 0, value: 0 },
    ]);
  });

  it("stop() removes all listeners; subsequent fires emit nothing", () => {
    src.stop();
    expect(target.count("keydown")).toBe(0);
    expect(target.count("pointermove")).toBe(0);
    expect(doc.count("pointerlockchange")).toBe(0);
    target.fire("keydown", {
      code: "KeyA",
      repeat: false,
      preventDefault() {},
    });
    doc.fire("pointerlockchange", {});
    expect(recorded).toEqual([]);
  });
});

/**
 * A target that remembers the exact `options` each listener was registered
 * and de-registered with. `removeEventListener` matches on the capture flag,
 * so "registered with capture, removed without" is a real leak the plain
 * FakeTarget above cannot see.
 */
class OptionRecordingTarget implements EventTarget {
  readonly added: Array<[string, EventListener, unknown]> = [];
  readonly removed: Array<[string, EventListener, unknown]> = [];
  addEventListener(
    name: string,
    l: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ): void {
    if (typeof l !== "function") return;
    this.added.push([name, l, options]);
  }
  removeEventListener(
    name: string,
    l: EventListenerOrEventListenerObject | null,
    options?: boolean | EventListenerOptions,
  ): void {
    if (typeof l !== "function") return;
    this.removed.push([name, l, options]);
  }
  dispatchEvent(_e: Event): boolean {
    return true;
  }
}

describe("BrowserInputSource — listener registration", () => {
  it("binds the keyboard in the capture phase and removes it the same way", () => {
    const target = new OptionRecordingTarget();
    const doc = Object.assign(new OptionRecordingTarget(), {
      pointerLockElement: null,
    });
    vi.stubGlobal("document", doc);
    const src = new BrowserInputSource(target as unknown as EventTarget);
    src.start(() => {}, () => {});

    // A focused widget can stopPropagation() a bubbling keydown — xterm.js
    // does exactly that for every key it handles — so the demo's global
    // input capture has to see the event before any target handler runs.
    for (const name of ["keydown", "keyup"]) {
      const entry = target.added.find(([n]) => n === name);
      expect(entry, `${name} must be bound`).toBeDefined();
      expect(entry![2], `${name} must bind in the capture phase`).toEqual({
        capture: true,
      });
    }

    src.stop();
    for (const [name, listener, options] of target.added) {
      expect(
        target.removed.some(
          ([n, l, o]) => n === name && l === listener && o === options,
        ),
        `${name} must be removed with the options it was added with`,
      ).toBe(true);
    }
    vi.unstubAllGlobals();
  });
});

/**
 * The paste gesture (`opts.paste`, the `clipboard` runtime feature): a
 * Cmd/Ctrl+V keydown is left to the browser; a `paste` event turns it into
 * an offer, and the chord plus every key typed meanwhile wait for the
 * guest's answer.
 */
describe("BrowserInputSource — paste gesture", () => {
  let target: FakeTarget;
  let reported: string[];
  let offers: string[];
  let failures: Array<{ reason: string; discardedKeystrokes: number }>;
  let noPastes: number;
  let answer: (result: { ok: true; seq: number } | { ok: false; reason: "no-agent" }) => void;
  let src: BrowserInputSource;

  const nextTask = () => new Promise((r) => setTimeout(r, 0));
  const key = (type: "keydown" | "keyup", init: Record<string, unknown>) => {
    let prevented = false;
    target.fire(type, {
      repeat: false,
      metaKey: false,
      ctrlKey: false,
      altKey: false,
      ...init,
      preventDefault() { prevented = true; },
    });
    return prevented;
  };
  const paste = (text: string) => {
    let prevented = false;
    target.fire("paste", {
      clipboardData: { getData: (t: string) => (t === "text/plain" ? text : "") },
      preventDefault() { prevented = true; },
    });
    return prevented;
  };
  const cmdV = () => {
    key("keydown", { code: "MetaLeft", key: "Meta", metaKey: true });
    return key("keydown", { code: "KeyV", key: "v", metaKey: true });
  };

  beforeEach(() => {
    target = new FakeTarget();
    vi.stubGlobal("document", Object.assign(new FakeTarget(), { pointerLockElement: null }));
    reported = [];
    offers = [];
    failures = [];
    noPastes = 0;
    src = new BrowserInputSource(target, {
      paste: {
        offer: (text) => {
          offers.push(text);
          return new Promise((resolve) => { answer = resolve; });
        },
        onFailure: (f) => failures.push(f),
        onNoPaste: () => { noPastes++; },
      },
    });
    src.start(() => {}, (record) => reported.push(words(record)));
  });

  afterEach(() => {
    src.stop();
    vi.unstubAllGlobals();
  });

  const HELD = ["key MetaLeft Meta down meta", "key KeyV v down meta pasteChord"];

  it("forgets a paste when the keyboard is lost", async () => {
    cmdV();
    paste("pending text");
    target.fire("blur", {});
    answer({ ok: true, seq: 1 });
    await nextTask();
    expect(reported).toEqual([...HELD, "keyboardLost"]);
  });

  it("ends a chord the browser does not paste as plain keys", async () => {
    // Ctrl+V on macOS: the keydown is not cancelled, and no paste follows.
    vi.useFakeTimers();
    try {
      expect(key("keydown", { code: "KeyV", key: "v", ctrlKey: true })).toBe(false);
      vi.advanceTimersByTime(PASTE_DECISION_MS - 1);
      expect(reported).toEqual(["key KeyV v down ctrl pasteChord"]);
      vi.advanceTimersByTime(1);
      expect(reported).toEqual(["key KeyV v down ctrl pasteChord", "pasteEnd done"]);
      expect(offers).toEqual([]);
      expect(noPastes).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("waits for a paste that arrives tasks after the keydown (real macOS menu path)", async () => {
    // Brave/Chrome on macOS: the keydown goes to the page first, and the
    // Edit > Paste menu command fires `paste` in a later task.
    cmdV();
    await nextTask();
    await nextTask();
    expect(paste("late text")).toBe(true);
    expect(offers).toEqual(["late text"]);
    expect(reported).toEqual(HELD);
    answer({ ok: true, seq: 1 });
    await nextTask();
    expect(reported).toEqual([...HELD, "pasteEnd done"]);
    expect(noPastes).toBe(0);
  });

  it("offers a text once, and ends the paste after the guest accepts", async () => {
    expect(cmdV()).toBe(false);
    expect(paste("echo hi")).toBe(true);
    // Only the first chord may be the browser's; later keys belong to the guest.
    expect(key("keydown", { code: "KeyV", key: "v", metaKey: true, repeat: false })).toBe(true);
    answer({ ok: true, seq: 1 });
    await nextTask();
    expect(reported).toEqual([...HELD, "key KeyV v down meta", "pasteEnd done"]);
    // The same text again is not re-offered: the guest already has it,
    // and an in-desktop copy made since must survive.
    cmdV();
    paste("echo hi");
    await nextTask();
    expect(offers).toEqual(["echo hi"]);
    expect(reported.at(-1)).toBe("pasteEnd done");
  });

  it("reports a failed paste with the keys it cost", async () => {
    cmdV();
    paste("rm -rf /tmp/x");
    key("keydown", { code: "Enter", key: "Enter", metaKey: true });
    key("keydown", { code: "Enter", key: "Enter", metaKey: true, repeat: true });
    key("keydown", { code: "ShiftLeft", key: "Shift", metaKey: true, shiftKey: true });
    answer({ ok: false, reason: "no-agent" });
    await nextTask();
    expect(reported.at(-1)).toBe("pasteEnd failed");
    expect(failures).toEqual([{ reason: "no-agent", discardedKeystrokes: 1 }]);
  });

  it("treats Shift+Insert as a paste chord", async () => {
    key("keydown", { code: "Insert", key: "Insert", shiftKey: true });
    expect(paste("from Insert")).toBe(true);
    expect(offers).toEqual(["from Insert"]);
  });

  it("pastes the guest's own selection when the clipboard holds no text", async () => {
    cmdV();
    paste("");
    expect(offers).toEqual([]);
    expect(reported).toEqual([...HELD, "pasteEnd done"]);
  });
});

/**
 * Copy-out (`opts.copy`): a copy chord over the desktop starts the host
 * clipboard write before the chord reaches the guest, and leaves the
 * chord's keys flowing as usual — the guest decides whether it copies.
 */
describe("BrowserInputSource — copy gesture", () => {
  let target: FakeTarget;
  let reported: string[];
  let gestures: number;
  let reportedAtGesture: number[];
  let copied: (text: string) => void;
  let offers: string[];
  let src: BrowserInputSource;

  const nextTask = () => new Promise((r) => setTimeout(r, 0));
  const key = (type: "keydown" | "keyup", init: Record<string, unknown>) => {
    let prevented = false;
    target.fire(type, {
      repeat: false,
      metaKey: false,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      ...init,
      preventDefault() { prevented = true; },
    });
    return prevented;
  };

  beforeEach(() => {
    target = new FakeTarget();
    vi.stubGlobal("document", Object.assign(new FakeTarget(), { pointerLockElement: null }));
    reported = [];
    gestures = 0;
    reportedAtGesture = [];
    offers = [];
    src = new BrowserInputSource(target, {
      paste: {
        offer: (text) => {
          offers.push(text);
          return Promise.resolve({ ok: true, seq: offers.length });
        },
      },
      copy: {
        onCopyGesture: () => {
          gestures++;
          reportedAtGesture.push(reported.length);
          return new Promise<string>((resolve) => { copied = resolve; });
        },
      },
    });
    src.start(() => {}, (record) => reported.push(words(record)));
  });

  afterEach(() => {
    src.stop();
    vi.unstubAllGlobals();
  });

  it("arms on each copy chord before the chord reaches the guest", () => {
    const chords: Array<[string, string, Record<string, boolean>]> = [
      ["KeyC", "c", { metaKey: true }],
      ["KeyX", "x", { metaKey: true }],
      ["KeyC", "c", { ctrlKey: true }],
      ["KeyC", "C", { ctrlKey: true, shiftKey: true }],
      ["Insert", "Insert", { ctrlKey: true }],
    ];
    chords.forEach(([code, k, mods], i) => {
      // The chord goes to the guest as well, which decides whether it copies.
      expect(key("keydown", { code, key: k, ...mods })).toBe(true);
      expect(gestures).toBe(i + 1);
      expect(reportedAtGesture[i]).toBe(i);
      expect(reported).toHaveLength(i + 1);
    });
  });

  it("does not arm on chords that cannot copy", () => {
    key("keydown", { code: "KeyC", key: "c" });
    key("keydown", { code: "KeyC", key: "c", ctrlKey: true, altKey: true });
    key("keydown", { code: "KeyC", key: "c", ctrlKey: true, metaKey: true });
    key("keydown", { code: "KeyC", key: "c", ctrlKey: true, repeat: true });
    key("keydown", { code: "Insert", key: "Insert", shiftKey: true });
    expect(gestures).toBe(0);
  });

  it("does not re-offer text the guest just copied out", async () => {
    key("keydown", { code: "ControlLeft", key: "Control", ctrlKey: true });
    key("keydown", { code: "ShiftLeft", key: "Shift", ctrlKey: true, shiftKey: true });
    key("keydown", { code: "KeyC", key: "C", ctrlKey: true, shiftKey: true });
    copied("from the guest");
    await nextTask();
    // Pasting it back: the guest's selection already holds it, so the
    // chord goes straight through without an offer.
    key("keydown", { code: "KeyV", key: "V", ctrlKey: true, shiftKey: true });
    target.fire("paste", {
      clipboardData: { getData: (t: string) => (t === "text/plain" ? "from the guest" : "") },
      preventDefault() {},
    });
    await nextTask();
    expect(offers).toEqual([]);
    expect(reported.at(-1)).toBe("pasteEnd done");
  });
});
