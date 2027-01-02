//! The computer's one keyboard: what a key event at the host means.
//!
//! A host reports each event as it happened (`shared::host_input_wire`): the
//! key's position and value as the W3C "UI Events" names them, the modifier
//! flags, press or release. This module turns that into the key codes a
//! keyboard sends, keeps what is held down, holds keys back while the host
//! pastes, and gives programs the copy and paste keys that they know. `report` then hands each key to `/dev/input/event0` and to
//! the console ([`super::console`]).

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use kandelo_shared::host_input_wire as wire;
use kandelo_shared::input::*;

use crate::process_table::ProcessTable;

/// `KeyboardEvent.code` → key code. Names without a key code are absent.
const BY_POSITION: &[(&str, u16)] = &[
    ("KeyA", KEY_A), ("KeyB", KEY_B), ("KeyC", KEY_C), ("KeyD", KEY_D), ("KeyE", KEY_E),
    ("KeyF", KEY_F), ("KeyG", KEY_G), ("KeyH", KEY_H), ("KeyI", KEY_I), ("KeyJ", KEY_J),
    ("KeyK", KEY_K), ("KeyL", KEY_L), ("KeyM", KEY_M), ("KeyN", KEY_N), ("KeyO", KEY_O),
    ("KeyP", KEY_P), ("KeyQ", KEY_Q), ("KeyR", KEY_R), ("KeyS", KEY_S), ("KeyT", KEY_T),
    ("KeyU", KEY_U), ("KeyV", KEY_V), ("KeyW", KEY_W), ("KeyX", KEY_X), ("KeyY", KEY_Y),
    ("KeyZ", KEY_Z),
    ("Digit1", KEY_1), ("Digit2", KEY_2), ("Digit3", KEY_3), ("Digit4", KEY_4),
    ("Digit5", KEY_5), ("Digit6", KEY_6), ("Digit7", KEY_7), ("Digit8", KEY_8),
    ("Digit9", KEY_9), ("Digit0", KEY_0),
    ("Minus", KEY_MINUS), ("Equal", KEY_EQUAL), ("BracketLeft", KEY_LEFTBRACE),
    ("BracketRight", KEY_RIGHTBRACE), ("Backslash", KEY_BACKSLASH), ("Semicolon", KEY_SEMICOLON),
    ("Quote", KEY_APOSTROPHE), ("Backquote", KEY_GRAVE), ("Comma", KEY_COMMA),
    ("Period", KEY_DOT), ("Slash", KEY_SLASH),
    ("IntlBackslash", KEY_102ND), ("IntlRo", KEY_RO), ("IntlYen", KEY_YEN),
    ("Enter", KEY_ENTER), ("Tab", KEY_TAB), ("Space", KEY_SPACE),
    ("Backspace", KEY_BACKSPACE), ("Escape", KEY_ESC),
    ("ShiftLeft", KEY_LEFTSHIFT), ("ShiftRight", KEY_RIGHTSHIFT),
    ("ControlLeft", KEY_LEFTCTRL), ("ControlRight", KEY_RIGHTCTRL),
    ("AltLeft", KEY_LEFTALT), ("AltRight", KEY_RIGHTALT),
    ("MetaLeft", KEY_LEFTMETA), ("MetaRight", KEY_RIGHTMETA), ("CapsLock", KEY_CAPSLOCK),
    ("F1", KEY_F1), ("F2", KEY_F2), ("F3", KEY_F3), ("F4", KEY_F4), ("F5", KEY_F5),
    ("F6", KEY_F6), ("F7", KEY_F7), ("F8", KEY_F8), ("F9", KEY_F9), ("F10", KEY_F10),
    ("F11", KEY_F11), ("F12", KEY_F12), ("F13", KEY_F13), ("F14", KEY_F14), ("F15", KEY_F15),
    ("F16", KEY_F16), ("F17", KEY_F17), ("F18", KEY_F18), ("F19", KEY_F19), ("F20", KEY_F20),
    ("F21", KEY_F21), ("F22", KEY_F22), ("F23", KEY_F23), ("F24", KEY_F24),
    ("Insert", KEY_INSERT), ("Delete", KEY_DELETE), ("Home", KEY_HOME), ("End", KEY_END),
    ("PageUp", KEY_PAGEUP), ("PageDown", KEY_PAGEDOWN), ("Help", KEY_HELP),
    ("ArrowUp", KEY_UP), ("ArrowDown", KEY_DOWN), ("ArrowLeft", KEY_LEFT),
    ("ArrowRight", KEY_RIGHT),
    ("PrintScreen", KEY_SYSRQ), ("ScrollLock", KEY_SCROLLLOCK), ("Pause", KEY_PAUSE),
    ("ContextMenu", KEY_COMPOSE), ("Power", KEY_POWER), ("Sleep", KEY_SLEEP),
    ("WakeUp", KEY_WAKEUP),
    ("NumLock", KEY_NUMLOCK), ("Numpad0", KEY_KP0), ("Numpad1", KEY_KP1), ("Numpad2", KEY_KP2),
    ("Numpad3", KEY_KP3), ("Numpad4", KEY_KP4), ("Numpad5", KEY_KP5), ("Numpad6", KEY_KP6),
    ("Numpad7", KEY_KP7), ("Numpad8", KEY_KP8), ("Numpad9", KEY_KP9),
    ("NumpadAdd", KEY_KPPLUS), ("NumpadSubtract", KEY_KPMINUS),
    ("NumpadMultiply", KEY_KPASTERISK), ("NumpadDivide", KEY_KPSLASH),
    ("NumpadDecimal", KEY_KPDOT), ("NumpadEnter", KEY_KPENTER), ("NumpadEqual", KEY_KPEQUAL),
    ("NumpadComma", KEY_KPCOMMA),
    ("Convert", KEY_HENKAN), ("NonConvert", KEY_MUHENKAN), ("KanaMode", KEY_KATAKANAHIRAGANA),
    ("Lang1", KEY_HANGEUL), ("Lang2", KEY_HANJA), ("Lang3", KEY_KATAKANA),
    ("Lang4", KEY_HIRAGANA), ("Lang5", KEY_ZENKAKUHANKAKU),
    ("AudioVolumeMute", KEY_MUTE), ("AudioVolumeDown", KEY_VOLUMEDOWN),
    ("AudioVolumeUp", KEY_VOLUMEUP), ("MediaPlayPause", KEY_PLAYPAUSE), ("MediaStop", KEY_STOPCD),
    ("MediaTrackNext", KEY_NEXTSONG), ("MediaTrackPrevious", KEY_PREVIOUSSONG),
    ("MediaSelect", KEY_MEDIA), ("Eject", KEY_EJECTCD),
    ("BrowserBack", KEY_BACK), ("BrowserForward", KEY_FORWARD), ("BrowserRefresh", KEY_REFRESH),
    ("BrowserStop", KEY_STOP), ("BrowserSearch", KEY_SEARCH), ("BrowserHome", KEY_HOMEPAGE),
    ("BrowserFavorites", KEY_BOOKMARKS), ("LaunchMail", KEY_MAIL), ("LaunchApp1", KEY_COMPUTER),
    ("LaunchApp2", KEY_CALC),
    ("Cut", KEY_CUT), ("Copy", KEY_COPY), ("Paste", KEY_PASTE), ("Undo", KEY_UNDO),
    ("Again", KEY_AGAIN), ("Find", KEY_FIND), ("Open", KEY_OPEN), ("Props", KEY_PROPS),
];

/// Key codes of the letters a to z.
///
/// WHY letters go by what was typed and not by position: the keymap of the
/// programs is a fixed US layout. On AZERTY the key labeled W sits at the US
/// position of Z, so Ctrl+W would arrive as Ctrl+Z. Digits and punctuation
/// stay positional, because their value depends on Shift and on the layout.
const BY_LETTER: [u16; 26] = [
    KEY_A, KEY_B, KEY_C, KEY_D, KEY_E, KEY_F, KEY_G, KEY_H, KEY_I, KEY_J, KEY_K, KEY_L, KEY_M,
    KEY_N, KEY_O, KEY_P, KEY_Q, KEY_R, KEY_S, KEY_T, KEY_U, KEY_V, KEY_W, KEY_X, KEY_Y, KEY_Z,
];

fn key_at(code: &str) -> Option<u16> {
    BY_POSITION.iter().find(|(name, _)| *name == code).map(|(_, key)| *key)
}

/// The key a value names when the event has no position (a virtual keyboard):
/// a letter, or a key whose value and position have the same name.
fn key_of(code: &str, value: &str) -> Option<u16> {
    let letter = match value.as_bytes() {
        [letter] if letter.is_ascii_alphabetic() => {
            Some(BY_LETTER[usize::from(letter.to_ascii_lowercase() - b'a')])
        }
        _ => None,
    };
    letter
        .or_else(|| key_at(code))
        .or_else(|| if code.is_empty() { key_at(value) } else { None })
}

/// A modifier follows what the operating system says a key IS, not where it
/// sits. With Caps Lock remapped to Control the position is still "CapsLock",
/// and Control shows as the key's value, or only as a flag on the keys pressed
/// with it.
struct Modifier {
    value: &'static str,
    flag: u32,
    left: (&'static str, u16),
    right: (&'static str, u16),
}

const CTRL: usize = 0;
const SHIFT: usize = 1;
const META: usize = 3;
const MODIFIERS: [Modifier; 4] = [
    Modifier {
        value: "Control",
        flag: wire::KEY_CTRL,
        left: ("ControlLeft", KEY_LEFTCTRL),
        right: ("ControlRight", KEY_RIGHTCTRL),
    },
    Modifier {
        value: "Shift",
        flag: wire::KEY_SHIFT,
        left: ("ShiftLeft", KEY_LEFTSHIFT),
        right: ("ShiftRight", KEY_RIGHTSHIFT),
    },
    Modifier {
        value: "Alt",
        flag: wire::KEY_ALT,
        left: ("AltLeft", KEY_LEFTALT),
        right: ("AltRight", KEY_RIGHTALT),
    },
    Modifier {
        value: "Meta",
        flag: wire::KEY_META,
        left: ("MetaLeft", KEY_LEFTMETA),
        right: ("MetaRight", KEY_RIGHTMETA),
    },
];

fn is_modifier(key: u16) -> bool {
    MODIFIERS.iter().any(|modifier| key == modifier.left.1 || key == modifier.right.1)
}

/// The modifier an event's key is. The side is the position's when position
/// and meaning agree, else left.
fn modifier_of(code: &str, value: &str) -> Option<(usize, u16)> {
    let index = MODIFIERS.iter().position(|modifier| modifier.value == value)?;
    let Modifier { left, right, .. } = &MODIFIERS[index];
    Some((index, if code == right.0 { right.1 } else { left.1 }))
}

/// The modifier and the key that programs know for copy, cut and paste.
///
/// WHY not Ctrl with the letter: in a terminal Ctrl+C interrupts the program.
/// GTK, Qt and foot (as our desktops configure it) know these three, so nobody
/// has to know which program has the keyboard.
fn clipboard_keys(letter: u16) -> Option<(usize, u16)> {
    match letter {
        KEY_C => Some((CTRL, KEY_INSERT)),
        KEY_X => Some((SHIFT, KEY_DELETE)),
        KEY_V => Some((SHIFT, KEY_INSERT)),
        _ => None,
    }
}

/// What the keyboard sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// `value` as in `EV_KEY`: 1 press, 2 repeat, 0 release. `text` is the
    /// character the user typed with it.
    Key { key: u16, value: i32, text: Option<char> },
    /// Everything since the last one happened at once (`SYN_REPORT`).
    Report,
}

fn press(key: u16) -> Signal {
    Signal::Key { key, value: 1, text: None }
}

fn release(key: u16) -> Signal {
    Signal::Key { key, value: 0, text: None }
}

struct HeldKey {
    /// The position, which stays the same from press to release even if the
    /// layout or a modifier changes the value.
    code: String,
    /// `None` if the guest got another chord for it, which is over already: the
    /// guest hears nothing more of this key until it is pressed again.
    key: Option<u16>,
    /// Pressed while Meta was down.
    ///
    /// macOS sends no release for a key let go while Cmd is held. After Cmd+V
    /// the guest would hold V forever, and libinput drops a press of a key it
    /// believes is down. Meta's own release is the only sign, so these keys
    /// are released with it. Where a real release comes later the guest sees
    /// a second one, which evdev readers ignore.
    under_meta: bool,
}

/// Keys held back while the host pastes, so that "paste, Enter" cannot run a
/// line before its text arrives.
struct Paste {
    /// The key of the chord that pastes: V, or what the guest gets for it.
    chord: u16,
    held_back: Vec<Signal>,
}

#[derive(Default)]
struct Keyboard {
    keys: Vec<HeldKey>,
    /// Modifiers the guest holds down, with the key that was pressed for each.
    modifiers: [Option<u16>; MODIFIERS.len()],
    paste: Option<Paste>,
}

impl Keyboard {
    fn key(&mut self, flags: u32, code: &str, value: &str) -> Vec<Signal> {
        let mut out = Vec::new();
        let owned = flags & wire::KEY_OUTSIDE == 0;
        let down = flags & wire::KEY_DOWN != 0;
        let repeat = flags & wire::KEY_REPEAT != 0;
        if down && !owned {
            return out;
        }
        if let Some((index, key)) = modifier_of(code, value) {
            if down {
                out.push(Signal::Key { key, value: if repeat { 2 } else { 1 }, text: None });
                self.modifiers[index] = Some(key);
            } else {
                if !owned && self.modifiers[index].is_none() {
                    return out;
                }
                self.release_modifier(index, key, &mut out);
            }
            out.push(Signal::Report);
            return self.deliver(out);
        }
        // A Caps Lock that did not engage is a remapped key. Its meaning shows
        // on the next key; sent as it is, it would turn on upper case.
        if down && value == "CapsLock" && flags & wire::KEY_CAPS_LOCK_OFF != 0 {
            return out;
        }
        let held = self.keys.iter().position(|held| held.code == code);
        if !owned && held.is_none() {
            return out;
        }
        let pressed = down && !repeat;
        if let Some(index) = held && self.keys[index].key.is_none() {
            if !repeat {
                self.keys.remove(index);
            }
            if !pressed {
                if owned {
                    self.sync_modifiers(flags, &mut out);
                }
                if !out.is_empty() {
                    out.push(Signal::Report);
                }
                return self.deliver(out);
            }
        }
        let held = self.keys.iter().position(|held| held.code == code);
        let Some(key) = held.and_then(|index| self.keys[index].key).or_else(|| key_of(code, value))
        else {
            return out;
        };
        let clipboard = if pressed && flags & wire::KEY_CLIPBOARD_CHORD != 0 { clipboard_keys(key) } else { None };
        if down && flags & wire::KEY_PASTE_CHORD != 0 && self.paste.is_none() {
            let chord = clipboard.map_or(key, |(_, key)| key);
            self.paste = Some(Paste { chord, held_back: Vec::new() });
        }
        if !down && let Some(index) = held {
            self.keys.remove(index);
        }
        if owned {
            self.sync_modifiers(flags, &mut out);
        }
        // The release of Meta took the keys pressed under it out of the list.
        let held = self.keys.iter().position(|held| held.code == code);
        if let Some((modifier, key)) = clipboard {
            if let Some(index) = held {
                out.extend(self.keys.remove(index).key.map(release));
            }
            self.press_without_meta(MODIFIERS[modifier].left.1, key, &mut out);
            self.keys.push(HeldKey { code: code.into(), key: None, under_meta: false });
        } else if down {
            let mut characters = value.chars();
            let text = characters.next().filter(|_| characters.next().is_none());
            let value = if repeat && held.is_some() { 2 } else { 1 };
            out.push(Signal::Key { key, value, text });
            let under_meta = self.modifiers[META].is_some();
            match held {
                Some(index) => self.keys[index].under_meta |= under_meta,
                None => self.keys.push(HeldKey { code: code.into(), key: Some(key), under_meta }),
            }
        } else {
            out.push(release(key));
        }
        out.push(Signal::Report);
        self.deliver(out)
    }

    /// Hold down exactly the modifiers the event's flags name. They are the
    /// operating system's word: this covers a remapped key that never sent a
    /// press of its own, and a release made while another window had focus.
    fn sync_modifiers(&mut self, flags: u32, out: &mut Vec<Signal>) {
        if flags & wire::KEY_MODIFIERS_KNOWN == 0 {
            return;
        }
        for (index, modifier) in MODIFIERS.iter().enumerate() {
            match (flags & modifier.flag != 0, self.modifiers[index]) {
                (true, None) => {
                    out.push(press(modifier.left.1));
                    self.modifiers[index] = Some(modifier.left.1);
                }
                (false, Some(key)) => self.release_modifier(index, key, out),
                _ => {}
            }
        }
    }

    /// Press and release `key` with `modifier` and nothing else. Meta is up in
    /// the meantime. The modifier goes down before Meta goes up, so that no
    /// desktop takes this for a press of Meta alone.
    fn press_without_meta(&mut self, modifier: u16, key: u16, out: &mut Vec<Signal>) {
        let meta = self.modifiers[META];
        out.push(press(modifier));
        out.extend(meta.map(release));
        out.extend([Signal::Report, press(key), Signal::Report, release(key), Signal::Report]);
        out.extend(meta.map(press));
        out.push(release(modifier));
    }

    fn release_modifier(&mut self, index: usize, key: u16, out: &mut Vec<Signal>) {
        if index == META {
            self.keys.retain(|held| {
                if held.under_meta {
                    out.extend(held.key.map(release));
                }
                !held.under_meta
            });
        }
        out.push(release(self.modifiers[index].take().unwrap_or(key)));
    }

    fn modifiers(&mut self, flags: u32) -> Vec<Signal> {
        let mut out = Vec::new();
        self.sync_modifiers(flags, &mut out);
        if !out.is_empty() {
            out.push(Signal::Report);
        }
        self.deliver(out)
    }

    fn deliver(&mut self, signals: Vec<Signal>) -> Vec<Signal> {
        match &mut self.paste {
            Some(paste) => {
                paste.held_back.extend(signals);
                Vec::new()
            }
            None => signals,
        }
    }

    /// Let go of the keys held back. If the paste failed, the chord and every
    /// key pressed since are dropped: "Enter" after a text that never came
    /// could run half a command. Modifiers still go through, so the guest's
    /// view of them stays true, and so do releases of keys pressed earlier.
    fn end_paste(&mut self, pasted: bool) -> Vec<Signal> {
        let Some(paste) = self.paste.take() else { return Vec::new() };
        if pasted {
            return paste.held_back;
        }
        let mut dropped: Vec<u16> = alloc::vec![paste.chord];
        let mut kept = Vec::new();
        for signal in paste.held_back {
            match signal {
                Signal::Key { key, value: 1, .. } if !is_modifier(key) => dropped.push(key),
                Signal::Key { key, .. } if !is_modifier(key) && dropped.contains(&key) => {}
                Signal::Report if matches!(kept.last(), None | Some(Signal::Report)) => {}
                signal => kept.push(signal),
            }
        }
        self.keys.retain(|held| held.key.is_none_or(|key| !dropped.contains(&key)));
        kept
    }

    /// The host's window lost the keyboard: release what the guest has seen
    /// pressed, ordinary keys before their modifiers.
    fn release_all(&mut self, mut pressed: Vec<u16>) -> Vec<Signal> {
        *self = Self::default();
        pressed.sort_by_key(|key| is_modifier(*key));
        let mut out: Vec<_> = pressed.into_iter().map(release).collect();
        if !out.is_empty() {
            out.push(Signal::Report);
        }
        out
    }
}

struct GlobalKeyboard(UnsafeCell<Option<Keyboard>>);
// SAFETY: the kernel is entered by one caller at a time.
unsafe impl Sync for GlobalKeyboard {}
static KEYBOARD: GlobalKeyboard = GlobalKeyboard(UnsafeCell::new(None));

/// Take one record. Returns false if it is not one of the keyboard's.
pub(super) fn report(table: &mut ProcessTable, record: &wire::Record, tv_sec: i64, tv_usec: i32) -> bool {
    // SAFETY: see `GlobalKeyboard`.
    let keyboard = unsafe { &mut *KEYBOARD.0.get() }.get_or_insert_default();
    // Without an agent there is nothing to share, and the keys are the desktop's.
    let unused = if crate::clipboard::has_agent() { 0 } else { wire::KEY_CLIPBOARD_CHORD };
    let signals = match record.kind {
        wire::KIND_KEY => keyboard.key(record.flags & !unused, record.text, record.more_text),
        wire::KIND_MODIFIERS => keyboard.modifiers(record.flags),
        wire::KIND_PASTE_END => keyboard.end_paste(record.flags & wire::PASTE_DONE != 0),
        wire::KIND_KEYBOARD_LOST => keyboard.release_all(super::pressed_keys(0)),
        _ => return false,
    };
    for signal in signals {
        match signal {
            Signal::Key { key, value, text } => {
                super::dispatch::push_event(0, EV_KEY, key, value, tv_sec, tv_usec);
                super::console::key(table, key, value, text);
            }
            Signal::Report => {
                super::dispatch::push_event(0, EV_SYN, SYN_REPORT, 0, tv_sec, tv_usec);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWN: u32 = wire::KEY_DOWN | wire::KEY_MODIFIERS_KNOWN;
    const UP: u32 = wire::KEY_MODIFIERS_KNOWN;
    const CTRL: u32 = wire::KEY_CTRL;
    const META: u32 = wire::KEY_META;
    const CHORD: u32 = wire::KEY_PASTE_CHORD;
    const SHARED: u32 = wire::KEY_CLIPBOARD_CHORD;

    /// The `(key, value)` pairs of `signals`, which must be whole reports.
    fn keys(signals: Vec<Signal>) -> Vec<(u16, i32)> {
        assert!(matches!(signals.last(), None | Some(Signal::Report)));
        signals
            .iter()
            .filter_map(|signal| match signal {
                Signal::Key { key, value, .. } => Some((*key, *value)),
                Signal::Report => None,
            })
            .collect()
    }

    #[test]
    fn a_letter_goes_by_its_value_and_the_rest_by_position() {
        let mut keyboard = Keyboard::default();
        // The key labeled W on AZERTY.
        assert_eq!(keys(keyboard.key(DOWN, "KeyZ", "w")), [(KEY_W, 1)]);
        assert_eq!(keys(keyboard.key(UP, "KeyZ", "w")), [(KEY_W, 0)]);
        assert_eq!(keys(keyboard.key(DOWN, "Digit1", "&")), [(KEY_1, 1)]);
        assert_eq!(keys(keyboard.key(DOWN, "KeyA", "å")), [(KEY_A, 1)]);
        assert_eq!(keys(keyboard.key(DOWN, "Numpad4", "ArrowLeft")), [(KEY_KP4, 1)]);
        // A virtual keyboard names no position.
        assert_eq!(keys(keyboard.key(DOWN, "", "Enter")), [(KEY_ENTER, 1)]);
        assert_eq!(keys(keyboard.key(DOWN, "NoSuchKey", "Dead")), []);
    }

    #[test]
    fn every_position_names_a_key_the_device_has() {
        for (index, (name, key)) in BY_POSITION.iter().enumerate() {
            assert!((1..=KEY_MICMUTE).contains(key), "{name}");
            assert!(name.len() <= wire::MAX_TEXT_BYTES);
            assert!(!BY_POSITION[..index].iter().any(|other| other.0 == *name || other.1 == *key), "{name}");
        }
    }

    #[test]
    fn a_repeat_is_2_only_for_a_key_that_is_down() {
        let mut keyboard = Keyboard::default();
        let repeat = DOWN | wire::KEY_REPEAT;
        assert_eq!(keys(keyboard.key(repeat, "Space", " ")), [(KEY_SPACE, 1)]);
        assert_eq!(keys(keyboard.key(repeat, "Space", " ")), [(KEY_SPACE, 2)]);
    }

    #[test]
    fn a_release_names_the_key_that_went_down() {
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN, "KeyZ", "w");
        // The layout changed in between.
        assert_eq!(keys(keyboard.key(UP, "KeyZ", "z")), [(KEY_W, 0)]);
    }

    #[test]
    fn a_remapped_caps_lock_is_what_the_system_says() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keys(keyboard.key(DOWN | CTRL, "CapsLock", "Control")), [(KEY_LEFTCTRL, 1)]);
        assert_eq!(keys(keyboard.key(UP, "CapsLock", "Control")), [(KEY_LEFTCTRL, 0)]);
        // Or it only shows as a flag on the next key.
        assert_eq!(keys(keyboard.key(DOWN | wire::KEY_CAPS_LOCK_OFF, "CapsLock", "CapsLock")), []);
        assert_eq!(keys(keyboard.key(DOWN | CTRL, "Space", " ")), [(KEY_LEFTCTRL, 1), (KEY_SPACE, 1)]);
        assert_eq!(keys(keyboard.key(UP | CTRL, "Space", " ")), [(KEY_SPACE, 0)]);
        assert_eq!(keys(keyboard.key(DOWN, "KeyA", "a")), [(KEY_LEFTCTRL, 0), (KEY_A, 1)]);
        // One that engaged is Caps Lock.
        assert_eq!(keys(keyboard.key(DOWN, "CapsLock", "CapsLock")), [(KEY_CAPSLOCK, 1)]);
    }

    #[test]
    fn a_modifier_keeps_its_side() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keys(keyboard.key(DOWN | CTRL, "ControlRight", "Control")), [(KEY_RIGHTCTRL, 1)]);
        assert_eq!(keys(keyboard.key(UP, "KeyQ", "q")), [(KEY_RIGHTCTRL, 0), (KEY_Q, 0)]);
    }

    #[test]
    fn a_pointer_press_brings_modifiers_up_to_date() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keys(keyboard.modifiers(UP | CTRL)), [(KEY_LEFTCTRL, 1)]);
        assert_eq!(keyboard.modifiers(UP | CTRL), []);
        assert_eq!(keyboard.modifiers(0), []);
        assert_eq!(keys(keyboard.modifiers(UP)), [(KEY_LEFTCTRL, 0)]);
    }

    #[test]
    fn keys_pressed_under_meta_end_with_it() {
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN, "KeyA", "a");
        keyboard.key(DOWN | META, "MetaLeft", "Meta");
        keyboard.key(DOWN | META, "KeyC", "c");
        keyboard.key(DOWN | META, "KeyX", "x");
        keyboard.key(UP | META, "KeyX", "x");
        assert_eq!(keys(keyboard.key(UP, "MetaLeft", "Meta")), [(KEY_C, 0), (KEY_LEFTMETA, 0)]);
        // The same when Meta's release shows only in the flags.
        keyboard.key(DOWN | META, "KeyV", "v");
        assert_eq!(
            keys(keyboard.key(DOWN, "KeyB", "b")),
            [(KEY_V, 0), (KEY_LEFTMETA, 0), (KEY_B, 1)]
        );
    }

    #[test]
    fn a_key_outlives_a_release_of_meta_that_only_its_flags_tell() {
        let repeat = DOWN | wire::KEY_REPEAT;
        // The key goes on repeating: for the guest it is pressed again.
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN | META, "KeyA", "a");
        assert_eq!(keys(keyboard.key(repeat, "KeyA", "a")), [(KEY_A, 0), (KEY_LEFTMETA, 0), (KEY_A, 1)]);
        assert_eq!(keys(keyboard.key(repeat, "KeyA", "a")), [(KEY_A, 2)]);
        // It is pressed again. A Mac did not tell of its first release.
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN | META, "KeyA", "a");
        assert_eq!(keys(keyboard.key(DOWN, "KeyA", "a")), [(KEY_A, 0), (KEY_LEFTMETA, 0), (KEY_A, 1)]);
        assert_eq!(keys(keyboard.key(UP, "KeyA", "a")), [(KEY_A, 0)]);
    }

    /// Whatever a host reports, in whatever order, the kernel goes on, and the
    /// guest hears of a repeat only for a key that it holds.
    #[test]
    fn no_order_of_events_stops_the_keyboard() {
        const KEYS: [(&str, &str); 8] = [
            ("KeyC", "c"), ("KeyV", "v"), ("KeyX", "X"), ("ArrowUp", "ArrowUp"), ("", "a"),
            ("MetaLeft", "Meta"), ("ShiftRight", "Shift"), ("CapsLock", "CapsLock"),
        ];
        let mut keyboard = Keyboard::default();
        let mut held: Vec<u16> = Vec::new();
        let mut seed = 1_u64;
        for _ in 0..200_000 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let random = (seed >> 33) as u32;
            let (code, value) = KEYS[(random >> 16) as usize % KEYS.len()];
            let signals = match random % 64 {
                0 => keyboard.end_paste(random & 64 != 0),
                1 => keyboard.release_all(held.clone()),
                2 | 3 => keyboard.modifiers(random >> 6 & 0x7ff),
                _ => keyboard.key(random >> 6 & 0x7ff, code, value),
            };
            for (key, value) in keys(signals) {
                assert!(value != 2 || is_modifier(key) || held.contains(&key), "{key} repeats");
                held.retain(|other| *other != key);
                if value != 0 {
                    held.push(key);
                }
            }
        }
    }

    #[test]
    fn outside_the_screen_only_a_held_key_is_released() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(DOWN | wire::KEY_OUTSIDE, "KeyA", "a"), []);
        assert_eq!(keyboard.key(UP | wire::KEY_OUTSIDE, "KeyA", "a"), []);
        assert_eq!(keyboard.key(UP | wire::KEY_OUTSIDE, "ShiftLeft", "Shift"), []);
        keyboard.key(DOWN | CTRL, "KeyA", "a");
        // Its flags say nothing about the guest.
        assert_eq!(keys(keyboard.key(UP | wire::KEY_OUTSIDE, "KeyA", "a")), [(KEY_A, 0)]);
        assert_eq!(
            keys(keyboard.key(UP | wire::KEY_OUTSIDE, "ControlLeft", "Control")),
            [(KEY_LEFTCTRL, 0)]
        );
    }

    fn paste(keyboard: &mut Keyboard) {
        assert_eq!(keys(keyboard.key(DOWN | META, "MetaLeft", "Meta")), [(KEY_LEFTMETA, 1)]);
        assert_eq!(keyboard.key(DOWN | META | CHORD, "KeyV", "v"), []);
    }

    #[test]
    fn keys_wait_behind_a_paste() {
        let mut keyboard = Keyboard::default();
        paste(&mut keyboard);
        assert_eq!(keyboard.key(UP | META, "KeyV", "v"), []);
        assert_eq!(keyboard.key(UP, "MetaLeft", "Meta"), []);
        assert_eq!(keyboard.key(DOWN, "Enter", "Enter"), []);
        assert_eq!(
            keys(keyboard.end_paste(true)),
            [(KEY_V, 1), (KEY_V, 0), (KEY_LEFTMETA, 0), (KEY_ENTER, 1)]
        );
        assert_eq!(keyboard.end_paste(true), []);
        assert_eq!(keys(keyboard.key(UP, "Enter", "Enter")), [(KEY_ENTER, 0)]);
    }

    #[test]
    fn a_failed_paste_drops_its_keys_and_keeps_modifiers_true() {
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN, "ArrowUp", "ArrowUp");
        paste(&mut keyboard);
        keyboard.key(DOWN | META, "Enter", "Enter");
        keyboard.key(UP | META, "Enter", "Enter");
        keyboard.key(UP | META, "ArrowUp", "ArrowUp");
        keyboard.key(UP, "MetaLeft", "Meta");
        assert_eq!(
            keyboard.end_paste(false),
            [release(KEY_UP), Signal::Report, release(KEY_LEFTMETA), Signal::Report]
        );
        // The guest never saw V go down.
        assert_eq!(keyboard.key(UP | wire::KEY_OUTSIDE, "KeyV", "v"), []);
    }

    /// What the guest gets for a chord with Meta: `modifier` and `key` alone.
    fn alone(modifier: u16, key: u16) -> Vec<(u16, i32)> {
        [(modifier, 1), (KEY_LEFTMETA, 0), (key, 1), (key, 0), (KEY_LEFTMETA, 1), (modifier, 0)].into()
    }

    #[test]
    fn the_hosts_clipboard_keys_become_those_that_programs_know() {
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN | META, "MetaLeft", "Meta");
        // Meta stays down throughout, and the Mac tells of no release.
        for (code, value, modifier, key) in [
            ("KeyC", "c", KEY_LEFTCTRL, KEY_INSERT),
            ("KeyC", "C", KEY_LEFTCTRL, KEY_INSERT),
            ("KeyX", "x", KEY_LEFTSHIFT, KEY_DELETE),
            ("KeyV", "v", KEY_LEFTSHIFT, KEY_INSERT),
            ("KeyC", "c", KEY_LEFTCTRL, KEY_INSERT),
        ] {
            assert_eq!(keys(keyboard.key(DOWN | META | SHARED, code, value)), alone(modifier, key));
        }
        assert_eq!(keys(keyboard.key(UP, "MetaLeft", "Meta")), [(KEY_LEFTMETA, 0)]);
    }

    #[test]
    fn programs_see_no_meta_with_the_clipboard_keys() {
        let mut keyboard = Keyboard::default();
        // Meta's press was lost, and the right one counts like the left one.
        assert_eq!(
            keyboard.key(DOWN | META | SHARED, "KeyC", "c"),
            [
                press(KEY_LEFTMETA),
                press(KEY_LEFTCTRL), release(KEY_LEFTMETA), Signal::Report,
                press(KEY_INSERT), Signal::Report,
                release(KEY_INSERT), Signal::Report,
                press(KEY_LEFTMETA), release(KEY_LEFTCTRL), Signal::Report,
            ]
        );
        keyboard.key(UP, "MetaLeft", "Meta");
        keyboard.key(DOWN | META, "MetaRight", "Meta");
        assert!(keys(keyboard.key(DOWN | META | SHARED, "KeyC", "c")).contains(&(KEY_RIGHTMETA, 0)));
        assert_eq!(keys(keyboard.key(UP, "MetaRight", "Meta")), [(KEY_RIGHTMETA, 0)]);
    }

    #[test]
    fn a_translated_key_says_nothing_more_until_it_is_pressed_again() {
        let mut keyboard = Keyboard::default();
        let repeat = DOWN | wire::KEY_REPEAT;
        keyboard.key(DOWN | META, "MetaLeft", "Meta");
        keyboard.key(DOWN | META | SHARED, "KeyV", "v");
        assert_eq!(keyboard.key(repeat | META | SHARED, "KeyV", "v"), []);
        // Meta is let go first, and the letter goes on repeating.
        assert_eq!(keys(keyboard.key(UP, "MetaLeft", "Meta")), [(KEY_LEFTMETA, 0)]);
        assert_eq!(keyboard.key(repeat, "KeyV", "v"), []);
        assert_eq!(keyboard.key(UP, "KeyV", "v"), []);
        assert_eq!(keys(keyboard.key(DOWN, "KeyV", "v")), [(KEY_V, 1)]);
        assert_eq!(keys(keyboard.key(UP, "KeyV", "v")), [(KEY_V, 0)]);
        // The release was lost, as it is while Meta is down on a Mac.
        keyboard.key(DOWN | META | SHARED, "KeyC", "c");
        assert_eq!(keys(keyboard.key(DOWN, "KeyC", "c")), [(KEY_LEFTMETA, 0), (KEY_C, 1)]);
        assert_eq!(keys(keyboard.key(UP, "KeyC", "c")), [(KEY_C, 0)]);
    }

    #[test]
    fn a_chord_that_the_host_does_not_name_stays_as_it_is() {
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN | META, "MetaLeft", "Meta");
        assert_eq!(keys(keyboard.key(DOWN | META, "KeyC", "c")), [(KEY_C, 1)]);
        keyboard.key(UP | META, "KeyC", "c");
        keyboard.key(DOWN | META | wire::KEY_SHIFT, "ShiftLeft", "Shift");
        assert_eq!(keys(keyboard.key(DOWN | META | wire::KEY_SHIFT, "KeyC", "C")), [(KEY_C, 1)]);
        // No other letter copies or pastes.
        assert_eq!(keys(keyboard.key(DOWN | META | SHARED, "KeyA", "a")), [(KEY_LEFTSHIFT, 0), (KEY_A, 1)]);
    }

    #[test]
    fn a_translated_paste_keeps_its_place() {
        let mut keyboard = Keyboard::default();
        keyboard.key(DOWN | META, "MetaLeft", "Meta");
        assert_eq!(keyboard.key(DOWN | META | CHORD | SHARED, "KeyV", "v"), []);
        assert_eq!(keyboard.key(UP, "MetaLeft", "Meta"), []);
        assert_eq!(keyboard.key(DOWN, "Enter", "Enter"), []);
        let mut expected = alone(KEY_LEFTSHIFT, KEY_INSERT);
        expected.extend([(KEY_LEFTMETA, 0), (KEY_ENTER, 1)]);
        assert_eq!(keys(keyboard.end_paste(true)), expected);
        keyboard.key(UP, "Enter", "Enter");
        // A paste that failed leaves only modifiers, which end as they are.
        keyboard.key(DOWN | META, "MetaLeft", "Meta");
        keyboard.key(DOWN | META | CHORD | SHARED, "KeyV", "v");
        keyboard.key(DOWN | META, "Enter", "Enter");
        assert_eq!(
            keys(keyboard.end_paste(false)),
            [(KEY_LEFTSHIFT, 1), (KEY_LEFTMETA, 0), (KEY_LEFTMETA, 1), (KEY_LEFTSHIFT, 0)]
        );
        assert_eq!(keyboard.key(UP | META, "KeyV", "v"), []);
        assert_eq!(keys(keyboard.key(DOWN | META | SHARED, "KeyC", "c")), alone(KEY_LEFTCTRL, KEY_INSERT));
    }

    #[test]
    fn losing_the_keyboard_releases_what_the_guest_saw() {
        let mut keyboard = Keyboard::default();
        paste(&mut keyboard);
        keyboard.key(DOWN | META, "Enter", "Enter");
        assert_eq!(
            keys(keyboard.release_all(alloc::vec![KEY_LEFTMETA, KEY_UP, KEY_RIGHTMETA])),
            [(KEY_UP, 0), (KEY_LEFTMETA, 0), (KEY_RIGHTMETA, 0)]
        );
        assert_eq!(keyboard.end_paste(true), []);
        // A repeat after that is a new press.
        let repeat = DOWN | wire::KEY_REPEAT;
        assert_eq!(keys(keyboard.key(repeat, "ArrowUp", "ArrowUp")), [(KEY_UP, 1)]);
    }

    #[test]
    fn a_key_carries_the_character_typed() {
        let mut keyboard = Keyboard::default();
        let text = |signals: Vec<Signal>| match signals[0] {
            Signal::Key { text, .. } => text,
            Signal::Report => panic!(),
        };
        assert_eq!(text(keyboard.key(DOWN, "Digit7", "è")), Some('è'));
        assert_eq!(text(keyboard.key(DOWN, "Enter", "Enter")), None);
        assert_eq!(text(keyboard.key(UP, "Digit7", "è")), None);
    }
}
