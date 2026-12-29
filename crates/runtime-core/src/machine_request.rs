//! Requests of whoever owns the machine: the page that shows it, or the program
//! that embeds it.
//!
//! A request is one record ([`wasm_posix_shared::machine_request_wire`]). The
//! host passes it on unread and takes the answer in pieces, so the kernel never
//! holds a whole file for it. What is to be written comes in pieces too. A
//! request that has to wait, for a file that is fetched first or for a change,
//! stays here, and a [`KIND_MACHINE_REQUEST`] notice tells the host to go on.
//! The number of a request is its owner's.
//!
//! The filesystem is copied to an image within one call of the host. The copy
//! has all or nothing of what a request changes if the host hands over all of
//! the request without doing something else in between.
//!
//! The owner may do with files and processes what root may. Still, a page can be wrong or
//! taken over, so nothing in a record is trusted.

use alloc::collections::BTreeMap;

use wasm_posix_shared::device_notice_wire::KIND_MACHINE_REQUEST;
use wasm_posix_shared::machine_request_wire as wire;
use wasm_posix_shared::mode::{S_IFDIR, S_IFMT, S_IFREG};
use wasm_posix_shared::{Errno, WasmStat};

use crate::IoBuffer;
use crate::process::{HostIO, Process};
use crate::process_table::{ProcessTable, SYNTHETIC_INIT_PID};
use crate::{fs_changes, machine_report, rootfs, syscall_counts, syscall_trace, syscalls};

/// Requests that wait at one time.
const MAX_REQUESTS: usize = 1024;
/// The longest path, without the zero byte that a program would add.
const MAX_NAME: usize = wasm_posix_shared::platform_limits::PATH_MAX_BYTES - 1;
/// How many bytes describe a file. An answer has at least this much room.
pub const DESCRIPTION: usize = size_of::<WasmStat>();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    DescribeFile,
    ListDirectory,
    ReadFile { from: i64, most: u64, whole: bool, renew: bool },
    RetryDownloads,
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
}

impl Kind {
    fn is_about_a_file(self) -> bool {
        use Kind::*;
        matches!(
            self,
            DescribeFile | ListDirectory | ReadFile { .. } | WriteFile { .. } | PrepareDirectory { .. } | RemoveFile
        )
    }
}

/// How far the answer is.
enum Progress {
    /// The bytes to write up to `at` are in the file.
    Taking { at: u64 },
    NotBegun,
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

static REQUESTS: spin::Mutex<MachineRequests> = spin::Mutex::new(MachineRequests::new());

pub fn with<R>(f: impl FnOnce(&mut MachineRequests) -> R) -> R {
    f(&mut REQUESTS.lock())
}

pub struct MachineRequests {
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

fn mode(value: u64) -> Result<u32, Errno> {
    number(value).and_then(|mode| if mode <= 0o7777 { Ok(mode) } else { Err(Errno::EINVAL) })
}

/// Without files of its own the machine has the host's, which are not for a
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
            wire::KIND_LIST_DIRECTORY if unused(0) => Kind::ListDirectory,
            wire::KIND_READ_FILE if values[2] <= 1 && values[3] <= 1 => Kind::ReadFile {
                from: i64::try_from(values[0]).map_err(|_| Errno::EINVAL)?,
                most: values[1],
                whole: values[2] == 1,
                renew: values[3] == 0,
            },
            wire::KIND_RETRY_DOWNLOADS if unused(0) => Kind::RetryDownloads,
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
            wire::KIND_TRACE_SYSCALLS if unused(1) => Kind::TraceSyscalls { on: flag(values[0])? },
            _ => return Err(Errno::EINVAL),
        };
        let length = word(record, wire::NAME_LENGTH_OFFSET) as usize;
        let (name, rest) = record[wire::HEADER_BYTES..].split_at_checked(length).ok_or(Errno::EINVAL)?;
        let writes = matches!(kind, Kind::WriteFile { .. });
        let named = kind.is_about_a_file() || kind == Kind::Watch;
        if name.contains(&0) || (!writes && !rest.is_empty()) || (!named && !name.is_empty()) {
            return Err(Errno::EINVAL);
        }
        if name.len() > MAX_NAME {
            return Err(Errno::ENAMETOOLONG);
        }
        let progress = if writes { Progress::Taking { at: 0 } } else { Progress::NotBegun };
        Ok((Self { kind, name: IoBuffer::copy_from(name)?, progress, waits: false }, rest))
    }

    /// Write the next `bytes` to the file. Returns whether they are the last.
    fn take(&mut self, proc: &Process, host: &mut dyn HostIO, bytes: &[u8]) -> Result<bool, Errno> {
        let (Kind::WriteFile { mode, length, lasting }, Progress::Taking { at }) = (self.kind, &mut self.progress)
        else {
            return Err(Errno::EEXIST);
        };
        check_own_files()?;
        let end = *at + bytes.len() as u64;
        if end > length {
            return Err(Errno::EINVAL);
        }
        syscalls::write_kernel_file(proc, host, &self.name, *at as i64, bytes, (*at == 0).then_some(mode))?;
        *at = end;
        if end < length {
            return Ok(false);
        }
        keep(lasting)?;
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
        if let Progress::NotBegun = self.progress {
            self.progress = match self.kind {
                Kind::DescribeFile => {
                    let mut bytes = IoBuffer::new();
                    append_description(&mut bytes, &self.describe(init(table)?, host)?)?;
                    ready(bytes)
                }
                Kind::ListDirectory => ready(self.list(init(table)?, host)?),
                Kind::RetryDownloads => {
                    crate::resolved::renew_all();
                    return Ok(0);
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
                Kind::ListProcesses => ready(machine_report::processes(table, host)?),
                Kind::ProcessMaps(pid) => {
                    ready(crate::procfs::generate_maps(table.get(pid).ok_or(Errno::ESRCH)?)?)
                }
                Kind::ForkCount(pid) => {
                    let count = table.get(pid).ok_or(Errno::ESRCH)?.fork_count();
                    ready(IoBuffer::copy_from(&count.to_le_bytes())?)
                }
                Kind::Signal { pid, signum } => {
                    machine_report::signal(table, host, pid, signum)?;
                    return Ok(0);
                }
                Kind::KernelMemory => ready(IoBuffer::copy_from(&kernel_memory().to_le_bytes())?),
                Kind::SyscallCounts => {
                    let mut bytes = IoBuffer::new();
                    for counts in syscall_counts::all() {
                        machine_report::append_words(&mut bytes, &counts)?;
                    }
                    ready(bytes)
                }
                Kind::TraceSyscalls { on } => return syscall_trace::with(|trace| {
                    if trace.enabled() != on {
                        trace.set_enabled(on);
                    }
                    trace.take(out)
                }),
                Kind::WriteFile { .. } => unreachable!("it takes bytes first"),
            };
        }
        match &mut self.progress {
            Progress::NotBegun => unreachable!("begun above"),
            // The host asks for the answer, but the file is not complete.
            Progress::Taking { .. } => Err(Errno::EINVAL),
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

    fn list(&self, proc: &Process, host: &mut dyn HostIO) -> Result<IoBuffer<u8>, Errno> {
        let mut bytes = IoBuffer::new();
        for (name, stat, target) in syscalls::inspect_namespace_directory(proc, host, &self.name)? {
            append_blob(&mut bytes, &name)?;
            append_description(&mut bytes, &stat)?;
            append_blob(&mut bytes, target.as_deref().unwrap_or(b""))?;
        }
        Ok(bytes)
    }
}

impl MachineRequests {
    const fn new() -> Self {
        Self { requests: BTreeMap::new() }
    }

    /// Take on the request that `piece` describes, or go on with one that is
    /// not complete. Returns whether it is now: then its answer is the next
    /// thing the host asks for. The first piece has at least the name.
    pub fn take(
        &mut self,
        id: u32,
        table: &ProcessTable,
        host: &mut dyn HostIO,
        piece: &[u8],
    ) -> Result<bool, Errno> {
        if let Some(request) = self.requests.get_mut(&id) {
            let result = request.take(init(table)?, host, piece);
            // A second request with this number does not end the first.
            if result.is_err() && matches!(request.progress, Progress::Taking { .. }) {
                self.end(id);
            }
            return result.map_err(cannot_wait);
        }
        if self.requests.len() >= MAX_REQUESTS {
            return Err(Errno::ENOBUFS);
        }
        let (mut request, bytes) = Request::read(piece)?;
        let complete = match request.kind {
            Kind::WriteFile { .. } => request.take(init(table)?, host, bytes).map_err(cannot_wait)?,
            Kind::Watch => fs_changes::watch(id, &request.name).map(|()| true)?,
            _ => true,
        };
        self.requests.insert(id, request);
        Ok(complete)
    }

    /// The host wants no more of this answer.
    pub fn end(&mut self, id: u32) {
        if let Some(Request { kind: Kind::Watch, .. }) = self.requests.remove(&id) {
            fs_changes::end(id);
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
            if request.kind != Kind::Watch && core::mem::take(&mut request.waits) {
                crate::device_notice::push_once(KIND_MACHINE_REQUEST, *id);
            }
        }
    }
}

fn ready(bytes: IoBuffer<u8>) -> Progress {
    Progress::Ready { bytes, given: 0 }
}

/// The process with whose rights the owner uses files.
fn init(table: &ProcessTable) -> Result<&Process, Errno> {
    table.get(SYNTHETIC_INIT_PID).ok_or(Errno::ESRCH)
}

/// The size of the kernel's own memory, which never shrinks.
fn kernel_memory() -> u64 {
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

    fn record(kind: u32, name: &[u8], values: [u64; wire::VALUE_COUNT]) -> Vec<u8> {
        let mut record = [kind.to_le_bytes(), (name.len() as u32).to_le_bytes()].concat();
        record.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        record.extend_from_slice(name);
        record
    }

    struct Machine {
        requests: MachineRequests,
        table: ProcessTable,
        host: MockHostIO,
        before: [bool; 2],
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            crate::rootfs::set_enabled(self.before[0]);
            crate::tmpfs::set_enabled(self.before[1]);
            crate::rootfs::reset();
        }
    }

    impl Machine {
        /// `/file` says `hello world`, which the host has to fetch.
        fn new() -> Self {
            let before = [crate::rootfs::set_enabled(true), crate::tmpfs::set_enabled(true)];
            crate::rootfs::reset();
            crate::rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
            crate::rootfs::insert_base_file(b"/file", 7, 11, 0o640, 12, 34, 2).unwrap();
            crate::rootfs::set_deferred_source(b"/file", b"test:blob/7", b"").unwrap();
            crate::rootfs::insert_base_symlink(b"/link", b"file", 0o777, 0, 0, 3).unwrap();
            let mut table = ProcessTable::new();
            table.ensure_init().unwrap();
            let mut host = MockHostIO::new();
            host.base_blobs.insert(7, b"hello world".to_vec());
            Self { requests: MachineRequests::new(), table, host, before }
        }

        /// The next piece of an answer, for a host with room for `room` bytes.
        fn piece(&mut self, id: u32, room: usize) -> Result<(Vec<u8>, bool), Errno> {
            let mut out = alloc::vec![0; room];
            let (count, last) = self.requests.answer(id, &mut self.table, &mut self.host, &mut out)?;
            assert!(last || count > 0, "a piece brings something");
            out.truncate(count);
            Ok((out, last))
        }

        /// Hand over a request or a part of one. Returns whether it is complete.
        fn begin(&mut self, id: u32, piece: &[u8]) -> Result<bool, Errno> {
            self.requests.take(id, &self.table, &mut self.host, piece)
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
    fn a_small_answer_is_one_piece() {
        let mut machine = Machine::new();
        machine.begin(1, &record(wire::KIND_READ_FILE, b"/file", [0, 11, 1, 0])).unwrap();
        let (piece, last) = machine.piece(1, 4096).unwrap();
        assert_eq!((&piece[DESCRIPTION..], last), (&b"hello world"[..], true));
        assert_eq!(machine.piece(1, 4096), Err(Errno::ESRCH));
    }

    fn field(description: &[u8], at: usize) -> u32 {
        word(description, at)
    }

    #[test]
    fn files_are_described_listed_and_read() {
        let mut machine = Machine::new();
        let mode = core::mem::offset_of!(WasmStat, st_mode);
        let described = machine.ask(&record(wire::KIND_DESCRIBE_FILE, b"/link", [0; 4]), 4096).unwrap();
        assert_eq!(described.len(), DESCRIPTION);
        assert_eq!(field(&described, mode), S_IFREG | 0o640, "of the file that the link leads to");
        assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_uid)), 12);

        let list = record(wire::KIND_LIST_DIRECTORY, b"/", [0; 4]);
        let listed = machine.ask(&list, 4096).unwrap();
        assert_eq!(listed, machine.ask(&list, DESCRIPTION).unwrap(), "in pieces of any size");
        let mut expected = [4u32.to_le_bytes().as_slice(), b"file"].concat();
        expected.extend_from_slice(&described);
        expected.extend([0; 4]);
        assert!(listed.starts_with(&expected));
        let link = &listed[expected.len()..];
        assert!(link.starts_with(&[4u32.to_le_bytes().as_slice(), b"link"].concat()));
        let target = &link[8 + DESCRIPTION..];
        assert!(target.starts_with(&[4u32.to_le_bytes().as_slice(), b"file"].concat()));

        assert_eq!(machine.read(b"/file", [0, 11, 1]).unwrap(), b"hello world");
        assert_eq!(machine.read(b"/file", [6, 3, 0]).unwrap(), b"wor");
        assert_eq!(machine.read(b"/file", [6, 0, 0]).unwrap(), b"");
        assert_eq!(machine.read(b"/file", [i64::MAX as u64, u64::MAX, 0]).unwrap(), b"");
        assert_eq!(machine.read(b"/file", [0, 10, 1]), Err(Errno::EFBIG));
        assert_eq!(machine.read(b"/", [0, 9, 0]), Err(Errno::EISDIR));
        assert_eq!(machine.read(b"/absent", [0, 9, 0]), Err(Errno::ENOENT));
        assert!(machine.requests.requests.is_empty(), "nothing stays of a request that has ended");

        crate::rootfs::set_enabled(false);
        assert_eq!(machine.read(b"/file", [0, 9, 0]), Err(Errno::ENOENT), "never a file of the host");
    }

    #[test]
    fn a_file_that_cannot_be_fetched_is_told_from_one_that_cannot_be_read() {
        let mut machine = Machine::new();
        machine.host.base_blobs.clear();
        assert_eq!(machine.read(b"/file", [0, 11, 0]), Err(Errno::ENODATA));
        // Written since, it needs nothing from there.
        let nothing = |_: crate::rootfs::ByteReq, _: &mut [u8]| Err(Errno::EIO);
        crate::rootfs::write_file_at(b"/file", 0, b"own", 0o640, true, nothing).unwrap();
        assert_eq!(machine.read(b"/file", [0, 11, 0]).unwrap(), b"own");
    }

    #[test]
    fn a_request_waits_for_a_file_that_is_fetched_first() {
        let mut machine = Machine::new();
        machine.host.blobs_pending = true;
        machine.begin(5, &record(wire::KIND_READ_FILE, b"/file", [0, 99, 1, 0])).unwrap();
        let (piece, last) = machine.piece(5, 4096).unwrap();
        assert_eq!((piece.len(), last), (DESCRIPTION, false));
        assert_eq!(machine.piece(5, 4096), Err(Errno::EAGAIN));
        crate::device_notice::take(usize::MAX);
        machine.requests.content_settled();
        machine.requests.content_settled();
        let notices = crate::device_notice::take(usize::MAX);
        assert_eq!(notices.iter().map(|notice| (notice.kind, notice.id)).collect::<Vec<_>>(), [(KIND_MACHINE_REQUEST, 5)]);
        // It was some other file.
        assert_eq!(machine.piece(5, 4096), Err(Errno::EAGAIN));
        machine.host.blobs_pending = false;
        assert_eq!(machine.piece(5, DESCRIPTION).unwrap(), (b"hello world".to_vec(), true));
        machine.requests.content_settled();
        assert!(crate::device_notice::take(usize::MAX).is_empty(), "it does not wait any more");
        assert_eq!(machine.piece(5, 4096), Err(Errno::ESRCH));
    }

    #[test]
    fn a_file_is_written_in_pieces_of_any_size() {
        let mut machine = Machine::new();
        let whole = |file: &str| [0, file.len() as u64, 1];
        for size in [1, 4, 7, 100] {
            let text = alloc::format!("written {size} at a time");
            let request = write_record(b"/link", 0o4755, text.as_bytes());
            let first = wire::HEADER_BYTES + b"/link".len();
            assert_eq!(machine.begin(1, &request[..first]), Ok(false));
            let pieces = request[first..].chunks(size);
            let count = pieces.len();
            for (index, piece) in pieces.enumerate() {
                assert_eq!(machine.begin(1, piece), Ok(index + 1 == count));
            }
            assert_eq!(machine.piece(1, 4096), Ok((Vec::new(), true)));
            assert_eq!(machine.read(b"/file", whole(&text)).unwrap(), text.as_bytes(), "through the link");
        }
        let described = machine.ask(&record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4]), 4096).unwrap();
        assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_mode)), S_IFREG | 0o4755);
        assert_eq!(field(&described, core::mem::offset_of!(WasmStat, st_uid)), 12, "it is the same file");

        for (name, text) in [(b"/new".as_slice(), ""), (b"/tmp/new", "scratch"), (b"/new", "again")] {
            assert_eq!(machine.ask(&write_record(name, 0o600, text.as_bytes()), 4096), Ok(Vec::new()));
            assert_eq!(machine.read(name, whole(text)).unwrap(), text.as_bytes());
        }
        crate::rootfs::insert_base_symlink(b"/scratch", b"tmp", 0o777, 0, 0, 4).unwrap();
        machine.ask(&write_record(b"/scratch/new", 0o600, b"through"), 4096).unwrap();
        assert_eq!(machine.read(b"/tmp/new", whole("through")).unwrap(), b"through", "from one filesystem to another");
        for (name, error) in [
            (b"/".as_slice(), Errno::EISDIR),
            (b"/absent/new", Errno::ENOENT),
            (b"/file/new", Errno::ENOTDIR),
            (b"/dev/null", Errno::EROFS),
        ] {
            assert_eq!(machine.ask(&write_record(name, 0o600, b"x"), 4096), Err(error));
        }
        crate::rootfs::set_enabled(false);
        assert_eq!(machine.ask(&write_record(b"/file", 0o600, b"x"), 4096), Err(Errno::ENOENT));
        assert!(machine.requests.requests.is_empty());
    }

    #[test]
    fn a_body_that_is_not_as_long_as_its_record_says_is_refused() {
        let mut machine = Machine::new();
        let request = write_record(b"/new", 0o600, b"12345");
        let start = request.len() - 5;
        assert_eq!(machine.ask(&[&request[..], b"6"].concat(), 4096), Err(Errno::EINVAL));
        assert_eq!(machine.begin(1, &request[..start + 2]), Ok(false));
        assert_eq!(machine.begin(1, b"3456"), Err(Errno::EINVAL));
        assert_eq!(machine.ask(&request[..start + 2], 4096), Err(Errno::EINVAL), "the host asks too early");
        for length in [6, i64::MAX as u64, 1 << 63, u64::MAX] {
            let damaged = [record(wire::KIND_WRITE_FILE, b"/new", [0o600, length, 0, 0]), b"12345".to_vec()].concat();
            assert_eq!(machine.ask(&damaged, 4096), Err(Errno::EINVAL));
        }
        // A second request with the number of one that waits does not end it.
        machine.begin(1, &record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4])).unwrap();
        assert_eq!(machine.begin(1, &request), Err(Errno::EEXIST));
        assert_eq!(machine.piece(1, 4096).unwrap().0.len(), DESCRIPTION);
        assert!(machine.requests.requests.is_empty());
    }

    #[test]
    fn directories_are_prepared_and_files_removed() {
        let mut machine = Machine::new();
        let prepare = |name: &[u8]| record(wire::KIND_PREPARE_DIRECTORY, name, [0o1770, 5, 6, 1]);
        assert_eq!(machine.ask(&prepare(b"/a/b/c"), 4096), Ok(Vec::new()));
        assert_eq!(machine.ask(&prepare(b"/a/b/c"), 4096), Ok(Vec::new()), "again");
        let mode = core::mem::offset_of!(WasmStat, st_mode);
        for (name, expected, uid) in [(b"/a/b".as_slice(), 0o755, 0), (b"/a/b/c", 0o1770, 5)] {
            let described = machine.ask(&record(wire::KIND_DESCRIBE_FILE, name, [0; 4]), 4096).unwrap();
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
            assert_eq!(machine.ask(&prepare(name), 4096), Err(error));
        }

        let remove = |name: &[u8]| record(wire::KIND_REMOVE_FILE, name, [0; 4]);
        machine.ask(&write_record(b"/tmp/new", 0o600, b"x"), 4096).unwrap();
        for name in [b"/link".as_slice(), b"/file", b"/tmp/new"] {
            assert_eq!(machine.ask(&remove(name), 4096), Ok(Vec::new()));
            assert_eq!(machine.ask(&remove(name), 4096), Err(Errno::ENOENT));
        }
        assert_eq!(machine.ask(&remove(b"/a"), 4096), Err(Errno::EISDIR));
        assert_eq!(machine.ask(&remove(b"/dev/null"), 4096), Err(Errno::EROFS));
        assert!(machine.requests.requests.is_empty());
    }

    #[test]
    fn a_watch_goes_on_until_the_host_ends_it() {
        let mut machine = Machine::new();
        let watch = |name: &[u8]| record(wire::KIND_WATCH, name, [0; 4]);
        assert_eq!(machine.begin(7, &watch(b"/")), Ok(true));
        assert_eq!(machine.piece(7, 4096), Err(Errno::EAGAIN));
        crate::device_notice::take(usize::MAX);
        machine.requests.content_settled();
        assert!(crate::device_notice::take(usize::MAX).is_empty(), "no file has changed");
        machine.ask(&write_record(b"/new", 0o600, b"x"), 4096).unwrap();
        machine.ask(&record(wire::KIND_REMOVE_FILE, b"/file", [0; 4]), 4096).unwrap();
        let notices = crate::device_notice::take(usize::MAX);
        assert_eq!(notices.iter().map(|notice| (notice.kind, notice.id)).collect::<Vec<_>>(), [(KIND_MACHINE_REQUEST, 7)]);
        let expected = [&[wire::CHANGED, 4, 0, 0, 0][..], b"/new", &[wire::REMOVED, 5, 0, 0, 0], b"/file"].concat();
        assert_eq!(machine.piece(7, 4096), Ok((expected, false)));
        assert_eq!(machine.piece(7, 4096), Err(Errno::EAGAIN));
        machine.requests.end(7);
        machine.requests.end(7);
        assert_eq!(machine.piece(7, 4096), Err(Errno::ESRCH));

        assert_eq!(machine.begin(7, &watch(b"/a/")), Err(Errno::EINVAL));
        crate::rootfs::set_enabled(false);
        machine.begin(7, &watch(b"/tmp")).unwrap();
        assert_eq!(machine.piece(7, 4096), Err(Errno::EAGAIN), "a machine without an image has scratch files");
        machine.requests.end(7);
        assert!(machine.requests.requests.is_empty());
    }

    #[test]
    fn processes_are_listed_and_get_signals() {
        use crate::process::ProcessState;
        let mut machine = Machine::new();
        // No file is involved.
        crate::rootfs::set_enabled(false);
        let pid = machine.table.create_process().unwrap();
        let process = machine.table.get_mut(pid).unwrap();
        process.argv = crate::process::ProcessStrings::copy_from(&[&b"/bin/sh"[..], b"-c", b"x y"]).unwrap();
        let list = record(wire::KIND_LIST_PROCESSES, b"", [0; 4]);
        let listed = machine.ask(&list, DESCRIPTION).unwrap();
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
        assert_eq!(machine.ask(&signal(pid, 0), 4096), Ok(Vec::new()));
        assert!(!crate::wait_park::with(|parks| parks.awaits_settle()), "nothing has changed");
        assert_eq!(machine.ask(&signal(pid, 65), 4096), Err(Errno::EINVAL));
        for absent in [0, SYNTHETIC_INIT_PID, 999] {
            assert_eq!(machine.ask(&signal(absent, 15), 4096), Err(Errno::ESRCH));
        }
        assert_eq!(machine.ask(&signal(pid, 19), 4096), Ok(Vec::new()));
        assert_eq!(machine.table.get(pid).unwrap().state, ProcessState::Stopped);
        assert!(crate::wait_park::with(|parks| parks.awaits_settle()), "the host has to look after it");
        crate::wait_park::with(|parks| parks.begin_settle());
        let forks = record(wire::KIND_FORK_COUNT, b"", [pid.into(), 0, 0, 0]);
        assert_eq!(machine.ask(&forks, 4096), Ok(0u64.to_le_bytes().to_vec()));
        for kind in [wire::KIND_PROCESS_MAPS, wire::KIND_FORK_COUNT] {
            assert_eq!(machine.ask(&record(kind, b"", [999, 0, 0, 0]), 4096), Err(Errno::ESRCH));
        }
        assert!(machine.requests.requests.is_empty());
    }

    #[test]
    fn system_calls_are_traced_while_the_owner_wants_it() {
        let mut machine = Machine::new();
        let trace = |on| record(wire::KIND_TRACE_SYSCALLS, b"", [on, 0, 0, 0]);
        let call = |machine: &mut Machine| crate::syscall_trace::note(&mut machine.host, 7, 7, 24, [0; 6]);
        call(&mut machine);
        assert_eq!(machine.ask(&trace(1), 4096), Ok(Vec::new()), "from now on");
        call(&mut machine);
        call(&mut machine);
        // In pieces with room for one.
        let traced = machine.ask(&trace(1), DESCRIPTION).unwrap();
        assert_eq!(traced.len() % 2, 0);
        assert_eq!(traced[8..16], [7, 0, 0, 0, 24, 0, 0, 0]);
        assert_eq!(traced[..traced.len() / 2][8..], traced[traced.len() / 2..][8..]);
        call(&mut machine);
        assert_eq!(machine.ask(&trace(0), 4096), Ok(Vec::new()));
        assert_eq!(machine.ask(&trace(1), 4096), Ok(Vec::new()));
        machine.ask(&trace(0), 4096).unwrap();
        crate::syscall_trace::forget_process(7);
    }

    #[test]
    fn a_damaged_record_is_refused() {
        let mut machine = Machine::new();
        let good = record(wire::KIND_READ_FILE, b"/file", [0, 11, 1, 0]);
        for length in 0..good.len() {
            assert_eq!(machine.ask(&good[..length], 4096), Err(Errno::EINVAL), "cut to {length}");
        }
        assert_eq!(machine.ask(&[&good[..], b"x"].concat(), 4096), Err(Errno::EINVAL));
        for kind in [0, wire::KIND_RETRY_DOWNLOADS, 16, 256, u32::MAX] {
            assert_eq!(machine.ask(&record(kind, b"/file", [0; 4]), 4096), Err(Errno::EINVAL));
        }
        for values in [[1 << 63, 1, 0, 0], [0, 1, 2, 0], [0, 1, u64::MAX, 0], [0, 1, 0, 2]] {
            assert_eq!(machine.ask(&record(wire::KIND_READ_FILE, b"/file", values), 4096), Err(Errno::EINVAL));
        }
        assert_eq!(machine.ask(&record(wire::KIND_DESCRIBE_FILE, b"/file", [0, 1, 0, 0]), 4096), Err(Errno::EINVAL));
        assert_eq!(machine.ask(&record(wire::KIND_DESCRIBE_FILE, b"/fi\0le", [0; 4]), 4096), Err(Errno::EINVAL));
        let long = alloc::vec![b'a'; MAX_NAME + 1];
        assert_eq!(machine.ask(&record(wire::KIND_DESCRIBE_FILE, &long, [0; 4]), 4096), Err(Errno::ENAMETOOLONG));
        for (kind, values) in [
            (wire::KIND_WRITE_FILE, [0o10000, 0, 0, 0]),
            (wire::KIND_WRITE_FILE, [1 << 32, 0, 0, 0]),
            (wire::KIND_WRITE_FILE, [0, 0, 1, 0]),
            (wire::KIND_WRITE_FILE, [0, 0, 0, 2]),
            (wire::KIND_PREPARE_DIRECTORY, [0o10000, 0, 0, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0, 1 << 32, 0, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0, 0, u64::MAX, 0]),
            (wire::KIND_PREPARE_DIRECTORY, [0, 0, 0, 2]),
            (wire::KIND_REMOVE_FILE, [0, 0, 0, 1]),
            (wire::KIND_WATCH, [1, 0, 0, 0]),
            // These say nothing of a file.
            (wire::KIND_LIST_PROCESSES, [0; 4]),
            (wire::KIND_KERNEL_MEMORY, [0; 4]),
        ] {
            assert_eq!(machine.ask(&record(kind, b"/file", values), 4096), Err(Errno::EINVAL), "{kind} {values:?}");
        }
        for (kind, values) in [
            (wire::KIND_LIST_PROCESSES, [1, 0, 0, 0]),
            (wire::KIND_PROCESS_MAPS, [1 << 32, 0, 0, 0]),
            (wire::KIND_FORK_COUNT, [1, 1, 0, 0]),
            (wire::KIND_SIGNAL, [1, 1 << 32, 0, 0]),
            (wire::KIND_SIGNAL, [1 << 32, 1, 0, 0]),
            (wire::KIND_KERNEL_MEMORY, [0, 0, 0, 1]),
            (wire::KIND_SYSCALL_COUNTS, [0, 1, 0, 0]),
            (wire::KIND_TRACE_SYSCALLS, [2, 0, 0, 0]),
        ] {
            assert_eq!(machine.ask(&record(kind, b"", values), 4096), Err(Errno::EINVAL), "{kind} {values:?}");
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
        ] {
            for at in 0..good.len() {
                for byte in 0..=u8::MAX {
                    let mut damaged = good.clone();
                    damaged[at] = byte;
                    if machine.ask(&damaged, 4096) == Err(Errno::EAGAIN) {
                        machine.requests.end(1);
                    }
                    assert!(machine.requests.requests.is_empty(), "byte {at} as {byte}");
                }
            }
        }
    }

    #[test]
    fn a_host_cannot_have_too_many_requests_or_one_twice() {
        let mut machine = Machine::new();
        let request = record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4]);
        for id in 0..MAX_REQUESTS as u32 {
            machine.begin(id, &request).unwrap();
        }
        assert_eq!(machine.begin(0, &request), Err(Errno::EEXIST));
        assert_eq!(machine.begin(u32::MAX, &request), Err(Errno::ENOBUFS));
        assert_eq!(machine.piece(0, DESCRIPTION - 1), Err(Errno::EINVAL), "without room it could not go on");
        assert_eq!(machine.piece(0, DESCRIPTION + 1).unwrap().0.len(), DESCRIPTION);
        machine.begin(0, &request).unwrap();
    }
}
