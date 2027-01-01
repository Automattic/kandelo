//! Unpacking zstd data with little memory gives `ENOMEM` or the right answer.
//!
//! `ruzstd` cannot report a failed allocation, so the kernel asks for room
//! before it runs (`src/zstd.rs`). Here, an allocation that gets no memory
//! although it cannot fail aborts this test program, as it traps the kernel.
//!
//! The damaged frames make `ruzstd` allocate the most that the kernel expects.
//! If a new version of it refuses them earlier, the limits can be lowered.

use runtime_core::zip::{self, ZipEntry};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use wasm_posix_shared::Errno;

thread_local! {
    /// How many more bytes this thread gets.
    static LEFT: Cell<usize> = const { Cell::new(usize::MAX / 2) };
}

struct Heap;
#[global_allocator]
static ALLOCATOR: Heap = Heap;

// SAFETY: every request goes to the system's allocator or fails. `realloc` is
// the default one: it allocates, copies and frees, which is the worst case.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(left) = LEFT.get().checked_sub(layout.size()) else {
            return core::ptr::null_mut();
        };
        LEFT.set(left);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LEFT.set(LEFT.get() + layout.size());
        unsafe { System.dealloc(pointer, layout) }
    }
}

const ZSTD: u16 = 93;
const MIB: usize = 1024 * 1024;
const BLOCK_BYTES: usize = 128 * 1024;
const REPEATED: usize = 1;
const COMPRESSED: usize = 2;

/// An archive with one member, whose packed bytes are `frame`.
fn archive(frame: &[u8], size: usize) -> (Vec<u8>, ZipEntry) {
    let mut bytes = vec![0; 30];
    bytes[..4].copy_from_slice(b"PK\x03\x04");
    bytes[8..10].copy_from_slice(&ZSTD.to_le_bytes());
    bytes.extend_from_slice(frame);
    let entry = ZipEntry {
        name: Vec::new(),
        creator_os: 3,
        method: ZSTD,
        compressed_size: frame.len() as u32,
        uncompressed_size: size as u32,
        external_attrs: 0,
        local_offset: 0,
    };
    (bytes, entry)
}

fn unpack((bytes, entry): &(Vec<u8>, ZipEntry), memory: usize) -> Result<Vec<u8>, Errno> {
    let before = LEFT.replace(memory);
    let result = zip::extract(bytes, entry);
    // What the result holds is given back after this.
    LEFT.set(before - result.as_ref().map_or(0, Vec::capacity));
    result
}

fn block(out: &mut Vec<u8>, kind: usize, size: usize, body: &[u8], last: bool) {
    let header = usize::from(last) | kind << 1 | size << 3;
    out.extend_from_slice(&header.to_le_bytes()[..3]);
    out.extend_from_slice(body);
}

/// A frame whose last block is `body`, after more output than its window.
fn ends_with(window_log: u8, body: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, (window_log - 10) << 3];
    for _ in 0..(1 << window_log) / BLOCK_BYTES + 4 {
        block(&mut frame, REPEATED, BLOCK_BYTES, b"x", false);
    }
    block(&mut frame, COMPRESSED, body.len(), body, true);
    frame
}

/// One byte, 2^20 - 1 times, as the literals of a block.
const MOST_LITERALS: [u8; 4] = [0xfd, 0xff, 0xff, b'A'];

#[test]
fn every_budget_gives_enomem_or_the_answer() {
    // The last of two sequences copies 128 KiB of literals and a match, when
    // the block has its full size already.
    let sequences = [
        0x02, 0x54, 0x23, 0x01, 0x33, 0xff, 0xff, 0xff, 0x7f, 0x00, 0x00, 0xfd, 0x7f, 0x01,
    ];
    let too_long = [&MOST_LITERALS[..], &sequences].concat();
    let too_many_literals = [&MOST_LITERALS[..], &[0]].concat();
    // No literals, and a table that lists a symbol for each two bits.
    let mut long_table = vec![0x0c, 0, 0, 1, 0x80, 0x10, 0xfe];
    long_table.resize(BLOCK_BYTES, 0xff);
    let size = 10 * MIB;
    let mut cases: Vec<_> = [17, 23]
        .iter()
        .flat_map(|&log| {
            [&too_long, &too_many_literals, &long_table].map(|body| ends_with(log, body))
        })
        .map(|frame| (archive(&frame, size), Err(Errno::EIO)))
        .collect();
    let text: Vec<u8> = (0..600_000_u32)
        .flat_map(|n| (n.wrapping_mul(n) % 9973).to_le_bytes())
        .collect();
    let frame = compress_to_vec(text.as_slice(), CompressionLevel::Fastest);
    cases.push((archive(&frame, text.len()), Ok(text)));
    for (case, (member, answer)) in cases.iter().enumerate() {
        let mut answered = false;
        for memory in (0..80)
            .map(|step| step * MIB / 4)
            .chain((10..=36).map(|step| step * 2 * MIB))
        {
            let result = unpack(member, memory);
            // More memory never takes the answer away.
            assert!(
                result == *answer || !answered && result == Err(Errno::ENOMEM),
                "case {case} with {memory} bytes"
            );
            answered = result == *answer;
        }
        assert!(answered, "case {case}");
    }
}

#[test]
fn damaged_frames_with_any_budget() {
    let text: Vec<u8> = (0..30_000_u32)
        .flat_map(|n| (n.wrapping_mul(n) % 9973).to_le_bytes())
        .collect();
    let frame = compress_to_vec(text.as_slice(), CompressionLevel::Fastest);
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 16) as usize % below
    };
    for _ in 0..400 {
        let mut frame = frame.clone();
        for _ in 0..1 + random(3) {
            let at = random(frame.len());
            let end = (at + random(300)).min(frame.len());
            frame[at..end].fill([0, 0xff, 0x10, 0x55][random(4)]);
            let bit = random(64 * 8);
            frame[bit / 8] ^= 1 << (bit % 8);
        }
        let result = unpack(&archive(&frame, text.len()), random(40 * MIB));
        assert!(
            matches!(result, Ok(_) | Err(Errno::ENOMEM | Errno::EIO)),
            "{:?}",
            result.err()
        );
    }
}
