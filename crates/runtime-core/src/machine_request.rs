//! Requests of whoever owns the machine: the page that shows it, or the program
//! that embeds it.
//!
//! A request is one record ([`wasm_posix_shared::machine_request_wire`]). The
//! host passes it on unread and takes the answer in pieces, so the kernel never
//! holds a whole file for it. A request that has to wait, for a file that is
//! fetched first, stays here, and a [`KIND_MACHINE_REQUEST`] notice tells the
//! host to go on. The number of a request is its owner's.
//!
//! The owner may do with files what root may. Still, a page can be wrong or
//! taken over, so nothing in a record is trusted.

use alloc::collections::BTreeMap;

use wasm_posix_shared::device_notice_wire::KIND_MACHINE_REQUEST;
use wasm_posix_shared::machine_request_wire as wire;
use wasm_posix_shared::mode::{S_IFDIR, S_IFMT, S_IFREG};
use wasm_posix_shared::{Errno, WasmStat};

use crate::IoBuffer;
use crate::process::{HostIO, Process};
use crate::syscalls;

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
}

/// How far the answer is.
enum Progress {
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

impl Request {
    fn read(record: &[u8]) -> Result<Self, Errno> {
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
            wire::KIND_RETRY_DOWNLOADS if unused(0) && record.len() == wire::HEADER_BYTES => Kind::RetryDownloads,
            _ => return Err(Errno::EINVAL),
        };
        let name = &record[wire::HEADER_BYTES..];
        if name.len() != word(record, wire::NAME_LENGTH_OFFSET) as usize || name.contains(&0) {
            return Err(Errno::EINVAL);
        }
        if name.len() > MAX_NAME {
            return Err(Errno::ENAMETOOLONG);
        }
        Ok(Self { kind, name: IoBuffer::copy_from(name)?, progress: Progress::NotBegun, waits: false })
    }

    /// Fill `out` with the next bytes of the answer. Returns how many, and
    /// whether the answer ends with them.
    fn answer(&mut self, proc: &Process, host: &mut dyn HostIO, out: &mut [u8]) -> Result<(usize, bool), Errno> {
        // Without files of its own the machine has the host's, which are not
        // for a page.
        if !crate::rootfs::is_enabled() {
            return Err(Errno::ENOENT);
        }
        let mut filled = 0;
        while filled < out.len() {
            match self.next(proc, host, &mut out[filled..]) {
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
    fn next(&mut self, proc: &Process, host: &mut dyn HostIO, out: &mut [u8]) -> Result<usize, Errno> {
        if let Progress::NotBegun = self.progress {
            self.progress = match self.kind {
                Kind::DescribeFile => {
                    let mut bytes = IoBuffer::new();
                    append_description(&mut bytes, &self.describe(proc, host)?)?;
                    Progress::Ready { bytes, given: 0 }
                }
                Kind::ListDirectory => Progress::Ready { bytes: self.list(proc, host)?, given: 0 },
                Kind::RetryDownloads => {
                    crate::resolved::renew_all();
                    Progress::Ready { bytes: IoBuffer::new(), given: 0 }
                }
                Kind::ReadFile { from, most, whole, renew } => {
                    let stat = self.describe(proc, host)?;
                    match stat.st_mode & S_IFMT {
                        S_IFREG => {}
                        S_IFDIR => return Err(Errno::EISDIR),
                        _ => return Err(Errno::EINVAL),
                    }
                    if whole && stat.st_size > most {
                        return Err(Errno::EFBIG);
                    }
                    if renew {
                        syscalls::inspect_namespace_renew_download(proc, host, &self.name)?;
                    }
                    let mut description = IoBuffer::new();
                    append_description(&mut description, &stat)?;
                    out[..DESCRIPTION].copy_from_slice(&description);
                    // One byte more shows that the file became too long.
                    let left = if whole { most.saturating_add(1) } else { most };
                    self.progress = Progress::File { at: from, left, whole };
                    return Ok(DESCRIPTION);
                }
            };
        }
        match &mut self.progress {
            Progress::NotBegun => unreachable!("begun above"),
            Progress::File { left: 0, whole, .. } => if *whole { Err(Errno::EFBIG) } else { Ok(0) },
            Progress::File { at, left, .. } => {
                let room = usize::try_from(*left).unwrap_or(usize::MAX).min(out.len());
                let count = syscalls::inspect_namespace_read_file(proc, host, &self.name, *at, &mut out[..room])?;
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

    /// Take on the request that `record` describes. Its answer is the next
    /// thing the host asks for.
    pub fn begin(&mut self, id: u32, record: &[u8]) -> Result<(), Errno> {
        if self.requests.contains_key(&id) {
            return Err(Errno::EEXIST);
        }
        if self.requests.len() >= MAX_REQUESTS {
            return Err(Errno::ENOBUFS);
        }
        self.requests.insert(id, Request::read(record)?);
        Ok(())
    }

    /// Put the next bytes of the answer to request `id` in `out`. Returns how
    /// many, and whether the answer ends with them. The request ends then, and
    /// with any error but `EAGAIN`: a notice says when to ask again.
    pub fn answer(
        &mut self,
        id: u32,
        proc: &Process,
        host: &mut dyn HostIO,
        out: &mut [u8],
    ) -> Result<(usize, bool), Errno> {
        if out.len() < DESCRIPTION {
            return Err(Errno::EINVAL);
        }
        let request = self.requests.get_mut(&id).ok_or(Errno::ESRCH)?;
        let result = request.answer(proc, host, out);
        request.waits = result == Err(Errno::EAGAIN);
        if !request.waits && !matches!(result, Ok((_, false))) {
            self.requests.remove(&id);
        }
        result
    }

    /// A fetched file is there, or will not come.
    pub fn content_settled(&mut self) {
        for (id, request) in &mut self.requests {
            if core::mem::take(&mut request.waits) {
                crate::device_notice::push_once(KIND_MACHINE_REQUEST, *id);
            }
        }
    }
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
    use crate::process_table::{ProcessTable, SYNTHETIC_INIT_PID};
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
        before: bool,
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            crate::rootfs::set_enabled(self.before);
            crate::rootfs::reset();
        }
    }

    impl Machine {
        /// `/file` says `hello world`, which the host has to fetch.
        fn new() -> Self {
            let before = crate::rootfs::set_enabled(true);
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
            let init = self.table.get(SYNTHETIC_INIT_PID).unwrap();
            let (count, last) = self.requests.answer(id, init, &mut self.host, &mut out)?;
            assert!(last || count > 0, "a piece brings something");
            out.truncate(count);
            Ok((out, last))
        }

        fn ask(&mut self, record: &[u8], room: usize) -> Result<Vec<u8>, Errno> {
            self.requests.begin(1, record)?;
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

    #[test]
    fn a_small_answer_is_one_piece() {
        let mut machine = Machine::new();
        machine.requests.begin(1, &record(wire::KIND_READ_FILE, b"/file", [0, 11, 1, 0])).unwrap();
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
        machine.requests.begin(5, &record(wire::KIND_READ_FILE, b"/file", [0, 99, 1, 0])).unwrap();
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
    fn a_damaged_record_is_refused() {
        let mut machine = Machine::new();
        let good = record(wire::KIND_READ_FILE, b"/file", [0, 11, 1, 0]);
        for length in 0..good.len() {
            assert_eq!(machine.ask(&good[..length], 4096), Err(Errno::EINVAL), "cut to {length}");
        }
        assert_eq!(machine.ask(&[&good[..], b"x"].concat(), 4096), Err(Errno::EINVAL));
        for kind in [0, wire::KIND_RETRY_DOWNLOADS, 5, 256, u32::MAX] {
            assert_eq!(machine.ask(&record(kind, b"/file", [0; 4]), 4096), Err(Errno::EINVAL));
        }
        for values in [[1 << 63, 1, 0, 0], [0, 1, 2, 0], [0, 1, u64::MAX, 0], [0, 1, 0, 2]] {
            assert_eq!(machine.ask(&record(wire::KIND_READ_FILE, b"/file", values), 4096), Err(Errno::EINVAL));
        }
        assert_eq!(machine.ask(&record(wire::KIND_DESCRIBE_FILE, b"/file", [0, 1, 0, 0]), 4096), Err(Errno::EINVAL));
        assert_eq!(machine.ask(&record(wire::KIND_DESCRIBE_FILE, b"/fi\0le", [0; 4]), 4096), Err(Errno::EINVAL));
        let long = alloc::vec![b'a'; MAX_NAME + 1];
        assert_eq!(machine.ask(&record(wire::KIND_DESCRIBE_FILE, &long, [0; 4]), 4096), Err(Errno::ENAMETOOLONG));
        // Any byte of a good record may be anything: that ends in an answer or
        // an error, and leaves nothing behind.
        for at in 0..good.len() {
            for byte in [0, 1, 0x7f, 0x80, 0xff] {
                let mut damaged = good.clone();
                damaged[at] = byte;
                let _ = machine.ask(&damaged, 4096);
                assert!(machine.requests.requests.is_empty(), "byte {at} as {byte}");
            }
        }
    }

    #[test]
    fn a_host_cannot_have_too_many_requests_or_one_twice() {
        let mut machine = Machine::new();
        let request = record(wire::KIND_DESCRIBE_FILE, b"/file", [0; 4]);
        for id in 0..MAX_REQUESTS as u32 {
            machine.requests.begin(id, &request).unwrap();
        }
        assert_eq!(machine.requests.begin(0, &request), Err(Errno::EEXIST));
        assert_eq!(machine.requests.begin(u32::MAX, &request), Err(Errno::ENOBUFS));
        assert_eq!(machine.piece(0, DESCRIPTION - 1), Err(Errno::EINVAL), "without room it could not go on");
        assert_eq!(machine.piece(0, DESCRIPTION + 1).unwrap().0.len(), DESCRIPTION);
        machine.requests.begin(0, &request).unwrap();
    }
}
