//! How the kernel's memory grows for one large allocation.
//!
//! dlmalloc asks for the whole size when no free part of the memory is large
//! enough, also when the memory ends with a free part that is nearly that
//! large. The memory never shrinks. So it grows by a piece at a time, until
//! that part is large enough.

/// Programs, for example, which exec reads as a whole.
const LARGE_BYTES: usize = 512 * 1024;
const PIECES: usize = 16;
const PAGE_BYTES: usize = 64 * 1024;

/// How many times to grow, and by how many pages, for `bytes` in a memory that
/// has `now` pages and can have `most`. `None` to grow at once.
///
/// WHY `now` is asked for: the answer comes from the engine, which can stop the
/// other Workers for it. That takes longer than a small allocation.
///
/// WHY not when the whole size would not fit: each piece stays, so an
/// allocation that fails in the end would have taken all that was left.
pub fn pieces(bytes: usize, now: impl FnOnce() -> usize, most: usize) -> Option<(usize, usize)> {
    let fits = bytes >= LARGE_BYTES && bytes.div_ceil(PAGE_BYTES) < most.saturating_sub(now());
    // One more: dlmalloc needs a few bytes of its own.
    fits.then(|| (PIECES + 1, (bytes / PIECES).div_ceil(PAGE_BYTES)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_allocation_grows_the_memory_by_pieces_if_it_can_succeed() {
        const MIB: usize = 1 << 20;
        // 100 MiB in a memory of 200 MiB that can have 1 GiB.
        assert_eq!(pieces(100 * MIB, || 3200, 16384), Some((17, 100)));
        assert_eq!(pieces(LARGE_BYTES - 1, || unreachable!("a small one does not ask"), 16384), None);
        // 512 MiB with 300 MiB left takes nothing, and neither does an exact fit,
        // which leaves no room for dlmalloc's own bytes.
        assert_eq!(pieces(512 * MIB, || 16384 - 4800, 16384), None);
        assert_eq!(pieces(300 * MIB, || 16384 - 4800, 16384), None);
        assert_eq!(pieces(299 * MIB, || 16384 - 4800, 16384), Some((17, 299)));
        // Before the host has said how large the memory can get.
        assert_eq!(pieces(100 * MIB, || 3200, 0), None);
        for (bytes, now, most) in [(MIB, 100, 200), (77 * MIB + 5, 100, 16384)] {
            let (times, pages) = pieces(bytes, || now, most).unwrap();
            assert!(times * pages * PAGE_BYTES > bytes);
        }
    }
}
