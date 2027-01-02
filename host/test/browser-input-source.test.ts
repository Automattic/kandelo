import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BrowserInputSource, PASTE_DECISION_MS } from "../src/input/browser-input-source.js";
import { HOST_INPUT_WIRE } from "../src/generated/abi.js";

/** One record in words: its kind, then its texts or numbers, then its flags. */
function words(record: Uint8Array): string {
  const { kinds, keyFlags, pointerFlags, headerBytes, pasteDone, wheelLines } = HOST_INPUT_WIRE;
  const header = new DataView(record.buffer, record.byteOffset);
  const [kind, flags, first, second] = [0, 4, 8, 12].map((at) => header.getUint32(at, true));
  const text = (at: number, length: number) =>
    new TextDecoder().decode(record.subarray(headerBytes + at, headerBytes + at + length));
  const name = Object.entries(kinds).find(([, value]) => value === kind)![0];
  if (kind === kinds.pasteEnd) return `${name} ${flags === pasteDone ? "done" : "failed"}`;
  if (kind === kinds.pointer || kind === kinds.wheel) {
    const flagNames = kind === kinds.wheel ? { lines: wheelLines } : pointerFlags;
    const numbers = [8, 12, 16, 20].map((at) => header.getFloat32(at, true));
    return [name, ...(kind === kinds.wheel ? numbers.slice(0, 2) : numbers),
      ...Object.entries(flagNames).filter(([, bit]) => flags & bit).map(([flag]) => flag)].join(" ");
  }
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
  let reported: string[];
  let src: BrowserInputSource;

  beforeEach(() => {
    target = new FakeTarget();
    doc = Object.assign(new FakeTarget(), {
      pointerLockElement: null as Element | null,
    });
    vi.stubGlobal("document", doc);
    vi.stubGlobal("window", { innerWidth: 640, innerHeight: 400 });
    reported = [];
    start({});
  });

  function start(opts: ConstructorParameters<typeof BrowserInputSource>[1]): void {
    src = new BrowserInputSource(target, opts);
    src.start((record) => reported.push(words(record)));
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
  });

  it("says that a synthetic event's modifiers are unknown", () => {
    const flags: number[] = [];
    src.stop();
    src = new BrowserInputSource(target);
    src.start((record) => flags.push(new DataView(record.buffer).getUint32(4, true)));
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
  });

  it("reports where the pointer is, and how far a locked one moved", () => {
    const at = { clientX: 10, clientY: 20, movementX: 3, movementY: -4 };
    target.fire("pointerdown", { type: "pointerdown", buttons: 2, ...at });
    target.fire("pointermove", { type: "pointermove", buttons: 8, ...at });
    doc.pointerLockElement = {} as Element;
    target.fire("pointermove", { type: "pointermove", buttons: 0, ...at });
    expect(reported).toEqual([
      "modifiers", "pointer 10 20 640 400 anyButton down right",
      "pointer 10 20 640 400 anyButton", "pointer 3 -4 640 400 relative",
    ]);
  });

  it("reports a lost pointer, and the keyboard's loss with it", () => {
    target.fire("pointercancel", {});
    expect(reported).toEqual(["pointerLost"]);
    target.fire("blur", {});
    expect(reported).toEqual(["pointerLost", "keyboardLost", "pointerLost"]);
  });

  it("reports the wheel in the browser's unit and keeps the page still", () => {
    const preventDefault = vi.fn();
    target.fire("wheel", { deltaX: 0, deltaY: -3, deltaMode: 1, preventDefault });
    target.fire("wheel", { deltaX: 120, deltaY: 0.5, deltaMode: 0, preventDefault });
    expect(reported).toEqual(["wheel 0 -3 lines", "wheel 120 0.5"]);
    expect(preventDefault).toHaveBeenCalledTimes(2);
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
    src.start(() => {});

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
      mac: false,
      paste: {
        offer: (text) => {
          offers.push(text);
          return new Promise((resolve) => { answer = resolve; });
        },
        onFailure: (f) => failures.push(f),
        onNoPaste: () => { noPastes++; },
      },
    });
    src.start((record) => reported.push(words(record)));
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
    expect(reported).toEqual([...HELD, "keyboardLost", "pointerLost"]);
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
    start(false);
  });

  function start(mac?: boolean): void {
    src = new BrowserInputSource(target, {
      mac,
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
    src.start((record) => reported.push(words(record)));
  }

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

  it("leaves every chord alone while nobody shares the clipboard", async () => {
    src.stop();
    reported = [];
    let shared = false;
    src = new BrowserInputSource(target, {
      mac: true,
      sharesClipboard: () => shared,
      paste: { offer: (text) => { offers.push(text); return Promise.resolve({ ok: true, seq: 1 }); } },
      copy: { onCopyGesture: () => { gestures++; return new Promise(() => {}); } },
    });
    src.start((record) => reported.push(words(record)));
    expect(key("keydown", { code: "KeyC", key: "c", metaKey: true })).toBe(true);
    expect(key("keydown", { code: "KeyV", key: "v", metaKey: true })).toBe(true);
    expect(gestures).toBe(0);
    expect(reported).toEqual(["key KeyC c down meta", "key KeyV v down meta"]);
    // An agent came with a desktop that was started later.
    shared = true;
    reported = [];
    key("keydown", { code: "KeyC", key: "c", metaKey: true });
    expect(key("keydown", { code: "KeyV", key: "v", metaKey: true })).toBe(false);
    expect(gestures).toBe(1);
    expect(reported).toEqual(["key KeyC c down meta clipboardChord", "key KeyV v down meta pasteChord clipboardChord"]);
  });

  it("offers a text again to a clipboard that is new", async () => {
    const pasteSame = async () => {
      key("keydown", { code: "KeyV", key: "v", ctrlKey: true });
      target.fire("paste", { clipboardData: { getData: () => "same" }, preventDefault() {} });
      await nextTask();
    };
    await pasteSame();
    await pasteSame();
    expect(offers).toEqual(["same"]);
    src.forgetClipboard();
    await pasteSame();
    expect(offers).toEqual(["same", "same"]);
  });

  it("names the chords with which a Mac copies, cuts and pastes, and no others", () => {
    const chords: Array<[code: string, key: string, mods: Record<string, boolean>, named: boolean]> = [
      ["KeyC", "c", { metaKey: true }, true],
      ["KeyX", "x", { metaKey: true }, true],
      // Caps Lock is on.
      ["KeyC", "C", { metaKey: true }, true],
      ["KeyC", "C", { metaKey: true, shiftKey: true }, false],
      ["KeyC", "c", { metaKey: true, altKey: true }, false],
      ["KeyC", "c", { ctrlKey: true }, false],
      ["KeyA", "a", { metaKey: true }, false],
      ["KeyV", "v", { metaKey: true }, true],
    ];
    const named = () => {
      reported = [];
      for (const [code, k, mods] of chords) key("keydown", { code, key: k, ...mods });
      return reported.map((record) => record.endsWith(" clipboardChord"));
    };
    src.stop();
    start(true);
    expect(named()).toEqual(chords.map(([, , , expected]) => expected));
    // On Linux and Windows Super with a letter is the desktop's own.
    src.stop();
    start(false);
    expect(named()).not.toContain(true);
    // Without being told, it asks the browser.
    for (const [platform, mac] of [["MacIntel", true], ["Win32", false], ["Linux x86_64", false]] as const) {
      vi.stubGlobal("navigator", { platform });
      src.stop();
      start();
      expect(named().includes(true)).toBe(mac);
    }
    // Without a shared clipboard there is nothing to name.
    src.stop();
    src = new BrowserInputSource(target, { mac: true });
    src.start((record) => reported.push(words(record)));
    expect(named()).not.toContain(true);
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
