//! How many system calls ran in the thread that made them, for diagnosis.
//!
//! Every program's Worker has the kernel in it (feature `direct-entry`), and
//! counts here without the kernel lock.

use core::sync::atomic::{AtomicU32, Ordering};

pub const COUNTED_SYSCALLS: usize = 512;

/// Calls by their number.
type Counts = [AtomicU32; COUNTED_SYSCALLS];

static SERVED: Counts = [const { AtomicU32::new(0) }; COUNTED_SYSCALLS];
static HANDED_OVER: Counts = [const { AtomicU32::new(0) }; COUNTED_SYSCALLS];

#[inline]
fn count(counts: &Counts, nr: u32) {
    if let Some(slot) = counts.get(nr as usize) {
        slot.fetch_add(1, Ordering::Relaxed);
    }
}

/// The calling thread had call `nr` served.
#[inline]
pub fn served(nr: u32) {
    count(&SERVED, nr);
}

/// The kernel Worker has to serve call `nr` of the calling thread.
#[inline]
pub fn handed_over(nr: u32) {
    count(&HANDED_OVER, nr);
}

/// The number of each call that was made, how many of them were served, and how
/// many were handed over.
pub fn all() -> impl Iterator<Item = [u32; 3]> {
    (0..).zip(SERVED.iter().zip(&HANDED_OVER))
        .map(|(nr, (served, handed_over))| [nr, served.load(Ordering::Relaxed), handed_over.load(Ordering::Relaxed)])
        .filter(|[_, served, handed_over]| served | handed_over != 0)
}
