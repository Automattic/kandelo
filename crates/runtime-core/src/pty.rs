extern crate alloc;

use crate::terminal::TerminalState;
use alloc::collections::VecDeque;
use alloc::string::String;
use core::cell::UnsafeCell;
use wasm_posix_shared::Errno;

/// Maximum number of concurrent PTY pairs.
pub const MAX_PTYS: usize = 64;

/// Initial permissions for a newly allocated devpts slave.
pub const DEFAULT_SLAVE_MODE: u32 = 0o620;

/// Default capacity for PTY data buffers (bytes).
const PTY_BUF_CAPACITY: usize = 4096;

/// With so much output that nobody has read, a terminal takes no more, and who
/// writes to it waits.
pub const OUTPUT_LIMIT: usize = 64 * 1024;

/// A pseudo-terminal pair: master ↔ slave connected through a line discipline.
///
/// Data flow:
///   master write → line discipline → slave read  (input: keyboard → program)
///   slave write  → output processing → master read (output: program → screen)
pub struct PtyPair {
    pub index: u32,
    /// Persistent devpts metadata initialized from the creator's effective
    /// credentials. In the absence of a separately configured tty group, the
    /// creator's effective GID is the authoritative tty-group source.
    owner_uid: u32,
    owner_gid: u32,
    mode: u32,
    /// Terminal state (termios attributes, winsize, foreground pgrp).
    pub terminal: TerminalState,
    /// Input buffer: data written by master, readable from slave (after line discipline).
    pub input_buf: VecDeque<u8>,
    /// Output buffer: data written by slave, readable from master (after output processing).
    pub output_buf: VecDeque<u8>,
    /// Whether the slave side is locked (unlockpt clears this).
    pub locked: bool,
    /// Number of open file descriptors referencing the master side.
    pub master_refs: u32,
    /// Number of open file descriptors referencing the slave side.
    pub slave_refs: u32,
    /// The process that the host started with this terminal, or 0. The host has
    /// the master side then (`read_for_host`).
    pub started_with: u32,
    /// The host knows that there is something to read.
    host_told: bool,
    /// The host has read here: somebody listens to this terminal.
    host_reads: bool,
    /// The program that the host started here has ended, later than those with
    /// a lower number.
    ended: Option<u64>,
    /// The kernel's own last message, while nothing followed it.
    last_message: Option<String>,
}

impl PtyPair {
    fn new(owner_uid: u32, owner_gid: u32) -> Self {
        PtyPair {
            index: u32::MAX,
            owner_uid,
            owner_gid,
            mode: DEFAULT_SLAVE_MODE,
            terminal: TerminalState::new(),
            input_buf: VecDeque::with_capacity(PTY_BUF_CAPACITY),
            output_buf: VecDeque::with_capacity(PTY_BUF_CAPACITY),
            locked: true, // locked until unlockpt()
            master_refs: 0,
            slave_refs: 0,
            started_with: 0,
            host_told: false,
            host_reads: false,
            ended: None,
            last_message: None,
        }
    }

    pub fn owner_uid(&self) -> u32 {
        self.owner_uid
    }

    pub fn owner_gid(&self) -> u32 {
        self.owner_gid
    }

    pub fn mode(&self) -> u32 {
        self.mode
    }

    pub fn set_mode(&mut self, mode: u32) {
        self.mode = mode & 0o7777;
    }

    pub fn set_owner(&mut self, uid: u32, gid: u32) {
        self.owner_uid = uid;
        self.owner_gid = gid;
    }

    /// Process a byte through the line discipline (for master→slave input).
    /// Returns an optional signal number if ISIG matched a signal character.
    /// Echo bytes are appended to the output buffer (master read side).
    pub fn process_master_input(&mut self, byte: u8) -> Option<u32> {
        let byte = self.terminal.translate_input_byte(byte)?;
        let old_input = self.input_buf.len() + self.terminal.cooked_buffer.len();
        let old_eof = self.terminal.eof_pending();
        let old_output = self.output_buf.len();
        let was_readable = self.slave_has_data();
        let had_output = self.master_has_data();
        let opost = self.terminal.c_oflag & crate::terminal::OPOST != 0;
        let onlcr = self.terminal.c_oflag & crate::terminal::ONLCR != 0;

        // Translate once, then use that same byte for signals, canonical
        // editing, noncanonical delivery, and echo.
        let (echo, signal) = self.terminal.process_translated_input_byte(byte);

        // If a signal was generated, flush input_buf too (unless NOFLSH)
        if signal.is_some() && self.terminal.c_lflag & crate::terminal::NOFLSH == 0 {
            self.input_buf.clear();
        }

        // Echo bytes go to the output buffer (master reads them back)
        // Apply OPOST/ONLCR to echo just like slave_write does
        for &b in &echo {
            if opost && onlcr && b == b'\n' {
                self.output_buf.push_back(b'\r');
                self.output_buf.push_back(b'\n');
            } else {
                self.output_buf.push_back(b);
            }
        }

        if signal.is_some() {
            crate::wakeup::push_pty_readiness();
            self.tell_host();
            return signal;
        }

        // In raw mode (non-canonical), pass byte directly to slave input.
        // process_translated_input_byte only handles ISIG in raw mode.
        if !self.terminal.is_canonical() {
            self.input_buf.push_back(byte);
            if self.terminal.c_lflag & crate::terminal::ECHO != 0 {
                if opost && onlcr && byte == b'\n' {
                    self.output_buf.push_back(b'\r');
                    self.output_buf.push_back(b'\n');
                } else {
                    self.output_buf.push_back(byte);
                }
            }
        }

        if self.input_buf.len() + self.terminal.cooked_buffer.len() > old_input
            || !old_eof && self.terminal.eof_pending()
        {
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, false), 0x41);
        }
        if self.output_buf.len() > old_output {
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, true), 0x41);
            self.tell_host();
        }

        if (!was_readable && self.slave_has_data()) || (!had_output && self.master_has_data()) {
            crate::wakeup::push_pty_readiness();
        }
        None
    }

    /// Prepare unread input for a terminal attribute change.
    ///
    /// POSIX attribute changes preserve input except for TCSAFLUSH. When
    /// ICANON is disabled, bytes already held by the canonical line
    /// discipline must become immediately readable from the raw queue.
    pub fn prepare_termios_change(&mut self, next_lflag: u32, discard_input: bool) {
        if discard_input {
            self.flush_input();
            return;
        }

        let was_canonical = self.terminal.is_canonical();
        let will_be_canonical = next_lflag & crate::terminal::ICANON != 0;
        if was_canonical && !will_be_canonical {
            self.input_buf
                .extend(self.terminal.take_pending_canonical_input());
        } else if !was_canonical && will_be_canonical {
            // Match Linux's EOF-push behavior: bytes already queued in
            // noncanonical mode become immediately readable in canonical
            // mode. They were received without canonical editing, so keep
            // them verbatim and start a fresh line for subsequent input.
            while let Some(byte) = self.input_buf.pop_front() {
                self.terminal.cooked_buffer.push(byte);
            }
        }
        if was_canonical != will_be_canonical {
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, false), 0x41);
            crate::wakeup::push_pty_readiness();
        }
    }

    /// Discard all master-to-slave input that has not yet been read.
    pub fn flush_input(&mut self) {
        self.input_buf.clear();
        self.terminal.flush_input();
    }

    /// Read from the slave side. In canonical mode, reads from cooked buffer.
    /// In raw mode, reads from input_buf directly.
    pub fn slave_read(&mut self, buf: &mut [u8]) -> usize {
        if self.terminal.is_canonical() {
            // First drain any cooked data from the terminal state
            let n = self.terminal.read_cooked(buf);
            if n > 0 {
                return n;
            }
            // Also check input_buf for data that was put there in raw-mode
            // transitions (shouldn't happen normally, but be safe)
            0
        } else {
            // Raw mode: read directly from input_buf
            let n = buf.len().min(self.input_buf.len());
            for i in 0..n {
                buf[i] = self.input_buf.pop_front().unwrap();
            }
            n
        }
    }

    /// Check if slave side has data available for reading. In canonical
    /// mode a pending VEOF-EOF counts as readable, so a blocked reader wakes
    /// and the read returns Ok(0) rather than sleeping through the EOF.
    pub fn slave_has_data(&self) -> bool {
        if self.terminal.is_canonical() {
            self.terminal.has_cooked_data() || self.terminal.eof_pending()
        } else {
            !self.input_buf.is_empty()
        }
    }

    /// Consume a one-shot canonical EOF (VEOF on an empty slave line).
    pub fn slave_take_eof(&mut self) -> bool {
        self.terminal.take_eof()
    }

    /// Whether a program may write.
    ///
    /// WHY the terminal then takes the whole write, however long: a blocking
    /// write comes back when all is written, also on macOS, the BSDs and Linux,
    /// and programs rely on that. There it waits in the middle. A held call
    /// cannot do that here yet: once `crate::blocked_retry` keeps how much of a
    /// write is done, as pipes need too, a terminal should take what it has room
    /// for and let the rest wait. Until then the buffer can exceed its limit by
    /// one write, which `crate::io_buffer` bounds (less than 15 MiB, else
    /// `ENOMEM`), twice if each byte becomes two.
    pub fn takes_output(&self) -> bool {
        self.output_buf.len() < OUTPUT_LIMIT
    }

    /// Make room for what a program writes.
    pub fn reserve_output(&mut self, data: &[u8]) -> Result<(), Errno> {
        let room = data.len() + data.iter().filter(|&&byte| byte == b'\n').count();
        self.output_buf.try_reserve(room).map_err(|_| Errno::ENOMEM)
    }

    /// Output was read or discarded. `took_output`: what [`Self::takes_output`]
    /// said before that. Tell who waits if it has changed.
    fn output_taken(&mut self, took_output: bool) {
        if !took_output && self.takes_output() {
            // One long write must not keep its memory for the terminal's life.
            self.output_buf.shrink_to(OUTPUT_LIMIT);
            use wasm_posix_shared::epoll::{EPOLLOUT, EPOLLWRNORM};
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, false), EPOLLOUT | EPOLLWRNORM);
        }
    }

    /// Discard all output that has not been read.
    pub fn flush_output(&mut self) {
        let took_output = self.takes_output();
        self.output_buf.clear();
        self.output_taken(took_output);
    }

    /// Write from the slave side. Does output processing (OPOST) and puts
    /// data into the output buffer for the master to read. A program asks
    /// [`Self::takes_output`] first; the kernel's own messages always go in.
    pub fn slave_write(&mut self, data: &[u8]) -> usize {
        if !data.is_empty() {
            self.last_message = None;
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, true), 0x41);
        }
        if !data.is_empty() && !self.master_has_data() {
            crate::wakeup::push_pty_readiness();
        }
        let opost = self.terminal.c_oflag & crate::terminal::OPOST != 0;
        let onlcr = self.terminal.c_oflag & crate::terminal::ONLCR != 0;

        for &byte in data {
            if opost && onlcr && byte == b'\n' {
                self.output_buf.push_back(b'\r');
                self.output_buf.push_back(b'\n');
            } else {
                self.output_buf.push_back(byte);
            }
        }
        if !data.is_empty() {
            self.tell_host();
        }
        data.len()
    }

    /// The host reads this terminal: tell it once that there is output, or that
    /// nobody writes any more.
    pub fn tell_host(&mut self) {
        if self.started_with != 0 && !core::mem::replace(&mut self.host_told, true) {
            crate::device_notice::push(wasm_posix_shared::device_notice_wire::KIND_TERMINAL, self.started_with, 0);
        }
    }

    /// One master side less. Without any, the terminal is gone: its session's
    /// leader hears of it.
    pub fn close_master(&mut self) {
        if self.master_refs == 0 {
            return;
        }
        self.master_refs -= 1;
        if self.master_refs == 0 {
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, false), wasm_posix_shared::epoll::EPOLLHUP);
            crate::wakeup::push_pty_readiness();
            if let Ok(leader @ 1..) = u32::try_from(self.terminal.session_id) {
                crate::process_table::queue_terminal_hangup(leader);
            }
        }
    }

    /// One slave side less.
    pub fn close_slave(&mut self) {
        self.slave_refs = self.slave_refs.saturating_sub(1);
        if self.slave_refs == 0 {
            crate::epoll::notify(crate::epoll::Source::Pty(self.index, true), wasm_posix_shared::epoll::EPOLLHUP);
            crate::wakeup::push_pty_readiness();
            self.tell_host();
        }
    }

    /// Write a line from the kernel to the person at this terminal, unless it
    /// would only repeat the line before it. A shell can try the same thing
    /// twice: `bash` calls `posix_spawn`, then `fork` and `execve`.
    pub fn tell_person(&mut self, message: &str) {
        if self.last_message.as_deref() != Some(message) {
            self.slave_write(message.as_bytes());
            self.slave_write(b"\n");
            self.last_message = Some(String::from(message));
        }
    }

    /// Read from the master side (reads slave's output).
    pub fn master_read(&mut self, buf: &mut [u8]) -> usize {
        let took_output = self.takes_output();
        let n = buf.len().min(self.output_buf.len());
        for i in 0..n {
            buf[i] = self.output_buf.pop_front().unwrap();
        }
        self.output_taken(took_output);
        n
    }

    /// Check if master side has data available for reading.
    pub fn master_has_data(&self) -> bool {
        !self.output_buf.is_empty()
    }

    /// Check if the PTY pair is still alive (at least one side open).
    pub fn is_alive(&self) -> bool {
        self.master_refs > 0 || self.slave_refs > 0
    }
}

/// Global PTY table wrapper using UnsafeCell (same pattern as pipe table).
#[cfg(not(test))]
struct GlobalPtyTable(UnsafeCell<[Option<PtyPair>; MAX_PTYS]>);
#[cfg(not(test))]
unsafe impl Sync for GlobalPtyTable {}

const NO_PTY: Option<PtyPair> = None;
#[cfg(not(test))]
static PTY_TABLE: GlobalPtyTable = GlobalPtyTable(UnsafeCell::new([NO_PTY; MAX_PTYS]));
// Native unit tests run in parallel, and the end of any session looks here.
#[cfg(test)]
std::thread_local! {
    static PTY_TABLE: UnsafeCell<[Option<PtyPair>; MAX_PTYS]> = const { UnsafeCell::new([NO_PTY; MAX_PTYS]) };
}

fn get_table() -> &'static mut [Option<PtyPair>; MAX_PTYS] {
    #[cfg(test)]
    return unsafe { &mut *PTY_TABLE.with(|table| table.get()) };
    #[cfg(not(test))]
    unsafe { &mut *PTY_TABLE.0.get() }
}

/// Allocate a new PTY pair. Returns the index (pty number) or None if full.
pub fn alloc_pty(owner_uid: u32, owner_gid: u32) -> Option<usize> {
    let table = get_table();
    if table.iter().all(Option::is_some) {
        // WHY: the host has the master side of a terminal that it started a
        // program on, and need not ever listen to it. The last output of
        // programs that have ended must not keep others from starting.
        let unheard = |pty: &PtyPair| pty.ended.filter(|_| pty.slave_refs == 0 && !pty.host_reads);
        let oldest = table.iter().enumerate()
            .filter_map(|(at, slot)| Some((unheard(slot.as_ref()?)?, at))).min();
        if let Some((_, at)) = oldest {
            table[at] = None;
        }
    }
    for (i, slot) in table.iter_mut().enumerate() {
        if slot.is_none() {
            let mut pair = PtyPair::new(owner_uid, owner_gid);
            pair.index = i as u32;
            *slot = Some(pair);
            return Some(i);
        }
    }
    None
}

/// Get a mutable reference to a PTY pair by index.
pub fn get_pty(idx: usize) -> Option<&'static mut PtyPair> {
    if idx >= MAX_PTYS {
        return None;
    }
    get_table()[idx].as_mut()
}

/// The session that `leader` led is over: it loses its terminals. Calls `each`
/// with the foreground process group of every one.
pub fn session_ended(leader: u32, mut each: impl FnMut(u32)) {
    for pty in get_table().iter_mut().flatten().filter(|pty| pty.terminal.session_id == leader as i32) {
        pty.terminal.session_id = 0;
        if let Ok(group @ 1..) = u32::try_from(core::mem::take(&mut pty.terminal.foreground_pgid)) {
            each(group);
        }
    }
}

/// The terminal that the host started `pid` with.
pub fn started_with(pid: u32) -> Option<usize> {
    get_table().iter().position(|slot| slot.as_ref().is_some_and(|pty| pid != 0 && pty.started_with == pid))
}

/// Process `pid` has ended. If the host started it on a terminal, nobody may
/// write there any more.
pub fn process_ended(pid: u32) {
    let ended = get_table().iter().flatten().filter_map(|pty| pty.ended).max().map_or(0, |last| last + 1);
    if let Some(pty) = started_with(pid).and_then(get_pty) {
        pty.ended = Some(ended);
        pty.tell_host();
    }
}

/// Read what programs wrote to the terminal that the host started `pid` with. 0:
/// that is all for now. The host closes its side once nobody can write there any
/// more: `ended` says that `pid` has ended, and then only an open slave side can.
/// It is `ENOENT` from then on. Until the host reads, the output stays here.
pub fn read_for_host(pid: u32, ended: bool, buf: &mut [u8]) -> Result<usize, Errno> {
    let index = started_with(pid).ok_or(Errno::ENOENT)?;
    let pty = get_pty(index).ok_or(Errno::ENOENT)?;
    pty.host_reads = true;
    let read = pty.master_read(buf);
    if read == 0 {
        pty.host_told = false;
        if ended && pty.slave_refs == 0 {
            free_pty(index);
            return Err(Errno::ENOENT);
        }
    }
    Ok(read)
}

/// Free a PTY pair (when both sides are closed).
pub fn free_pty(idx: usize) {
    if idx < MAX_PTYS {
        get_table()[idx] = None;
    }
}

/// Serialize host-target tests that access the process-global PTY table.
///
/// The production kernel enters this table under its global kernel lock, but
/// Rust's test harness runs independent unit tests on multiple host threads.
#[cfg(test)]
pub fn test_table_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reset all PTY slots (for testing).
#[cfg(test)]
fn reset_table() {
    let table = get_table();
    for slot in table.iter_mut() {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_mappings_apply_in_both_terminal_modes() {
        use crate::terminal::{ECHO, ICANON, ICRNL, IGNCR, INLCR, VEOL};

        let cases: &[(u32, &[u8])] = &[
            (0, b"0\r\nx!"),
            (ICRNL, b"0\n\nx!"),
            (INLCR, b"0\r\rx!"),
            (ICRNL | INLCR, b"0\n\rx!"),
            (IGNCR, b"0\nx!"),
            (IGNCR | ICRNL, b"0\nx!"),
            (IGNCR | INLCR, b"0\rx!"),
            (IGNCR | ICRNL | INLCR, b"0\rx!"),
        ];
        for canonical in [false, true] {
            for &(flags, expected) in cases {
                let mut pty = PtyPair::new(0, 0);
                pty.terminal.c_iflag = flags;
                pty.terminal.c_lflag &= !ECHO;
                if !canonical {
                    pty.terminal.c_lflag &= !ICANON;
                }
                pty.terminal.c_cc[VEOL] = b'!';
                for &byte in b"0\r\nx!" {
                    assert_eq!(pty.process_master_input(byte), None);
                }
                let mut bytes = [0; 16];
                let n = pty.slave_read(&mut bytes);
                assert_eq!(
                    &bytes[..n],
                    expected,
                    "canonical={canonical}, flags={flags:o}"
                );
                assert_eq!(pty.slave_read(&mut bytes), 0);
                assert!(!pty.master_has_data(), "echo remains disabled");
            }
        }
    }

    #[test]
    fn noncanonical_echo_uses_the_translated_input_byte() {
        use crate::terminal::{ICANON, ICRNL, IGNCR};

        let mut pty = PtyPair::new(0, 0);
        pty.terminal.c_lflag &= !ICANON;
        pty.terminal.c_iflag = ICRNL;
        pty.process_master_input(b'\r');
        let mut bytes = [0; 8];
        assert_eq!(pty.slave_read(&mut bytes), 1);
        assert_eq!(bytes[0], b'\n');
        let n = pty.master_read(&mut bytes);
        assert_eq!(
            &bytes[..n],
            b"\r\n",
            "echo applies output processing after input mapping"
        );

        pty.terminal.c_iflag |= IGNCR;
        pty.process_master_input(b'\r');
        assert!(!pty.slave_has_data());
        assert!(!pty.master_has_data());
    }

    #[test]
    fn readiness_notifications_follow_input_output_and_mode_transitions() {
        use crate::wakeup::take_pty_readiness_changed as take;
        take();
        let mut pty = PtyPair::new(0, 0);
        pty.terminal.c_lflag &= !crate::terminal::ECHO;
        pty.process_master_input(b'a');
        assert!(!take(), "an incomplete canonical line is not readable");
        pty.process_master_input(b'\n');
        assert!(take());
        assert!(!take(), "taking a notification consumes it");
        let mut bytes = [0; 32];
        assert_eq!(pty.slave_read(&mut bytes), 2);

        pty.process_master_input(0x04);
        assert!(take(), "canonical EOF wakes readers too");
        assert!(pty.slave_take_eof());
        pty.process_master_input(b'b');
        assert!(!take());
        let next_lflag = pty.terminal.c_lflag & !crate::terminal::ICANON;
        pty.prepare_termios_change(next_lflag, false);
        pty.terminal.c_lflag = next_lflag;
        assert!(take(), "switching to raw exposes the pending line");
        assert_eq!(pty.slave_read(&mut bytes), 1);
        pty.process_master_input(b'c');
        assert!(take(), "raw input wakes a reader immediately");

        assert_eq!(pty.slave_write(b"first"), 5);
        assert_eq!(pty.slave_write(b"second"), 6);
        assert!(take(), "output wakes the terminal's master reader");
        assert!(!take(), "successive writes coalesce");
        assert_eq!(pty.master_read(&mut bytes), 11);
        pty.slave_write(b"next repaint");
        assert!(take(), "drain then write emits a fresh wake");
    }

    #[test]
    fn a_host_hears_of_output_once_until_it_has_read_all() {
        let _pty_table = test_table_lock();
        reset_table();
        let notices = || crate::device_notice::take(9).into_iter().map(|notice| (notice.kind, notice.id)).collect::<alloc::vec::Vec<_>>();
        const TOLD: (u32, u32) = (wasm_posix_shared::device_notice_wire::KIND_TERMINAL, 41);
        notices();
        let guests_own = get_pty(alloc_pty(0, 0).unwrap()).unwrap();
        guests_own.slave_write(b"x");
        assert_eq!(notices(), [], "a program reads this one");

        let pty = get_pty(alloc_pty(0, 0).unwrap()).unwrap();
        (pty.started_with, pty.master_refs, pty.slave_refs) = (41, 1, 2);
        pty.slave_write(b"one");
        pty.slave_write(b"two");
        assert_eq!(notices(), [TOLD]);
        let mut buf = [0; 4];
        assert_eq!(read_for_host(41, false, &mut buf), Ok(4));
        pty.slave_write(b"!");
        assert_eq!(notices(), [], "it still reads");
        assert_eq!(read_for_host(41, false, &mut buf), Ok(3));
        assert_eq!(read_for_host(41, false, &mut buf), Ok(0));
        pty.process_master_input(b'a');
        assert_eq!(notices(), [TOLD], "what is typed is echoed");
        assert_eq!(read_for_host(41, false, &mut buf), Ok(1));
        assert_eq!(read_for_host(41, false, &mut buf), Ok(0));

        pty.close_slave();
        assert_eq!(read_for_host(41, true, &mut buf), Ok(0), "a child still has it");
        pty.slave_write(b"z");
        pty.close_slave();
        assert_eq!(notices(), [TOLD]);
        assert_eq!(read_for_host(41, true, &mut buf), Ok(1));
        assert_eq!(read_for_host(41, true, &mut buf), Err(Errno::ENOENT));
        assert_eq!(started_with(41), None);
        reset_table();
    }

    #[test]
    fn a_terminal_goes_with_the_last_program_on_it() {
        let _pty_table = test_table_lock();
        reset_table();
        let mut table = crate::process_table::ProcessTable::new();
        let mut host = crate::process::test_host::GuestMemoryHost::new(0x1000, 64);
        for _ in 0..=MAX_PTYS {
            let pid = table.create_process().unwrap();
            table.start_on_terminal(pid, &mut host).unwrap();
            let mut buf = [0; 4];
            assert_eq!(read_for_host(pid, false, &mut buf), Ok(0));
            crate::device_notice::take(9);
            crate::syscalls::sys_exit(table.get_mut(pid).unwrap(), &mut host, 0);
            assert_eq!(crate::device_notice::take(9).len(), 1);
            assert_eq!(read_for_host(pid, true, &mut buf), Err(Errno::ENOENT));
        }
        reset_table();
    }

    #[test]
    fn test_alloc_pty() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(1000, 2000).unwrap();
        assert_eq!(idx, 0);
        let pty = get_pty(idx).unwrap();
        assert!(pty.locked);
        assert_eq!((pty.owner_uid(), pty.owner_gid()), (1000, 2000));
        assert_eq!(pty.mode(), DEFAULT_SLAVE_MODE);
        assert_eq!(pty.master_refs, 0);
        assert_eq!(pty.slave_refs, 0);

        let idx2 = alloc_pty(3000, 4000).unwrap();
        assert_eq!(idx2, 1);

        free_pty(idx);
        let idx3 = alloc_pty(5000, 6000).unwrap();
        assert_eq!(idx3, 0); // reuses freed slot
        let replacement = get_pty(idx3).unwrap();
        assert_eq!(
            (
                replacement.owner_uid(),
                replacement.owner_gid(),
                replacement.mode()
            ),
            (5000, 6000, DEFAULT_SLAVE_MODE),
        );

        reset_table();
    }

    #[test]
    fn test_pty_data_flow_raw_mode() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();
        pty.terminal.c_lflag &= !crate::terminal::ICANON; // raw mode
        pty.terminal.c_lflag &= !crate::terminal::ECHO; // no echo

        // Master writes → slave reads
        for &b in b"hello" {
            pty.process_master_input(b);
        }
        assert!(pty.slave_has_data());
        let mut buf = [0u8; 32];
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"hello");

        // Slave writes → master reads
        pty.slave_write(b"world");
        assert!(pty.master_has_data());
        let n = pty.master_read(&mut buf);
        assert_eq!(&buf[..n], b"world");

        reset_table();
    }

    #[test]
    fn test_pty_canonical_mode() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();
        // Default is canonical mode with echo

        // Type "hi\n" via master
        for &b in b"hi\n" {
            pty.process_master_input(b);
        }

        // Slave should have cooked data
        assert!(pty.slave_has_data());
        let mut buf = [0u8; 32];
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"hi\n");

        // Master should have echo data
        assert!(pty.master_has_data());
        let n = pty.master_read(&mut buf);
        assert_eq!(&buf[..n], b"hi\r\n"); // echo with ONLCR: \n → \r\n

        reset_table();
    }

    #[test]
    fn test_pty_veof_empty_line_delivers_eof() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();

        // ^D on an empty line: the slave must become readable (so a blocked
        // reader wakes), slave_read yields 0 bytes, and a one-shot EOF is
        // pending — the read syscall turns that into Ok(0).
        pty.process_master_input(0x04);
        assert!(
            pty.slave_has_data(),
            "empty-line VEOF must make the slave readable so a blocked read wakes"
        );
        let mut buf = [0u8; 8];
        assert_eq!(pty.slave_read(&mut buf), 0);
        assert!(pty.slave_take_eof(), "empty-line VEOF must deliver EOF");
        assert!(!pty.slave_take_eof(), "EOF is one-shot");
        assert!(!pty.slave_has_data());

        // A normal line still works afterward (regression guard).
        for &b in b"ok\n" {
            pty.process_master_input(b);
        }
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"ok\n");

        reset_table();
    }

    #[test]
    fn test_pty_line_then_veof_delivers_line_then_eof() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();

        // "ok\n" followed immediately by ^D: the completed line is delivered
        // first, then the next read observes EOF.
        for &b in b"ok\n" {
            pty.process_master_input(b);
        }
        pty.process_master_input(0x04);

        let mut buf = [0u8; 8];
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"ok\n");
        // Now empty, but EOF still pending.
        assert!(pty.slave_has_data());
        assert_eq!(pty.slave_read(&mut buf), 0);
        assert!(pty.slave_take_eof());

        reset_table();
    }

    #[test]
    fn test_pty_canonical_to_raw_preserves_pending_input_order() {
        let mut pty = PtyPair::new(0, 0);
        pty.terminal.c_lflag &= !crate::terminal::ECHO;

        for &byte in b"first\nq" {
            pty.process_master_input(byte);
        }
        assert_eq!(pty.terminal.cooked_buffer, b"first\n");
        assert_eq!(pty.terminal.line_buffer, b"q");

        let next_lflag = pty.terminal.c_lflag & !crate::terminal::ICANON;
        pty.prepare_termios_change(next_lflag, false);
        pty.terminal.c_lflag = next_lflag;

        let mut buf = [0u8; 16];
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"first\nq");
        assert!(pty.terminal.cooked_buffer.is_empty());
        assert!(pty.terminal.line_buffer.is_empty());
    }

    #[test]
    fn test_pty_tcsaflush_discards_pending_input() {
        let mut pty = PtyPair::new(0, 0);
        pty.terminal.c_lflag &= !crate::terminal::ECHO;

        for &byte in b"first\nq" {
            pty.process_master_input(byte);
        }

        let next_lflag = pty.terminal.c_lflag & !crate::terminal::ICANON;
        pty.prepare_termios_change(next_lflag, true);
        pty.terminal.c_lflag = next_lflag;

        assert!(!pty.slave_has_data());
        assert!(pty.input_buf.is_empty());
        assert!(pty.terminal.cooked_buffer.is_empty());
        assert!(pty.terminal.line_buffer.is_empty());
    }

    #[test]
    fn test_pty_raw_to_canonical_makes_unread_input_immediately_readable() {
        let mut pty = PtyPair::new(0, 0);
        pty.terminal.c_lflag &= !(crate::terminal::ICANON | crate::terminal::ECHO);
        pty.process_master_input(b'q');
        pty.process_master_input(0);

        let next_lflag = pty.terminal.c_lflag | crate::terminal::ICANON;
        pty.prepare_termios_change(next_lflag, false);
        pty.terminal.c_lflag = next_lflag;
        assert!(pty.slave_has_data());
        let mut buf = [0u8; 8];
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"q\0");

        pty.process_master_input(b'\n');
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], b"\n");
    }

    /// A terminal as `start_on_terminal` makes it, whose program has ended.
    fn ended_terminal(pid: u32) -> Option<usize> {
        let index = alloc_pty(0, 0)?;
        let pty = get_pty(index).unwrap();
        (pty.started_with, pty.master_refs, pty.slave_refs) = (pid, 1, 1);
        pty.slave_write(b"last words");
        pty.close_slave();
        process_ended(pid);
        Some(index)
    }

    #[test]
    fn a_terminal_takes_no_write_while_it_is_full_but_never_a_part_of_one() {
        let mut pty = PtyPair::new(0, 0);
        pty.slave_write(&[b'x'; OUTPUT_LIMIT - 1]);
        assert!(pty.takes_output());
        assert_eq!(pty.slave_write(&[b'y'; 3 * OUTPUT_LIMIT]), 3 * OUTPUT_LIMIT);
        assert!(!pty.takes_output());
        assert!(pty.output_buf.capacity() > 2 * OUTPUT_LIMIT);
        // What the kernel says goes in all the same.
        pty.tell_person("out of memory");
        let mut buf = [0; 4096];
        while !pty.takes_output() {
            assert!(pty.master_read(&mut buf) > 0);
        }
        assert!(pty.output_buf.capacity() <= 2 * OUTPUT_LIMIT, "it gives the memory back");
        pty.slave_write(&[b'z'; OUTPUT_LIMIT]);
        assert!(!pty.takes_output());
        pty.flush_output();
        assert!(pty.takes_output() && !pty.master_has_data());
    }

    #[test]
    fn the_host_reads_late_what_an_ended_program_wrote() {
        let _pty_table = test_table_lock();
        reset_table();
        let index = ended_terminal(7).unwrap();
        let mut buf = [0; 64];
        assert_eq!(read_for_host(7, true, &mut buf), Ok(10));
        assert_eq!(&buf[..10], b"last words");
        assert_eq!(read_for_host(7, true, &mut buf), Err(Errno::ENOENT));
        assert!(get_pty(index).is_none());
        reset_table();
    }

    #[test]
    fn terminals_that_nobody_listened_to_make_room_for_others() {
        let _pty_table = test_table_lock();
        reset_table();
        for pid in 1..=MAX_PTYS as u32 {
            ended_terminal(pid).unwrap();
        }
        // The host reads the oldest one, and a program still has the next.
        read_for_host(1, false, &mut [0; 4]).unwrap();
        get_pty(started_with(2).unwrap()).unwrap().slave_refs = 1;
        let index = alloc_pty(0, 0).unwrap();
        assert_eq!(started_with(3), None, "the oldest of the others goes");
        assert!(started_with(1).is_some() && started_with(2).is_some() && started_with(4).is_some());
        assert_eq!(get_pty(index).unwrap().started_with, 0);
        for pid in 4..=MAX_PTYS as u32 {
            read_for_host(pid, false, &mut [0; 4]).unwrap();
        }
        assert_eq!(alloc_pty(0, 0), None, "all of them are in use");
        reset_table();
    }

    #[test]
    fn test_pty_onlcr() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();
        // OPOST | ONLCR is on by default

        // Slave writes newline
        pty.slave_write(b"a\nb");
        let mut buf = [0u8; 32];
        let n = pty.master_read(&mut buf);
        assert_eq!(&buf[..n], b"a\r\nb"); // NL → CR+NL

        reset_table();
    }

    #[test]
    fn test_pty_isig_canonical() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();
        // Default: canonical + ISIG + ECHO

        // Type some chars then Ctrl-C
        for &b in b"hello" {
            assert!(pty.process_master_input(b).is_none());
        }
        let sig = pty.process_master_input(0x03); // Ctrl-C
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));

        // Input buffers should be flushed
        assert!(!pty.slave_has_data());

        // Master should have echo output: "hello" + "^C\r\n" (ONLCR converts \n → \r\n)
        assert!(pty.master_has_data());
        let mut buf = [0u8; 64];
        let n = pty.master_read(&mut buf);
        assert_eq!(&buf[..n], b"hello^C\r\n");

        reset_table();
    }

    #[test]
    fn test_pty_isig_raw_mode() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();
        pty.terminal.c_lflag &= !crate::terminal::ICANON; // raw mode
        // ISIG still set by default

        // Ctrl-C in raw mode with ISIG should still generate signal
        let sig = pty.process_master_input(0x03);
        assert_eq!(sig, Some(wasm_posix_shared::signal::SIGINT));

        // No data passed to slave (signal consumed the byte)
        assert!(!pty.slave_has_data());

        reset_table();
    }

    #[test]
    fn test_pty_isig_disabled_raw_mode() {
        let _pty_table = test_table_lock();
        reset_table();

        let idx = alloc_pty(0, 0).unwrap();
        let pty = get_pty(idx).unwrap();
        pty.terminal.c_lflag &= !crate::terminal::ICANON; // raw mode
        pty.terminal.c_lflag &= !crate::terminal::ISIG; // disable ISIG
        pty.terminal.c_lflag &= !crate::terminal::ECHO; // no echo

        // Ctrl-C without ISIG should pass through as data
        let sig = pty.process_master_input(0x03);
        assert!(sig.is_none());
        assert!(pty.slave_has_data());

        let mut buf = [0u8; 8];
        let n = pty.slave_read(&mut buf);
        assert_eq!(&buf[..n], &[0x03]); // raw byte passed through

        reset_table();
    }
}
