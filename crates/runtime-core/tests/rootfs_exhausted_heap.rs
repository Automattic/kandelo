//! A write to a lazy file must keep its bytes. It answers `ENOSPC` when the
//! kernel heap cannot hold them, and leaves the file as it was. A read only
//! caches them, and succeeds either way.
//!
//! WHY a capped allocator: the kernel's heap is its fixed-size Wasm linear
//! memory, and every infallible allocation that cannot be served there
//! panics, which the kernel build turns into a Wasm `unreachable` that kills
//! the whole kernel instance. Natively the system allocator would just
//! succeed, so this binary installs an allocator with a movable ceiling. An
//! infallible allocation that hits the ceiling aborts this test binary, the
//! native image of the kernel trap.
//!
//! The defect this pins (D6-1): exec of the grouped static ScummVM (since retired) read
//! its SDK group image, a 34.6 MB DEFLATE member of a lazy archive, through
//! `kernel_exec_target_read`. Under a small kernel cap the member's
//! inflation (`zip::extract`) and then its copy into the inode both
//! allocated infallibly, and the kernel trapped instead of failing the exec
//! with `ENOMEM`.

use runtime_core::resolved::{self, ResolutionPorts, STEP_MORE};
use runtime_core::rootfs::{self, ByteReq};
use sha2::{Digest, Sha256};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use wasm_posix_shared::{Errno, flags::O_RDWR};

#[path = "support/built_image.rs"]
mod built_image;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

struct CappedHeap;
#[global_allocator]
static ALLOCATOR: CappedHeap = CappedHeap;

impl CappedHeap {
    fn admit(size: usize) -> bool {
        let before = LIVE.fetch_add(size, Ordering::SeqCst);
        if before.saturating_add(size) > LIMIT.load(Ordering::SeqCst) {
            LIVE.fetch_sub(size, Ordering::SeqCst);
            return false;
        }
        true
    }
}

unsafe impl GlobalAlloc for CappedHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !Self::admit(layout.size()) {
            return core::ptr::null_mut();
        }
        let pointer = unsafe { System.alloc(layout) };
        if pointer.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() && !Self::admit(new_size - layout.size()) {
            return core::ptr::null_mut();
        }
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if moved.is_null() {
            if new_size > layout.size() {
                LIVE.fetch_sub(new_size - layout.size(), Ordering::SeqCst);
            }
        } else if new_size < layout.size() {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
        }
        moved
    }
}

/// Let the heap grow by at most `bytes` from what is live now.
fn cap_headroom(bytes: usize) {
    LIMIT.store(LIVE.load(Ordering::SeqCst) + bytes, Ordering::SeqCst);
}

fn uncap() {
    LIMIT.store(usize::MAX, Ordering::SeqCst);
}

const MEMBER: &[u8] = b"program.wasm";
const MEMBER_BYTES: usize = 8 * 1024 * 1024;
/// The small allocations a read makes besides the file's bytes (addresses,
/// map nodes, the parsed central directory).
const SLACK: usize = 256 * 1024;
/// The buffers of a decoder that streams a member: input, output and as much
/// earlier output, 64 KiB each.
const IO_BUFFERS: usize = 192 * 1024;
/// The most of a packed archive the kernel keeps: four cached 1 MiB chunks.
const CHUNKS: usize = 4 * 1024 * 1024;

/// Deterministic bytes that DEFLATE shrinks, like a Wasm program does.
fn member_bytes() -> Vec<u8> {
    (0..MEMBER_BYTES)
        .map(|i| ((i as u32).wrapping_mul(2_654_435_761) >> 27) as u8)
        .collect()
}

fn le16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn le32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// A one-member ZIP. The reader checks no CRC, so the field stays zero.
fn zip(method: u16, member: &[u8]) -> Vec<u8> {
    let packed = match method {
        0 => member.to_vec(),
        8 => miniz_oxide::deflate::compress_to_vec(member, 6),
        _ => unreachable!(),
    };
    let mut out = Vec::new();
    le32(&mut out, 0x0403_4b50);
    for value in [20, 0, method, 0, 0] {
        le16(&mut out, value);
    }
    for value in [0, packed.len() as u32, member.len() as u32] {
        le32(&mut out, value);
    }
    le16(&mut out, MEMBER.len() as u16);
    le16(&mut out, 0);
    out.extend_from_slice(MEMBER);
    out.extend_from_slice(&packed);
    let directory = out.len() as u32;
    le32(&mut out, 0x0201_4b50);
    for value in [20, 20, 0, method, 0, 0] {
        le16(&mut out, value);
    }
    for value in [0, packed.len() as u32, member.len() as u32] {
        le32(&mut out, value);
    }
    for value in [MEMBER.len() as u16, 0, 0, 0, 0] {
        le16(&mut out, value);
    }
    le32(&mut out, 0o100755 << 16);
    le32(&mut out, 0);
    out.extend_from_slice(MEMBER);
    let directory_len = out.len() as u32 - directory;
    le32(&mut out, 0x0605_4b50);
    for value in [0, 0, 1, 1] {
        le16(&mut out, value);
    }
    le32(&mut out, directory_len);
    le32(&mut out, directory);
    le16(&mut out, 0);
    out
}

/// The host side of deferred resources: it resolves an address into the
/// bytes registered for it and keeps the kernel's scratch store.
///
/// WHY delivery happens between capped reads: the kernel stores and checks
/// a resource as it arrives, in its own resolution calls and background
/// steps, before any read may use it. Only the read itself is the operation
/// under test, so the cap covers reads and nothing else.
struct Host {
    resources: Vec<(&'static [u8], Vec<u8>)>,
    pending: Vec<(u32, Vec<u8>)>,
    /// Sized up front, so storing a resolution allocates nothing.
    store: Vec<u8>,
}

impl Host {
    fn new() -> Self {
        Host { resources: Vec::new(), pending: Vec::new(), store: vec![0; 64 * 1024 * 1024] }
    }

    fn serve(&mut self, uri: &'static [u8], bytes: &[u8]) {
        self.resources.push((uri, bytes.to_vec()));
    }

    /// Answer a read's byte request through the kernel's resolved store.
    fn read(&mut self, request: ByteReq, buffer: &mut [u8]) -> Result<usize, Errno> {
        match request {
            ByteReq::Deferred { uri, offset, size } => resolved::read(self, &uri, size, offset, buffer),
            ByteReq::DiscardDeferred { uri } => {
                resolved::discard(self, &uri);
                Ok(0)
            }
            _ => Err(Errno::EIO),
        }
    }

    /// Deliver every requested resolution, then run the kernel's checking
    /// steps until none is left. False when nothing was requested.
    fn deliver(&mut self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        for (request, uri) in core::mem::take(&mut self.pending) {
            let bytes = self.resources.iter().find(|(name, _)| *name == uri.as_slice())
                .map(|(_, bytes)| bytes.clone()).expect("a registered resource");
            for piece in bytes.chunks(64 * 1024) {
                resolved::data(self, request, piece).unwrap();
            }
            resolved::end(self, request, 0, None).unwrap();
        }
        while resolved::step(self) & STEP_MORE != 0 {}
        true
    }
}

impl ResolutionPorts for Host {
    fn resolve(&mut self, request: u32, uri: &[u8], _size: u64, _reload: bool) -> Result<u32, Errno> {
        self.pending.push((request, uri.to_vec()));
        Ok(0)
    }
    fn cancel(&mut self, request: u32) {
        self.pending.retain(|(pending, _)| *pending != request);
    }
    fn failed(&mut self, uri: &[u8], _error: Option<Errno>) {
        panic!("the kernel refused {}", String::from_utf8_lossy(uri));
    }
    fn store_read(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        let bytes = self.store.get(start..start + dst.len()).ok_or(Errno::EIO)?;
        dst.copy_from_slice(bytes);
        Ok(dst.len())
    }
    fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        self.store.get_mut(start..start + src.len()).ok_or(Errno::ENOSPC)?.copy_from_slice(src);
        Ok(src.len())
    }
    fn wake(&mut self, _events: i32) {}
    // Every resolution ends before the next step: no time passes.
    fn now_ms(&mut self) -> u64 {
        0
    }
    fn alarm(&mut self, _ms: u64) {}
}

/// A fresh `/` holding `/big`: a member of the archive at `uri`, or (with no
/// archive) a standalone deferred file at `uri`. `/second` is a member of
/// another archive with the same bytes.
fn image(uri: &[u8], archive: Option<&[u8]>, member: &[u8]) {
    let size = member.len() as u64;
    built_image::start(|| match archive {
        Some(archive) => {
            for (id, name) in [(1, b"/big".as_slice()), (2, b"/second")] {
                rootfs::declare_archive(id, archive.len() as u64).unwrap();
                rootfs::set_archive_source(id, uri, &Sha256::digest(archive)).unwrap();
                rootfs::insert_lazy_file(name, id, MEMBER, size, 0o755, 0, 0, b"", b"", b"").unwrap();
            }
        }
        None => {
            rootfs::insert_lazy_file(b"/big", 0, b"", size, 0o755, 0, 0, uri, &Sha256::digest(member), b"").unwrap();
        }
    });
}

/// Read the first window of `/big` with `headroom` bytes of heap to spare.
/// A read that asks for bytes the kernel does not hold yet answers `EAGAIN`;
/// the host then delivers them, uncapped, and the read is retried.
fn read_with_headroom(headroom: usize, host: &mut Host) -> Result<Vec<u8>, Errno> {
    read_path_with_headroom(b"/big", headroom, host)
}

fn read_path_with_headroom(path: &[u8], headroom: usize, host: &mut Host) -> Result<Vec<u8>, Errno> {
    let mut window = vec![0u8; 64 * 1024];
    let handle = rootfs::open(path, 0, 0, 0, 0).unwrap();
    let result = loop {
        cap_headroom(headroom);
        let mut source = |request: ByteReq, buffer: &mut [u8]| host.read(request, buffer);
        let result = rootfs::read(handle, 0, &mut window, &mut source);
        uncap();
        if result != Err(Errno::EAGAIN) {
            break result;
        }
        assert!(host.deliver(), "EAGAIN with no resolution requested");
    };
    rootfs::release_handle(handle);
    result.map(|count| window[..count].to_vec())
}

/// Change one byte of `/big`, for which the kernel keeps all of it.
fn write_with_headroom(headroom: usize, host: &mut Host) -> Result<usize, Errno> {
    let handle = rootfs::open(b"/big", O_RDWR, 0, 0, 0).unwrap();
    let result = loop {
        cap_headroom(headroom);
        let result = rootfs::write(handle, 1, b"!", |request: ByteReq, buffer: &mut [u8]| host.read(request, buffer));
        uncap();
        if result != Err(Errno::EAGAIN) {
            break result;
        }
        assert!(host.deliver(), "EAGAIN with no resolution requested");
    };
    rootfs::release_handle(handle);
    result
}

#[test]
fn a_full_heap_never_traps_and_lazy_files_stay_usable() {
    let member = member_bytes();
    let expected = &member[..64 * 1024];
    let archive = zip(8, &member);
    assert!(archive.len() < MEMBER_BYTES / 4, "the fixture must compress");
    let mut host = Host::new();
    host.serve(b"test:deflate", &archive);
    host.serve(b"test:store", &zip(0, &member));
    host.serve(b"test:big", &member);

    // A member that fits is kept without its packed archive, which stays in
    // the host's store.
    for (uri, packed) in [(b"test:deflate".as_slice(), &archive), (b"test:store", &zip(0, &member))] {
        image(uri, Some(packed), &member);
        let before = LIVE.load(Ordering::SeqCst);
        assert_eq!(read_with_headroom(MEMBER_BYTES + SLACK + CHUNKS, &mut host).as_deref(), Ok(expected));
        let kept = LIVE.load(Ordering::SeqCst) - before;
        assert!((MEMBER_BYTES..MEMBER_BYTES + SLACK + CHUNKS).contains(&kept), "kept {kept} bytes");

        // A second member takes the memory of the first when there is no
        // more to be had.
        let second = read_path_with_headroom(b"/second", MEMBER_BYTES / 2, &mut host);
        assert_eq!(second.as_deref(), Ok(expected));
        assert!(LIVE.load(Ordering::SeqCst) - before < MEMBER_BYTES + SLACK + CHUNKS);

        // With no room to decode the member at all, the read streams it.
        image(uri, Some(packed), &member);
        assert_eq!(read_with_headroom(MEMBER_BYTES / 2, &mut host).as_deref(), Ok(expected));

        // Without room for a second decoder, the read takes that of the first.
        let second = read_path_with_headroom(b"/second", IO_BUFFERS / 2, &mut host);
        assert_eq!(second.as_deref(), Ok(expected));
    }

    // A write has to keep the whole file. Files leave memory to the kernel, so without room for it the disk is full,
    // and nothing changes.
    for (uri, archive) in [(b"test:big".as_slice(), None), (b"test:deflate", Some(&archive[..]))] {
        image(uri, archive, &member);
        assert_eq!(write_with_headroom(MEMBER_BYTES / 2, &mut host), Err(Errno::ENOSPC));
        assert_eq!(read_with_headroom(MEMBER_BYTES / 2, &mut host).as_deref(), Ok(expected));
        assert_eq!(write_with_headroom(usize::MAX / 2, &mut host), Ok(1));
        let mut changed = expected.to_vec();
        changed[1] = b'!';
        assert_eq!(read_with_headroom(SLACK, &mut host), Ok(changed));
    }

    rootfs::reset();
}
