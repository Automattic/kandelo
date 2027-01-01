//! The keyboard side of a virtual terminal: what a key sends to the terminal
//! in front, by the mode a program chose with `KDSKBMODE`.
//!
//! The terminal in front is that of the program that owns `/dev/fb0`, which
//! draws over it. Without such a program no terminal is: the page's terminal
//! emulator already sends each terminal its own characters.

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use wasm_posix_shared::input::*;
use wasm_posix_shared::Errno;

use crate::process_table::{ProcessTable, FB0_OWNER};

/// `KDGKBMODE` and `KDSKBMODE` values, from `<sys/kd.h>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum KeyboardMode {
    /// PC scancodes, set 1.
    Raw = 0,
    /// Characters, one byte each.
    Xlate = 1,
    /// Key codes with a release bit.
    MediumRaw = 2,
    /// Characters in UTF-8.
    #[default]
    Unicode = 3,
    /// Nothing. The program reads the keyboard some other way.
    Off = 4,
}

impl KeyboardMode {
    pub fn from_ioctl(value: i32) -> Result<Self, Errno> {
        [Self::Raw, Self::Xlate, Self::MediumRaw, Self::Unicode, Self::Off]
            .into_iter()
            .find(|mode| *mode as i32 == value)
            .ok_or(Errno::EINVAL)
    }
}

/// The modifiers that change what a key types.
#[derive(Clone, Copy, Default)]
struct Held {
    ctrl: bool,
    alt: bool,
}

/// Send one `EV_KEY` event to the terminal in front.
pub fn key(
    table: &mut ProcessTable,
    host: &mut dyn crate::process::HostIO,
    key: u16,
    value: i32,
    text: Option<char>,
) {
    let Some(session) = u32::try_from(FB0_OWNER.load(Ordering::SeqCst))
        .ok()
        .and_then(|pid| table.get(pid))
        .map(|owner| owner.sid as i32)
        .filter(|session| *session > 0)
    else {
        return;
    };
    let Some((index, mode)) = (0..crate::pty::MAX_PTYS).find_map(|index| {
        let terminal = &crate::pty::get_pty(index)?.terminal;
        (terminal.session_id == session).then_some((index, terminal.keyboard_mode))
    }) else {
        return;
    };
    let pressed = super::pressed_keys(0);
    let held = Held {
        ctrl: pressed.contains(&KEY_LEFTCTRL) || pressed.contains(&KEY_RIGHTCTRL),
        alt: pressed.contains(&KEY_LEFTALT),
    };
    let _ = table.write_pty_input(host, index, &encode(mode, key, value, text, held));
}

fn encode(mode: KeyboardMode, key: u16, value: i32, text: Option<char>, held: Held) -> Vec<u8> {
    let release = if value == 0 { 0x80 } else { 0 };
    match mode {
        KeyboardMode::Off => Vec::new(),
        KeyboardMode::MediumRaw if key < 0x80 => alloc::vec![key as u8 | release],
        // A code that does not fit takes three bytes: 0, then seven bits each.
        KeyboardMode::MediumRaw => alloc::vec![release, (key >> 7) as u8 | 0x80, key as u8 | 0x80],
        KeyboardMode::Raw => scancodes(key, release),
        KeyboardMode::Xlate | KeyboardMode::Unicode if value == 0 => Vec::new(),
        KeyboardMode::Xlate | KeyboardMode::Unicode => {
            characters(mode == KeyboardMode::Unicode, key, text, held)
        }
    }
}

/// The scancodes a PC keyboard sends for a key. Up to `KEY_F12` they are the
/// key codes themselves. The keys a PC added later have a prefix.
fn scancodes(key: u16, release: u8) -> Vec<u8> {
    let extended = match key {
        KEY_PAUSE => return alloc::vec![0xe1, 0x1d | release, 0x45 | release],
        1..=KEY_F12 => return alloc::vec![key as u8 | release],
        KEY_KPENTER => 0x1c,
        KEY_RIGHTCTRL => 0x1d,
        KEY_KPSLASH => 0x35,
        KEY_SYSRQ => 0x37,
        KEY_RIGHTALT => 0x38,
        KEY_HOME => 0x47,
        KEY_UP => 0x48,
        KEY_PAGEUP => 0x49,
        KEY_LEFT => 0x4b,
        KEY_RIGHT => 0x4d,
        KEY_END => 0x4f,
        KEY_DOWN => 0x50,
        KEY_PAGEDOWN => 0x51,
        KEY_INSERT => 0x52,
        KEY_DELETE => 0x53,
        KEY_LEFTMETA => 0x5b,
        KEY_RIGHTMETA => 0x5c,
        KEY_COMPOSE => 0x5d,
        _ => return Vec::new(),
    };
    alloc::vec![0xe0, extended | release]
}

/// What a key types. Keys without a character send what xterm sends, because
/// an xterm is what these terminals are (`TERM`).
fn characters(utf8: bool, key: u16, text: Option<char>, held: Held) -> Vec<u8> {
    let mut out = Vec::new();
    if held.alt {
        out.push(0x1b);
    }
    let fixed: &[u8] = match (text, key) {
        (Some(character), _) => {
            match character {
                '@'..='~' if held.ctrl => out.push(character as u8 & 0x1f),
                ' ' if held.ctrl => out.push(0),
                _ if utf8 => {
                    out.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
                }
                '\0'..='\u{ff}' => out.push(character as u8),
                _ => return Vec::new(),
            }
            b""
        }
        (None, KEY_ENTER | KEY_KPENTER) => b"\r",
        (None, KEY_TAB) => b"\t",
        (None, KEY_BACKSPACE) => b"\x7f",
        (None, KEY_ESC) => b"\x1b",
        (None, KEY_UP) => b"\x1b[A",
        (None, KEY_DOWN) => b"\x1b[B",
        (None, KEY_RIGHT) => b"\x1b[C",
        (None, KEY_LEFT) => b"\x1b[D",
        (None, KEY_HOME) => b"\x1b[H",
        (None, KEY_END) => b"\x1b[F",
        (None, KEY_INSERT) => b"\x1b[2~",
        (None, KEY_DELETE) => b"\x1b[3~",
        (None, KEY_PAGEUP) => b"\x1b[5~",
        (None, KEY_PAGEDOWN) => b"\x1b[6~",
        (None, KEY_F1) => b"\x1bOP",
        (None, KEY_F2) => b"\x1bOQ",
        (None, KEY_F3) => b"\x1bOR",
        (None, KEY_F4) => b"\x1bOS",
        (None, KEY_F5) => b"\x1b[15~",
        (None, KEY_F6) => b"\x1b[17~",
        (None, KEY_F7) => b"\x1b[18~",
        (None, KEY_F8) => b"\x1b[19~",
        (None, KEY_F9) => b"\x1b[20~",
        (None, KEY_F10) => b"\x1b[21~",
        (None, KEY_F11) => b"\x1b[23~",
        (None, KEY_F12) => b"\x1b[24~",
        _ => return Vec::new(),
    };
    out.extend_from_slice(fixed);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::NoopHost;
    use KeyboardMode::*;

    const NONE: Held = Held { ctrl: false, alt: false };

    #[test]
    fn a_mode_is_one_of_the_five() {
        for value in 0..=4 {
            assert_eq!(KeyboardMode::from_ioctl(value).unwrap() as i32, value);
        }
        assert_eq!(KeyboardMode::from_ioctl(5), Err(Errno::EINVAL));
        assert_eq!(KeyboardMode::from_ioctl(-1), Err(Errno::EINVAL));
    }

    #[test]
    fn medium_raw_sends_key_codes_with_a_release_bit() {
        assert_eq!(encode(MediumRaw, KEY_W, 1, Some('w'), NONE), [17]);
        assert_eq!(encode(MediumRaw, KEY_W, 2, Some('w'), NONE), [17]);
        assert_eq!(encode(MediumRaw, KEY_W, 0, None, NONE), [0x91]);
        assert_eq!(encode(MediumRaw, KEY_PLAYPAUSE, 1, None, NONE), [0, 0x81, 0xa4]);
        assert_eq!(encode(MediumRaw, KEY_PLAYPAUSE, 0, None, NONE), [0x80, 0x81, 0xa4]);
    }

    #[test]
    fn raw_sends_scancodes() {
        assert_eq!(encode(Raw, KEY_W, 0, None, NONE), [0x91]);
        assert_eq!(encode(Raw, KEY_UP, 1, None, NONE), [0xe0, 0x48]);
        assert_eq!(encode(Raw, KEY_UP, 0, None, NONE), [0xe0, 0xc8]);
        assert_eq!(encode(Raw, KEY_PAUSE, 1, None, NONE), [0xe1, 0x1d, 0x45]);
        assert_eq!(encode(Raw, KEY_PLAYPAUSE, 1, None, NONE), b"");
    }

    #[test]
    fn characters_come_from_presses_only() {
        let ctrl = Held { ctrl: true, alt: false };
        let alt = Held { ctrl: false, alt: true };
        assert_eq!(encode(Unicode, KEY_7, 1, Some('è'), NONE), "è".as_bytes());
        assert_eq!(encode(Xlate, KEY_7, 1, Some('è'), NONE), [0xe8]);
        assert_eq!(encode(Xlate, KEY_7, 1, Some('€'), NONE), b"");
        assert_eq!(encode(Unicode, KEY_7, 0, None, NONE), b"");
        assert_eq!(encode(Unicode, KEY_C, 1, Some('c'), ctrl), [3]);
        assert_eq!(encode(Unicode, KEY_SPACE, 1, Some(' '), ctrl), [0]);
        assert_eq!(encode(Unicode, KEY_B, 1, Some('b'), alt), [0x1b, b'b']);
        assert_eq!(encode(Unicode, KEY_UP, 2, None, NONE), b"\x1b[A");
        assert_eq!(encode(Unicode, KEY_LEFTSHIFT, 1, None, NONE), b"");
        assert_eq!(encode(Off, KEY_A, 1, Some('a'), NONE), b"");
    }

    /// A key reaches the terminal of the program that owns the framebuffer,
    /// and goes through its line discipline like any other input.
    #[test]
    fn a_key_goes_to_the_terminal_of_the_framebuffer_owner() {
        let _device = crate::framebuffer::lock_device_for_test();
        let _ptys = crate::pty::test_table_lock();
        let index = crate::pty::alloc_pty(0, 0).unwrap();
        let pty = crate::pty::get_pty(index).unwrap();
        pty.terminal.session_id = 70;
        pty.terminal.c_lflag &= !(crate::terminal::ICANON | crate::terminal::ECHO | crate::terminal::ISIG);
        let mut table = ProcessTable::new();
        let mut owner = crate::process::Process::new(71);
        owner.sid = 70;
        table.processes.insert(71, owner);
        let mut read = || {
            let mut bytes = [0; 8];
            let count = crate::pty::get_pty(index).unwrap().slave_read(&mut bytes);
            bytes[..count].to_vec()
        };

        key(&mut table, &mut NoopHost, KEY_A, 1, Some('a'));
        assert_eq!(read(), b"");
        FB0_OWNER.store(71, Ordering::SeqCst);
        key(&mut table, &mut NoopHost, KEY_A, 1, Some('a'));
        key(&mut table, &mut NoopHost, KEY_A, 0, None);
        assert_eq!(read(), b"a");
        crate::pty::get_pty(index).unwrap().terminal.keyboard_mode = MediumRaw;
        key(&mut table, &mut NoopHost, KEY_A, 1, Some('a'));
        key(&mut table, &mut NoopHost, KEY_A, 0, None);
        assert_eq!(read(), [30, 0x9e]);
        crate::pty::free_pty(index);
    }
}
