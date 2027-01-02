//! Requests of whoever owns the computer: the page that shows it, or the program
//! that embeds it.
//!
//! A request is one record ([`kandelo_shared::computer_request_wire`]). The
//! host passes it on unread and takes the answer in pieces, so the kernel never
//! holds a whole file for it. What is to be written comes in pieces too. A
//! request that has to wait, for a file that is fetched first, for a change or
//! for a program that reads its input or answers, stays here, and a [`KIND_COMPUTER_REQUEST`] notice tells the host to go on.
//! The number of a request is its owner's.
//!
//! The filesystem is copied to an image within one call of the host. The copy
//! has all or nothing of what a request changes if the host hands over all of
//! the request without doing something else in between.
//!
//! The owner may do with files and processes what root may. Still, a page can be wrong or
//! taken over, so nothing in a record is trusted.

use alloc::collections::BTreeMap;

use kandelo_shared::device_notice_wire::KIND_COMPUTER_REQUEST;
use kandelo_shared::computer_request_wire as wire;
use kandelo_shared::mode::{S_IFDIR, S_IFMT, S_IFREG};
use kandelo_shared::{Errno, WasmStat};

use crate::IoBuffer;
use crate::dri::modes::DisplayReport;
use crate::exchange::ids::{self, ExchangeId};
use crate::exchange::offers::Offer;
use crate::exchange::{activation, batches, device, outputs, streams, wire as exchange_wire};
use crate::process::{HostIO, Process};
use crate::process_table::{ProcessTable, SYNTHETIC_INIT_PID};
use crate::{audio, clipboard, fs_changes, host_input, input, computer_report, owner_program, rootfs, syscall_counts, syscall_trace, syscalls};

/// Requests that wait at one time.
const MAX_REQUESTS: usize = 1024;
/// The longest path, without the zero byte that a program would add.
const MAX_NAME: usize = kandelo_shared::platform_limits::PATH_MAX_BYTES - 1;
/// How many bytes describe a file. An answer has at least this much room.
pub const DESCRIPTION: usize = size_of::<WasmStat>();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    DescribeFile,
    /// `made`: when the computer was made of an image that a person has.
    ListDirectory { made: Option<(i64, u32)> },
    ReadFile { from: i64, most: u64, whole: bool, renew: bool },
    RetryDownloads,
    ListDownloads,
    WriteFile { mode: u32, length: u64, lasting: bool },
    PrepareDirectory { mode: u32, uid: u32, gid: u32, lasting: bool },
    RemoveFile,
    Watch,
    ListProcesses,
    ProcessMaps(u32),
    ForkCount(u32),
    Signal { pid: u32, signum: u32 },
    KernelMemory,
    SyscallCounts,
    TraceSyscalls { on: bool },
    GiveInput { pid: u32, length: u64, last: bool },
    Type { pid: u32, length: u64 },
    ResizeTerminal { pid: u32, rows: u16, columns: u16 },
    CloseTerminal { pid: u32 },
    ReportInput { length: u64 },
    ReportDisplay { crtc: u32, report: DisplayReport },
    OfferText { length: u64, timeout_ms: u32 },
    /// `made`: the one that there is.
    NextSelection { timeout_ms: u32, made: bool },
    OfferFiles { length: u64 },
    CancelOffer,
    AcceptOutputs(bool),
    ReadOutput { from: u64, most: u64 },
    OutputEnd,
    ReleaseOutput,
    FeedStream { source: u64, length: u64, then: Then },
    Consumer,
    WatchExchange,
    /// The host has the program behind this handle, or it is a file.
    RunProgram { image: Option<i64>, length: u64 },
    SoundEnd { timeout_ms: u32 },
}

/// How an offered stream goes on after some bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    GoesOn,
    Ends,
    Fails,
}

impl Kind {
    /// How many bytes come after the name, for a kind that has some.
    fn body(self) -> Option<u64> {
        match self {
            Self::WriteFile { length, .. }
            | Self::GiveInput { length, .. }
            | Self::Type { length, .. }
            | Self::ReportInput { length }
            | Self::OfferText { length, .. }
            | Self::OfferFiles { length }
            | Self::FeedStream { length, .. }
            | Self::RunProgram { length, .. } => Some(length),
            _ => None,
        }
    }

    fn has_name(self) -> bool {
        use Kind::*;
        self.is_about_a_file()
            || matches!(self, Watch | OfferFiles { .. } | CancelOffer | ReadOutput { .. } | OutputEnd | ReleaseOutput)
            || matches!(self, RunProgram { image: None, .. })
    }

    fn is_about_a_file(self) -> bool {
        use Kind::*;
        matches!(
            self,
            DescribeFile | ListDirectory { .. } | ReadFile { .. } | WriteFile { .. } | PrepareDirectory { .. } | RemoveFile
        )
    }
}

/// How far the answer is.
enum Progress {
    /// The bytes up to `at` are in the file or the terminal, or here if they
    /// are of use only when all have come.
    Taking { at: u64, held: IoBuffer<u8> },
    /// The host gave the bytes up to `at`. All but the `rest` of them are in
    /// the pipe. It gives no more until there is no rest.
    Giving { pipe: usize, at: u64, rest: IoBuffer<u8> },
    /// The same for a stream, which is no pipe of a program.
    Feeding { at: u64, rest: IoBuffer<u8> },
    /// The bytes up to `at` are in the offer.
    Offering { at: u64, offer: Offer },
    /// The next bytes are at `at` in the output, of which `left` are wanted.
    Output { id: ExchangeId, at: u64, left: u64 },
    NotBegun,
    /// How much the host has of the answer about a program (`owner_program`).
    Program { given: usize },
    /// The clipboard's agent has yet to do something, with this offer or, if
    /// it is 0, of its own accord.
    Asked { offer: u32 },
    /// The next bytes are at `at` in the file. The answer ends after `left`,
    /// or fails if it was to be the `whole` file.
    File { at: i64, left: u64, whole: bool },
    /// All of the answer, and how much of it the host has.
    Ready { bytes: IoBuffer<u8>, given: usize },
}

struct Request {
    kind: Kind,
    name: IoBuffer<u8>,
    progress: Progress,
    waits: bool,
}

static REQUESTS: spin::Mutex<ComputerRequests> = spin::Mutex::new(ComputerRequests::new());

pub fn with<R>(f: impl FnOnce(&mut ComputerRequests) -> R) -> R {
    f(&mut REQUESTS.lock())
}

pub struct ComputerRequests {
    requests: BTreeMap<u32, Request>,
}

fn word(record: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(record[at..at + 4].try_into().unwrap())
}

fn value(record: &[u8], index: usize) -> u64 {
    let at = wire::VALUES_OFFSET + 8 * index;
    u64::from_le_bytes(record[at..at + 8].try_into().unwrap())
}

fn flag(value: u64) -> Result<bool, Errno> {
    if value <= 1 { Ok(value == 1) } else { Err(Errno::EINVAL) }
}

fn number(value: u64) -> Result<u32, Errno> {
    u32::try_from(value).map_err(|_| Errno::EINVAL)
}

/// The lower and the upper half.
fn halves(value: u64) -> (u32, u32) {
    (value as u32, (value >> 32) as u32)
}

fn mode(value: u64) -> Result<u32, Errno> {
    number(value).and_then(|mode| if mode <= 0o7777 { Ok(mode) } else { Err(Errno::EINVAL) })
}

/// Without files of its own the computer has the host's, which are not for a
/// page.
fn check_own_files() -> Result<(), Errno> {
    if rootfs::is_enabled() { Ok(()) } else { Err(Errno::ENOENT) }
}

/// Have the changes on a saved computer's disk.
fn keep(lasting: bool) -> Result<(), Errno> {
    if lasting { rootfs::sync_persistence() } else { Ok(()) }
}

impl Request {
    /// Read the first piece of a request. Returns with it the bytes after the
    /// name.
    fn read(record: &[u8]) -> Result<(Self, &[u8]), Errno> {
        if record.len() < wire::HEADER_BYTES {
            return Err(Errno::EINVAL);
        }
        let values: [u64; wire::VALUE_COUNT] = core::array::from_fn(|index| value(record, index));
        let unused = |from: usize| values[from..].iter().all(|value| *value == 0);
        let kind = match word(record, wire::KIND_OFFSET) {
            wire::KIND_DESCRIBE_FILE if unused(0) => Kind::DescribeFile,
            wire::KIND_LIST_DIRECTORY if unused(2) => {
                let nanoseconds = u32::try_from(values[1]).ok().filter(|&part| part < 1_000_000_000).ok_or(Errno::EINVAL)?;
                let seconds = i64::try_from(values[0]).map_err(|_| Errno::EINVAL)?;
                Kind::ListDirectory { made: (values[..2] != [0, 0]).then_some((seconds, nanoseconds)) }
            }
            wire::KIND_READ_FILE if values[2] <= 1 && values[3] <= 1 => Kind::ReadFile {
                from: i64::try_from(values[0]).map_err(|_| Errno::EINVAL)?,
                most: values[1],
                whole: values[2] == 1,
                renew: values[3] == 0,
            },
            wire::KIND_RETRY_DOWNLOADS if unused(0) => Kind::RetryDownloads,
            wire::KIND_LIST_DOWNLOADS if unused(0) => Kind::ListDownloads,
            wire::KIND_WRITE_FILE if values[2] == 0 && values[1] <= i64::MAX as u64 => {
                Kind::WriteFile { mode: mode(values[0])?, length: values[1], lasting: flag(values[3])? }
            }
            wire::KIND_PREPARE_DIRECTORY => Kind::PrepareDirectory {
                mode: mode(values[0])?,
                uid: number(values[1])?,
                gid: number(values[2])?,
                lasting: flag(values[3])?,
            },
            wire::KIND_REMOVE_FILE if unused(0) => Kind::RemoveFile,
            wire::KIND_WATCH if unused(0) => Kind::Watch,
            wire::KIND_LIST_PROCESSES if unused(0) => Kind::ListProcesses,
            wire::KIND_PROCESS_MAPS if unused(1) => Kind::ProcessMaps(number(values[0])?),
            wire::KIND_FORK_COUNT if unused(1) => Kind::ForkCount(number(values[0])?),
            wire::KIND_SIGNAL if unused(2) => Kind::Signal { pid: number(values[0])?, signum: number(values[1])? },
            wire::KIND_KERNEL_MEMORY if unused(0) => Kind::KernelMemory,
            wire::KIND_SYSCALL_COUNTS if unused(0) => Kind::SyscallCounts,
            wire::KIND_GIVE_INPUT if unused(3) => {
                Kind::GiveInput { pid: number(values[0])?, length: values[1], last: flag(values[2])? }
            }
            wire::KIND_TYPE if unused(2) => Kind::Type { pid: number(values[0])?, length: values[1] },
            wire::KIND_RESIZE_TERMINAL if unused(3) => Kind::ResizeTerminal {
                pid: number(values[0])?,
                rows: u16::try_from(values[1]).map_err(|_| Errno::EINVAL)?,
                columns: u16::try_from(values[2]).map_err(|_| Errno::EINVAL)?,
            },
            wire::KIND_CLOSE_TERMINAL if unused(1) => Kind::CloseTerminal { pid: number(values[0])? },
            wire::KIND_REPORT_INPUT if unused(1) => {
                if values[0] > wire::MAX_INPUT_REPORT {
                    return Err(Errno::EMSGSIZE);
                }
                Kind::ReportInput { length: values[0] }
            }
            wire::KIND_REPORT_DISPLAY => {
                let (crtc, reference) = halves(values[0]);
                let reference = flag(reference.into())?;
                let [(width, height), maximum, mm] = [values[1], values[2], values[3]].map(halves);
                let report = DisplayReport {
                    width,
                    height,
                    maximum: (maximum.0 != 0 && maximum.1 != 0).then_some(maximum),
                    mm: if reference { (0, 0) } else { mm },
                    reference,
                };
                Kind::ReportDisplay { crtc, report }
            }
            wire::KIND_OFFER_TEXT if unused(2) => {
                if values[0] > kandelo_shared::clipboard::MAX_TEXT_BYTES.into() {
                    return Err(Errno::EMSGSIZE);
                }
                Kind::OfferText { length: values[0], timeout_ms: number(values[1])? }
            }
            wire::KIND_NEXT_SELECTION if unused(2) => {
                Kind::NextSelection { timeout_ms: number(values[0])?, made: flag(values[1])? }
            }
            wire::KIND_OFFER_FILES if values[0] == 0 && unused(2) => Kind::OfferFiles { length: values[1] },
            wire::KIND_CANCEL_OFFER if unused(0) => Kind::CancelOffer,
            wire::KIND_ACCEPT_OUTPUTS if unused(1) => Kind::AcceptOutputs(flag(values[0])?),
            wire::KIND_READ_OUTPUT if unused(2) => Kind::ReadOutput { from: values[0], most: values[1] },
            wire::KIND_OUTPUT_END if unused(0) => Kind::OutputEnd,
            wire::KIND_RELEASE_OUTPUT if unused(0) => Kind::ReleaseOutput,
            wire::KIND_FEED_STREAM if unused(3) => Kind::FeedStream {
                source: values[0],
                length: values[1],
                then: match values[2] {
                    wire::exchange::GOES_ON => Then::GoesOn,
                    wire::exchange::ENDS => Then::Ends,
                    wire::exchange::FAILS => Then::Fails,
                    _ => return Err(Errno::EINVAL),
                },
            },
            wire::KIND_CONSUMER if unused(0) => Kind::Consumer,
            wire::KIND_WATCH_EXCHANGE if unused(0) => Kind::WatchExchange,
            wire::KIND_RUN_PROGRAM if unused(2) => {
                // Before any of it is held.
                if values[1] > owner_program::MAX_BODY {
                    return Err(Errno::E2BIG);
                }
                let image = match values[0] {
                    0 => None,
                    handle if handle >= wire::run_program::FIRST_IMAGE_HANDLE => {
                        Some(i64::try_from(handle).map_err(|_| Errno::EINVAL)?)
                    }
                    _ => return Err(Errno::EINVAL),
                };
                Kind::RunProgram { image, length: values[1] }
            }
            wire::KIND_SOUND_END if unused(1) => Kind::SoundEnd { timeout_ms: number(values[0])? },
            wire::KIND_TRACE_SYSCALLS if unused(1) => Kind::TraceSyscalls { on: flag(values[0])? },
            _ => return Err(Errno::EINVAL),
        };
        let length = word(record, wire::NAME_LENGTH_OFFSET) as usize;
        let (name, rest) = record[wire::HEADER_BYTES..].split_at_checked(length).ok_or(Errno::EINVAL)?;
        let has_body = kind.body().is_some();
        if name.contains(&0) || (!has_body && !rest.is_empty()) || (!kind.has_name() && !name.is_empty()) {
            return Err(Errno::EINVAL);
        }
        if name.len() > MAX_NAME {
            return Err(Errno::ENAMETOOLONG);
        }
        let progress = if has_body { Progress::Taking { at: 0, held: IoBuffer::new() } } else { Progress::NotBegun };
        Ok((Self { kind, name: IoBuffer::copy_from(name)?, progress, waits: false }, rest))
    }

    /// Take the next `bytes` of the body. Returns whether they are the last.
    /// `EAGAIN` says that they were taken, but that the host has to wait before
    /// it gives more.
    fn take(
        &mut self,
        id: u32,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        bytes: &[u8],
    ) -> Result<bool, Errno> {
        let length = self.kind.body().ok_or(Errno::EEXIST)?;
        let (Progress::Taking { at, .. }
        | Progress::Giving { at, .. }
        | Progress::Feeding { at, .. }
        | Progress::Offering { at, .. }) = self.progress
        else {
            return Err(Errno::EEXIST);
        };
        let end = at + bytes.len() as u64;
        if end > length {
            return Err(Errno::EINVAL);
        }
        match self.kind {
            Kind::WriteFile { mode, lasting, .. } => {
                check_own_files()?;
                let start = i64::try_from(at).map_err(|_| Errno::EFBIG)?;
                let replace = (at == 0).then_some(mode);
                syscalls::write_kernel_file(init(table)?, host, &self.name, start, bytes, replace)
                    .and_then(|()| keep(lasting && end == length))
                    .map_err(cannot_wait)?;
            }
            Kind::Type { pid, .. } => table.write_pty_input(terminal(table, pid)?, bytes)?,
            Kind::GiveInput { pid, .. } => {
                let pipe = match &self.progress {
                    Progress::Giving { pipe, rest, .. } if rest.is_empty() => *pipe,
                    // The host did not wait.
                    Progress::Giving { .. } => return Err(Errno::EINVAL),
                    _ => host_input::with(|input| input.begin(table, id, pid))?,
                };
                self.progress = Progress::Giving { pipe, at: end, rest: IoBuffer::copy_from(bytes)? };
                return self.go_on(id);
            }
            Kind::ReportInput { .. } | Kind::OfferText { .. } | Kind::RunProgram { .. } => {
                if let Progress::Taking { held, .. } = &mut self.progress {
                    held.try_reserve(bytes.len())?;
                    held.extend_from_slice(bytes);
                }
            }
            Kind::FeedStream { .. } => {
                // The host did not wait.
                if matches!(&self.progress, Progress::Feeding { rest, .. } if !rest.is_empty()) {
                    return Err(Errno::EINVAL);
                }
                self.progress = Progress::Feeding { at: end, rest: IoBuffer::copy_from(bytes)? };
                return self.go_on(id);
            }
            Kind::OfferFiles { .. } => {
                let now = syscalls::exchange_now_ms(host)?;
                if let Progress::Taking { .. } = self.progress {
                    self.progress = Progress::Offering { at, offer: Offer::begin(&self.name, now)? };
                }
                let Progress::Offering { at, offer } = &mut self.progress else { unreachable!("begun above") };
                offer.take(bytes, now)?;
                *at = end;
                if end == length {
                    let answer = offer.commit(init(table)?, host)?;
                    self.progress = ready(answer);
                    owe_settle();
                }
                return Ok(end == length);
            }
            _ => unreachable!("it has no body"),
        }
        if let Progress::Taking { at, .. } = &mut self.progress {
            *at = end;
        }
        if end < length {
            return Ok(false);
        }
        let Progress::Taking { held, .. } = core::mem::replace(&mut self.progress, ready(IoBuffer::new())) else {
            unreachable!("it takes bytes")
        };
        match self.kind {
            Kind::Type { .. } => owe_settle(),
            Kind::ReportInput { .. } => {
                // What came before a damaged record counts.
                owe_settle();
                let (seconds, nanoseconds) =
                    host.host_clock_gettime(kandelo_shared::clock::CLOCK_MONOTONIC).unwrap_or((0, 0));
                input::report(table, &held, seconds, (nanoseconds / 1000) as i32)?;
            }
            Kind::OfferText { timeout_ms, .. } => {
                let offer = clipboard::offer(&held, id, clipboard::deadline(host, timeout_ms)?)?;
                owe_settle();
                self.progress = Progress::Asked { offer };
            }
            Kind::RunProgram { image, .. } => {
                owner_program::with(|programs| programs.order(table, host, id, &self.name, image, &held))?;
                self.progress = Progress::Program { given: 0 };
            }
            _ => {}
        }
        Ok(true)
    }

    /// Write what there is of a program's input. Returns whether it is all of
    /// it, and `EAGAIN` as [`Self::take`] does.
    fn go_on(&mut self, id: u32) -> Result<bool, Errno> {
        if let (Kind::FeedStream { source, length, then }, Progress::Feeding { at, rest }) =
            (self.kind, &mut self.progress)
        {
            let written = streams::feed(id, source, rest)?;
            if written > 0 {
                owe_settle();
            }
            if written < rest.len() {
                *rest = IoBuffer::copy_from(&rest[written..])?;
                return Err(Errno::EAGAIN);
            }
            *rest = IoBuffer::new();
            if *at < length {
                return Ok(false);
            }
            if then != Then::GoesOn {
                streams::end_input(source, then == Then::Fails)?;
                owe_settle();
            }
            self.progress = ready(IoBuffer::new());
            return Ok(true);
        }
        let (Kind::GiveInput { length, last, .. }, Progress::Giving { pipe, at, rest }) = (self.kind, &mut self.progress)
        else {
            return Ok(true);
        };
        let written = host_input::with(|input| input.write(id, *pipe, rest))?;
        if written > 0 {
            owe_settle();
        }
        if written < rest.len() {
            *rest = IoBuffer::copy_from(&rest[written..])?;
            return Err(Errno::EAGAIN);
        }
        *rest = IoBuffer::new();
        if *at < length {
            return Ok(false);
        }
        host_input::with(|input| input.end(id, *pipe, last));
        self.progress = ready(IoBuffer::new());
        Ok(true)
    }

    /// Fill `out` with the next bytes of the answer. Returns how many, and
    /// whether the answer ends with them.
    fn answer(
        &mut self,
        id: u32,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        out: &mut [u8],
    ) -> Result<(usize, bool), Errno> {
        // Without an image there still are scratch files that can change.
        if self.kind.is_about_a_file() {
            check_own_files()?;
        }
        if !self.go_on(id)? {
            // The host can give the next piece.
            return Ok((0, false));
        }
        let mut filled = 0;
        while filled < out.len() {
            match self.next(id, table, host, &mut out[filled..]) {
                Ok(0) => return Ok((filled, true)),
                Ok(count) => filled += count,
                // It comes up again when the host asks for more.
                Err(_) if filled > 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok((filled, false))
    }

    /// Some of the next bytes of the answer, or 0 after its end.
    fn next(
        &mut self,
        id: u32,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        out: &mut [u8],
    ) -> Result<usize, Errno> {
        if let Progress::Asked { offer } = self.progress {
            self.progress = ready(clipboard_answer(offer, clipboard::outcome(id).ok_or(Errno::EAGAIN)?)?);
        }
        if let Progress::NotBegun = self.progress {
            self.progress = match self.kind {
                Kind::DescribeFile => {
                    let mut bytes = IoBuffer::new();
                    append_description(&mut bytes, &self.describe(init(table)?, host)?)?;
                    ready(bytes)
                }
                Kind::ListDirectory { made } => ready(self.list(made, init(table)?, host)?),
                Kind::RetryDownloads => {
                    crate::resolved::renew_all();
                    return Ok(0);
                }
                Kind::ListDownloads => {
                    let mut bytes = IoBuffer::new();
                    if rootfs::is_enabled() {
                        for address in rootfs::download_addresses()?.iter() {
                            append_blob(&mut bytes, address)?;
                        }
                    }
                    ready(bytes)
                }
                Kind::ReadFile { from, most, whole, renew } => {
                    let stat = self.describe(init(table)?, host)?;
                    match stat.st_mode & S_IFMT {
                        S_IFREG => {}
                        S_IFDIR => return Err(Errno::EISDIR),
                        _ => return Err(Errno::EINVAL),
                    }
                    if whole && stat.st_size > most {
                        return Err(Errno::EFBIG);
                    }
                    if renew {
                        syscalls::inspect_namespace_renew_download(init(table)?, host, &self.name)?;
                    }
                    let mut description = IoBuffer::new();
                    append_description(&mut description, &stat)?;
                    out[..DESCRIPTION].copy_from_slice(&description);
                    // One byte more shows that the file became too long.
                    let left = if whole { most.saturating_add(1) } else { most };
                    self.progress = Progress::File { at: from, left, whole };
                    return Ok(DESCRIPTION);
                }
                Kind::PrepareDirectory { mode, uid, gid, lasting } => {
                    syscalls::prepare_kernel_directory(host, &self.name, mode, uid, gid)
                        .and_then(|()| keep(lasting))
                        .map_err(cannot_wait)?;
                    return Ok(0);
                }
                Kind::RemoveFile => {
                    syscalls::remove_kernel_file(init(table)?, host, &self.name).map_err(cannot_wait)?;
                    return Ok(0);
                }
                Kind::Watch => return fs_changes::take(id, out),
                Kind::ListProcesses => ready(computer_report::processes(table, host)?),
                Kind::ProcessMaps(pid) => {
                    ready(crate::procfs::generate_maps(table.get(pid).ok_or(Errno::ESRCH)?)?)
                }
                Kind::ForkCount(pid) => {
                    let count = table.get(pid).ok_or(Errno::ESRCH)?.fork_count();
                    ready(IoBuffer::copy_from(&count.to_le_bytes())?)
                }
                Kind::Signal { pid, signum } => {
                    computer_report::signal(table, host, pid, signum)?;
                    return Ok(0);
                }
                Kind::KernelMemory => ready(IoBuffer::copy_from(&kernel_memory().to_le_bytes())?),
                Kind::SyscallCounts => {
                    let mut bytes = IoBuffer::new();
                    for counts in syscall_counts::all() {
                        computer_report::append_words(&mut bytes, &counts)?;
                    }
                    ready(bytes)
                }
                Kind::TraceSyscalls { on } => return syscall_trace::with(|trace| {
                    if trace.enabled() != on {
                        trace.set_enabled(on);
                    }
                    trace.take(out)
                }),
                Kind::ResizeTerminal { pid, rows, columns } => {
                    table.set_pty_winsize(terminal(table, pid)?, rows, columns, host)?;
                    owe_settle();
                    return Ok(0);
                }
                Kind::CloseTerminal { pid } => {
                    let index = terminal(table, pid)?;
                    crate::pty::get_pty(index).ok_or(Errno::ESRCH)?.close_master();
                    owe_settle();
                    return Ok(0);
                }
                Kind::ReportDisplay { crtc, report } => {
                    let (width, height) = crate::dri::kms::report_display(crtc, report).ok_or(Errno::ENXIO)?;
                    owe_settle();
                    let drawn = crate::dri::kms::drawn_size().unwrap_or_default();
                    let mut bytes = IoBuffer::new();
                    computer_report::append_words(&mut bytes, &[width, height, drawn.0, drawn.1])?;
                    ready(bytes)
                }
                Kind::NextSelection { made: true, .. } => {
                    let copy = ready(IoBuffer::copy_from(clipboard::take_copy().ok_or(Errno::ENXIO)?)?);
                    owe_settle();
                    copy
                }
                Kind::NextSelection { timeout_ms, .. } => {
                    clipboard::await_selection(id, clipboard::deadline(host, timeout_ms)?);
                    owe_settle();
                    self.progress = Progress::Asked { offer: 0 };
                    return Err(Errno::EAGAIN);
                }
                Kind::CancelOffer => {
                    batches::cancel(&ids::parse(&self.name)?)?;
                    owe_settle();
                    return Ok(0);
                }
                Kind::AcceptOutputs(accept) => {
                    device::set_outputs_accepting(accept);
                    owe_settle();
                    return Ok(0);
                }
                Kind::ReadOutput { from, most } => {
                    let output = ids::parse(&self.name)?;
                    if !streams::is_output(&output) {
                        Progress::Output { id: output, at: from, left: most }
                    } else if from != 0 || most == 0 {
                        return Err(Errno::EINVAL);
                    } else {
                        let room = usize::try_from(most).unwrap_or(usize::MAX).min(out.len());
                        // Whoever writes it may wait for a reader or for room.
                        owe_settle();
                        let count = streams::read_output(id, &output, &mut out[..room])?;
                        self.progress = ready(IoBuffer::new());
                        return Ok(count);
                    }
                }
                Kind::OutputEnd => {
                    let end = outputs::end_state(&ids::parse(&self.name)?)?.ok_or(Errno::ENODATA)?;
                    ready(IoBuffer::copy_from(&end)?)
                }
                Kind::ReleaseOutput => {
                    outputs::release_output(&ids::parse(&self.name)?)?;
                    owe_settle();
                    return Ok(0);
                }
                Kind::Consumer => {
                    let mut bytes = IoBuffer::new();
                    exchange_wire::append_consumer(&mut bytes, activation::consumer(init(table)?, host))?;
                    ready(bytes)
                }
                Kind::WatchExchange => return batches::take_events(id, out),
                Kind::SoundEnd { timeout_ms } => {
                    return audio::await_end(id, crate::wait_park::now_ns(host)?, timeout_ms).map(|()| 0);
                }
                Kind::WriteFile { .. }
                | Kind::GiveInput { .. }
                | Kind::Type { .. }
                | Kind::ReportInput { .. }
                | Kind::OfferText { .. }
                | Kind::OfferFiles { .. }
                | Kind::FeedStream { .. }
                | Kind::RunProgram { .. } => unreachable!("it takes bytes first"),
            };
        }
        match &mut self.progress {
            Progress::NotBegun | Progress::Asked { .. } => unreachable!("begun above"),
            // The host asks for the answer, but the file is not complete.
            Progress::Taking { .. }
            | Progress::Giving { .. }
            | Progress::Feeding { .. }
            | Progress::Offering { .. } => Err(Errno::EINVAL),
            Progress::Output { id, at, left } => {
                let room = usize::try_from(*left).unwrap_or(usize::MAX).min(out.len());
                let count = outputs::read_output(id, *at, &mut out[..room])?;
                *at += count as u64;
                *left -= count as u64;
                Ok(count)
            }
            Progress::Program { given } => {
                let count = owner_program::with(|programs| programs.answer(id, *given, out))?;
                *given += count;
                Ok(count)
            }
            Progress::File { left: 0, whole, .. } => if *whole { Err(Errno::EFBIG) } else { Ok(0) },
            Progress::File { at, left, .. } => {
                let room = usize::try_from(*left).unwrap_or(usize::MAX).min(out.len());
                let count = syscalls::inspect_namespace_read_file(init(table)?, host, &self.name, *at, &mut out[..room])?;
                *at = at.checked_add(count as i64).ok_or(Errno::EOVERFLOW)?;
                *left -= count as u64;
                Ok(count)
            }
            Progress::Ready { bytes, given } => {
                let count = out.len().min(bytes.len() - *given);
                out[..count].copy_from_slice(&bytes[*given..*given + count]);
                *given += count;
                Ok(count)
            }
        }
    }

    fn describe(&self, proc: &Process, host: &mut dyn HostIO) -> Result<WasmStat, Errno> {
        syscalls::inspect_namespace_stat(proc, host, &self.name, true)
    }

    fn list(
        &self, made: Option<(i64, u32)>, proc: &Process, host: &mut dyn HostIO,
    ) -> Result<IoBuffer<u8>, Errno> {
        let directory = syscalls::inspect_namespace_stat(proc, host, &self.name, true)?;
        let unchanged = crate::rootfs::unchanged_entries(&directory, made)?;
        let mut bytes = IoBuffer::new();
        for (name, stat, target) in syscalls::inspect_namespace_directory(proc, host, &self.name)? {
            append_blob(&mut bytes, &name)?;
            append_description(&mut bytes, &stat)?;
            append_blob(&mut bytes, target.as_deref().unwrap_or(b""))?;
            bytes.try_reserve(4)?;
            bytes.extend_from_slice(&u32::from(!unchanged.has(&stat)).to_le_bytes());
        }
        Ok(bytes)
    }
}

impl ComputerRequests {
    const fn new() -> Self {
        Self { requests: BTreeMap::new() }
    }

    /// Take on the request that `piece` describes, or go on with one that is
    /// not complete. Returns whether it is now: then its answer is the next
    /// thing the host asks for. `EAGAIN` says that the piece was taken, and a
    /// notice when to ask for more. The first piece has at least the name.
    pub fn take(
        &mut self,
        id: u32,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        piece: &[u8],
    ) -> Result<bool, Errno> {
        if let Some(request) = self.requests.get_mut(&id) {
            let result = request.take(id, table, host, piece);
            // A second request with this number does not end the first.
            if !matches!(result, Ok(_) | Err(Errno::EAGAIN | Errno::EEXIST)) {
                self.end(id);
            }
            return result;
        }
        if self.requests.len() >= MAX_REQUESTS {
            return Err(Errno::ENOBUFS);
        }
        let (request, bytes) = Request::read(piece)?;
        let kind = request.kind;
        // Only the host that runs the kernel can see a program through. It says
        // in its own request what a page may ask for.
        if matches!(kind, Kind::RunProgram { .. }) && id < wire::FIRST_HOST_REQUEST {
            return Err(Errno::EPERM);
        }
        if kind == Kind::Watch {
            fs_changes::watch(id, &request.name)?;
        }
        if kind == Kind::WatchExchange {
            batches::watch(id)?;
        }
        let request = self.requests.entry(id).or_insert(request);
        if kind.body().is_none() {
            return Ok(true);
        }
        let result = request.take(id, table, host, bytes);
        if !matches!(result, Ok(_) | Err(Errno::EAGAIN)) {
            self.end(id);
        }
        result
    }

    /// The host wants no more of this answer.
    pub fn end(&mut self, id: u32) {
        match self.requests.remove(&id) {
            Some(Request { kind: Kind::Watch, .. }) => fs_changes::end(id),
            Some(Request { kind: Kind::OfferText { .. } | Kind::NextSelection { .. }, .. }) => clipboard::forget(id),
            Some(Request { kind: Kind::WatchExchange, .. }) => batches::unwatch(id),
            Some(Request { kind: Kind::SoundEnd { .. }, .. }) => audio::forget_end(id),
            Some(Request { progress: Progress::Program { .. }, .. }) => owner_program::with(|programs| programs.end(id)),
            Some(Request { kind: Kind::FeedStream { .. } | Kind::ReadOutput { .. }, .. }) => streams::give_up(id),
            Some(Request { progress: Progress::Giving { pipe, .. }, .. }) => {
                host_input::with(|input| input.end(id, pipe, false));
            }
            _ => {}
        }
    }

    /// Put the next bytes of the answer to request `id` in `out`. Returns how
    /// many, and whether the answer ends with them. The request ends then, and
    /// with any error but `EAGAIN`: a notice says when to ask again.
    pub fn answer(
        &mut self,
        id: u32,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        out: &mut [u8],
    ) -> Result<(usize, bool), Errno> {
        if out.len() < DESCRIPTION {
            return Err(Errno::EINVAL);
        }
        let request = self.requests.get_mut(&id).ok_or(Errno::ESRCH)?;
        let result = request.answer(id, table, host, out);
        request.waits = result == Err(Errno::EAGAIN);
        if !request.waits && !matches!(result, Ok((_, false))) {
            self.end(id);
        }
        result
    }

    /// A fetched file is there, or will not come.
    pub fn content_settled(&mut self) {
        for (id, request) in &mut self.requests {
            let can_wait = request.kind.is_about_a_file() || matches!(request.kind, Kind::RunProgram { .. });
            if can_wait && core::mem::take(&mut request.waits) {
                crate::device_notice::push_once(KIND_COMPUTER_REQUEST, *id);
            }
        }
    }
}

fn ready(bytes: IoBuffer<u8>) -> Progress {
    Progress::Ready { bytes, given: 0 }
}

/// The answer after the clipboard's agent did its part, or did not.
fn clipboard_answer(offer: u32, status: i32) -> Result<IoBuffer<u8>, Errno> {
    if offer != 0 {
        let mut bytes = IoBuffer::new();
        computer_report::append_words(&mut bytes, &[offer, status as u32])?;
        return Ok(bytes);
    }
    if status != 0 {
        return Err(Errno::ETIMEDOUT);
    }
    IoBuffer::copy_from(clipboard::selection().ok_or(Errno::ENXIO)?)
}

/// The process with whose rights the owner uses files.
fn init(table: &ProcessTable) -> Result<&Process, Errno> {
    table.get(SYNTHETIC_INIT_PID).ok_or(Errno::ESRCH)
}

/// The terminal that the host started `pid` with, while that program runs and
/// the owner has not closed it.
fn terminal(table: &ProcessTable, pid: u32) -> Result<usize, Errno> {
    let runs = table.get(pid).is_some_and(|process| process.is_live_explicit_tid(pid));
    crate::pty::started_with(pid)
        .filter(|&index| runs && crate::pty::get_pty(index).is_some_and(|pty| pty.master_refs != 0))
        .ok_or(Errno::ESRCH)
}

/// Programs may wait for what this request brought.
fn owe_settle() {
    crate::wait_park::with(|parks| parks.owe_settle());
}

/// The size of the kernel's own memory, which never shrinks.
pub(crate) fn kernel_memory() -> u64 {
    #[cfg(target_arch = "wasm32")]
    return core::arch::wasm32::memory_size(0) as u64 * 65536;
    #[cfg(target_arch = "wasm64")]
    return core::arch::wasm64::memory_size(0) as u64 * 65536;
    #[cfg(not(any(target_arch = "wasm32", target_arch = "wasm64")))]
    0
}

/// `EAGAIN` would promise a notice.
fn cannot_wait(error: Errno) -> Errno {
    if error == Errno::EAGAIN { Errno::EIO } else { error }
}

/// Add `bytes` behind their length, a `u32`.
pub fn append_blob(out: &mut IoBuffer<u8>, bytes: &[u8]) -> Result<(), Errno> {
    let len = u32::try_from(bytes.len()).map_err(|_| Errno::EOVERFLOW)?;
    out.try_reserve(bytes.len().checked_add(4).ok_or(Errno::ENOMEM)?)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

// repr(C) includes padding. Never read it as bytes: initialize the wire record
// and copy each declared field using the authoritative Rust layout instead.
fn append_description(out: &mut IoBuffer<u8>, stat: &WasmStat) -> Result<(), Errno> {
    let start = out.len();
    out.try_reserve(size_of::<WasmStat>())?;
    out.extend_from_slice(&[0u8; size_of::<WasmStat>()]);
    macro_rules! field {
        ($field:ident) => {{
            let at = start + core::mem::offset_of!(WasmStat, $field);
            let bytes = stat.$field.to_le_bytes();
            out[at..at + bytes.len()].copy_from_slice(&bytes);
        }};
    }
    field!(st_dev);
    field!(st_ino);
    field!(st_mode);
    field!(st_nlink);
    field!(st_uid);
    field!(st_gid);
    field!(st_size);
    field!(st_atime_sec);
    field!(st_atime_nsec);
    field!(st_mtime_sec);
    field!(st_mtime_nsec);
    field!(st_ctime_sec);
    field!(st_ctime_nsec);
    field!(_pad);
    field!(st_rdev);
    field!(st_blksize);
    field!(st_blocks);
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::syscalls::tests::MockHostIO;
    use alloc::vec::Vec;
    use kandelo_shared::device_notice_wire::KIND_CLIPBOARD;

    fn record(kind: u32, name: &[u8], values: [u64; wire::VALUE_COUNT]) -> Vec<u8> {
        let mut record = [kind.to_le_bytes(), (name.len() as u32).to_le_bytes()].concat();
        record.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        record.extend_from_slice(name);
        record
    }

    struct Computer {
        requests: ComputerRequests,
        table: ProcessTable,
        host: MockHostIO,
        before: [bool; 2],
    }

    impl Drop for Computer {
        fn drop(&mut self) {
            crate::rootfs::set_enabled(self.before[0]);
            crate::tmpfs::set_enabled(self.before[1]);
            crate::rootfs::reset();
        }
    }

    impl Computer {
        /// `/file` says `hello world`, which the host has to fetch.
        fn new() -> Self {
            let before = [crate::rootfs::set_enabled(true), crate::tmpfs::set_enabled(true)];
            crate::rootfs::reset();
            crate::rootfs::tests::insert_deferred_file(b"/file", 11, 0o640, 12, 34).unwrap();
            crate::rootfs::set_deferred_source(b"/file", b"test:blob/7", b"").unwrap();
            crate::rootfs::symlink(b"file", b"/link", 0, 0).unwrap();
            let mut table = ProcessTable::new();
            table.ensure_init().unwrap();
            let mut host = MockHostIO::new();
            host.base_blobs.insert(7, b"hello world".to_vec());
            Self { requests: ComputerRequests::new(), table, host, before }
        }

        /// The next piece of an answer, for a host with room for `room` bytes.
        fn piece(&mut self, id: u32, room: usize) -> Result<(Vec<u8>, bool), Errno> {
            let mut out = alloc::vec![0; room];
            let (count, last) = self.requests.answer(id, &mut self.table, &mut self.host, &mut out)?;
            assert!(last || count > 0, "a piece brings something");
            out.truncate(count);
            Ok((out, last))
        }

        /// As the host asks after a notice: an answer can be empty.
        fn piece_or_end(&mut self, id: u32) -> Result<(Vec<u8>, bool), Errno> {
            let mut out = alloc::vec![0; 4096];
            let (count, last) = self.requests.answer(id, &mut self.table, &mut self.host, &mut out)?;
            out.truncate(count);
            Ok((out, last))
        }

        /// Hand over a request or a part of one. Returns whether it is complete.
        fn begin(&mut self, id: u32, piece: &[u8]) -> Result<bool, Errno> {
            self.requests.take(id, &mut self.table, &mut self.host, piece)
        }

        fn ask(&mut self, record: &[u8], room: usize) -> Result<Vec<u8>, Errno> {
            self.begin(1, record)?;
            let mut answer = Vec::new();
            loop {
                let (piece, last) = self.piece(1, room)?;
                answer.extend(piece);
                if last {
                    return Ok(answer);
                }
            }
        }

        fn read(&mut self, name: &[u8], values: [u64; 3]) -> Result<Vec<u8>, Errno> {
            let [from, most, whole] = values;
            let answer = self.ask(&record(wire::KIND_READ_FILE, name, [from, most, whole, 0]), DESCRIPTION)?;
            Ok(answer[DESCRIPTION..].to_vec())
        }
    }

    fn write_record(name: &[u8], mode: u64, bytes: &[u8]) -> Vec<u8> {
        [record(wire::KIND_WRITE_FILE, name, [mode, bytes.len() as u64, 0, 1]), bytes.to_vec()].concat()
    }

    #[test]
    fn only_the_host_itself_runs_a_program() {
        let mut computer = Computer::new();
        let request = record(wire::KIND_RUN_PROGRAM, b"/file", [0, 100, 0, 0]);
        assert_eq!(computer.begin(wire::FIRST_HOST_REQUEST - 1, &request), Err(Errno::EPERM));
        assert_eq!(computer.begin(wire::FIRST_HOST_REQUEST, &request), Ok(false), "its body is to come");
    }

    #[test]
    fn a_small_answer_is_one_piece() {
        let mut computer = Computer::new();
        computer.begin(1, &record(wire::KIND_READ_FILE, b"/file", [0, 11, 1, 0])).unwrap();
        let (piece, last) = computer.piece(1, 4096).unwrap();
        assert_eq!((&piece[DESCRIPTION..], last), (&b"hello world"[..], true));
        assert_eq!(computer.piece(1, 4096), Err(Errno::ESRCH));
    }

    fn field(description: &[u8], at: usize) -> u32 {
        word(description, at)
    }

    #[test]
    fn files_kept_for_speed_leave_room_for_a_listing() {
        let mut computer = Computer::new();
        let used = crate::io_buffer::IO_MEMORY.usage().0;
        crate::rootfs::fill_read_caches();
        // One kept piece of a file has four times this.
        let _limit = crate::io_buffer::test_budget(used + 256 * 1024);
        computer.ask(&record(wire::KIND_LIST_DIRECTORY, b"/", [0; 4]), 4096).unwrap();
    }

    #[test]
    fn files_are_described_listed_and_read() {
        let mut computer = Computer::new();
        let mode = core::mem::offset_of!(WasmStat, st_mode);
        let described = computer.ask(&record(wire::KIND_DESCRIBE_FILE, b"/link", [0; 4]), 4096).unwrap();
        assert_eq!(described.len(), DESCRIPTION);
        assert_eq!(field(&described, mode), S_IFREG | 0o640, "of the file that the link leads to");
        assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_uid)), 12);

        let list = record(wire::KIND_LIST_DIRECTORY, b"/", [0; 4]);
        let listed = computer.ask(&list, 4096).unwrap();
        assert_eq!(listed, computer.ask(&list, DESCRIPTION).unwrap(), "in pieces of any size");
        let mut expected = [4u32.to_le_bytes().as_slice(), b"file"].concat();
        expected.extend_from_slice(&described);
        expected.extend([0; 4]);
        // This root has no image.
        expected.extend(1u32.to_le_bytes());
        assert!(listed.starts_with(&expected));
        let link = &listed[expected.len()..];
        assert!(link.starts_with(&[4u32.to_le_bytes().as_slice(), b"link"].concat()));
        let target = &link[8 + DESCRIPTION..];
        assert!(target.starts_with(&[4u32.to_le_bytes().as_slice(), b"file"].concat()));

        assert_eq!(computer.read(b"/file", [0, 11, 1]).unwrap(), b"hello world");
        assert_eq!(computer.read(b"/file", [6, 3, 0]).unwrap(), b"wor");
        assert_eq!(computer.read(b"/file", [6, 0, 0]).unwrap(), b"");
        assert_eq!(computer.read(b"/file", [i64::MAX as u64, u64::MAX, 0]).unwrap(), b"");
        assert_eq!(computer.read(b"/file", [0, 10, 1]), Err(Errno::EFBIG));
        assert_eq!(computer.read(b"/", [0, 9, 0]), Err(Errno::EISDIR));
        assert_eq!(computer.read(b"/absent", [0, 9, 0]), Err(Errno::ENOENT));
        assert!(computer.requests.requests.is_empty(), "nothing stays of a request that has ended");

        crate::rootfs::set_enabled(false);
        assert_eq!(computer.read(b"/file", [0, 9, 0]), Err(Errno::ENOENT), "never a file of the host");
    }

    #[test]
    fn a_file_that_cannot_be_fetched_is_told_from_one_that_cannot_be_read() {
        let mut computer = Computer::new();
        computer.host.base_blobs.clear();
        assert_eq!(computer.read(b"/file", [0, 11, 0]), Err(Errno::ENODATA));
        // Written since, it needs nothing from there.
        let nothing = |_: crate::rootfs::ByteReq, _: &mut [u8]| Err(Errno::EIO);
        crate::rootfs::write_file_at(b"/file", 0, b"own", 0o640, true, nothing).unwrap();
        assert_eq!(computer.read(b"/file", [0, 11, 0]).unwrap(), b"own");
    }

    #[test]
    fn a_request_waits_for_a_file_that_is_fetched_first() {
        let mut computer = Computer::new();
        computer.host.blobs_pending = true;
        computer.begin(5, &record(wire::KIND_READ_FILE, b"/file", [0, 99, 1, 0])).unwrap();
        let (piece, last) = computer.piece(5, 4096).unwrap();
        assert_eq!((piece.len(), last), (DESCRIPTION, false));
        assert_eq!(computer.piece(5, 4096), Err(Errno::EAGAIN));
        crate::device_notice::take(usize::MAX);
        computer.requests.content_settled();
        computer.requests.content_settled();
        let notices = crate::device_notice::take(usize::MAX);
        assert_eq!(notices.iter().map(|notice| (notice.kind, notice.id)).collect::<Vec<_>>(), [(KIND_COMPUTER_REQUEST, 5)]);
        // It was some other file.
        assert_eq!(computer.piece(5, 4096), Err(Errno::EAGAIN));
        computer.host.blobs_pending = false;
        assert_eq!(computer.piece(5, DESCRIPTION).unwrap(), (b"hello world".to_vec(), true));
        computer.requests.content_settled();
        assert!(crate::device_notice::take(usize::MAX).is_empty(), "it does not wait any more");
        assert_eq!(computer.piece(5, 4096), Err(Errno::ESRCH));
    }

    #[test]
    fn a_file_is_written_in_pieces_of_any_size() {
        let mut computer = Computer::new();
        let whole = |file: &str| [0, file.len() as u64, 1];
        for size in [1, 4, 7, 100] {
            let text = alloc::format!("written {size} at a time");
            let request = write_record(b"/link", 0o4755, text.as_bytes());
            let first = wire::HEADER_BYTES + b"/link".len();
            assert_eq!(computer.begin(1, &request[..first]), Ok(false));
            let pieces = request[first..].chunks(size);
            let count = pieces.len();
            for (index, piece) in pieces.enumerate() {
                assert_eq!(computer.begin(1, piece), Ok(index + 1 == count));
            }
            assert_eq!(computer.piece(1, 4096), Ok((Vec::new(), true)));
            assert_eq!(computer.read(b"/file", whole(&text)).unwrap(), text.as_bytes(), "through the link");
        }
        let described = computer.ask(&record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4]), 4096).unwrap();
        assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_mode)), S_IFREG | 0o4755);
        assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_uid)), 12, "it is the same file");

        for (name, text) in [(b"/new".as_slice(), ""), (b"/tmp/new", "scratch"), (b"/new", "again")] {
            assert_eq!(computer.ask(&write_record(name, 0o600, text.as_bytes()), 4096), Ok(Vec::new()));
            assert_eq!(computer.read(name, whole(text)).unwrap(), text.as_bytes());
        }
        crate::rootfs::symlink(b"tmp", b"/scratch", 0, 0).unwrap();
        computer.ask(&write_record(b"/scratch/new", 0o600, b"through"), 4096).unwrap();
        assert_eq!(computer.read(b"/tmp/new", whole("through")).unwrap(), b"through", "from one filesystem to another");
        for (name, error) in [
            (b"/".as_slice(), Errno::EISDIR),
            (b"/absent/new", Errno::ENOENT),
            (b"/file/new", Errno::ENOTDIR),
            (b"/dev/null", Errno::EROFS),
        ] {
            assert_eq!(computer.ask(&write_record(name, 0o600, b"x"), 4096), Err(error));
        }
        crate::rootfs::set_enabled(false);
        assert_eq!(computer.ask(&write_record(b"/file", 0o600, b"x"), 4096), Err(Errno::ENOENT));
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn a_body_that_is_not_as_long_as_its_record_says_is_refused() {
        let mut computer = Computer::new();
        let request = write_record(b"/new", 0o600, b"12345");
        let start = request.len() - 5;
        assert_eq!(computer.ask(&[&request[..], b"6"].concat(), 4096), Err(Errno::EINVAL));
        assert_eq!(computer.begin(1, &request[..start + 2]), Ok(false));
        assert_eq!(computer.begin(1, b"3456"), Err(Errno::EINVAL));
        assert_eq!(computer.ask(&request[..start + 2], 4096), Err(Errno::EINVAL), "the host asks too early");
        for length in [6, i64::MAX as u64, 1 << 63, u64::MAX] {
            let damaged = [record(wire::KIND_WRITE_FILE, b"/new", [0o600, length, 0, 0]), b"12345".to_vec()].concat();
            assert_eq!(computer.ask(&damaged, 4096), Err(Errno::EINVAL));
        }
        // A second request with the number of one that waits does not end it.
        computer.begin(1, &record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4])).unwrap();
        assert_eq!(computer.begin(1, &request), Err(Errno::EEXIST));
        assert_eq!(computer.piece(1, 4096).unwrap().0.len(), DESCRIPTION);
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn directories_are_prepared_and_files_removed() {
        let mut computer = Computer::new();
        let prepare = |name: &[u8]| record(wire::KIND_PREPARE_DIRECTORY, name, [0o1770, 5, 6, 1]);
        assert_eq!(computer.ask(&prepare(b"/a/b/c"), 4096), Ok(Vec::new()));
        assert_eq!(computer.ask(&prepare(b"/a/b/c"), 4096), Ok(Vec::new()), "again");
        let mode = core::mem::offset_of!(WasmStat, st_mode);
        for (name, expected, uid) in [(b"/a/b".as_slice(), 0o755, 0), (b"/a/b/c", 0o1770, 5)] {
            let described = computer.ask(&record(wire::KIND_DESCRIBE_FILE, name, [0; 4]), 4096).unwrap();
            assert_eq!(field(&described, mode), S_IFDIR | expected);
            assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_uid)), uid);
        }
        for (name, error) in [
            (b"/file".as_slice(), Errno::ENOTDIR),
            (b"/tmp/a", Errno::EROFS),
            (b"/dev/a", Errno::EROFS),
            (b"a", Errno::EINVAL),
            (b"/a/../b", Errno::EINVAL),
            (b"", Errno::ENOENT),
        ] {
            assert_eq!(computer.ask(&prepare(name), 4096), Err(error));
        }

        let remove = |name: &[u8]| record(wire::KIND_REMOVE_FILE, name, [0; 4]);
        computer.ask(&write_record(b"/tmp/new", 0o600, b"x"), 4096).unwrap();
        for name in [b"/link".as_slice(), b"/file", b"/tmp/new"] {
            assert_eq!(computer.ask(&remove(name), 4096), Ok(Vec::new()));
            assert_eq!(computer.ask(&remove(name), 4096), Err(Errno::ENOENT));
        }
        assert_eq!(computer.ask(&remove(b"/a"), 4096), Err(Errno::EISDIR));
        assert_eq!(computer.ask(&remove(b"/dev/null"), 4096), Err(Errno::EROFS));
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn a_watch_goes_on_until_the_host_ends_it() {
        let mut computer = Computer::new();
        let watch = |name: &[u8]| record(wire::KIND_WATCH, name, [0; 4]);
        assert_eq!(computer.begin(7, &watch(b"/")), Ok(true));
        assert_eq!(computer.piece(7, 4096), Err(Errno::EAGAIN));
        crate::device_notice::take(usize::MAX);
        computer.requests.content_settled();
        assert!(crate::device_notice::take(usize::MAX).is_empty(), "no file has changed");
        computer.ask(&write_record(b"/new", 0o600, b"x"), 4096).unwrap();
        computer.ask(&record(wire::KIND_REMOVE_FILE, b"/file", [0; 4]), 4096).unwrap();
        let notices = crate::device_notice::take(usize::MAX);
        assert_eq!(notices.iter().map(|notice| (notice.kind, notice.id)).collect::<Vec<_>>(), [(KIND_COMPUTER_REQUEST, 7)]);
        let expected = [&[wire::CHANGED, 4, 0, 0, 0][..], b"/new", &[wire::REMOVED, 5, 0, 0, 0], b"/file"].concat();
        assert_eq!(computer.piece(7, 4096), Ok((expected, false)));
        assert_eq!(computer.piece(7, 4096), Err(Errno::EAGAIN));
        computer.requests.end(7);
        computer.requests.end(7);
        assert_eq!(computer.piece(7, 4096), Err(Errno::ESRCH));

        assert_eq!(computer.begin(7, &watch(b"/a/")), Err(Errno::EINVAL));
        crate::rootfs::set_enabled(false);
        computer.begin(7, &watch(b"/tmp")).unwrap();
        assert_eq!(computer.piece(7, 4096), Err(Errno::EAGAIN), "a computer without an image has scratch files");
        computer.requests.end(7);
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn processes_are_listed_and_get_signals() {
        use crate::process::ProcessState;
        let mut computer = Computer::new();
        // No file is involved.
        crate::rootfs::set_enabled(false);
        let pid = computer.table.create_process().unwrap();
        let process = computer.table.get_mut(pid).unwrap();
        process.argv = crate::process::ProcessStrings::copy_from(&[&b"/bin/sh"[..], b"-c", b"x y"]).unwrap();
        let list = record(wire::KIND_LIST_PROCESSES, b"", [0; 4]);
        let listed = computer.ask(&list, DESCRIPTION).unwrap();
        // Init comes first. Each has five numbers and two sizes.
        let texts = |record: &[u8]| {
            let name = 40 + word(record, 36) as usize;
            let end = name + 4 + word(record, name) as usize;
            (record[40..name].to_vec(), record[name + 4..end].to_vec(), end)
        };
        assert_eq!(word(&listed, 0), SYNTHETIC_INIT_PID);
        let second = &listed[texts(&listed).2..];
        assert_eq!((word(second, 0), word(second, 16)), (pid, b'R'.into()));
        assert_eq!(texts(second), (b"sh".to_vec(), b"/bin/sh\0-c\0x y\0".to_vec(), second.len()));

        let signal = |pid: u32, signum: u64| record(wire::KIND_SIGNAL, b"", [pid.into(), signum, 0, 0]);
        crate::wait_park::with(|parks| parks.begin_settle());
        assert_eq!(computer.ask(&signal(pid, 0), 4096), Ok(Vec::new()));
        assert!(!crate::wait_park::with(|parks| parks.awaits_settle()), "nothing has changed");
        assert_eq!(computer.ask(&signal(pid, 65), 4096), Err(Errno::EINVAL));
        for absent in [0, SYNTHETIC_INIT_PID, 999] {
            assert_eq!(computer.ask(&signal(absent, 15), 4096), Err(Errno::ESRCH));
        }
        assert_eq!(computer.ask(&signal(pid, 19), 4096), Ok(Vec::new()));
        assert_eq!(computer.table.get(pid).unwrap().state, ProcessState::Stopped);
        assert!(crate::wait_park::with(|parks| parks.awaits_settle()), "the host has to look after it");
        crate::wait_park::with(|parks| parks.begin_settle());
        let forks = record(wire::KIND_FORK_COUNT, b"", [pid.into(), 0, 0, 0]);
        assert_eq!(computer.ask(&forks, 4096), Ok(0u64.to_le_bytes().to_vec()));
        for kind in [wire::KIND_PROCESS_MAPS, wire::KIND_FORK_COUNT] {
            assert_eq!(computer.ask(&record(kind, b"", [999, 0, 0, 0]), 4096), Err(Errno::ESRCH));
        }
        assert!(computer.requests.requests.is_empty());
    }

    /// A program whose standard input is given here, and its pipe.
    fn reader(computer: &mut Computer) -> (u32, usize) {
        let pid = computer.table.create_process().unwrap();
        let pipe = computer.table.install_host_stdin_pipe(pid, &mut computer.host).unwrap();
        crate::host_input::with(|input| input.attach(&computer.table, pid, pipe));
        (pid, pipe)
    }

    fn drain(pipe: usize, most: usize) -> Vec<u8> {
        let mut out = alloc::vec![0; most];
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(pipe).unwrap();
        let count = pipe.read(&mut out);
        out.truncate(count);
        out
    }

    fn give(pid: u32, bytes: &[u8], last: bool) -> Vec<u8> {
        [record(wire::KIND_GIVE_INPUT, b"", [pid.into(), bytes.len() as u64, last.into(), 0]), bytes.to_vec()].concat()
    }

    fn notified() -> Vec<u32> {
        let notices = crate::device_notice::take(usize::MAX);
        notices.iter().filter(|notice| notice.kind != KIND_CLIPBOARD).map(|notice| notice.id).collect()
    }

    #[test]
    fn input_waits_for_room_and_keeps_its_order() {
        let mut computer = Computer::new();
        crate::rootfs::set_enabled(false);
        let (pid, pipe) = reader(&mut computer);
        let room = crate::pipe::DEFAULT_PIPE_CAPACITY;
        let bytes: Vec<u8> = (0..room as u32 + 3000).map(|at| (at % 251) as u8).collect();
        let request = give(pid, &bytes, false);
        // The third piece does not fit. The kernel keeps what is left of it.
        let split = wire::HEADER_BYTES + room - 10;
        assert_eq!(computer.begin(1, &request[..100]), Ok(false));
        assert_eq!(computer.begin(1, &request[100..split]), Ok(false));
        assert_eq!(computer.begin(1, &request[split..split + 20]), Err(Errno::EAGAIN));
        assert_eq!(computer.begin(2, &give(pid, b"later", false)), Err(Errno::EAGAIN), "after the first");
        assert_eq!(computer.begin(3, &give(pid, b"", true)), Err(Errno::EAGAIN));
        notified();
        assert_eq!(computer.piece(1, 4096), Err(Errno::EAGAIN));
        assert!(notified().is_empty());
        let mut read = drain(pipe, 1000);
        assert_eq!(notified(), [1]);
        assert_eq!(computer.requests.answer(1, &mut computer.table, &mut computer.host, &mut [0; 4096]), Ok((0, false)));
        assert_eq!(computer.begin(1, &request[split + 20..]), Err(Errno::EAGAIN));
        read.extend(drain(pipe, usize::MAX >> 40));
        assert_eq!(notified(), [1]);
        assert_eq!(computer.piece(1, 4096), Ok((Vec::new(), true)));
        assert_eq!(notified(), [2]);
        assert_eq!(computer.piece(2, 4096), Ok((Vec::new(), true)));
        assert_eq!(notified(), [3]);
        assert_eq!(computer.piece(3, 4096), Ok((Vec::new(), true)));
        read.extend(drain(pipe, usize::MAX >> 40));
        assert_eq!(read, [&bytes[..], b"later"].concat());
        assert_eq!(computer.ask(&give(pid, b"x", false), 4096), Err(Errno::EPIPE), "it has ended");
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn input_goes_to_whoever_reads_the_pipe() {
        let mut computer = Computer::new();
        let (pid, pipe) = reader(&mut computer);
        let child = computer.table.create_process().unwrap();
        computer.table.get_mut(child).unwrap().ppid = pid;
        assert_eq!(computer.ask(&give(child, b"to the child", false), 4096), Ok(Vec::new()));
        assert_eq!(drain(pipe, 100), b"to the child");
        let other = computer.table.create_process().unwrap();
        for nobody in [other, 0, 999] {
            assert_eq!(computer.ask(&give(nobody, b"x", false), 4096), Err(Errno::EPIPE));
        }
        // What waits ends when the last reader is gone.
        let full = alloc::vec![7; crate::pipe::DEFAULT_PIPE_CAPACITY + 1];
        assert_eq!(computer.begin(1, &give(pid, &full, false)), Err(Errno::EAGAIN));
        assert_eq!(computer.begin(2, &give(pid, b"x", false)), Err(Errno::EAGAIN));
        notified();
        crate::syscalls::sys_close(computer.table.get_mut(pid).unwrap(), &mut computer.host, 0).unwrap();
        assert_eq!(notified(), [1]);
        assert_eq!(computer.piece(1, 4096), Err(Errno::EPIPE));
        assert_eq!(notified(), [1, 2]);
        assert_eq!(computer.piece(2, 4096), Err(Errno::EPIPE));
        assert!(computer.requests.requests.is_empty());
        // The host gives up a request in the middle.
        let (pid, _) = reader(&mut computer);
        assert_eq!(computer.begin(1, &give(pid, &full, true)), Err(Errno::EAGAIN));
        assert_eq!(computer.begin(2, &give(pid, b"x", false)), Err(Errno::EAGAIN));
        notified();
        computer.requests.end(1);
        assert_eq!(notified(), [2]);
        computer.requests.end(2);
    }

    #[test]
    fn a_program_gets_what_is_typed_and_its_terminals_size() {
        let mut computer = Computer::new();
        crate::rootfs::set_enabled(false);
        let pid = computer.table.create_process().unwrap();
        let index = crate::pty::alloc_pty(0, 0).unwrap();
        let pty = crate::pty::get_pty(index).unwrap();
        (pty.started_with, pty.master_refs, pty.slave_refs) = (pid, 1, 1);
        pty.terminal.session_id = pid as i32;
        let typed = |pid: u32| {
            [record(wire::KIND_TYPE, b"", [pid.into(), 3, 0, 0]), b"ls\r".to_vec()].concat()
        };
        assert_eq!(computer.ask(&typed(pid), 4096), Ok(Vec::new()));
        let mut line = [0; 8];
        let count = crate::pty::get_pty(index).unwrap().slave_read(&mut line);
        assert_eq!(&line[..count], b"ls\n");
        let resize = |pid: u32| record(wire::KIND_RESIZE_TERMINAL, b"", [pid.into(), 40, 100, 0]);
        assert_eq!(computer.ask(&resize(pid), 4096), Ok(Vec::new()));
        let size = crate::pty::get_pty(index).unwrap().terminal.winsize;
        assert_eq!((size.ws_row, size.ws_col), (40, 100));
        for absent in [0, 999, SYNTHETIC_INIT_PID] {
            assert_eq!(computer.ask(&typed(absent), 4096), Err(Errno::ESRCH));
            assert_eq!(computer.ask(&resize(absent), 4096), Err(Errno::ESRCH));
        }
        let close = record(wire::KIND_CLOSE_TERMINAL, b"", [pid.into(), 0, 0, 0]);
        assert_eq!(computer.ask(&close, 4096), Ok(Vec::new()));
        assert!(crate::process_table::has_pending_exits(), "the program is about to hear of it");
        for request in [close, typed(pid), resize(pid)] {
            assert_eq!(computer.ask(&request, 4096), Err(Errno::ESRCH));
        }
        crate::pty::free_pty(index);
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn system_calls_are_traced_while_the_owner_wants_it() {
        let mut computer = Computer::new();
        let trace = |on| record(wire::KIND_TRACE_SYSCALLS, b"", [on, 0, 0, 0]);
        let call = |computer: &mut Computer| crate::syscall_trace::note(&mut computer.host, 7, 7, 24, [0; 6]);
        call(&mut computer);
        assert_eq!(computer.ask(&trace(1), 4096), Ok(Vec::new()), "from now on");
        call(&mut computer);
        call(&mut computer);
        // In pieces with room for one.
        let traced = computer.ask(&trace(1), DESCRIPTION).unwrap();
        assert_eq!(traced.len() % 2, 0);
        assert_eq!(traced[8..16], [7, 0, 0, 0, 24, 0, 0, 0]);
        assert_eq!(traced[..traced.len() / 2][8..], traced[traced.len() / 2..][8..]);
        call(&mut computer);
        assert_eq!(computer.ask(&trace(0), 4096), Ok(Vec::new()));
        assert_eq!(computer.ask(&trace(1), 4096), Ok(Vec::new()));
        computer.ask(&trace(0), 4096).unwrap();
        crate::syscall_trace::forget_process(7);
    }

    /// An offer of these entries by request `kind`.
    fn offer(label: &[u8], entries: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> =
            entries.iter().flat_map(|entry| [&(entry.len() as u32).to_le_bytes()[..], entry].concat()).collect();
        [record(wire::KIND_OFFER_FILES, label, [0, body.len() as u64, 0, 0]), body].concat()
    }

    /// The texts of an answer from `at` on.
    fn texts(answer: &[u8], mut at: usize) -> Vec<Vec<u8>> {
        let mut texts = Vec::new();
        while at < answer.len() {
            let length = word(answer, at) as usize;
            texts.push(answer[at + 4..at + 4 + length].to_vec());
            at += 4 + length;
        }
        texts
    }

    use crate::exchange::wire::tests::entry;
    use wire::exchange::{ENTRY_DIRECTORY, ENTRY_FILE, ENTRY_STREAM};

    /// The exchange without a consumer, and nobody who watches.
    fn exchange() -> (batches::tests::TestGuard, Computer) {
        let guard = batches::tests::TestGuard::acquire();
        batches::unwatch(0);
        activation::configure(activation::Mode::Off);
        (guard, Computer::new())
    }

    #[test]
    fn an_offer_arrives_in_pieces_and_waits_for_a_consumer() {
        let (_guard, mut computer) = exchange();
        computer.begin(9, &record(wire::KIND_WATCH_EXCHANGE, b"", [0; 4])).unwrap();
        assert_eq!(computer.piece(9, 4096), Err(Errno::EAGAIN));
        let whole = offer(b"drop", &[
            entry(ENTRY_FILE, &[b"photos", b"a.jpg"], 7, 5, b"image/jpeg"),
            entry(ENTRY_DIRECTORY, &[b"empty"], 0, 0, b""),
        ]);
        for size in [1, 7, whole.len()] {
            let (head, body) = whole.split_at(wire::HEADER_BYTES + 4);
            let mut complete = computer.begin(1, head).unwrap();
            for piece in body.chunks(size) {
                assert!(!complete);
                complete = computer.begin(1, piece).unwrap();
            }
            assert!(complete);
            let (answer, last) = computer.piece(1, 4096).unwrap();
            assert_eq!((answer[0], last), (0, true), "nobody takes files yet");
            let ids = texts(&answer, 1);
            assert_eq!(ids.len(), 3, "the batch and its entries");
            computer.ask(&record(wire::KIND_CANCEL_OFFER, &ids[0], [0; 4]), 4096).unwrap();
            assert_eq!(computer.ask(&record(wire::KIND_CANCEL_OFFER, &ids[0], [0; 4]), 4096), Err(Errno::ENOENT));
            batches::tell_watcher();
            assert_eq!(notified(), [9]);
            let (events, _) = computer.piece(9, 4096).unwrap();
            assert_eq!(events[..2], [wire::exchange::EVENT_SOURCE_RELEASED, 7]);
            assert_eq!((events[9], word(&events, 10)), (wire::exchange::EVENT_SETTLED, 36));
            assert_eq!(&events[14..50], &ids[0][..]);
        }

        device::open_events(1000, 1000).unwrap();
        batches::on_consumer_open();
        let answer = computer.ask(&whole, 4096).unwrap();
        assert_eq!(answer[0], 1, "programs see it at once");
    }

    #[test]
    fn a_failed_offer_leaves_nothing() {
        let (_guard, mut computer) = exchange();
        let good = entry(ENTRY_FILE, &[b"a"], 1, 1, b"");
        let whole = offer(b"api", &[good.clone(), good.clone()]);
        // One batch more than there can be shows that none stayed.
        for _ in 0..=batches::MAX_BATCHES {
            assert_eq!(computer.ask(&whole, 4096), Err(Errno::EEXIST), "two of one name");
            assert_eq!(computer.begin(1, &offer(b"elsewhere", &[good.clone()])), Err(Errno::EINVAL));
            assert_eq!(computer.begin(1, &offer(b"api", &[entry(ENTRY_FILE, &[b".."], 1, 1, b"")])), Err(Errno::EINVAL));
            let mut cut = offer(b"api", &[good.clone()]);
            cut[wire::HEADER_BYTES + 3] += 1;
            assert_eq!(computer.begin(1, &cut), Err(Errno::EINVAL), "the last entry is not complete");
            // The page went away in the middle.
            computer.begin(1, &whole[..whole.len() - 9]).unwrap();
            computer.requests.end(1);
        }
        assert!(computer.requests.requests.is_empty());
        let many: Vec<_> = (0..=batches::MAX_ENTRIES)
            .map(|index| entry(ENTRY_FILE, &[alloc::format!("f{index}").as_bytes()], 1, 1, b""))
            .collect();
        assert_eq!(computer.begin(1, &offer(b"api", &many)), Err(Errno::ENOSPC));
        assert!(computer.begin(1, &offer(b"api", &many[1..])).unwrap());
    }

    #[test]
    fn a_damaged_offer_is_refused_or_read_as_another() {
        let (_guard, mut computer) = exchange();
        let whole = offer(b"api", &[
            entry(ENTRY_FILE, &[b"dir", b"a.txt"], 1, 3, b"text/plain"),
            entry(ENTRY_STREAM, &[b"feed"], 2, 0, b""),
        ]);
        for at in 0..whole.len() {
            for value in [0, 1, 0x80, 0xff] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                let result = computer.begin(1, &damaged);
                if result == Ok(true) && let Ok((answer, _)) = computer.piece(1, 4096)
                    && let [batch, _, _] = &texts(&answer, 1)[..]
                {
                    batches::cancel(&ids::parse(batch).unwrap()).unwrap();
                }
                computer.requests.end(1);
            }
        }
        for _ in 0..batches::MAX_BATCHES {
            assert!(computer.begin(1, &whole).unwrap(), "no batch stayed");
            computer.requests.end(1);
        }
    }

    #[test]
    fn only_one_request_watches_the_exchange_and_it_hears_of_the_consumer_first() {
        let (_guard, mut computer) = exchange();
        let watch = record(wire::KIND_WATCH_EXCHANGE, b"", [0; 4]);
        // What happened before is over.
        batches::push_notification(batches::Notification::SourceReleased { source: 1 });
        computer.begin(2, &watch).unwrap();
        assert_eq!(computer.begin(3, &watch), Err(Errno::EBUSY));
        assert!(activation::take_check(), "the kernel looks who takes files");
        activation::decide(0, false, false, false);
        let consumer = [wire::exchange::EVENT_CONSUMER, wire::exchange::CONSUMER_IDLE, 0, 0, 0, 0, 0, 0];
        assert_eq!(computer.piece(2, 4096).unwrap(), (consumer.to_vec(), false));
        assert_eq!(computer.ask(&record(wire::KIND_CONSUMER, b"", [0; 4]), 4096).unwrap(), consumer[1..]);
        computer.requests.end(2);
        computer.begin(3, &watch).unwrap();
    }

    fn feed(source: u64, bytes: &[u8], then: u64) -> Vec<u8> {
        [record(wire::KIND_FEED_STREAM, b"", [source, bytes.len() as u64, then, 0]), bytes.to_vec()].concat()
    }

    #[test]
    fn an_offered_stream_waits_for_room() {
        let (_guard, mut computer) = exchange();
        device::open_events(1000, 1000).unwrap();
        let answer = computer.ask(&offer(b"api", &[entry(ENTRY_STREAM, &[b"feed"], 4, 0, b"")]), 4096).unwrap();
        let mut path = batches::batch_path(&ids::parse(&texts(&answer, 1)[0]).unwrap());
        path.extend_from_slice(b"/feed");
        // SAFETY: tests that use pipes hold the exchange's guard.
        let pipe = unsafe { crate::fifo::global_fifo_table() }.lookup(&path).unwrap();
        let table = unsafe { crate::pipe::global_pipe_table() };
        assert_eq!(computer.begin(6, &feed(4, b"early", wire::exchange::GOES_ON)), Err(Errno::EAGAIN), "nobody reads yet");
        table.get_mut(pipe).unwrap().prepare_fifo_io().unwrap();
        table.get_mut(pipe).unwrap().add_fifo_endpoint_ref(crate::pipe::FifoOpenSide::Reader);
        table.get_mut(pipe).unwrap().publish_fifo_open(crate::pipe::FifoOpenSide::Reader);
        assert_eq!(computer.piece_or_end(6), Ok((Vec::new(), true)));

        let much = alloc::vec![b'x'; 70_000];
        assert_eq!(computer.begin(6, &feed(4, &much, wire::exchange::ENDS)), Err(Errno::EAGAIN));
        streams::collect();
        notified();
        assert_eq!(drain(pipe, 65_536).len(), 65_536);
        streams::collect();
        assert_eq!(notified(), [6]);
        assert_eq!(computer.piece_or_end(6), Ok((Vec::new(), true)));
        assert_eq!(drain(pipe, 65_536).len(), 5 + 70_000 - 65_536);
        assert_eq!(computer.begin(6, &feed(4, b"late", wire::exchange::GOES_ON)), Err(Errno::EPIPE));
        assert_eq!(computer.begin(6, &feed(5, b"x", wire::exchange::GOES_ON)), Err(Errno::ENOENT));
        assert_eq!(computer.begin(6, &feed(4, b"x", 3)), Err(Errno::EINVAL));
    }

    #[test]
    fn events_at_the_keyboard_come_in_pieces_of_any_size() {
        use kandelo_shared::host_input_wire::Record;
        let mut computer = Computer::new();
        let mut events = [0; 256];
        // The end of a key press that never began changes nothing.
        let length = Record::key(0, "KeyA", "").encode(&mut events).unwrap();
        let events = &events[..length];
        let request = record(wire::KIND_REPORT_INPUT, b"", [length as u64, 0, 0, 0]);
        assert_eq!(computer.begin(1, &[&request[..], &events[..5]].concat()), Ok(false));
        assert_eq!(computer.begin(1, &events[5..]), Ok(true));
        assert_eq!(computer.piece(1, 4096), Ok((Vec::new(), true)));

        let damaged = [&request[..], &alloc::vec![0xff; length]].concat();
        assert_eq!(computer.ask(&damaged, 4096), Err(Errno::EINVAL));
        let long = record(wire::KIND_REPORT_INPUT, b"", [wire::MAX_INPUT_REPORT + 1, 0, 0, 0]);
        assert_eq!(computer.ask(&long, 4096), Err(Errno::EMSGSIZE));
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn a_display_gets_a_mode_and_a_size() {
        use crate::dri::kms::{CRTC_ID, reset_for_test};
        let _master = crate::dri::master::lock_for_test();
        reset_for_test();
        let mut computer = Computer::new();
        let both = |width: u64, height: u64| height << 32 | width;
        let mut ask = |crtc: u64, size: u64, maximum: u64| {
            let answer = computer.ask(&record(wire::KIND_REPORT_DISPLAY, b"", [crtc, size, maximum, 0]), 4096)?;
            Ok(core::array::from_fn::<u32, 4, _>(|index| word(&answer, 4 * index)))
        };
        let crtc = CRTC_ID.into();
        assert_eq!(ask(crtc, 0, 0), Ok([1920, 1080, 0, 0]), "nobody has seen it");
        assert_eq!(ask(crtc, both(960 * 256, 540 * 256), 0), Ok([960, 540, 960, 540]));
        assert_eq!(ask(crtc, 0, 0), Ok([960, 540, 960, 540]), "a hidden one keeps its size");
        assert_eq!(ask(1 << 32 | crtc, both(2000 * 256, 1000 * 256), both(1000, 500)), Ok([1000, 500, 1000, 500]));
        assert_eq!(ask(crtc + 1, 0, 0), Err(Errno::ENXIO));
        // Whatever the numbers are, it answers.
        for size in [both(1, 1), both(u32::MAX.into(), 1), u64::MAX] {
            assert!(ask(crtc, size, size).is_ok(), "{size:x}");
        }
        reset_for_test();
    }

    #[test]
    fn text_goes_to_the_clipboards_agent_and_comes_from_it() {
        let _clipboard = clipboard::TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        clipboard::reset_for_test();
        let mut computer = Computer::new();
        let offer = |text: &[u8]| {
            [record(wire::KIND_OFFER_TEXT, b"", [text.len() as u64, 0, 0, 0]), text.to_vec()].concat()
        };
        let next = record(wire::KIND_NEXT_SELECTION, b"", [500, 0, 0, 0]);
        assert_eq!(computer.ask(&offer(b"text"), 4096), Err(Errno::ENXIO), "there is no agent");

        clipboard::acquire_or_busy(7).unwrap();
        assert_eq!(computer.ask(&offer(&[0xff]), 4096), Err(Errno::EINVAL));
        let long = record(wire::KIND_OFFER_TEXT, b"", [(1 << 20) + 1, 0, 0, 0]);
        assert_eq!(computer.ask(&long, 4096), Err(Errno::EMSGSIZE));

        // It comes in two pieces, and is offered when it is complete.
        let request = offer(b"text");
        assert_eq!(computer.begin(1, &request[..wire::HEADER_BYTES + 2]), Ok(false));
        assert!(!clipboard::has_data());
        assert_eq!(computer.begin(1, &request[wire::HEADER_BYTES + 2..]), Ok(true));
        assert_eq!(computer.piece(1, 4096), Err(Errno::EAGAIN));
        let mut offered = [0; 64];
        assert_eq!(clipboard::read_into(&mut offered), Ok(16 + 4));
        assert_eq!(&offered[16..20], b"text");
        assert!(notified().is_empty());
        let sequence = word(&offered, 8);
        let answer = |status: i32| [sequence.to_le_bytes(), status.to_le_bytes()].concat();
        clipboard::write_ack(&answer(-5)).unwrap();
        assert_eq!(notified(), [1]);
        assert_eq!(computer.piece(1, 4096), Ok((answer(-5), true)));

        computer.begin(2, &next).unwrap();
        assert_eq!(computer.piece(2, 4096), Err(Errno::EAGAIN));
        let selected = |text: &[u8]| {
            let words = [1, 2, 0, text.len() as u32].map(u32::to_le_bytes).concat();
            clipboard::write_from_agent(&[&words[..], text].concat()).unwrap();
        };
        selected(b"selected");
        assert_eq!(notified(), [2]);
        assert_eq!(computer.piece(2, 4096), Ok((b"selected".to_vec(), true)));

        // The one that there is, for a user who asks for it afterwards.
        let made = record(wire::KIND_NEXT_SELECTION, b"", [0, 1, 0, 0]);
        selected(b"from a menu");
        assert_eq!(computer.ask(&made, 4096), Ok(b"from a menu".to_vec()));
        assert_eq!(computer.ask(&record(wire::KIND_NEXT_SELECTION, b"", [0, 2, 0, 0]), 4096), Err(Errno::EINVAL));

        // The agent went away with it, none came in time, or nobody waits.
        computer.begin(3, &next).unwrap();
        assert_eq!(computer.piece(3, 4096), Err(Errno::EAGAIN));
        selected(b"");
        clipboard::release(7);
        assert_eq!(computer.piece(3, 4096), Err(Errno::ENXIO));
        computer.begin(4, &next).unwrap();
        assert_eq!(computer.piece(4, 4096), Err(Errno::EAGAIN));
        clipboard::expire(i64::MAX);
        assert_eq!(computer.piece(4, 4096), Err(Errno::ETIMEDOUT));
        computer.begin(5, &next).unwrap();
        assert_eq!(computer.piece(5, 4096), Err(Errno::EAGAIN));
        computer.requests.end(5);
        assert_eq!(clipboard::next_deadline(), None);
        assert_eq!(computer.ask(&made, 4096), Err(Errno::ENXIO));
        assert!(computer.requests.requests.is_empty());
    }

    #[test]
    fn a_damaged_record_is_refused() {
        let (_guard, mut computer) = exchange();
        let good = record(wire::KIND_READ_FILE, b"/file", [0, 11, 1, 0]);
        for length in 0..good.len() {
            assert_eq!(computer.ask(&good[..length], 4096), Err(Errno::EINVAL), "cut to {length}");
        }
        assert_eq!(computer.ask(&[&good[..], b"x"].concat(), 4096), Err(Errno::EINVAL));
        for kind in [0, wire::KIND_RETRY_DOWNLOADS, 23, 256, u32::MAX] {
            assert_eq!(computer.ask(&record(kind, b"/file", [0; 4]), 4096), Err(Errno::EINVAL));
        }
        for values in [[1 << 63, 1, 0, 0], [0, 1, 2, 0], [0, 1, u64::MAX, 0], [0, 1, 0, 2]] {
            assert_eq!(computer.ask(&record(wire::KIND_READ_FILE, b"/file", values), 4096), Err(Errno::EINVAL));
        }
        assert_eq!(computer.ask(&record(wire::KIND_DESCRIBE_FILE, b"/file", [0, 1, 0, 0]), 4096), Err(Errno::EINVAL));
        assert_eq!(computer.ask(&record(wire::KIND_DESCRIBE_FILE, b"/fi\0le", [0; 4]), 4096), Err(Errno::EINVAL));
        let long = alloc::vec![b'a'; MAX_NAME + 1];
        assert_eq!(computer.ask(&record(wire::KIND_DESCRIBE_FILE, &long, [0; 4]), 4096), Err(Errno::ENAMETOOLONG));
        for (kind, values) in [
            (wire::KIND_WRITE_FILE, [0o10000, 0, 0, 0]),
            (wire::KIND_WRITE_FILE, [1 << 32, 0, 0, 0]),
            (wire::KIND_WRITE_FILE, [0, 0, 1, 0]),
            (wire::KIND_WRITE_FILE, [0, 0, 0, 2]),
            (wire::KIND_LIST_DIRECTORY, [1, 1_000_000_000, 0, 0]),
            (wire::KIND_LIST_DIRECTORY, [1, 0, 1, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0o10000, 0, 0, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0, 1 << 32, 0, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0, 0, u64::MAX, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0, 0, 0, 2]),
            (wire::KIND_REMOVE_FILE, [0, 0, 0, 1]),
            (wire::KIND_WATCH, [1, 0, 0, 0]),
            // These say nothing of a file.
            (wire::KIND_LIST_PROCESSES, [0; 4]),
            (wire::KIND_KERNEL_MEMORY, [0; 4]),
            (wire::KIND_LIST_DOWNLOADS, [0; 4]),
        ] {
            assert_eq!(computer.ask(&record(kind, b"/file", values), 4096), Err(Errno::EINVAL), "{kind} {values:?}");
        }
        for (kind, values) in [
            (wire::KIND_LIST_PROCESSES, [1, 0, 0, 0]),
            (wire::KIND_PROCESS_MAPS, [1 << 32, 0, 0, 0]),
            (wire::KIND_FORK_COUNT, [1, 1, 0, 0]),
            (wire::KIND_SIGNAL, [1, 1 << 32, 0, 0]),
            (wire::KIND_SIGNAL, [1 << 32, 1, 0, 0]),
            (wire::KIND_KERNEL_MEMORY, [0, 0, 0, 1]),
            (wire::KIND_LIST_DOWNLOADS, [1, 0, 0, 0]),
            (wire::KIND_SYSCALL_COUNTS, [0, 1, 0, 0]),
            (wire::KIND_TRACE_SYSCALLS, [2, 0, 0, 0]),
            (wire::KIND_REPORT_INPUT, [0, 1, 0, 0]),
            (wire::KIND_REPORT_DISPLAY, [2 << 32 | 1, 0, 0, 0]),
            (wire::KIND_OFFER_TEXT, [0, 1 << 32, 0, 0]),
            (wire::KIND_OFFER_TEXT, [0, 0, 1, 0]),
            (wire::KIND_NEXT_SELECTION, [1 << 32, 0, 0, 0]),
            (wire::KIND_NEXT_SELECTION, [0, 2, 0, 0]),
            (wire::KIND_NEXT_SELECTION, [0, 1, 1, 0]),
            (wire::KIND_GIVE_INPUT, [100, 0, 2, 0]),
            (wire::KIND_GIVE_INPUT, [100, 0, 0, 1]),
            (wire::KIND_GIVE_INPUT, [1 << 32, 0, 0, 0]),
            (wire::KIND_TYPE, [100, 0, 1, 0]),
            (wire::KIND_RESIZE_TERMINAL, [100, 1 << 16, 80, 0]),
            (wire::KIND_RESIZE_TERMINAL, [100, 24, 1 << 16, 0]),
            (wire::KIND_CLOSE_TERMINAL, [100, 1, 0, 0]),
            (wire::KIND_OFFER_FILES, [1, 0, 0, 0]),
            (wire::KIND_CANCEL_OFFER, [0; 4]),
            (wire::KIND_ACCEPT_OUTPUTS, [2, 0, 0, 0]),
            (wire::KIND_READ_OUTPUT, [0, 1, 0, 0]),
            (wire::KIND_OUTPUT_END, [0; 4]),
            (wire::KIND_RELEASE_OUTPUT, [0; 4]),
            (wire::KIND_FEED_STREAM, [1, 0, 3, 0]),
            (wire::KIND_CONSUMER, [0, 0, 0, 1]),
            (wire::KIND_WATCH_EXCHANGE, [1, 0, 0, 0]),
        ] {
            assert_eq!(computer.ask(&record(kind, b"", values), 4096), Err(Errno::EINVAL), "{kind} {values:?}");
        }
        // Any byte of a good record may be anything: that ends in an answer or
        // an error, and leaves nothing behind.
        for good in [
            good,
            write_record(b"/file", 0o600, b"bytes"),
            record(wire::KIND_PREPARE_DIRECTORY, b"/made", [0o700, 1, 2, 1]),
            record(wire::KIND_REMOVE_FILE, b"/link", [0; 4]),
            record(wire::KIND_WATCH, b"/file", [0; 4]),
            record(wire::KIND_LIST_PROCESSES, b"", [0; 4]),
            record(wire::KIND_SIGNAL, b"", [100, 15, 0, 0]),
            record(wire::KIND_TRACE_SYSCALLS, b"", [1, 0, 0, 0]),
            [record(wire::KIND_GIVE_INPUT, b"", [100, 2, 1, 0]), b"ab".to_vec()].concat(),
            [record(wire::KIND_TYPE, b"", [100, 2, 0, 0]), b"ab".to_vec()].concat(),
            record(wire::KIND_RESIZE_TERMINAL, b"", [100, 24, 80, 0]),
            record(wire::KIND_CLOSE_TERMINAL, b"", [100, 0, 0, 0]),
            record(wire::KIND_CANCEL_OFFER, b"0192f3a1-7c4e-7a2b-8f00-3c1d9e5b4a10", [0; 4]),
            record(wire::KIND_READ_OUTPUT, b"0192f3a1-7c4e-7a2b-8f00-3c1d9e5b4a10", [0, 9, 0, 0]),
            record(wire::KIND_RELEASE_OUTPUT, b"0192f3a1-7c4e-7a2b-8f00-3c1d9e5b4a10", [0; 4]),
            [record(wire::KIND_FEED_STREAM, b"", [4, 2, 1, 0]), b"ab".to_vec()].concat(),
            record(wire::KIND_WATCH_EXCHANGE, b"", [0; 4]),
        ] {
            for at in 0..good.len() {
                for byte in 0..=u8::MAX {
                    let mut damaged = good.clone();
                    damaged[at] = byte;
                    if computer.ask(&damaged, 4096) == Err(Errno::EAGAIN) {
                        computer.requests.end(1);
                    }
                    assert!(computer.requests.requests.is_empty(), "byte {at} as {byte}");
                }
            }
        }
    }

    #[test]
    fn a_host_cannot_have_too_many_requests_or_one_twice() {
        let mut computer = Computer::new();
        let request = record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4]);
        for id in 0..MAX_REQUESTS as u32 {
            computer.begin(id, &request).unwrap();
        }
        assert_eq!(computer.begin(0, &request), Err(Errno::EEXIST));
        assert_eq!(computer.begin(u32::MAX, &request), Err(Errno::ENOBUFS));
        assert_eq!(computer.piece(0, DESCRIPTION - 1), Err(Errno::EINVAL), "without room it could not go on");
        assert_eq!(computer.piece(0, DESCRIPTION + 1).unwrap().0.len(), DESCRIPTION);
        computer.begin(0, &request).unwrap();
    }
}
