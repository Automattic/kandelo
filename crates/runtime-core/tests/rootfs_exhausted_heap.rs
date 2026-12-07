//! A lazy file read must answer `ENOMEM` when the kernel heap cannot hold
//! the bytes, and leave the kernel able to serve the file once memory is
//! available.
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

use runtime_core::rootfs::{self, ByteReq};
use sha2::{Digest, Sha256};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use wasm_posix_shared::Errno;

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

/// What a host serves: the bytes behind one address.
fn source<'a>(uri: &'static [u8], bytes: &'a [u8]) -> impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno> + 'a {
    move |request, buffer| match request {
        ByteReq::Deferred { uri: asked, offset, .. } if asked == uri => {
            let start = (offset as usize).min(bytes.len());
            let count = buffer.len().min(bytes.len() - start);
            buffer[..count].copy_from_slice(&bytes[start..start + count]);
            Ok(count)
        }
        ByteReq::DiscardDeferred { .. } => Ok(0),
        _ => Err(Errno::EIO),
    }
}

/// A fresh `/` holding `/big`: a member of archive 1, or (with no archive)
/// a standalone deferred file at `test:big`.
fn image(archive: Option<&[u8]>, member: &[u8], member_digest: bool) {
    rootfs::reset();
    rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
    let digest: Vec<u8> = if member_digest { Sha256::digest(member).to_vec() } else { Vec::new() };
    match archive {
        Some(archive) => {
            rootfs::declare_archive(1, archive.len() as u64).unwrap();
            rootfs::set_archive_source(1, b"test:archive", &Sha256::digest(archive)).unwrap();
            rootfs::insert_lazy_file(
                b"/big", 1, MEMBER, member.len() as u64, 0o755, 0, 0, 2, b"", &digest, b"",
            )
            .unwrap();
        }
        None => {
            rootfs::insert_base_file(b"/big", 7, member.len() as u64, 0o755, 0, 0, 2).unwrap();
            rootfs::set_deferred_source(b"/big", b"test:big", &digest).unwrap();
        }
    }
}

/// Read the first window of `/big` with `headroom` bytes of heap to spare.
fn read_with_headroom(
    headroom: usize,
    byte_source: &mut dyn FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<Vec<u8>, Errno> {
    let mut window = vec![0u8; 64 * 1024];
    let handle = rootfs::open(b"/big", 0, 0, 0, 0).unwrap();
    cap_headroom(headroom);
    let result = rootfs::read(handle, 0, &mut window, &mut *byte_source);
    uncap();
    rootfs::release_handle(handle);
    result.map(|count| window[..count].to_vec())
}

#[test]
fn lazy_reads_fail_with_enomem_and_recover_when_the_heap_is_full() {
    let member = member_bytes();
    let expected = &member[..64 * 1024];

    // The grouped-exec shape: a DEFLATE member whose digest the image
    // declares, so the first read materializes it into the inode.
    let archive = zip(8, &member);
    assert!(archive.len() < MEMBER_BYTES / 4, "the fixture must compress");
    image(Some(&archive), &member, true);
    let mut bytes = source(b"test:archive", &archive);
    // Room for the fetched archive but not the inflated member.
    assert_eq!(read_with_headroom(archive.len() + MEMBER_BYTES / 2, &mut bytes), Err(Errno::ENOMEM));
    // Room for one inflated copy: the inode takes the member over instead
    // of keeping a second copy, so this fits.
    assert_eq!(
        read_with_headroom(MEMBER_BYTES + SLACK, &mut bytes).as_deref(),
        Ok(expected),
    );

    // The same member with room for its inflation but not a second copy.
    image(Some(&archive), &member, true);
    assert_eq!(
        read_with_headroom(archive.len() + MEMBER_BYTES + SLACK, &mut bytes).as_deref(),
        Ok(expected),
    );

    // A STORE member with no digest: read through the archive's member
    // cache without materializing the inode.
    let stored = zip(0, &member);
    image(Some(&stored), &member, false);
    let mut bytes = source(b"test:archive", &stored);
    assert_eq!(read_with_headroom(stored.len() + MEMBER_BYTES / 2, &mut bytes), Err(Errno::ENOMEM));
    assert_eq!(read_with_headroom(usize::MAX / 2, &mut bytes).as_deref(), Ok(expected));

    // A standalone deferred file with a digest: materialized from its own
    // address.
    image(None, &member, true);
    let mut bytes = source(b"test:big", &member);
    assert_eq!(read_with_headroom(MEMBER_BYTES / 2, &mut bytes), Err(Errno::ENOMEM));
    assert_eq!(read_with_headroom(usize::MAX / 2, &mut bytes).as_deref(), Ok(expected));

    rootfs::reset();
}
