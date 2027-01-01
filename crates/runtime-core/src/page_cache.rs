//! Recently read pages of the storage behind `/`: a KIFS v3 volume's backing
//! file or the boot image.
//!
//! The pages live in kernel memory, which every Worker's kernel instance
//! shares, so a call running in a process Worker can read them without the
//! storage handle only the kernel Worker has. There is one cache per computer.
//!
//! A page is named by its *source* and its position there. Every
//! [`CachedStorage`] is a new source, so pages of a volume that compaction
//! replaced can never answer a read of its successor, whatever file the
//! host's handle routes to.
//!
//! The cache holds bytes exactly as storage returned them and checks nothing.
//! KIFS verifies each block against its reference after reading it, from here
//! or from storage.

use crate::positioned_storage::{LookAtPage, PositionedStorage};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use spin::Mutex;
use wasm_posix_shared::Errno;

pub(crate) const PAGE_BYTES: usize = 64 * 1024;
/// Most memory the cache uses, spare buffer included.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The I/O limit of a kernel with the default memory maximum. A smaller one
/// means a host with little memory to spare (`CONSTRAINED_MEMORY_PROFILE`).
pub(crate) const FULL_IO_LIMIT: usize =
    wasm_posix_shared::platform_limits::MAX_KERNEL_IO_BUDGET_BYTES - crate::io_buffer::WRITEBACK_BYTES;

static CACHE: Mutex<PageCache> = Mutex::new(PageCache::new());
static NEXT_SOURCE: AtomicU64 = AtomicU64::new(1);
static FILL_SUSPENDED: AtomicU32 = AtomicU32::new(0);

/// A name for one immutable or exclusively written byte store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Source(u64);

impl Source {
    pub(crate) fn new() -> Self {
        Self(NEXT_SOURCE.fetch_add(1, Ordering::Relaxed))
    }
}

/// Buffers the cache may own, from the kernel's I/O limit, which the host
/// derives from the kernel memory's maximum. The pages are not charged to
/// that budget: its users treat a refusal as `ENOMEM` for the program, and
/// pages kept only for speed must not cause one.
///
/// A quarter of a full limit holds what a warm WordPress page reads (its
/// source, PHP's compiled files and the database); with half as much, those
/// files evict each other on every request.
fn buffer_limit() -> usize {
    buffers_for(crate::io_buffer::IO_MEMORY.usage().1)
}

/// Whether the kernel may use as much memory as kernels do by default.
pub(crate) fn has_full_io_limit() -> bool {
    crate::io_buffer::IO_MEMORY.usage().1 >= FULL_IO_LIMIT
}

fn buffers_for(io_limit: usize) -> usize {
    let share = if io_limit >= FULL_IO_LIMIT { 4 } else { 16 };
    (io_limit / share).min(MAX_BYTES) / PAGE_BYTES
}

/// While held, reads use cached pages but add none. For readers that pass
/// over a lot of storage once (loading a program, export, compaction) and
/// would otherwise push out the pages programs keep using.
pub(crate) struct SuspendFill(());

pub(crate) fn suspend_fill() -> SuspendFill {
    FILL_SUSPENDED.fetch_add(1, Ordering::Relaxed);
    SuspendFill(())
}

impl Drop for SuspendFill {
    fn drop(&mut self) {
        FILL_SUSPENDED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Pages a [`ReadAhead`] keeps. A walk goes back and forth between a few
/// places: an index, an inode table, a directory.
const AHEAD_PAGES: usize = 8;

/// What a read that follows no other one takes. The index of a large file lies
/// scattered between the file's contents, and reading a whole page for each
/// piece of it would read the contents too.
const PIECE_BYTES: usize = 4096;

/// What a pass that reads each block once read last, such as the walk that
/// checks an image. Where its reads follow each other it reads ahead, because a
/// host call costs a browser more than the bytes do. Nothing else stays in
/// memory, because such a pass does not come back.
pub struct ReadAhead {
    length: u64,
    /// The one used last comes first.
    pages: [AheadPage; AHEAD_PAGES],
}

struct AheadPage {
    bytes: crate::IoBuffer<u8>,
    start: u64,
    valid: usize,
}

impl ReadAhead {
    /// For a source of `length` bytes.
    pub const fn new(length: u64) -> Self {
        const EMPTY: AheadPage = AheadPage { bytes: crate::IoBuffer::new(), start: 0, valid: 0 };
        Self { length, pages: [EMPTY; AHEAD_PAGES] }
    }

    /// Read what is at `offset`. Both this and `fill` may return fewer bytes
    /// than asked for.
    pub fn read(
        &mut self,
        offset: u64,
        target: &mut [u8],
        mut fill: impl FnMut(u64, &mut [u8]) -> Result<usize, Errno>,
    ) -> Result<usize, Errno> {
        let known = self.pages.iter().position(|page| {
            offset.checked_sub(page.start).is_some_and(|within| within < page.valid as u64)
        });
        let start = match known {
            Some(known) => self.pages[known].start,
            None => offset - offset % PIECE_BYTES as u64,
        };
        let within = (offset - start) as usize;
        let follows = self.pages.iter().any(|page| page.start + page.valid as u64 == start);
        let size = if follows { PAGE_BYTES } else { PIECE_BYTES };
        let size = self.length.saturating_sub(start).min(size as u64) as usize;
        if known.is_none() && (within >= size || target.len() >= size) {
            return fill(offset, target);
        }
        self.pages[..=known.unwrap_or(AHEAD_PAGES - 1)].rotate_right(1);
        let page = &mut self.pages[0];
        if known.is_none() {
            if page.bytes.is_empty() {
                let Ok(bytes) = crate::IoBuffer::try_filled(PAGE_BYTES, 0) else {
                    return fill(offset, target);
                };
                page.bytes = bytes;
            }
            (page.start, page.valid) = (start, 0);
            while page.valid < size {
                match fill(start + page.valid as u64, &mut page.bytes[page.valid..size]) {
                    Ok(count) if (1..=size - page.valid).contains(&count) => page.valid += count,
                    // What came before it may be all the caller needs.
                    _ => break,
                }
            }
            if page.valid <= within {
                return fill(offset, target);
            }
        }
        let count = target.len().min(page.valid - within);
        target[..count].copy_from_slice(&page.bytes[within..within + count]);
        Ok(count)
    }
}

/// Release every page, under memory pressure or when `/` is replaced.
pub(crate) fn clear() {
    *CACHE.lock() = PageCache::new();
}

/// Bytes of kernel memory the cache owns.
pub fn resident_bytes() -> usize {
    CACHE.lock().buffers() * PAGE_BYTES
}

struct Frame {
    source: Source,
    page: u64,
    /// Valid bytes; less than a page only at the end of the source.
    length: usize,
    /// Read since the clock hand last passed.
    recent: bool,
    bytes: Vec<u8>,
    /// The checksums of the index pages in it that were checked, or 0.
    checked: Option<Box<[u32; INDEX_PAGES]>>,
}

const INDEX_BYTES: usize = crate::filesystem_tree::PAGE_BYTES;
const INDEX_PAGES: usize = PAGE_BYTES / INDEX_BYTES;
const HINTS: usize = 64;

struct PageCache {
    frames: Vec<Frame>,
    /// Which frame a page was in last, by the end of the page's number.
    hints: [u16; HINTS],
    /// The buffer the next page is read into. A page replaces another only
    /// once its read succeeded, so a failed read, or one refused because this
    /// Worker cannot reach storage, costs no cached page.
    spare: Option<Vec<u8>>,
    hand: usize,
}

impl PageCache {
    const fn new() -> Self {
        Self { frames: Vec::new(), hints: [0; HINTS], spare: None, hand: 0 }
    }

    fn buffers(&self) -> usize {
        self.frames.len() + usize::from(self.spare.is_some())
    }

    #[inline(always)]
    fn position(&mut self, source: Source, page: u64) -> Option<usize> {
        let is = |frame: &Frame| frame.page == page && frame.source == source;
        let hint = &mut self.hints[page as usize % HINTS];
        if self.frames.get(usize::from(*hint)).is_some_and(is) {
            return Some(usize::from(*hint));
        }
        let index = self.frames.iter().position(is)?;
        *hint = index as u16;
        Some(index)
    }

    /// [`PositionedStorage::look_at_page`] of a page of this source.
    #[optimize(speed)]
    fn look_at_page(&mut self, source: Source, offset: u64, check: u32, look: &mut LookAtPage<'_>) -> bool {
        let (page, within) = locate(offset);
        let Some(index) = self.position(source, page) else { return false };
        let frame = &mut self.frames[index];
        let Some(bytes) = frame.bytes[..frame.length].get(within..within + INDEX_BYTES) else { return false };
        if !frame.recent {
            frame.recent = true;
        }
        let place = within / INDEX_BYTES;
        let known = check != 0 && frame.checked.as_ref().is_some_and(|checked| checked[place] == check);
        if look(bytes, &[], known) && !known {
            // Without memory for it, the page is checked again next time.
            if frame.checked.is_none() {
                frame.checked = Box::try_new([0; INDEX_PAGES]).ok();
            }
            if let Some(checked) = &mut frame.checked {
                checked[place] = check;
            }
        }
        true
    }

    /// Copy `target.len()` bytes at `within` a page, if all are cached.
    fn copy(&mut self, source: Source, page: u64, within: usize, target: &mut [u8]) -> bool {
        let Some(index) = self.position(source, page) else { return false };
        let frame = &mut self.frames[index];
        let end = within + target.len();
        if end > frame.length {
            return false;
        }
        target.copy_from_slice(&frame.bytes[within..end]);
        if !frame.recent {
            frame.recent = true;
        }
        true
    }

    /// A page-sized buffer to read into, or `None` when there is no memory.
    fn take_spare(&mut self) -> Option<Vec<u8>> {
        self.spare.take().or_else(|| {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(PAGE_BYTES).ok()?;
            bytes.resize(PAGE_BYTES, 0);
            Some(bytes)
        })
    }

    /// Publish a page just read into `bytes`, replacing another at the limit.
    fn install(&mut self, source: Source, page: u64, length: usize, bytes: Vec<u8>, limit: usize) {
        self.remove(source, page);
        let frame = Frame { source, page, length, recent: false, bytes, checked: None };
        // One buffer of the limit is the spare.
        if self.frames.len() + 1 < limit && self.frames.try_reserve(1).is_ok() {
            self.frames.push(frame);
            return;
        }
        if self.frames.is_empty() {
            self.spare = Some(frame.bytes);
            return;
        }
        let victim = self.victim();
        self.spare = Some(core::mem::replace(&mut self.frames[victim], frame).bytes);
        while self.buffers() > limit {
            self.frames.pop();
        }
    }

    /// The clock algorithm: the first page not read since the last pass.
    fn victim(&mut self) -> usize {
        loop {
            let index = self.hand % self.frames.len();
            self.hand = index + 1;
            if !core::mem::take(&mut self.frames[index].recent) {
                return index;
            }
        }
    }

    fn remove(&mut self, source: Source, page: u64) {
        if let Some(index) = self.position(source, page) {
            let frame = self.frames.swap_remove(index);
            self.spare.get_or_insert(frame.bytes);
        }
    }

    /// Bytes `input` were written at `offset`: update pages that hold all of
    /// the range they share with it, and drop the others.
    fn update(&mut self, source: Source, offset: u64, input: &[u8]) {
        for (at, range) in pieces(offset, input.len()) {
            let (page, within) = locate(at);
            let Some(index) = self.position(source, page) else { continue };
            let end = within + range.len();
            if end <= self.frames[index].length {
                let frame = &mut self.frames[index];
                frame.bytes[within..end].copy_from_slice(&input[range]);
                if let Some(checked) = &mut frame.checked {
                    checked[within / INDEX_BYTES..end.div_ceil(INDEX_BYTES)].fill(0);
                }
            } else {
                self.remove(source, page);
            }
        }
    }

    /// Forget the source's pages that hold any byte at or after `offset`.
    fn drop_from(&mut self, source: Source, offset: u64) {
        let first = offset / PAGE_BYTES as u64;
        self.frames.retain(|frame| frame.source != source || frame.page < first);
    }
}

fn locate(offset: u64) -> (u64, usize) {
    (offset / PAGE_BYTES as u64, (offset % PAGE_BYTES as u64) as usize)
}

/// Split `length` bytes at `offset` at page boundaries: each piece's position
/// and its range within the request.
fn pieces(offset: u64, length: usize) -> impl Iterator<Item = (u64, core::ops::Range<usize>)> {
    let mut done = 0;
    core::iter::from_fn(move || {
        if done == length {
            return None;
        }
        let at = offset + done as u64;
        let start = done;
        done += (PAGE_BYTES - locate(at).1).min(length - start);
        Some((at, start..done))
    })
}

/// Read `target` at `offset` of `source`, `length` bytes long, from cached
/// pages, and from storage through `fill` where they are missing.
pub(crate) fn read(
    source: Source,
    length: u64,
    offset: u64,
    target: &mut [u8],
    fill: impl FnMut(u64, &mut [u8]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let admit = FILL_SUSPENDED.load(Ordering::Relaxed) == 0;
    read_in(&CACHE, if admit { buffer_limit() } else { 0 }, source, length, offset, target, fill)
}

/// [`read`] in a given cache of at most `limit` buffers. The cache is not
/// locked while `fill` runs.
fn read_in(
    cache: &Mutex<PageCache>,
    limit: usize,
    source: Source,
    length: u64,
    offset: u64,
    target: &mut [u8],
    mut fill: impl FnMut(u64, &mut [u8]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    offset.checked_add(target.len() as u64).ok_or(Errno::EIO)?;
    for (at, range) in pieces(offset, target.len()) {
        let target = &mut target[range];
        let (page, within) = locate(at);
        if cache.lock().copy(source, page, within, target) {
            continue;
        }
        let start = at - within as u64;
        let valid = length.saturating_sub(start).min(PAGE_BYTES as u64) as usize;
        // Past the end, storage gives the error. A cache of one buffer could
        // hold only the spare.
        let buffer = if limit < 2 || within + target.len() > valid {
            None
        } else {
            cache.lock().take_spare()
        };
        let Some(mut bytes) = buffer else {
            fill(at, target)?;
            continue;
        };
        match fill(start, &mut bytes[..valid]) {
            Ok(()) => {
                target.copy_from_slice(&bytes[within..within + target.len()]);
                cache.lock().install(source, page, valid, bytes, limit);
            }
            Err(_) => {
                cache.lock().spare = Some(bytes);
                // The rest of the page may be what storage could not read.
                fill(at, target)?;
            }
        }
    }
    Ok(())
}

/// Positioned storage read through the cache. Its owner is the only writer.
pub(crate) struct CachedStorage<S> {
    storage: S,
    source: Source,
    /// The storage's length once asked. Asking is a host call.
    length: Option<u64>,
}

impl<S: PositionedStorage> CachedStorage<S> {
    pub(crate) fn new(storage: S) -> Self {
        Self { storage, source: Source::new(), length: None }
    }
}

impl<S> Drop for CachedStorage<S> {
    fn drop(&mut self) {
        CACHE.lock().drop_from(self.source, 0);
    }
}

impl<S: PositionedStorage> PositionedStorage for CachedStorage<S> {
    fn len(&mut self) -> Result<u64, Errno> {
        if let Some(length) = self.length {
            return Ok(length);
        }
        let length = self.storage.len()?;
        self.length = Some(length);
        Ok(length)
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        let length = self.len()?;
        let storage = &mut self.storage;
        read(self.source, length, offset, dst, |at, bytes| storage.read_exact_at(at, bytes))
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        // A failed write may have stored part of its bytes.
        let known = self.length.take();
        if let Err(error) = self.storage.write_all_at(offset, src) {
            CACHE.lock().drop_from(self.source, offset);
            return Err(error);
        }
        CACHE.lock().update(self.source, offset, src);
        self.length = known.map(|length| length.max(offset + src.len() as u64));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.storage.flush()
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        self.length = None;
        CACHE.lock().drop_from(self.source, len);
        self.storage.truncate(len)
    }

    fn look_at_page(&mut self, offset: u64, check: u32, look: &mut LookAtPage<'_>) -> bool {
        CACHE.lock().look_at_page(self.source, offset, check, look)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use alloc::vec;

    const PAGE: u64 = PAGE_BYTES as u64;

    fn data(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index / 251 + index) as u8).collect()
    }

    /// Reads of `bytes` through a private cache, counting storage reads.
    struct Reader {
        cache: Mutex<PageCache>,
        limit: usize,
        source: Source,
        bytes: Vec<u8>,
        fills: Vec<(u64, usize)>,
    }

    impl Reader {
        fn new(length: usize, limit: usize) -> Self {
            Self {
                cache: Mutex::new(PageCache::new()),
                limit,
                source: Source::new(),
                bytes: data(length),
                fills: Vec::new(),
            }
        }

        fn read(&mut self, offset: u64, length: usize) -> Result<Vec<u8>, Errno> {
            let mut out = vec![0xee; length];
            let (bytes, fills) = (&self.bytes, &mut self.fills);
            read_in(&self.cache, self.limit, self.source, bytes.len() as u64, offset, &mut out, |at, dst| {
                fills.push((at, dst.len()));
                let at = at as usize;
                dst.copy_from_slice(bytes.get(at..at + dst.len()).ok_or(Errno::EIO)?);
                Ok(())
            })?;
            Ok(out)
        }

        fn check(&mut self, offset: u64, length: usize) {
            let expected = self.bytes[offset as usize..offset as usize + length].to_vec();
            assert_eq!(self.read(offset, length).unwrap(), expected, "{length} bytes at {offset}");
        }

        fn cached(&self, page: u64) -> bool {
            self.cache.lock().position(self.source, page).is_some()
        }
    }

    #[test]
    fn read_ahead_asks_once_per_page_and_never_hides_an_error() {
        let bytes: Vec<u8> = (0..PAGE_BYTES * 2 + 100).map(|index| (index % 251) as u8).collect();
        let bad = PAGE_BYTES + 5000;
        let mut calls = 0;
        let mut ahead = ReadAhead::new(bytes.len() as u64);
        let mut read = |offset: usize, length: usize| {
            let mut target = alloc::vec![0; length];
            let result = ahead.read(offset as u64, &mut target, |at, output| {
                calls += 1;
                let at = at as usize;
                let end = (at + output.len().min(40_000)).min(bytes.len());
                if at == bad { return Err(Errno::EIO); }
                let end = if at < bad { end.min(bad) } else { end };
                output[..end - at].copy_from_slice(&bytes[at..end]);
                Ok(end - at)
            });
            if let Ok(count) = result { assert_eq!(target[..count], bytes[offset..offset + count]); }
            (result, core::mem::take(&mut calls))
        };
        assert_eq!(read(0, 100), (Ok(100), 2));
        assert_eq!(read(4096, 4096), (Ok(4096), 0));
        assert_eq!(read(PAGE_BYTES - 10, 20), (Ok(10), 0));
        // The page is good up to the bad place.
        assert_eq!(read(PAGE_BYTES, 4096), (Ok(4096), 2));
        assert_eq!(read(PAGE_BYTES + 4096, 4096), (Ok(904), 0));
        assert_eq!(read(bad, 10).0, Err(Errno::EIO));
        assert_eq!(read(PAGE_BYTES * 2 + 90, 100).0, Ok(10));
        assert_eq!(read(bytes.len(), 10).0, Ok(0));
        // Earlier pages are still there.
        assert_eq!(read(200, 100), (Ok(100), 0));
        assert_eq!(read(PAGE_BYTES + 100, 100), (Ok(100), 0));
    }

    #[test]
    fn read_ahead_takes_little_around_a_read_that_follows_no_other() {
        let mut ahead = ReadAhead::new((4 * PAGE_BYTES) as u64);
        let mut read = |offset: usize| {
            let mut asked = Vec::new();
            ahead.read(offset as u64, &mut [0; 1024], |at, output| {
                asked.push((at as usize, output.len()));
                Ok(output.len())
            }).unwrap();
            asked
        };
        let place = 2 * PAGE_BYTES + 3 * PIECE_BYTES;
        assert_eq!(read(place + 2048), [(place, PIECE_BYTES)]);
        assert_eq!(read(place + 3072), []);
        assert_eq!(read(place + PIECE_BYTES), [(place + PIECE_BYTES, PAGE_BYTES)]);
        assert_eq!(read(place - 1024), [(place - PIECE_BYTES, PIECE_BYTES)]);
    }

    #[test]
    fn read_ahead_forgets_the_page_used_longest_ago() {
        let mut ahead = ReadAhead::new((AHEAD_PAGES * 2 * PAGE_BYTES) as u64);
        let mut read = |page: usize| {
            let mut calls = 0;
            ahead.read((page * PAGE_BYTES) as u64, &mut [0; 10], |_, output| {
                calls += 1;
                Ok(output.len())
            }).unwrap();
            calls
        };
        for page in 0..AHEAD_PAGES { assert_eq!(read(page), 1); }
        assert_eq!(read(0), 0);
        assert_eq!(read(AHEAD_PAGES), 1);
        assert_eq!(read(0), 0);
        assert_eq!(read(1), 1);
    }

    #[test]
    fn a_page_is_read_from_storage_once_and_serves_every_offset_in_it() {
        let mut reader = Reader::new(3 * PAGE_BYTES + 100, 8);
        reader.check(10, 20);
        reader.check(0, PAGE_BYTES);
        reader.check(PAGE - 1, 1);
        assert_eq!(reader.fills, [(0, PAGE_BYTES)]);
        // Across a boundary, only the missing page is read.
        reader.check(PAGE - 5, 10);
        assert_eq!(reader.fills[1..], [(PAGE, PAGE_BYTES)]);
        // The last page is short, and its final byte is readable.
        reader.check(3 * PAGE + 99, 1);
        assert_eq!(reader.fills[2..], [(3 * PAGE, 100)]);
        reader.check(0, 3 * PAGE_BYTES + 100);
        assert_eq!(reader.fills.len(), 4);
        assert!(reader.read(0, 0).unwrap().is_empty());
    }

    #[test]
    fn a_read_past_the_end_gets_the_storage_error_and_caches_nothing() {
        let mut reader = Reader::new(100, 8);
        assert_eq!(reader.read(90, 11), Err(Errno::EIO));
        assert_eq!(reader.read(100, 1), Err(Errno::EIO));
        assert_eq!(reader.read(u64::MAX, 2), Err(Errno::EIO));
        assert!(!reader.cached(0));
        reader.check(90, 10);
    }

    #[test]
    fn the_limit_bounds_memory_and_recently_read_pages_stay() {
        let mut reader = Reader::new(8 * PAGE_BYTES, 4);
        for page in 0..3 {
            reader.check(page * PAGE, 1);
        }
        assert_eq!(reader.cache.lock().buffers(), 3);
        // Page 0 was read again, so the clock passes it.
        reader.check(5, 1);
        reader.check(3 * PAGE, 1);
        assert_eq!([0, 1, 2, 3].map(|page| reader.cached(page)), [true, false, true, true]);
        for page in 0..8 {
            reader.check(page * PAGE + 7, 100);
            assert!(reader.cache.lock().buffers() <= 4);
        }
        // A lower limit takes effect as pages are replaced.
        reader.limit = 2;
        for page in 0..8 {
            reader.check(page * PAGE, 9);
        }
        assert_eq!(reader.cache.lock().buffers(), 2);
    }

    #[test]
    fn the_limit_follows_the_kernels_memory() {
        const MIB: usize = 1024 * 1024;
        let bytes = |io_limit| buffers_for(io_limit) * PAGE_BYTES;
        // The desktop and constrained profiles, and a 64 MiB kernel.
        assert_eq!(bytes(126 * MIB), 63 * MIB / 2);
        assert_eq!(bytes(94 * MIB), 94 * MIB / 16);
        assert_eq!(bytes(6 * MIB), 6 * MIB / 16);
        assert!(bytes(usize::MAX) <= MAX_BYTES);
    }

    #[test]
    fn a_reader_that_may_not_fill_uses_pages_but_adds_none() {
        let mut reader = Reader::new(2 * PAGE_BYTES, 8);
        reader.check(0, 1);
        reader.limit = 0;
        reader.check(4, 4);
        reader.check(PAGE + 3, 4);
        assert_eq!(reader.fills, [(0, PAGE_BYTES), (PAGE + 3, 4)]);
        assert!(!reader.cached(1));
    }

    #[test]
    fn a_refused_read_costs_no_cached_page() {
        let mut reader = Reader::new(4 * PAGE_BYTES, 3);
        reader.check(0, 1);
        reader.check(PAGE, 1);
        let mut out = [0; 4];
        let length = reader.bytes.len() as u64;
        for _ in 0..4 {
            let refused = read_in(&reader.cache, 3, reader.source, length, 2 * PAGE, &mut out, |_, _| Err(Errno::ENOSYS));
            assert_eq!(refused, Err(Errno::ENOSYS));
        }
        assert!(reader.cached(0) && reader.cached(1) && !reader.cached(2));
        assert!(reader.cache.lock().buffers() <= 3);
    }

    #[test]
    fn bytes_beside_an_unreadable_range_stay_readable() {
        let cache = Mutex::new(PageCache::new());
        let bytes = data(PAGE_BYTES);
        let mut out = [0; 8];
        read_in(&cache, 4, Source::new(), PAGE, 16, &mut out, |at, dst| {
            let at = at as usize;
            // The second half of the page is damaged.
            if at + dst.len() > PAGE_BYTES / 2 {
                return Err(Errno::EIO);
            }
            dst.copy_from_slice(&bytes[at..at + dst.len()]);
            Ok(())
        })
        .unwrap();
        assert_eq!(out, bytes[16..24]);
    }

    #[test]
    fn sources_do_not_share_pages() {
        let mut reader = Reader::new(PAGE_BYTES, 8);
        reader.check(0, 8);
        reader.bytes.fill(9);
        reader.source = Source::new();
        reader.check(0, 8);
    }

    /// Storage a test can also inspect directly.
    #[derive(Clone)]
    struct Shared(Arc<Mutex<(Vec<u8>, bool)>>);

    impl Shared {
        fn new(bytes: Vec<u8>) -> Self {
            Self(Arc::new(Mutex::new((bytes, false))))
        }
    }

    impl PositionedStorage for Shared {
        fn len(&mut self) -> Result<u64, Errno> {
            Ok(self.0.lock().0.len() as u64)
        }
        fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
            let offset = offset as usize;
            dst.copy_from_slice(self.0.lock().0.get(offset..offset + dst.len()).ok_or(Errno::EIO)?);
            Ok(())
        }
        fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
            let mut state = self.0.lock();
            let offset = offset as usize;
            let stored = if state.1 { src.len() / 2 } else { src.len() };
            if state.0.len() < offset + stored {
                state.0.resize(offset + stored, 0);
            }
            state.0[offset..offset + stored].copy_from_slice(&src[..stored]);
            if state.1 { Err(Errno::ENOSPC) } else { Ok(()) }
        }
        fn flush(&mut self) -> Result<(), Errno> {
            Ok(())
        }
        fn truncate(&mut self, len: u64) -> Result<(), Errno> {
            self.0.lock().0.resize(len as usize, 0);
            Ok(())
        }
    }

    /// Every byte reads the same through the cache as from storage.
    fn assert_matches(cached: &mut CachedStorage<Shared>, storage: &Shared) {
        let expected = storage.0.lock().0.clone();
        assert_eq!(cached.len().unwrap(), expected.len() as u64);
        for step in [1000, PAGE_BYTES + 13] {
            let mut actual = vec![0; expected.len()];
            for (index, chunk) in actual.chunks_mut(step).enumerate() {
                cached.read_exact_at((index * step) as u64, chunk).unwrap();
            }
            assert!(actual == expected);
        }
        let end = expected.len() as u64;
        assert_eq!(cached.read_exact_at(end, &mut [0]), Err(Errno::EIO));
    }

    #[test]
    fn cached_storage_follows_its_own_writes_truncates_and_failures() {
        let storage = Shared::new(data(2 * PAGE_BYTES + 500));
        let mut cached = CachedStorage::new(storage.clone());
        assert_matches(&mut cached, &storage);
        // Inside a page, across a boundary, over the short tail, and beyond it.
        for (offset, length) in [(100, 50), (PAGE - 10, 20), (2 * PAGE + 490, 30), (2 * PAGE + 9000, 3 * PAGE_BYTES)] {
            cached.write_all_at(offset, &vec![offset as u8 | 1; length]).unwrap();
            assert_matches(&mut cached, &storage);
        }
        cached.truncate(PAGE + 77).unwrap();
        assert_matches(&mut cached, &storage);
        cached.truncate(3 * PAGE).unwrap();
        assert_matches(&mut cached, &storage);
        storage.0.lock().1 = true;
        assert_eq!(cached.write_all_at(PAGE - 100, &[5; 1000]), Err(Errno::ENOSPC));
        storage.0.lock().1 = false;
        assert_matches(&mut cached, &storage);
    }

    #[test]
    fn dropping_cached_storage_releases_its_pages() {
        let storage = Shared::new(data(PAGE_BYTES));
        let mut cached = CachedStorage::new(storage);
        cached.read_exact_at(0, &mut [0; 4]).unwrap();
        let source = cached.source;
        drop(cached);
        assert!(CACHE.lock().position(source, 0).is_none());
    }
}
