//! Fast regression replays (Rust GPU slice 7, ruling J8): the `kgpu-replay`
//! v1 format, the executor's capture of what it consumed, the packer that
//! turns a capture into a committed replay, and the replay driver.
//!
//! Ownership: Rust defines the format and decides what is captured and
//! replayed; the GPU worker shell only moves bytes (`capture_write`,
//! `capture_copy`, `replay_backing` and `replay_poke` on `Backend`).
//!
//! **What a capture holds.** The executor's input in the order it consumed
//! it, from capture start to its end: each record the shell handed
//! `handle` with its stream bytes and the completions it answered at once,
//! each `flush`, `poll` and `vblank` with its arguments, a `Present` marker
//! after each vblank that drew a frame, and an `End` naming the last frame
//! drawn. Before the event that reads them, `Data` records hold the group
//! backing's bytes the event resolves: the READ extents of a submit's
//! buffer table at `handle`, and a CPU scanout or cursor plane at the
//! vblank that uploads it. A capture names group backing offsets.
//!
//! **What a replay holds.** The packer (`pack`) keeps the capture up to the
//! named present, maps every range the capture read into a compact backing,
//! rewrites each record's extents to it (an extent the capture never read
//! goes to a scratch range: nothing reads it), and keeps a `Data` record
//! only where the bytes differ from what the backing already holds there,
//! so a texture uploaded again unchanged costs nothing.
//!
//! **Replay.** `Replayer` feeds a replay to a fresh executor: `Data` fills
//! the backing, records run through `handle` and must answer exactly the
//! completions recorded (kind, context, sequence and status), and each
//! `Present` must name the frame the presenter has just drawn. A replay
//! that ends before its `End`, a device fault, or any mismatch fails with
//! a message. A version mismatch fails before anything runs, naming the
//! re-record command: there is no compatibility path.
//!
//! WHY in the executor crate rather than `kgpu-stream`: the format's
//! readers and writers are the executor, its tests and the packer. The
//! kernel and the guest driver (`kandelo-gl`) never read it, and placing it
//! in `kgpu-stream`, or in a new crate with new dependencies (which edits
//! `Cargo.lock`), would re-key the kernel, `kandelo-gl` and every program
//! that links it for a test fixture format.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_shared::kgpu::{
    BufferSpec, Completion, Extent, KGPU_ACCESS_BO, KGPU_ACCESS_READ, KGPU_PROTOCOL_VERSION, SubmissionKind,
    decode_completion, decode_submission, encode_completion, encode_submission,
};

use crate::Executor;
use crate::backend::Backend;

/// The format version. A change to the layout below bumps it.
pub const REPLAY_VERSION: u16 = 1;
pub const REPLAY_MAGIC: [u8; 8] = *b"KGPURPLY";
/// magic, version, stream, protocol, shell interface, flags, present,
/// backing, program digest.
pub const REPLAY_HEADER_SIZE: usize = 64;
/// The header's flag for a packed replay; a capture has none.
pub const FLAG_COMPACT: u32 = 1;
/// The largest `Data` record a replay holds (the packer splits larger
/// ranges), so the replay driver buffers at most this plus one record.
pub const MAX_DATA_PIECE: usize = 1 << 20;
/// The largest record the streaming reader accepts: a maximal submission
/// record (about 4.2 MiB), a maximal stream and its completions.
pub const MAX_RECORD_BYTES: usize = 6 << 20;
/// The command that re-records every replay (named by version errors).
pub const RECORD_COMMAND: &str = "scripts/record-kgpu-replays.sh";

const TAG_DATA: u32 = 1;
const TAG_HANDLE: u32 = 2;
const TAG_FLUSH: u32 = 3;
const TAG_POLL: u32 = 4;
const TAG_VBLANK: u32 = 5;
const TAG_PRESENT: u32 = 6;
const TAG_END: u32 = 7;
const COMPLETION_SIZE: usize = wasm_posix_shared::kgpu::COMPLETION_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayHeader {
    /// `kgpu_stream::KGPU_STREAM_VERSION` when recorded.
    pub stream: u16,
    /// `KGPU_PROTOCOL_VERSION` when recorded.
    pub protocol: u16,
    /// The GPU worker shell interface (`GE_INTERFACE_VERSION`) when recorded.
    pub shell_iface: u16,
    /// SHA-256 of the captured program's Wasm (zero in a capture).
    pub program_sha256: [u8; 32],
    /// The named present: the frame the replay ends on (0 in a capture).
    pub present: u32,
    /// The compact backing's size in bytes (0 in a capture).
    pub backing: u64,
    /// Packed (`FLAG_COMPACT`): extents name the compact backing.
    pub compact: bool,
}

impl ReplayHeader {
    /// The versions this executor runs, for a capture it starts.
    pub fn current() -> Self {
        ReplayHeader {
            stream: kgpu_stream::KGPU_STREAM_VERSION,
            protocol: KGPU_PROTOCOL_VERSION as u16,
            shell_iface: crate::GE_INTERFACE_VERSION as u16,
            program_sha256: [0; 32],
            present: 0,
            backing: 0,
            compact: false,
        }
    }

    pub fn encode(&self) -> [u8; REPLAY_HEADER_SIZE] {
        let mut out = [0u8; REPLAY_HEADER_SIZE];
        out[0..8].copy_from_slice(&REPLAY_MAGIC);
        out[8..10].copy_from_slice(&REPLAY_VERSION.to_le_bytes());
        out[10..12].copy_from_slice(&self.stream.to_le_bytes());
        out[12..14].copy_from_slice(&self.protocol.to_le_bytes());
        out[14..16].copy_from_slice(&self.shell_iface.to_le_bytes());
        out[16..20].copy_from_slice(&(if self.compact { FLAG_COMPACT } else { 0 }).to_le_bytes());
        out[20..24].copy_from_slice(&self.present.to_le_bytes());
        out[24..32].copy_from_slice(&self.backing.to_le_bytes());
        out[32..64].copy_from_slice(&self.program_sha256);
        out
    }

    /// The header, without judging its versions (`check_versions`).
    pub fn decode(bytes: &[u8]) -> Result<Self, ReplayError> {
        let b = bytes.get(..REPLAY_HEADER_SIZE).ok_or(ReplayError::Truncated)?;
        if b[0..8] != REPLAY_MAGIC {
            return Err(ReplayError::Magic);
        }
        let u16_at = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let version = u16_at(8);
        if version != REPLAY_VERSION {
            return Err(ReplayError::Version { what: "replay format", recorded: version.into(), current: REPLAY_VERSION.into() });
        }
        let flags = u32_at(16);
        if flags & !FLAG_COMPACT != 0 {
            return Err(ReplayError::Malformed("unknown header flags"));
        }
        let mut program_sha256 = [0u8; 32];
        program_sha256.copy_from_slice(&b[32..64]);
        Ok(ReplayHeader {
            stream: u16_at(10),
            protocol: u16_at(12),
            shell_iface: u16_at(14),
            program_sha256,
            present: u32_at(20),
            backing: u64::from_le_bytes(b[24..32].try_into().expect("8 bytes")),
            compact: flags & FLAG_COMPACT != 0,
        })
    }

    /// Whether this executor can run what the header was recorded with:
    /// the stream version must be one the executor decodes, as the kernel
    /// accepts it from an already-linked program; the kernel-executor protocol
    /// one whose records mean the same (`REPLAY_MIN_PROTOCOL`); the shell
    /// interface one whose calls mean the same (`REPLAY_MIN_INTERFACE`).
    pub fn check_versions(&self) -> Result<(), ReplayError> {
        let now = Self::current();
        if !(kgpu_stream::KGPU_STREAM_MIN_VERSION..=now.stream).contains(&self.stream) {
            return Err(ReplayError::Version { what: "stream", recorded: self.stream.into(), current: now.stream.into() });
        }
        for (what, recorded, oldest, current) in [
            ("kernel-executor protocol", self.protocol, crate::REPLAY_MIN_PROTOCOL as u16, now.protocol),
            ("GPU worker shell interface", self.shell_iface, crate::REPLAY_MIN_INTERFACE as u16, now.shell_iface),
        ] {
            if !(oldest..=current).contains(&recorded) {
                return Err(ReplayError::Version { what, recorded: recorded.into(), current: current.into() });
            }
        }
        Ok(())
    }
}

/// One record of a capture or a replay, borrowing its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayRecord<'a> {
    /// The backing holds `bytes` at `at` from here on.
    Data { at: u64, bytes: &'a [u8] },
    /// A record `handle` was given, its stream bytes, and the completions
    /// it answered at once (`COMPLETION_SIZE` bytes each).
    Handle { record: &'a [u8], stream: &'a [u8], completions: &'a [u8] },
    Flush,
    Poll { max: u32 },
    Vblank { time_us: u64, display: [u32; 2], sink_ready: bool },
    /// The vblank before drew frame `frame` (counting from 1).
    Present { frame: u64 },
    /// The capture ends; `frame` is the named present.
    End { frame: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    Magic,
    /// Recorded with another version of `what`.
    Version { what: &'static str, recorded: u32, current: u32 },
    Truncated,
    Malformed(&'static str),
    /// A capture where a replay is needed, or the reverse.
    NotCompact,
    Compact,
    /// The capture has no `End`, or names a present it never drew.
    NoPresent { frame: u64 },
    TooLarge,
}

impl core::fmt::Display for ReplayError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Magic => f.write_str("not a kgpu replay (bad magic)"),
            Self::Version { what, recorded, current } => write!(
                f,
                "replay recorded at {what} version {recorded}; this executor is {current}; re-record with `{RECORD_COMMAND}`"
            ),
            Self::Truncated => f.write_str("replay truncated"),
            Self::Malformed(what) => write!(f, "malformed replay: {what}"),
            Self::NotCompact => f.write_str("a raw capture, not a packed replay"),
            Self::Compact => f.write_str("already a packed replay, not a capture"),
            Self::NoPresent { frame: 0 } => f.write_str("the capture ended before its named present (no End record)"),
            Self::NoPresent { frame } => write!(f, "the capture ended before its named present (frame {frame} never drawn)"),
            Self::TooLarge => f.write_str("replay record too large"),
        }
    }
}

fn pad4(len: usize) -> usize {
    (4 - len % 4) % 4
}

/// The 16 bytes that open a `Data` record of `len` bytes; the bytes and
/// `data_padding(len)` zero bytes follow.
pub fn data_prefix(at: u64, len: u32) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&TAG_DATA.to_le_bytes());
    out[4..8].copy_from_slice(&(len + 8).to_le_bytes());
    out[8..16].copy_from_slice(&at.to_le_bytes());
    out
}

pub fn data_padding(len: u32) -> usize {
    pad4(len as usize + 8)
}

/// Append one record to `out`.
pub fn encode_record(record: &ReplayRecord<'_>, out: &mut Vec<u8>) {
    let start = out.len();
    let put = |out: &mut Vec<u8>, tag: u32, parts: &[&[u8]]| {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
        for p in parts {
            out.extend_from_slice(p);
        }
        out.resize(out.len() + pad4(len), 0);
    };
    match *record {
        ReplayRecord::Data { at, bytes } => put(out, TAG_DATA, &[&at.to_le_bytes(), bytes]),
        ReplayRecord::Handle { record, stream, completions } => {
            let mut lens = [0u8; 16];
            lens[0..4].copy_from_slice(&(record.len() as u32).to_le_bytes());
            lens[4..8].copy_from_slice(&(stream.len() as u32).to_le_bytes());
            lens[8..12].copy_from_slice(&(completions.len() as u32).to_le_bytes());
            put(out, TAG_HANDLE, &[&lens, record, stream, completions]);
        }
        ReplayRecord::Flush => put(out, TAG_FLUSH, &[]),
        ReplayRecord::Poll { max } => put(out, TAG_POLL, &[&max.to_le_bytes()]),
        ReplayRecord::Vblank { time_us, display, sink_ready } => put(
            out,
            TAG_VBLANK,
            &[&time_us.to_le_bytes(), &display[0].to_le_bytes(), &display[1].to_le_bytes(), &u32::from(sink_ready).to_le_bytes(), &[0; 4]],
        ),
        ReplayRecord::Present { frame } => put(out, TAG_PRESENT, &[&frame.to_le_bytes()]),
        ReplayRecord::End { frame } => put(out, TAG_END, &[&frame.to_le_bytes()]),
    }
    debug_assert_eq!((out.len() - start) % 4, 0);
}

/// Decode the record at the start of `bytes`: the record and the bytes it
/// takes, or `None` if `bytes` holds only part of it.
pub fn decode_record(bytes: &[u8]) -> Result<Option<(ReplayRecord<'_>, usize)>, ReplayError> {
    if bytes.len() < 8 {
        return Ok(None);
    }
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"));
    let tag = u32_at(bytes, 0);
    let len = u32_at(bytes, 4) as usize;
    if len > MAX_RECORD_BYTES {
        return Err(ReplayError::TooLarge);
    }
    let total = 8 + len + pad4(len);
    if bytes.len() < total {
        return Ok(None);
    }
    let p = &bytes[8..8 + len];
    let exact = |n: usize| if len == n { Ok(()) } else { Err(ReplayError::Malformed("record length")) };
    let record = match tag {
        TAG_DATA => {
            if len < 8 {
                return Err(ReplayError::Malformed("data record"));
            }
            ReplayRecord::Data { at: u64_at(p, 0), bytes: &p[8..] }
        }
        TAG_HANDLE => {
            if len < 16 {
                return Err(ReplayError::Malformed("handle record"));
            }
            let (r, s, c) = (u32_at(p, 0) as usize, u32_at(p, 4) as usize, u32_at(p, 8) as usize);
            if 16 + r + s + c != len || c % COMPLETION_SIZE != 0 || u32_at(p, 12) != 0 {
                return Err(ReplayError::Malformed("handle record lengths"));
            }
            ReplayRecord::Handle { record: &p[16..16 + r], stream: &p[16 + r..16 + r + s], completions: &p[16 + r + s..] }
        }
        TAG_FLUSH => {
            exact(0)?;
            ReplayRecord::Flush
        }
        TAG_POLL => {
            exact(4)?;
            ReplayRecord::Poll { max: u32_at(p, 0) }
        }
        TAG_VBLANK => {
            exact(24)?;
            let sink = u32_at(p, 16);
            if sink > 1 || u32_at(p, 20) != 0 {
                return Err(ReplayError::Malformed("vblank record"));
            }
            ReplayRecord::Vblank { time_us: u64_at(p, 0), display: [u32_at(p, 8), u32_at(p, 12)], sink_ready: sink == 1 }
        }
        TAG_PRESENT => {
            exact(8)?;
            ReplayRecord::Present { frame: u64_at(p, 0) }
        }
        TAG_END => {
            exact(8)?;
            ReplayRecord::End { frame: u64_at(p, 0) }
        }
        _ => return Err(ReplayError::Malformed("unknown record tag")),
    };
    if bytes[8 + len..total].iter().any(|&b| b != 0) {
        return Err(ReplayError::Malformed("nonzero padding"));
    }
    Ok(Some((record, total)))
}

/// A whole replay or capture, its records borrowing the bytes.
#[derive(Clone, Debug)]
pub struct Replay<'a> {
    pub header: ReplayHeader,
    pub records: Vec<ReplayRecord<'a>>,
}

/// Write a replay: the header, then each record.
pub fn write_replay(header: &ReplayHeader, records: &[ReplayRecord<'_>], out: &mut Vec<u8>) -> Result<(), ReplayError> {
    out.extend_from_slice(&header.encode());
    for record in records {
        if let ReplayRecord::Data { bytes, .. } = record
            && bytes.len() > MAX_RECORD_BYTES - 8
        {
            return Err(ReplayError::TooLarge);
        }
        encode_record(record, out);
    }
    Ok(())
}

/// Read a whole replay or capture. Its versions must be this executor's
/// (`ReplayError::Version` otherwise), and every record must decode.
pub fn read_replay(bytes: &[u8]) -> Result<Replay<'_>, ReplayError> {
    let header = ReplayHeader::decode(bytes)?;
    header.check_versions()?;
    let mut records = Vec::new();
    let mut at = REPLAY_HEADER_SIZE;
    while at < bytes.len() {
        let (record, used) = decode_record(&bytes[at..])?.ok_or(ReplayError::Truncated)?;
        records.push(record);
        at += used;
    }
    Ok(Replay { header, records })
}

/// Sorted, merged ranges of the group backing the capture read, each with
/// its offset in the compact backing.
struct Layout {
    /// (group start, group end, compact start).
    ranges: Vec<(u64, u64, u64)>,
    scratch: u64,
}

impl Layout {
    /// Where `[offset, offset + len)` of the group backing is in the
    /// compact one: inside the range that holds all of it, else the
    /// scratch range (the capture never read it, so nothing will).
    fn map(&self, offset: u64, len: u32) -> u64 {
        let end = offset + u64::from(len);
        let i = self.ranges.partition_point(|r| r.1 < end);
        match self.ranges.get(i) {
            Some(&(start, stop, compact)) if start <= offset && end <= stop => compact + (offset - start),
            _ => self.scratch,
        }
    }
}

/// Rewrite every extent of a submission record through `layout`.
fn rewrite_record(record: &[u8], layout: &Layout) -> Result<Vec<u8>, ReplayError> {
    let view = decode_submission(record).map_err(|_| ReplayError::Malformed("captured submission record"))?;
    let map = |e: Extent| Extent { offset: layout.map(e.offset, e.len), len: e.len, pad: 0 };
    let stream: Vec<Extent> = (0..view.stream_extent_count()).filter_map(|i| view.stream_extent(i)).map(map).collect();
    let mut tables: Vec<(u32, u32, Vec<Extent>)> = Vec::new();
    for i in 0..view.buffer_count() {
        let b = view.buffer(i).ok_or(ReplayError::Malformed("captured buffer table"))?;
        tables.push((b.access, b.bo, (0..b.extent_count()).filter_map(|j| b.extent(j)).map(map).collect()));
    }
    let specs: Vec<BufferSpec<'_>> = tables.iter().map(|(access, bo, extents)| BufferSpec { access: *access, bo: *bo, extents }).collect();
    let mut out = alloc::vec![0u8; record.len()];
    let n = encode_submission(&mut out, &view.header, &stream, &specs, view.payload())
        .map_err(|_| ReplayError::Malformed("re-encoded submission record"))?;
    if n != record.len() {
        return Err(ReplayError::Malformed("re-encoded submission record length"));
    }
    Ok(out)
}

/// Pack a capture into a replay that ends on the capture's named present
/// (module docs): compact backing, rewritten extents, changed bytes only.
pub fn pack(capture: &[u8], program_sha256: [u8; 32]) -> Result<Vec<u8>, ReplayError> {
    let Replay { header, records } = read_replay(capture)?;
    if header.compact {
        return Err(ReplayError::Compact);
    }
    let frame = match records.iter().rev().find_map(|r| match r {
        ReplayRecord::End { frame } => Some(*frame),
        _ => None,
    }) {
        Some(frame) => frame,
        None => return Err(ReplayError::NoPresent { frame: 0 }),
    };
    let cut = records
        .iter()
        .position(|r| *r == ReplayRecord::Present { frame })
        .filter(|_| frame != 0)
        .ok_or(ReplayError::NoPresent { frame })?;
    let present = u32::try_from(frame).map_err(|_| ReplayError::TooLarge)?;
    let records = &records[..=cut];

    // The ranges read, merged, laid out one after another; then scratch.
    let mut read: Vec<(u64, u64)> = records
        .iter()
        .filter_map(|r| match r {
            ReplayRecord::Data { at, bytes } if !bytes.is_empty() => Some((*at, *at + bytes.len() as u64)),
            _ => None,
        })
        .collect();
    read.sort_unstable();
    let mut ranges: Vec<(u64, u64, u64)> = Vec::new();
    let mut compact = 0u64;
    for (start, end) in read {
        match ranges.last_mut() {
            Some(last) if start <= last.1 => {
                if end > last.1 {
                    compact += end - last.1;
                    last.1 = end;
                }
            }
            _ => {
                ranges.push((start, end, compact));
                compact += end - start;
            }
        }
    }
    // Scratch holds what no Data covers: the longest such extent.
    let layout0 = Layout { ranges, scratch: compact };
    let mut scratch_len = 0u64;
    for r in records {
        let ReplayRecord::Handle { record, .. } = r else { continue };
        let Ok(view) = decode_submission(record) else { continue };
        let mut note = |e: Extent| {
            if layout0.map(e.offset, e.len) == layout0.scratch {
                scratch_len = scratch_len.max(u64::from(e.len));
            }
        };
        (0..view.stream_extent_count()).filter_map(|i| view.stream_extent(i)).for_each(&mut note);
        for i in 0..view.buffer_count() {
            if let Some(b) = view.buffer(i) {
                (0..b.extent_count()).filter_map(|j| b.extent(j)).for_each(&mut note);
            }
        }
    }
    let layout = layout0;
    let backing = compact + scratch_len;
    let data_len = usize::try_from(compact).map_err(|_| ReplayError::TooLarge)?;

    let mut state = alloc::vec![0u8; data_len];
    let mut out = Vec::new();
    let header = ReplayHeader { program_sha256, present, backing, compact: true, ..header };
    write_replay(&header, &[], &mut out)?;
    let mut rewritten: Vec<u8>;
    for r in records {
        match *r {
            ReplayRecord::Data { at, bytes } => {
                if bytes.is_empty() {
                    continue;
                }
                let base = layout.map(at, bytes.len() as u32) as usize;
                // Only the runs that change what the backing holds; runs
                // closer than 64 bytes merge into one record.
                let old = &mut state[base..base + bytes.len()];
                let mut i = 0;
                while i < bytes.len() {
                    if old[i] == bytes[i] {
                        i += 1;
                        continue;
                    }
                    let start = i;
                    let mut end = i + 1;
                    let mut j = end;
                    while j < bytes.len() && j - end < 64 && j - start < MAX_DATA_PIECE {
                        if old[j] != bytes[j] {
                            end = j + 1;
                        }
                        j += 1;
                    }
                    let piece = &bytes[start..end];
                    old[start..end].copy_from_slice(piece);
                    encode_record(&ReplayRecord::Data { at: (base + start) as u64, bytes: piece }, &mut out);
                    i = end;
                }
            }
            ReplayRecord::Handle { record, stream, completions } => {
                rewritten = rewrite_record(record, &layout)?;
                encode_record(&ReplayRecord::Handle { record: &rewritten, stream, completions }, &mut out);
            }
            ReplayRecord::End { .. } => {}
            other => encode_record(&other, &mut out),
        }
    }
    encode_record(&ReplayRecord::End { frame }, &mut out);
    Ok(out)
}

/// Why a replay failed, for the person reading the test's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFault(pub String);

impl core::fmt::Display for ReplayFault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ReplayError> for ReplayFault {
    fn from(e: ReplayError) -> Self {
        ReplayFault(format!("{e}"))
    }
}

/// What feeding a replay reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Every whole record given so far has run; feed more bytes.
    More,
    /// The presenter drew this frame, as recorded; feed again (with no
    /// bytes, if none are left) to continue.
    Frame(u64),
    /// The named present was reached: the presenter's last frame is the
    /// replay's result.
    End(u64),
}

/// Feeds a replay, in pieces of any size, to a fresh executor (module
/// docs). The executor must not have handled anything before.
#[derive(Debug, Default)]
pub struct Replayer {
    buf: Vec<u8>,
    at: usize,
    header: Option<ReplayHeader>,
    records: u64,
    ended: Option<u64>,
}

impl Replayer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The header, once its bytes have arrived.
    pub fn header(&self) -> Option<&ReplayHeader> {
        self.header.as_ref()
    }

    /// Append `bytes` and run every whole record, stopping after a frame.
    pub fn feed<B: Backend>(&mut self, exec: &mut Executor<B>, bytes: &[u8]) -> Result<Step, ReplayFault> {
        if let Some(frame) = self.ended {
            if bytes.is_empty() && self.at == self.buf.len() {
                return Ok(Step::End(frame));
            }
            return Err(ReplayFault(format!("bytes after the replay's End (frame {frame})")));
        }
        if self.at > 0 && self.at * 2 >= self.buf.len() {
            self.buf.drain(..self.at);
            self.at = 0;
        }
        self.buf.extend_from_slice(bytes);
        if self.header.is_none() {
            if self.buf.len() < REPLAY_HEADER_SIZE {
                return Ok(Step::More);
            }
            let header = ReplayHeader::decode(&self.buf)?;
            header.check_versions()?;
            if !header.compact {
                return Err(ReplayError::NotCompact.into());
            }
            exec.backend_mut()
                .replay_backing(header.backing)
                .map_err(|e| ReplayFault(format!("the replay's backing of {} bytes was refused ({e})", header.backing)))?;
            self.header = Some(header);
            self.at = REPLAY_HEADER_SIZE;
        }
        loop {
            let Some((record, used)) = decode_record(&self.buf[self.at..])? else {
                return Ok(Step::More);
            };
            self.records += 1;
            let index = self.records;
            let step = Self::apply(exec, record, index, self.header.as_ref().expect("header read"))?;
            self.at += used;
            match step {
                Step::More => {}
                Step::End(frame) => {
                    self.ended = Some(frame);
                    if self.at != self.buf.len() {
                        return Err(ReplayFault(format!("bytes after the replay's End (frame {frame})")));
                    }
                    return Ok(step);
                }
                Step::Frame(_) => return Ok(step),
            }
        }
    }

    /// The named present, if the replay reached it; otherwise why not.
    pub fn finish(&self) -> Result<u64, ReplayFault> {
        match (self.ended, &self.header) {
            (Some(frame), _) => Ok(frame),
            (None, Some(h)) => Err(ReplayFault(format!(
                "the replay ended after {} records, before its named present (frame {})",
                self.records, h.present
            ))),
            (None, None) => Err(ReplayError::Truncated.into()),
        }
    }

    fn apply<B: Backend>(exec: &mut Executor<B>, record: ReplayRecord<'_>, index: u64, header: &ReplayHeader)
        -> Result<Step, ReplayFault> {
        let fault = |what: String| ReplayFault(format!("replay record {index}: {what}"));
        let step = match record {
            ReplayRecord::Data { at, bytes } => {
                exec.backend_mut().replay_poke(at, bytes).map_err(|e| fault(format!("backing write refused ({e})")))?;
                Step::More
            }
            ReplayRecord::Handle { record, stream, completions } => {
                let done = exec.handle(record, stream);
                let recorded: Vec<Completion> = completions
                    .chunks_exact(COMPLETION_SIZE)
                    .map(decode_completion)
                    .collect::<Result<_, _>>()
                    .map_err(|_| fault(String::from("undecodable recorded completion")))?;
                let key = |c: &Completion| (c.kind, c.context, c.seqno, c.status);
                if done.iter().map(key).ne(recorded.iter().map(key)) {
                    return Err(fault(format!("answered {done:?}; recorded {recorded:?}")));
                }
                Step::More
            }
            ReplayRecord::Flush => {
                exec.flush();
                Step::More
            }
            ReplayRecord::Poll { max } => {
                exec.poll(max as usize);
                Step::More
            }
            ReplayRecord::Vblank { time_us, display, sink_ready } => {
                exec.vblank(time_us, display, sink_ready);
                Step::More
            }
            ReplayRecord::Present { frame } => {
                if exec.frames_presented() != frame {
                    return Err(fault(format!("recorded frame {frame} drawn; the presenter has drawn {}", exec.frames_presented())));
                }
                Step::Frame(frame)
            }
            ReplayRecord::End { frame } => {
                if frame != u64::from(header.present) || exec.frames_presented() != frame {
                    return Err(fault(format!(
                        "End names frame {frame}; the header names {} and the presenter drew {}",
                        header.present,
                        exec.frames_presented()
                    )));
                }
                Step::End(frame)
            }
        };
        if exec.device_faulted() {
            return Err(fault(String::from("the executor's device work faulted")));
        }
        Ok(step)
    }
}

/// Run a whole replay held in memory; the named present's frame.
pub fn replay_all<B: Backend>(exec: &mut Executor<B>, bytes: &[u8]) -> Result<u64, ReplayFault> {
    let mut replayer = Replayer::new();
    let mut step = replayer.feed(exec, bytes)?;
    while let Step::Frame(_) = step {
        step = replayer.feed(exec, &[])?;
    }
    replayer.finish()
}

impl<B: Backend> Executor<B> {
    /// Handle one record (`handle_record`) and return every completion it
    /// decided now: a context the record's owner change faulted (ruling
    /// G4), then the record's own. While capturing, the READ extents of a
    /// submit's buffer table are captured before it runs, and the record,
    /// its stream and these completions after.
    pub fn handle(&mut self, record: &[u8], stream: &[u8]) -> Vec<Completion> {
        if self.capturing {
            self.capture_reads(record);
        }
        let own = self.handle_record(record, stream);
        let mut done = self.take_immediate();
        done.extend(own);
        if self.capturing {
            let mut completions = alloc::vec![0u8; done.len() * COMPLETION_SIZE];
            for (bytes, c) in completions.chunks_exact_mut(COMPLETION_SIZE).zip(&done) {
                let _ = encode_completion(bytes, c);
            }
            self.capture_record(&ReplayRecord::Handle { record, stream, completions: &completions });
        }
        done
    }

    /// Start capturing (test-only; `GpuWorkerInit.capture`): the capture's
    /// header, then everything consumed from here on.
    pub fn capture_start(&mut self) {
        let header = ReplayHeader::current().encode();
        self.backend.capture_write(&header);
        self.capturing = true;
    }

    /// End the capture, naming the last frame drawn as its present.
    pub fn capture_end(&mut self) {
        if self.capturing {
            self.capture_record(&ReplayRecord::End { frame: self.frames_presented() });
            self.capturing = false;
        }
    }

    /// Name the last frame drawn as a present the capture may be packed
    /// at (an `End` record), and keep capturing: one session can give
    /// several replays (`pack` takes a capture's prefix up to its last
    /// `End`).
    pub fn capture_mark(&mut self) {
        if self.capturing {
            self.capture_record(&ReplayRecord::End { frame: self.frames_presented() });
        }
    }

    pub fn capturing(&self) -> bool {
        self.capturing
    }

    pub(crate) fn capture_record(&mut self, record: &ReplayRecord<'_>) {
        let mut bytes = Vec::new();
        encode_record(record, &mut bytes);
        self.backend.capture_write(&bytes);
    }

    /// Capture the group backing's bytes at `extent` as a `Data` record:
    /// the shell copies them (`capture_copy`) between its prefix and
    /// padding.
    pub(crate) fn capture_data(&mut self, extent: &Extent) {
        if extent.len == 0 {
            return;
        }
        self.backend.capture_write(&data_prefix(extent.offset, extent.len));
        self.backend.capture_copy(extent);
        let pad = data_padding(extent.len);
        if pad > 0 {
            self.backend.capture_write(&[0u8; 3][..pad]);
        }
    }

    /// The READ extents of a submit's buffer table, which the record's
    /// commands may read while it runs. A display record's planes are
    /// read at the vblank that uploads them, and captured there.
    fn capture_reads(&mut self, record: &[u8]) {
        let Ok(view) = decode_submission(record) else { return };
        if view.header.kind != SubmissionKind::Submit {
            return;
        }
        for i in 0..view.buffer_count() {
            let Some(b) = view.buffer(i) else { continue };
            if b.access & KGPU_ACCESS_READ == 0 || b.access & KGPU_ACCESS_BO != 0 {
                continue;
            }
            for j in 0..b.extent_count() {
                if let Some(e) = b.extent(j) {
                    self.capture_data(&e);
                }
            }
        }
    }
}
