//! One EGL context's command buffer: the `kgpu-stream` bytes queued for its
//! next submission.
//!
//! Ownership: each context owns one `CommandBuffer`, a heap stream that
//! grows as records are queued and is submitted whole. Records are encoded
//! as they are queued, by `kgpu_stream::Encoder` (the wire format's single
//! definition), so a flush only finalizes the stream header and submits.
//! A record that would push the stream past `KGPU_MAX_STREAM`, or past
//! `kgpu_stream::MAX_RECORDS` records, first submits what is queued, so no
//! stream the kernel or the executor would refuse is ever built.
//!
//! A submitted stream is read later, not at the submit: the kernel pins its
//! frames and queues it, and the GPU worker copies its bytes out of guest
//! memory only when it drains the record. So the bytes of every submission
//! must stay exactly as submitted until it retires. Each successful flush
//! therefore moves its stream into `in_flight` and starts the next one in
//! other memory. A stream is released only once the driver knows its
//! submission retired: a wait on it or a later one succeeded (`retire`),
//! the throttle's included (`take_throttle`, once `RECLAIM_AT` streams
//! are held). A submission retires in order on its context, so retiring one
//! retires every earlier one.
//!
//! Upload staging copies (`record_upload`, the tight rows of a texture
//! upload in the driver's heap) follow the same rule: they travel with
//! their stream into `in_flight` and are released only with it. So do the
//! words occlusion query results are written to (`record_result`): the GPU
//! worker writes one before its submission retires, so the word must
//! outlive the query object, which the program may delete, and the
//! context, which it may destroy, until then.
//!
//! A submission packs its staging copies into a staging arena (slice
//! review S1): chunks of at most `ARENA_CHUNK` bytes, each one READ entry
//! of the buffer table, and each upload record names its chunk's entry
//! and its byte offset in it (stream version 20). WHY: the table holds
//! `KGPU_MAX_BUFFERS` (64) entries, and one entry per copy made a draw
//! from client arrays (vertices and indices, two copies) fill it every 32
//! draws, so a frame of such draws submitted every 32 draws and, past the
//! throttle's count, waited for the GPU while still issuing. A chunk grows
//! while the stream is queued (its address is written into its entry only
//! when the stream is submitted), so the arena costs no copy beyond the
//! staging copy itself. A copy of `ARENA_CHUNK` bytes or more is a chunk
//! of its own, as is any copy the open chunk cannot grow to hold, so a
//! large upload is never copied again and a failed growth costs nothing.
//! `ProgramCreate`'s sources keep an entry each: their lengths are their
//! entries' (`record_program`).
//!
//! Destroying the context does not retire its streams: the kernel queues
//! the destroy after them, so the GPU worker may still copy one after the
//! destroy is issued. Were its memory freed and reused, the copy would
//! read other bytes and fault the dying context with a spurious
//! diagnostic. So the driver's destroy polls the last submission once
//! without waiting (`poll_retired`). If something is still held, the
//! command buffer moves, with its kgpu context id, to the driver's
//! retiring list (`egl::Driver::poll_retiring`, Ruling S13): later
//! flushes on any context, `eglMakeCurrent` and `eglTerminate` poll it,
//! never parking, and once the last submission retires (or a poll answers
//! `-EIO`, after which the GPU reads none of it) the streams and staging
//! copies are freed and only then is the kgpu context destroyed. Nothing
//! is leaked and nothing blocks.
//!
//! Retention is bounded by a submission throttle (ruling F15), as a native
//! driver bounds the work it lets one context queue: a flush that finds
//! `RECLAIM_AT` streams, or more than `RECLAIM_BYTES` of staging copies,
//! held arms a wait on the newest held submission whose retirement brings
//! both back under the limits (`take_throttle`). The entry point that took
//! the lock makes that one blocking `kgpu wait` after releasing it
//! (`gles::call`), and then releases what retired; it takes only the
//! throttle of its thread's current context, so a throttle armed by a
//! flush of another context waits for that context's own next call
//! (`egl::Driver::take_throttles`). So every surface kind,
//! pbuffers included, has at most about `RECLAIM_AT` submissions in flight
//! per context, and a program that only submits blocks in its submit as it
//! would on a native driver. A failed staging allocation still polls every
//! held submission once before the call reports `GL_OUT_OF_MEMORY`
//! (`reclaim_all`).

use crate::kgpu::{Buffer, Device, KGPU_MAX_BUFFERS, KGPU_MAX_STREAM};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::AtomicU32;
use crate::kgpu::{KGPU_ACCESS_READ, KGPU_ACCESS_WRITE};
use wasm_posix_shared::kgpu::KGPU_ACCESS_BO;
use kgpu_stream::{Command, Encoder, RECORD_HEADER_SIZE, STREAM_HEADER_SIZE, prog};

/// The offset of the stream header's `record_bytes` field (the layout in
/// `crates/kgpu-stream/src/lib.rs`). A test pins the header this module
/// writes to the one `Encoder::finish` writes for the same records.
const RECORD_BYTES_OFFSET: usize = 12;

/// The largest record.
const MAX_RECORD: usize = RECORD_HEADER_SIZE + kgpu_stream::MAX_PAYLOAD_SIZE as usize;

/// How many submitted streams a flush holds before it throttles. A program
/// that waits (glFinish, glReadPixels) before this many flushes makes no
/// throttle wait at all; one that only flushes makes one blocking wait per
/// flush once it holds this many.
pub(crate) const RECLAIM_AT: usize = 8;

/// How many bytes of submitted staging copies a flush holds before it
/// throttles, so a few large uploads are not kept as long as eight small
/// streams would be.
pub(crate) const RECLAIM_BYTES: usize = 16 << 20;

/// The errno of a wait on a context the renderer lost: the kernel has
/// retired the context's work by then.
const EIO: i32 = -5;
/// A zero-timeout wait on a submission that has not retired.
const ETIME: i32 = -62;

/// The most bytes one staging arena chunk packs (module docs): far above
/// a client-array draw's copies, far below `RECLAIM_BYTES`.
pub(crate) const ARENA_CHUNK: usize = 64 << 10;

/// One submission the GPU may not have read yet.
struct InFlight {
    seqno: u64,
    /// Its index among the context's successful submissions.
    ordinal: u64,
    stream: Vec<u8>,
    /// Held only so the memory stays allocated; dropped at retirement.
    #[allow(dead_code)]
    staging: Vec<(u32, Vec<u8>)>,
    /// The staging copies' total length.
    staging_bytes: usize,
    /// The query result words it writes; held, as `staging` is.
    #[allow(dead_code)]
    results: Vec<Arc<AtomicU32>>,
}

pub struct CommandBuffer {
    kgpu: u32,
    /// The stream header's space, then every queued record; empty when no
    /// record is queued.
    bytes: Vec<u8>,
    /// How many records `bytes` holds (at most `kgpu_stream::MAX_RECORDS`).
    records: u32,
    /// The guest ranges the queued records reference, by index.
    buffers: Vec<Buffer>,
    /// The sequence number of the last successful submission.
    last_seqno: Option<u64>,
    /// The queued submission's staging arena chunks and program sources,
    /// each with the index of the READ entry that names it; the entries'
    /// addresses are written at the flush (module docs).
    staging: Vec<(u32, Vec<u8>)>,
    /// The chunk of `staging` later uploads are packed into, if any.
    open: Option<usize>,
    /// The query result words the queued records write (`record_result`).
    results: Vec<Arc<AtomicU32>>,
    /// Submitted streams not yet known to be retired, oldest first, with
    /// their sequence numbers and staging copies. Their bytes must not
    /// change (module docs).
    in_flight: VecDeque<InFlight>,
    /// One released stream's allocation, reused for the next stream.
    spare: Vec<u8>,
    /// The staging bytes `in_flight` holds.
    held_bytes: usize,
    /// The submission a flush found the context must wait for, without the
    /// lock, to stay under the retention limits (ruling F15).
    throttle: Option<u64>,
    /// Successful submissions so far, so a caller can tell that a call
    /// submitted (`gles::with_context` then polls the retiring list).
    submissions: u64,
    /// The interface table bytes the queued `ProgramCreate` records name,
    /// at most `prog::MAX_STREAM_INTERFACE_BYTES` (`record_program`).
    interface_bytes: usize,
    /// Which BOs each queued command touches, and how (ruling F19,
    /// `listing`): a submission lists exactly those, with the access each
    /// needs, as an execbuffer lists the BOs its batch uses.
    listing: super::listing::Listing,
}

impl CommandBuffer {
    pub fn new(kgpu: u32) -> Self {
        Self {
            kgpu,
            bytes: Vec::new(),
            records: 0,
            buffers: Vec::new(),
            staging: Vec::new(),
            open: None,
            results: Vec::new(),
            last_seqno: None,
            in_flight: VecDeque::new(),
            spare: Vec::new(),
            held_bytes: 0,
            throttle: None,
            submissions: 0,
            interface_bytes: 0,
            listing: super::listing::Listing::new(),
        }
    }

    /// The kgpu context the stream is for.
    pub fn kgpu(&self) -> u32 {
        self.kgpu
    }

    /// How many submissions have succeeded: also the ordinal the queued
    /// submission will have.
    pub fn submissions(&self) -> u64 {
        self.submissions
    }

    /// The sequence number of submission `ordinal` while it is held, or
    /// `None` once it is known to have retired (or for the queued one,
    /// which has none yet).
    pub fn seqno_of(&self, ordinal: u64) -> Option<u64> {
        self.in_flight.iter().find(|f| f.ordinal == ordinal).map(|f| f.seqno)
    }

    /// Records that every submission up to `seqno` has retired (a wait on
    /// it succeeded), releasing their streams.
    pub fn retire(&mut self, seqno: u64) {
        while self.in_flight.front().is_some_and(|f| f.seqno <= seqno) {
            let InFlight { mut stream, staging_bytes, .. } = self.in_flight.pop_front().expect("checked above");
            self.held_bytes -= staging_bytes;
            if stream.capacity() > self.spare.capacity() {
                stream.clear();
                self.spare = stream;
            }
        }
    }

    /// Whether submission `seqno` is known to have retired: a wait on it or
    /// a later submission succeeded, which released every stream up to it.
    /// A submission not yet seen retired answers `false` even if the GPU
    /// has finished it; only a kgpu wait or poll tells.
    pub fn retired(&self, seqno: u64) -> bool {
        self.in_flight.front().is_none_or(|f| f.seqno > seqno)
    }

    /// The newest held submission whose retirement leaves fewer than
    /// `RECLAIM_AT` streams and at most `RECLAIM_BYTES` of staging held, or
    /// `None` while the context is under both limits.
    fn throttle_target(&self) -> Option<u64> {
        let (mut streams, mut bytes) = (self.in_flight.len(), self.held_bytes);
        let mut target = None;
        for held in &self.in_flight {
            if streams < RECLAIM_AT && bytes <= RECLAIM_BYTES {
                break;
            }
            streams -= 1;
            bytes -= held.staging_bytes;
            target = Some(held.seqno);
        }
        target
    }

    /// The submission the context must wait for, without the lock, before
    /// its call returns (ruling F15), once: `gles::call` takes it.
    pub fn take_throttle(&mut self) -> Option<u64> {
        self.throttle.take()
    }

    /// Polls the oldest held submissions, without waiting, until one is
    /// still pending, releasing each that retired: what a failed staging
    /// allocation does before it reports `GL_OUT_OF_MEMORY`.
    pub fn reclaim_all(&mut self, dev: &mut impl Device) {
        while !self.in_flight.is_empty() && self.poll_oldest(dev) {}
    }

    /// Polls the oldest held submission once; whether it retired.
    fn poll_oldest(&mut self, dev: &mut impl Device) -> bool {
        let seqno = self.in_flight.front().expect("a held submission").seqno;
        match dev.wait(self.kgpu, seqno, 0) {
            Ok(()) => {
                self.retire(seqno);
                true
            }
            Err(_) => false,
        }
    }

    /// For the context's destroy (module docs, Ruling S13): polls the last
    /// submission once with a zero timeout, which never parks, so this may
    /// run under the driver lock. `Ok(true)` when nothing is held any more:
    /// it retired, or the poll answered `-EIO` (the kernel has retired the
    /// context's work and the GPU reads none of it), so the memory is
    /// released. `Ok(false)` while it is pending (`ETIME`). Any other errno
    /// is a defect whose effect on the GPU's reads is unknown: `Err` with
    /// it, and the held memory is never freed.
    pub fn poll_retired(&mut self, dev: &mut impl Device) -> Result<bool, i32> {
        let Some(last) = self.in_flight.back().map(|f| f.seqno) else { return Ok(true) };
        match dev.wait(self.kgpu, last, 0) {
            Ok(()) | Err(EIO) => {
                self.retire(last);
                Ok(true)
            }
            Err(ETIME) => Ok(false),
            Err(errno) => {
                for held in self.in_flight.drain(..) {
                    core::mem::forget(held);
                }
                self.held_bytes = 0;
                Err(errno)
            }
        }
    }

    /// How many submitted streams are held, for tests.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// The sequence number of the oldest held submission, for tests.
    #[cfg(test)]
    pub(crate) fn oldest_held_for_test(&self) -> Option<u64> {
        self.in_flight.front().map(|f| f.seqno)
    }

    /// The staging bytes held with submitted streams, for tests.
    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.held_bytes
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The sequence number of the last successful submission, which a
    /// finish waits for.
    pub fn last_seqno(&self) -> Option<u64> {
        self.last_seqno
    }

    /// Whether `more` buffer table entries would overfill the table.
    fn table_full(&self, more: usize) -> bool {
        self.buffers.len() + more > KGPU_MAX_BUFFERS as usize
    }

    /// The BOs of `touched` the queued table does not list yet.
    fn new_entries(&self, touched: &[((i32, u32), u32)]) -> usize {
        let mut seen: Vec<(i32, u32)> = Vec::new();
        for &(bo, _) in touched {
            let listed = self.buffers.iter().any(|b| b.access & KGPU_ACCESS_BO != 0 && (b.fd, b.handle) == bo);
            if !listed && !seen.contains(&bo) {
                seen.push(bo);
            }
        }
        seen.len()
    }

    /// Makes room for a record that touches `touched` and adds `own`
    /// entries of its own, then lists `touched` (ruling F19): what is
    /// queued is submitted first if the stream or the table would
    /// overflow, so the record and every entry it needs go in one
    /// submission.
    fn list(&mut self, dev: &mut impl Device, touched: &[((i32, u32), u32)], own: usize) -> Result<(), i32> {
        self.make_room(dev, MAX_RECORD)?;
        if self.table_full(self.new_entries(touched) + own) {
            self.flush(dev)?;
        }
        for &((fd, handle), access) in touched {
            self.bo_entry(fd, handle, access);
        }
        Ok(())
    }

    /// The index of a BO entry for (`fd`, `handle`) with `access` in the
    /// queued submission's table: an existing entry for the BO gains the
    /// access, else one is added.
    fn bo_entry(&mut self, fd: i32, handle: u32, access: u32) -> u32 {
        let access = access | KGPU_ACCESS_BO;
        if let Some(i) = self.buffers.iter().position(|b| b.access & KGPU_ACCESS_BO != 0 && b.fd == fd && b.handle == handle) {
            self.buffers[i].access |= access;
            return i as u32;
        }
        self.buffers.push(Buffer { addr: 0, len: 0, access, fd, handle });
        (self.buffers.len() - 1) as u32
    }

    /// Queues the record `command` builds from the buffer table index of a
    /// BO entry for (`fd`, `handle`) with `access` (`SurfaceBo`,
    /// `SurfaceColor`, `TextureFromBo`, `RenderbufferFromBo`). The record
    /// touches only that BO (`listing`), which may need more access.
    pub fn record_bo(
        &mut self,
        dev: &mut impl Device,
        command: impl FnOnce(u32) -> Command,
        (fd, handle): (i32, u32),
        access: u32,
    ) -> Result<(), i32> {
        if self.table_full(1) {
            self.flush(dev)?;
        }
        self.make_room(dev, MAX_RECORD)?;
        let index = self.bo_entry(fd, handle, access);
        let command = command(index);
        for (_, more) in self.listing.apply(&command, Some((fd, handle))) {
            self.bo_entry(fd, handle, more);
        }
        self.record_raw(dev, command)
    }

    /// Queues `command`, listing the BOs it touches (`listing`) and
    /// submitting what is queued first if the record would push the stream
    /// past `KGPU_MAX_STREAM` or the table past `KGPU_MAX_BUFFERS`. `Err` is
    /// the failed submission's errno; `command` is then not queued.
    pub fn record(&mut self, dev: &mut impl Device, command: Command) -> Result<(), i32> {
        let touched = self.listing.apply(&command, None);
        if !touched.is_empty() {
            self.list(dev, &touched, 0)?;
        }
        self.record_raw(dev, command)
    }

    /// Queues `command` as it is, with no listing.
    fn record_raw(&mut self, dev: &mut impl Device, command: Command) -> Result<(), i32> {
        let mut scratch = [0u8; STREAM_HEADER_SIZE + MAX_RECORD];
        let mut e = Encoder::new(&mut scratch, self.kgpu);
        e.command(&command).expect("the scratch buffer holds the largest record");
        let end = e.finish().expect("the scratch buffer holds the largest record");
        let record = &scratch[STREAM_HEADER_SIZE..end];
        self.make_room(dev, record.len())?;
        if self.bytes.is_empty() {
            self.bytes.resize(STREAM_HEADER_SIZE, 0);
        }
        self.bytes.extend_from_slice(record);
        self.records += 1;
        Ok(())
    }

    /// Queues a `ReadPixels` of `x, y, w, h` into `target`, which becomes
    /// the next entry of the submission's buffer table.
    pub fn record_read_pixels(
        &mut self,
        dev: &mut impl Device,
        (x, y, w, h): (i32, i32, i32, i32),
        type_: u32,
        target: Buffer,
    ) -> Result<(), i32> {
        self.record_readback(dev, |buffer| Command::ReadPixels { x, y, w, h, type_, buffer }, target)
    }

    /// Queues the readback record `command` builds from its buffer table
    /// index, with `target` (a WRITE range the GPU fills) as that entry.
    pub fn record_readback(
        &mut self,
        dev: &mut impl Device,
        command: impl Fn(u32) -> Command,
        target: Buffer,
    ) -> Result<(), i32> {
        // Room and the BOs it reads listed first, so the record's buffer
        // index names the table the record is submitted with.
        let touched = self.listing.apply(&command(0), None);
        self.list(dev, &touched, 1)?;
        self.record_raw(dev, command(self.buffers.len() as u32))?;
        self.buffers.push(target);
        Ok(())
    }

    /// Queues the readback record `command` builds from its buffer table
    /// index, writing one query result into `word`, which the submission
    /// holds until it retires (module docs). The record is in submission
    /// `submissions()` once this returns.
    pub fn record_result(
        &mut self,
        dev: &mut impl Device,
        command: impl Fn(u32) -> Command,
        word: Arc<AtomicU32>,
    ) -> Result<(), i32> {
        let address = word.as_ptr() as usize as u64;
        self.record_readback(dev, command, Buffer::memory(address, kgpu_stream::query::RESULT_BYTES, KGPU_ACCESS_WRITE))?;
        self.results.push(word);
        Ok(())
    }

    /// Queues the upload record `command` builds from the buffer table
    /// index and byte offset of `staging` (an upload's tight bytes, not
    /// empty) in the submission's staging arena (module docs). `staging`
    /// is held until the submission retires.
    pub fn record_upload(
        &mut self,
        dev: &mut impl Device,
        command: impl Fn(u32, u32) -> Command,
        staging: Vec<u8>,
    ) -> Result<(), i32> {
        u32::try_from(staging.len()).expect("an upload fits a kgpu buffer");
        let touched = self.listing.apply(&command(0, 0), None);
        let fits = self.open.is_some_and(|open| self.staging[open].1.len() + staging.len() <= ARENA_CHUNK);
        self.list(dev, &touched, usize::from(!fits))?;
        // `list` made room for the record, so queuing it submits nothing
        // and the index and offset name this submission's arena.
        let (index, offset) = self.place(staging);
        let submissions = self.submissions;
        self.record_raw(dev, command(index, offset))?;
        debug_assert_eq!(self.submissions, submissions, "the record went in the arena's submission");
        Ok(())
    }

    /// Puts `bytes` in the staging arena: at the end of the open chunk if
    /// it can grow to hold them within `ARENA_CHUNK`, else as a new chunk
    /// with an entry of its own, which becomes the open chunk unless it
    /// already holds `ARENA_CHUNK` bytes. The chunk's entry index and the
    /// bytes' offset in it.
    fn place(&mut self, bytes: Vec<u8>) -> (u32, u32) {
        if let Some(open) = self.open {
            let (index, chunk) = &mut self.staging[open];
            if chunk.len() + bytes.len() <= ARENA_CHUNK && chunk.try_reserve(bytes.len()).is_ok() {
                let offset = chunk.len() as u32;
                chunk.extend_from_slice(&bytes);
                return (*index, offset);
            }
        }
        let index = self.buffers.len() as u32;
        // The address is the chunk's once it stops growing (`flush`).
        self.buffers.push(Buffer::memory(0, 0, KGPU_ACCESS_READ));
        let small = bytes.len() < ARENA_CHUNK;
        self.staging.push((index, bytes));
        // A large copy leaves the open chunk open for the next small one.
        if small {
            self.open = Some(self.staging.len() - 1);
        }
        (index, 0)
    }

    /// Queues the record `command` builds from `N` consecutive buffer table
    /// indices, with `staging` (uploads, none empty) as those READ entries,
    /// held until the submission retires as `record_upload`'s are.
    pub fn record_uploads<const N: usize>(
        &mut self,
        dev: &mut impl Device,
        command: impl Fn([u32; N]) -> Command,
        staging: [Vec<u8>; N],
    ) -> Result<(), i32> {
        let touched = self.listing.apply(&command([0; N]), None);
        self.list(dev, &touched, N)?;
        let first = self.buffers.len() as u32;
        self.record_raw(dev, command(core::array::from_fn(|i| first + i as u32)))?;
        for bytes in staging {
            u32::try_from(bytes.len()).expect("an upload fits a kgpu buffer");
            let index = self.buffers.len() as u32;
            self.buffers.push(Buffer::memory(0, 0, KGPU_ACCESS_READ));
            self.staging.push((index, bytes));
        }
        Ok(())
    }

    /// Queues the `ProgramCreate` `command` builds from its three buffer
    /// table indices, with `staging` (the vertex and fragment sources and
    /// the interface table) as those READ entries, as `record_uploads`. The
    /// executor keeps each table of a stream in its memory until the stream
    /// has run and refuses a stream whose tables pass
    /// `prog::MAX_STREAM_INTERFACE_BYTES` together, so what is queued is
    /// submitted first if this table would pass it.
    pub fn record_program(
        &mut self,
        dev: &mut impl Device,
        command: impl Fn([u32; 3]) -> Command,
        staging: [Vec<u8>; 3],
    ) -> Result<(), i32> {
        let table = staging[2].len();
        if self.interface_bytes + table > prog::MAX_STREAM_INTERFACE_BYTES {
            self.flush(dev)?;
        }
        // A flush inside `record_uploads` starts the count again; the
        // table is then the new stream's first.
        self.record_uploads(dev, command, staging)?;
        self.interface_bytes += table;
        Ok(())
    }

    /// Submits what is queued if one more record of `len` bytes would push
    /// the stream past `KGPU_MAX_STREAM` or past `MAX_RECORDS` records.
    fn make_room(&mut self, dev: &mut impl Device, len: usize) -> Result<(), i32> {
        let queued = if self.bytes.is_empty() { STREAM_HEADER_SIZE } else { self.bytes.len() };
        if queued + len > KGPU_MAX_STREAM as usize || self.records >= kgpu_stream::MAX_RECORDS {
            self.flush(dev)?;
        }
        Ok(())
    }

    /// Submits the queued records, if any, without waiting, and returns the
    /// submission's sequence number. `Err` is the submission's errno; the
    /// queue is discarded either way.
    pub fn flush(&mut self, dev: &mut impl Device) -> Result<Option<u64>, i32> {
        if self.bytes.is_empty() {
            return Ok(None);
        }
        self.interface_bytes = 0;
        self.records = 0;
        let record_bytes = (self.bytes.len() - STREAM_HEADER_SIZE) as u32;
        Encoder::new(&mut self.bytes[..STREAM_HEADER_SIZE], self.kgpu)
            .finish()
            .expect("the header space is a stream header");
        self.bytes[RECORD_BYTES_OFFSET..RECORD_BYTES_OFFSET + 4].copy_from_slice(&record_bytes.to_le_bytes());
        let throttle = self.throttle_target();
        // The arena's chunks have stopped growing: their entries get their
        // addresses now.
        for (index, chunk) in &self.staging {
            let len = u32::try_from(chunk.len()).expect("a chunk fits a kgpu buffer");
            self.buffers[*index as usize] = Buffer::memory(chunk.as_ptr() as usize as u64, len, KGPU_ACCESS_READ);
        }
        self.open = None;
        let result = dev.submit(self.kgpu, &self.bytes, &self.buffers);
        let Ok(seqno) = result else {
            // The kernel commits a submission whole or not at all, so a
            // refused stream is not in flight and its memory is reused.
            self.discard();
            return result.map(Some);
        };
        let next = core::mem::take(&mut self.spare);
        let stream = core::mem::replace(&mut self.bytes, next);
        let staging = core::mem::take(&mut self.staging);
        let staging_bytes = staging.iter().map(|(_, chunk)| chunk.len()).sum();
        self.held_bytes += staging_bytes;
        let results = core::mem::take(&mut self.results);
        let ordinal = self.submissions;
        self.in_flight.push_back(InFlight { seqno, ordinal, stream, staging, staging_bytes, results });
        // Several flushes under one lock wait once, for the newest target:
        // retiring it retires every earlier one.
        self.throttle = self.throttle.max(throttle);
        self.submissions += 1;
        self.buffers.clear();
        self.last_seqno = Some(seqno);
        Ok(Some(seqno))
    }

    /// Before the command buffer joins the driver's retiring list: drops
    /// what the GPU can never read (the unsubmitted records and their
    /// staging, and the spare stream allocation), keeping only the
    /// submitted streams and uploads still in flight.
    pub fn trim_for_retiring(&mut self) {
        self.discard();
        self.bytes = Vec::new();
        self.buffers = Vec::new();
        self.staging = Vec::new();
        self.results = Vec::new();
        self.open = None;
        self.spare = Vec::new();
    }

    /// Drops the queued records without submitting them.
    pub fn discard(&mut self) {
        self.interface_bytes = 0;
        self.records = 0;
        self.bytes.clear();
        self.buffers.clear();
        self.staging.clear();
        self.results.clear();
        self.open = None;
    }

    /// What the command buffer holds beyond its submitted work, for tests:
    /// unsubmitted record and staging bytes, and the spare's capacity.
    #[cfg(test)]
    pub(crate) fn extra_for_test(&self) -> usize {
        self.bytes.capacity() + self.buffers.len() + self.staging.iter().map(|(_, chunk)| chunk.len()).sum::<usize>() + self.spare.capacity()
    }

    /// The bytes a flush would submit now, header included, for tests.
    #[cfg(test)]
    pub(crate) fn stream_len(&self) -> usize {
        self.bytes.len()
    }
}
