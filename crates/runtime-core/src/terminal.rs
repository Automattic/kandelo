extern crate alloc;

use alloc::vec::Vec;

/// Terminal attribute flags (c_lflag)
pub const ECHO: u32 = 0o0010;
pub const ECHOE: u32 = 0o0020;
pub const ECHOK: u32 = 0o0040;
pub const ECHONL: u32 = 0o0100;
pub const ICANON: u32 = 0o0002;
pub const ISIG: u32 = 0o0001;
pub const IEXTEN: u32 = 0o100000;
pub const TOSTOP: u32 = 0o0400;
pub const NOFLSH: u32 = 0o0200;
pub const ECHOCTL: u32 = 0o1000;

/// Terminal attribute flags (c_iflag)
pub const ICRNL: u32 = 0o0400;
pub const INLCR: u32 = 0o0100;
pub const IGNCR: u32 = 0o0200;
pub const IXON: u32 = 0o2000;
pub const IXOFF: u32 = 0o10000;
pub const IXANY: u32 = 0o4000;
pub const IMAXBEL: u32 = 0o20000;

/// Terminal attribute flags (c_oflag)
pub const OPOST: u32 = 0o0001;
pub const ONLCR: u32 = 0o0004;

/// Terminal attribute flags (c_cflag)
pub const CS8: u32 = 0o0060;
pub const CREAD: u32 = 0o0200;
pub const HUPCL: u32 = 0o2000;

/// Control character indices
pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VTIME: usize = 5;
pub const VMIN: usize = 6;
pub const VSTART: usize = 8;
pub const VSTOP: usize = 9;
pub const VSUSP: usize = 10;
pub const VEOL: usize = 11;
pub const NCCS: usize = 32;

/// tcsetattr action constants
pub const TCSANOW: u32 = 0;
pub const TCSADRAIN: u32 = 1;
pub const TCSAFLUSH: u32 = 2;

// WHY: these values also select host scratch direction and capacity. Re-export
// the shared contract instead of maintaining a kernel-only mirror.
pub use wasm_posix_shared::ioctl_contract::{
    TCGETS, TCSETS, TCSETSF, TCSETSW, TCFLSH, TCSBRK, TIOCGPGRP, TIOCGPTN, TIOCGSID,
    TIOCGWINSZ, TIOCNOTTY, TIOCSPGRP, TIOCSPTLCK, TIOCSCTTY, TIOCSWINSZ, TCXONC,
};

/// musl struct termios size: 4 flags (16) + c_line (1) + c_cc (32) + pad (3) + speeds (8) = 60
pub const TERMIOS_SIZE: usize = wasm_posix_shared::ioctl_contract::TERMIOS_SIZE as usize;

/// Whether ECHOCTL renders `byte` as a printable `^X` pair rather than echoing
/// it raw.
///
/// Matches Linux's `echo_char()` in `n_tty.c`: every control character except
/// TAB, which must keep its column-advancing effect. Newline never reaches
/// this path — line completion handles it earlier.
///
/// This is what stops a program with no line editing from driving the terminal
/// with its own keystrokes: an arrow key sends `ESC [ A`, and echoing the ESC
/// raw would have the emulator obey it as a cursor-movement command.
fn echoctl_renders_as_caret(byte: u8) -> bool {
    (byte < 0x20 || byte == 0x7F) && byte != b'\t'
}

/// Window size structure
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinSize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}

/// Captured kernel-owned terminal routing, consumed only after the caller's
/// mutable Process borrow ends. Never a host-selected signal target.
#[derive(Debug)]
pub(crate) struct TerminalResizeEffect {
    pub foreground_pgid: i32,
    pub session_id: i32,
    pub cell_dimensions_changed: bool,
}

/// Kernel-internal terminal state (simulated, not affecting actual host I/O).
#[derive(Debug, Clone)]
pub struct TerminalState {
    pub c_iflag: u32,
    pub c_oflag: u32,
    pub c_cflag: u32,
    pub c_lflag: u32,
    pub c_line: u8,
    pub c_cc: [u8; NCCS],
    pub c_ispeed: u32,
    pub c_ospeed: u32,
    pub winsize: WinSize,
    /// Foreground process group ID (for tcgetpgrp/tcsetpgrp via TIOCGPGRP/TIOCSPGRP).
    pub foreground_pgid: i32,
    /// Session ID that owns this terminal (for tcgetsid / TIOCGSID).
    pub session_id: i32,
    /// Line buffer for ICANON mode line editing.
    pub line_buffer: Vec<u8>,
    /// Completed lines ready to be read (includes the terminating newline).
    pub cooked_buffer: Vec<u8>,
    /// One-shot end-of-input, armed when VEOF (Ctrl-D) is received on an
    /// empty line in canonical mode. A zero-length cooked buffer alone is
    /// indistinguishable from "no input yet", so the read paths consume this
    /// flag to return Ok(0) (EOF) instead of EAGAIN. Consumed on the read
    /// that reports EOF and cleared by any fresh input.
    pub eof_pending: bool,
    /// What a key sends here while this terminal is in front (`KDSKBMODE`).
    pub keyboard_mode: crate::input::console::KeyboardMode,
}

impl TerminalState {
    /// Create default terminal state matching a typical Linux terminal.
    pub fn new() -> Self {
        let mut c_cc = [0u8; NCCS];
        c_cc[VINTR] = 0x03; // Ctrl-C
        c_cc[VQUIT] = 0x1C; // Ctrl-backslash
        c_cc[VERASE] = 0x7F; // DEL
        c_cc[VKILL] = 0x15; // Ctrl-U
        c_cc[VEOF] = 0x04; // Ctrl-D
        c_cc[VSTART] = 0x11; // Ctrl-Q
        c_cc[VSTOP] = 0x13; // Ctrl-S
        c_cc[VSUSP] = 0x1A; // Ctrl-Z
        c_cc[VMIN] = 1;
        c_cc[VTIME] = 0;

        // B38400 = 0o0000017 = 15 — default baud rate for PTYs
        const B38400: u32 = 0o0000017;

        TerminalState {
            c_iflag: ICRNL | IXON | IXANY | IMAXBEL,
            c_oflag: OPOST | ONLCR,
            c_cflag: CS8 | CREAD | HUPCL | B38400,
            c_lflag: ECHO | ECHOE | ECHOK | ECHOCTL | ICANON | ISIG | IEXTEN,
            c_line: 0,
            c_cc,
            c_ispeed: B38400,
            c_ospeed: B38400,
            winsize: WinSize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
            // No foreground process group exists until a Process or PTY
            // allocation binds this terminal to authoritative process state.
            foreground_pgid: 0,
            session_id: 0,
            line_buffer: Vec::new(),
            cooked_buffer: Vec::new(),
            eof_pending: false,
            keyboard_mode: Default::default(),
        }
    }

    /// Publish the complete shared winsize and report an actual change.
    pub(crate) fn replace_winsize(&mut self, next: WinSize) -> Option<TerminalResizeEffect> {
        let previous = core::mem::replace(&mut self.winsize, next);
        (previous != next).then_some(TerminalResizeEffect {
            foreground_pgid: self.foreground_pgid,
            session_id: self.session_id,
            cell_dimensions_changed: previous.ws_row != next.ws_row
                || previous.ws_col != next.ws_col,
        })
    }

    /// Serialize terminal attributes to musl's 60-byte `struct termios` layout.
    /// Layout: c_iflag(4) + c_oflag(4) + c_cflag(4) + c_lflag(4) + c_line(1) +
    ///         c_cc(32) + pad(3) + __c_ispeed(4) + __c_ospeed(4) = 60 bytes.
    pub fn write_termios(&self, buf: &mut [u8]) {
        buf[0..4].copy_from_slice(&self.c_iflag.to_le_bytes());
        buf[4..8].copy_from_slice(&self.c_oflag.to_le_bytes());
        buf[8..12].copy_from_slice(&self.c_cflag.to_le_bytes());
        buf[12..16].copy_from_slice(&self.c_lflag.to_le_bytes());
        buf[16] = self.c_line;
        buf[17..49].copy_from_slice(&self.c_cc);
        buf[49..52].copy_from_slice(&[0, 0, 0]); // padding
        buf[52..56].copy_from_slice(&self.c_ispeed.to_le_bytes());
        buf[56..60].copy_from_slice(&self.c_ospeed.to_le_bytes());
    }

    /// Deserialize terminal attributes from musl's 60-byte `struct termios` layout.
    pub fn read_termios(&mut self, buf: &[u8]) {
        self.c_iflag = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        self.c_oflag = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        self.c_cflag = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        self.c_lflag = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        self.c_line = buf[16];
        self.c_cc.copy_from_slice(&buf[17..49]);
        self.c_ispeed = u32::from_le_bytes([buf[52], buf[53], buf[54], buf[55]]);
        self.c_ospeed = u32::from_le_bytes([buf[56], buf[57], buf[58], buf[59]]);
    }

    /// Check if ICANON mode is enabled.
    pub fn is_canonical(&self) -> bool {
        self.c_lflag & ICANON != 0
    }

    #[inline]
    fn control_char_matches(&self, index: usize, byte: u8) -> bool {
        // Kandelo's guest headers define _POSIX_VDISABLE as NUL. A zero
        // control-character slot is disabled and must not make an input NUL
        // act as VINTR/VEOL/etc.
        self.c_cc[index] != 0 && self.c_cc[index] == byte
    }

    /// Process a byte through the line discipline.
    /// Returns echo bytes and an optional signal number if ISIG matched.
    /// ISIG is checked independently of ICANON — signal characters generate
    /// signals in both canonical and raw modes when ISIG is set.
    pub fn process_input_byte(&mut self, byte: u8) -> (Vec<u8>, Option<u32>) {
        match self.translate_input_byte(byte) {
            Some(byte) => self.process_translated_input_byte(byte),
            None => (Vec::new(), None),
        }
    }

    /// Input mappings apply before signal handling and in both canonical and
    /// noncanonical mode. IGNCR takes precedence over ICRNL; INLCR only maps
    /// an original newline, not a carriage return already mapped by ICRNL.
    pub(crate) fn translate_input_byte(&self, byte: u8) -> Option<u8> {
        match byte {
            b'\r' if self.c_iflag & IGNCR != 0 => None,
            b'\r' if self.c_iflag & ICRNL != 0 => Some(b'\n'),
            b'\n' if self.c_iflag & INLCR != 0 => Some(b'\r'),
            _ => Some(byte),
        }
    }

    pub(crate) fn process_translated_input_byte(&mut self, byte: u8) -> (Vec<u8>, Option<u32>) {
        let mut echo = Vec::new();
        let do_echo = self.c_lflag & ECHO != 0;

        // ISIG: check for signal-generating characters before line editing.
        // This works in both canonical and raw modes.
        if self.c_lflag & ISIG != 0 {
            use wasm_posix_shared::signal;
            let sig = if self.control_char_matches(VINTR, byte) {
                Some(signal::SIGINT)
            } else if self.control_char_matches(VQUIT, byte) {
                Some(signal::SIGQUIT)
            } else if self.control_char_matches(VSUSP, byte) {
                Some(signal::SIGTSTP)
            } else {
                None
            };

            if let Some(signum) = sig {
                // Echo the control character as ^X
                if do_echo {
                    echo.push(b'^');
                    echo.push(byte ^ 0x40); // 0x03 → 'C', 0x1A → 'Z', 0x1C → '\\'
                    echo.push(b'\n');
                }
                // Flush input queues unless NOFLSH is set
                if self.c_lflag & NOFLSH == 0 {
                    self.line_buffer.clear();
                    self.cooked_buffer.clear();
                    self.eof_pending = false;
                }
                return (echo, Some(signum));
            }
        }

        // The rest is ICANON-only line editing (raw mode handled by caller)
        if self.c_lflag & ICANON == 0 {
            return (echo, None);
        }

        // Check for VERASE (backspace/delete)
        if self.control_char_matches(VERASE, byte) {
            if !self.line_buffer.is_empty() {
                self.line_buffer.pop();
                if do_echo && self.c_lflag & ECHOE != 0 {
                    // Echo backspace-space-backspace to erase character
                    echo.extend_from_slice(b"\x08 \x08");
                }
            }
            return (echo, None);
        }

        // Check for VKILL (kill line, ^U)
        if self.control_char_matches(VKILL, byte) {
            if do_echo && self.c_lflag & ECHOK != 0 {
                // Erase the whole line from display
                for _ in 0..self.line_buffer.len() {
                    echo.extend_from_slice(b"\x08 \x08");
                }
            }
            self.line_buffer.clear();
            return (echo, None);
        }

        // Check for VEOF (^D)
        if self.control_char_matches(VEOF, byte) {
            if self.line_buffer.is_empty() {
                // POSIX: VEOF on an empty line delivers end-of-input. The
                // next read returns 0 (EOF). Represented as a one-shot flag
                // because an empty cooked buffer is otherwise read as EAGAIN.
                self.eof_pending = true;
            } else {
                // Non-empty line: flush the partial line immediately as a
                // short read, without adding the EOF character or a newline.
                self.cooked_buffer.extend_from_slice(&self.line_buffer);
                self.line_buffer.clear();
            }
            return (echo, None);
        }

        // Newline or VEOL: complete the line
        if byte == b'\n' || self.control_char_matches(VEOL, byte) {
            // A completed line supersedes any stale empty-line EOF.
            self.eof_pending = false;
            self.line_buffer.push(byte);
            self.cooked_buffer.extend_from_slice(&self.line_buffer);
            self.line_buffer.clear();
            if do_echo || (self.c_lflag & ECHONL != 0 && byte == b'\n') {
                echo.push(byte);
            }
            return (echo, None);
        }

        // Regular character: add to line buffer. Fresh input supersedes any
        // stale empty-line EOF that no reader has consumed yet.
        self.eof_pending = false;
        self.line_buffer.push(byte);
        if do_echo {
            if self.c_lflag & ECHOCTL != 0 && echoctl_renders_as_caret(byte) {
                echo.push(b'^');
                echo.push(byte ^ 0x40);
            } else {
                echo.push(byte);
            }
        }
        (echo, None)
    }

    /// Read from the cooked buffer (for ICANON mode).
    /// Returns the number of bytes read.
    pub fn read_cooked(&mut self, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.cooked_buffer.len());
        if n == 0 {
            return 0;
        }
        buf[..n].copy_from_slice(&self.cooked_buffer[..n]);
        self.cooked_buffer.drain(..n);
        n
    }

    /// Check if cooked data is available for reading.
    pub fn has_cooked_data(&self) -> bool {
        !self.cooked_buffer.is_empty()
    }

    /// Whether a one-shot canonical EOF (VEOF on an empty line) is armed.
    /// Used by read/poll paths to treat EOF as a readable condition.
    pub fn eof_pending(&self) -> bool {
        self.eof_pending
    }

    /// Consume the one-shot canonical EOF. Returns true exactly once per
    /// VEOF-on-empty-line, then false until another is armed.
    pub fn take_eof(&mut self) -> bool {
        core::mem::take(&mut self.eof_pending)
    }

    /// Take every byte already accepted by the canonical line discipline.
    ///
    /// Completed lines precede the current partial line, preserving input
    /// order. Canonical editing has already been applied to `line_buffer`, so
    /// the resulting bytes are the terminal's authoritative pending input.
    pub fn take_pending_canonical_input(&mut self) -> Vec<u8> {
        let mut pending = core::mem::take(&mut self.cooked_buffer);
        pending.append(&mut self.line_buffer);
        pending
    }

    /// Prepare unread input owned by this terminal for an attribute change.
    ///
    /// Character-device stdin has no separate PTY raw queue. Keep bytes that
    /// already entered the canonical line discipline in `cooked_buffer`, which
    /// acts as the mode-neutral unread queue until `read` drains it. This makes
    /// canonical-to-raw-to-canonical round trips preserve accepted bytes while
    /// leaving host-owned bytes that have not entered the kernel untouched.
    pub fn prepare_termios_change(&mut self, next_lflag: u32, discard_input: bool) {
        if discard_input {
            self.flush_input();
            return;
        }

        if self.is_canonical() && next_lflag & ICANON == 0 {
            let pending = self.take_pending_canonical_input();
            self.cooked_buffer = pending;
        }
    }

    /// Discard all input received by the line discipline but not yet read.
    pub fn flush_input(&mut self) {
        self.line_buffer.clear();
        self.cooked_buffer.clear();
    }

    /// Get VMIN value (minimum bytes for raw read).
    pub fn vmin(&self) -> u8 {
        self.c_cc[VMIN]
    }

    /// Get VTIME value (timeout in tenths of a second for raw read).
    pub fn vtime(&self) -> u8 {
        self.c_cc[VTIME]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_terminal_state_defaults() {
        let ts = TerminalState::new();
        assert!(ts.c_lflag & ECHO != 0);
        assert!(ts.c_lflag & ICANON != 0);
        assert!(ts.c_lflag & ISIG != 0);
        assert!(ts.c_iflag & ICRNL != 0);
        assert!(ts.c_oflag & OPOST != 0);
        assert_eq!(ts.c_cc[VINTR], 0x03);
        assert_eq!(ts.c_cc[VEOF], 0x04);
        assert_eq!(ts.winsize.ws_row, 24);
        assert_eq!(ts.winsize.ws_col, 80);
    }

    #[test]
    fn test_canonical_mode_default() {
        let ts = TerminalState::new();
        assert!(ts.is_canonical());
    }

    #[test]
    fn test_line_buffer_newline() {
        let mut ts = TerminalState::new();

        // Type "hello\n"
        for &b in b"hello" {
            ts.process_input_byte(b);
        }
        assert!(!ts.has_cooked_data()); // not yet complete
        ts.process_input_byte(b'\n');
        assert!(ts.has_cooked_data()); // now complete

        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"hello\n");
    }

    #[test]
    fn disabled_zero_control_char_does_not_consume_input_nul() {
        let mut ts = TerminalState::new();

        let (_, signal) = ts.process_input_byte(0);
        assert_eq!(signal, None);
        assert!(!ts.has_cooked_data());

        ts.process_input_byte(b'\n');
        let mut buf = [0u8; 4];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"\0\n");
    }

    #[test]
    fn test_line_buffer_cr_to_nl() {
        let mut ts = TerminalState::new();
        // ICRNL is set by default, so CR becomes NL
        for &b in b"hi" {
            ts.process_input_byte(b);
        }
        ts.process_input_byte(b'\r');
        assert!(ts.has_cooked_data());

        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"hi\n");
    }

    #[test]
    fn test_verase_backspace() {
        let mut ts = TerminalState::new();

        for &b in b"abc" {
            ts.process_input_byte(b);
        }
        // Delete 'c'
        ts.process_input_byte(0x7F); // DEL = VERASE default
        ts.process_input_byte(b'\n');

        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"ab\n");
    }

    #[test]
    fn test_vkill_clears_line() {
        let mut ts = TerminalState::new();

        for &b in b"hello" {
            ts.process_input_byte(b);
        }
        // ^U kills the line
        ts.process_input_byte(0x15);
        assert_eq!(ts.line_buffer.len(), 0);

        for &b in b"world" {
            ts.process_input_byte(b);
        }
        ts.process_input_byte(b'\n');

        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"world\n");
    }

    #[test]
    fn test_veof_flushes_without_newline() {
        let mut ts = TerminalState::new();

        for &b in b"data" {
            ts.process_input_byte(b);
        }
        // ^D flushes without adding newline
        ts.process_input_byte(0x04);
        assert!(ts.has_cooked_data());

        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"data"); // no trailing newline
    }

    #[test]
    fn test_veof_empty_line_returns_eof() {
        let mut ts = TerminalState::new();

        // ^D on empty line
        ts.process_input_byte(0x04);
        // Should flush empty buffer (returns 0 bytes = EOF to reader)
        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(n, 0);
    }

    #[test]
    fn test_veof_empty_line_arms_one_shot_eof() {
        let mut ts = TerminalState::new();
        assert!(!ts.eof_pending());

        // ^D on an empty line arms a one-shot EOF. A zero-length cooked
        // buffer is otherwise indistinguishable from "no input yet", so the
        // read paths need this flag to return Ok(0) instead of EAGAIN.
        ts.process_input_byte(0x04);
        assert!(ts.eof_pending(), "VEOF on empty line must arm EOF");

        let mut buf = [0u8; 8];
        assert_eq!(ts.read_cooked(&mut buf), 0);

        // One-shot: consumed once, then gone.
        assert!(ts.take_eof());
        assert!(!ts.take_eof());
        assert!(!ts.eof_pending());
    }

    #[test]
    fn test_veof_nonempty_line_does_not_arm_eof() {
        let mut ts = TerminalState::new();
        for &b in b"data" {
            ts.process_input_byte(b);
        }
        // ^D on a non-empty line flushes the partial line as a short read,
        // NOT an EOF.
        ts.process_input_byte(0x04);
        assert!(!ts.eof_pending());
        assert!(ts.has_cooked_data());
    }

    #[test]
    fn test_fresh_input_clears_pending_eof() {
        let mut ts = TerminalState::new();
        ts.process_input_byte(0x04); // arm EOF on empty line
        assert!(ts.eof_pending());
        // Fresh input supersedes a stale empty-line EOF nobody read yet.
        ts.process_input_byte(b'x');
        assert!(!ts.eof_pending());
    }

    #[test]
    fn test_echo_output() {
        let mut ts = TerminalState::new();

        // Typing 'a' should echo 'a'
        let (echo, sig) = ts.process_input_byte(b'a');
        assert_eq!(echo, vec![b'a']);
        assert!(sig.is_none());

        // Newline should echo newline
        let (echo, sig) = ts.process_input_byte(b'\n');
        assert_eq!(echo, vec![b'\n']);
        assert!(sig.is_none());
    }

    #[test]
    fn test_echoctl_is_on_by_default() {
        // Linux's TTYDEF_LFLAG (sys/ttydefaults.h, vendored in libc/musl)
        // includes ECHOCTL. A tty that echoes control bytes raw lets a program
        // with no line editing drive the emulator with its own keystrokes.
        let ts = TerminalState::new();
        assert!(ts.c_lflag & ECHOCTL != 0);
    }

    #[test]
    fn test_echoctl_echoes_escape_as_caret_bracket() {
        // The reported failure: pressing an arrow key sends ESC [ A. Echoed
        // raw, the emulator obeys it as a cursor-up command and the cursor
        // walks over earlier output. ECHOCTL echoes ESC as the two printable
        // characters "^[", so the sequence is visible and inert.
        let mut ts = TerminalState::new();

        let (echo, _) = ts.process_input_byte(0x1B);
        assert_eq!(echo, b"^[");

        // The rest of the sequence is printable and echoes unchanged.
        let (echo, _) = ts.process_input_byte(b'[');
        assert_eq!(echo, vec![b'[']);
        let (echo, _) = ts.process_input_byte(b'A');
        assert_eq!(echo, vec![b'A']);
    }

    #[test]
    fn test_echoctl_does_not_alter_the_line_buffer() {
        // ECHOCTL changes what the terminal displays, never what the program
        // reads. The shell still receives the raw escape bytes.
        let mut ts = TerminalState::new();
        for byte in [0x1B, b'[', b'A', b'\n'] {
            ts.process_input_byte(byte);
        }
        let mut buf = [0u8; 16];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"\x1b[A\n");
    }

    #[test]
    fn test_echoctl_exempts_tab_and_newline() {
        // POSIX exempts TAB, NL and the flow-control characters: echoing TAB
        // as "^I" would break column alignment.
        let mut ts = TerminalState::new();

        let (echo, _) = ts.process_input_byte(b'\t');
        assert_eq!(echo, vec![b'\t']);

        let (echo, _) = ts.process_input_byte(b'\n');
        assert_eq!(echo, vec![b'\n']);
    }

    #[test]
    fn test_echoctl_disabled_echoes_control_bytes_raw() {
        let mut ts = TerminalState::new();
        ts.c_lflag &= !ECHOCTL;

        let (echo, _) = ts.process_input_byte(0x1B);
        assert_eq!(echo, vec![0x1B]);
    }

    #[test]
    fn test_echo_disabled() {
        let mut ts = TerminalState::new();
        ts.c_lflag &= !ECHO; // disable echo

        let (echo, _) = ts.process_input_byte(b'a');
        assert!(echo.is_empty());
    }

    #[test]
    fn test_echonl_without_echo() {
        let mut ts = TerminalState::new();
        ts.c_lflag &= !ECHO;
        ts.c_lflag |= ECHONL;

        let (echo, _) = ts.process_input_byte(b'a');
        assert!(echo.is_empty()); // no echo for regular chars

        let (echo, _) = ts.process_input_byte(b'\n');
        assert_eq!(echo, vec![b'\n']); // but newline is echoed
    }

    #[test]
    fn test_backspace_echo_erases() {
        let mut ts = TerminalState::new();

        ts.process_input_byte(b'x');
        let (echo, _) = ts.process_input_byte(0x7F); // DEL
        // Should echo BS-SPACE-BS (erase character from display)
        assert_eq!(echo, b"\x08 \x08");
    }

    #[test]
    fn test_backspace_on_empty_line() {
        let mut ts = TerminalState::new();

        // Backspace on empty line should do nothing
        let (echo, _) = ts.process_input_byte(0x7F);
        assert!(echo.is_empty());
    }

    #[test]
    fn test_multiple_lines() {
        let mut ts = TerminalState::new();

        // First line
        for &b in b"line1\n" {
            ts.process_input_byte(b);
        }
        // Second line
        for &b in b"line2\n" {
            ts.process_input_byte(b);
        }

        let mut buf = [0u8; 64];
        // Read first line
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"line1\nline2\n");
    }

    #[test]
    fn test_vmin_vtime_defaults() {
        let ts = TerminalState::new();
        assert_eq!(ts.vmin(), 1);
        assert_eq!(ts.vtime(), 0);
    }

    #[test]
    fn test_igncr_discards_cr() {
        let mut ts = TerminalState::new();
        ts.c_iflag &= !ICRNL; // disable CR->NL
        ts.c_iflag |= IGNCR; // enable ignore CR

        for &b in b"ab" {
            ts.process_input_byte(b);
        }
        ts.process_input_byte(b'\r'); // should be discarded
        ts.process_input_byte(b'\n');

        let mut buf = [0u8; 64];
        let n = ts.read_cooked(&mut buf);
        assert_eq!(&buf[..n], b"ab\n");
    }

    #[test]
    fn test_isig_ctrl_c_generates_sigint() {
        let mut ts = TerminalState::new();
        // ISIG is on by default

        for &b in b"hello" {
            ts.process_input_byte(b);
        }
        assert_eq!(ts.line_buffer.len(), 5);

        // Ctrl-C should generate SIGINT and flush line buffer
        let (echo, sig) = ts.process_input_byte(0x03);
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));
        assert_eq!(echo, b"^C\n"); // echo ^C + newline
        assert!(ts.line_buffer.is_empty()); // flushed
        assert!(ts.cooked_buffer.is_empty()); // flushed
    }

    #[test]
    fn test_isig_ctrl_backslash_generates_sigquit() {
        let mut ts = TerminalState::new();

        let (_, sig) = ts.process_input_byte(0x1C); // Ctrl-backslash
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGQUIT));
    }

    #[test]
    fn test_isig_ctrl_z_generates_sigtstp() {
        let mut ts = TerminalState::new();

        let (_, sig) = ts.process_input_byte(0x1A); // Ctrl-Z
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGTSTP));
    }

    #[test]
    fn test_isig_disabled_no_signal() {
        let mut ts = TerminalState::new();
        ts.c_lflag &= !ISIG; // disable ISIG

        let (_, sig) = ts.process_input_byte(0x03); // Ctrl-C
        assert!(sig.is_none());
        // Ctrl-C is added to line buffer as a regular character
        assert_eq!(ts.line_buffer, vec![0x03]);
    }

    #[test]
    fn test_isig_noflsh_preserves_buffers() {
        let mut ts = TerminalState::new();
        ts.c_lflag |= NOFLSH;

        for &b in b"hello" {
            ts.process_input_byte(b);
        }
        assert_eq!(ts.line_buffer.len(), 5);

        let (_, sig) = ts.process_input_byte(0x03); // Ctrl-C
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));
        // With NOFLSH, buffers are preserved
        assert_eq!(ts.line_buffer.len(), 5);
    }

    #[test]
    fn test_isig_flushes_cooked_buffer() {
        let mut ts = TerminalState::new();

        // Complete a line to put data in cooked buffer
        for &b in b"line1\n" {
            ts.process_input_byte(b);
        }
        assert!(ts.has_cooked_data());

        // Ctrl-C should flush both buffers
        let (_, sig) = ts.process_input_byte(0x03);
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));
        assert!(!ts.has_cooked_data()); // cooked buffer flushed
    }

    #[test]
    fn test_isig_works_in_raw_mode() {
        let mut ts = TerminalState::new();
        ts.c_lflag &= !ICANON; // raw mode, but ISIG still set

        let (_, sig) = ts.process_input_byte(0x03);
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));
    }

    #[test]
    fn test_isig_no_echo_when_echo_disabled() {
        let mut ts = TerminalState::new();
        ts.c_lflag &= !ECHO;

        let (echo, sig) = ts.process_input_byte(0x03);
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));
        assert!(echo.is_empty()); // no echo when ECHO is off
    }
}
