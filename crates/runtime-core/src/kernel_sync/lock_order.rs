//! Lock-order checking for debug builds (feature `lock-order`).
//!
//! The same idea as Linux's `lockdep` and FreeBSD's `WITNESS`, reduced to
//! what the kernel needs while it has a handful of lock classes: every lock
//! belongs to a class (a small integer), each thread keeps the stack of
//! classes it holds, and acquiring class `B` while holding `A` records the
//! edge `A → B` in one global graph. Recording an edge that closes a cycle
//! (`B` already reaches `A`) is an ordering violation, reported on the first
//! occurrence rather than when two threads finally deadlock.
//!
//! The graph is a bitset adjacency matrix of up to [`MAX_CLASSES`] classes
//! in atomics, so threads in different kernel instances share it through
//! the kernel memory. Each thread's held stack is plain data the caller keeps
//! in TLS.

#[cfg(loom)]
use loom::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(loom))]
use core::sync::atomic::{AtomicU64, Ordering};

/// Number of lock classes the checker can track.
pub const MAX_CLASSES: usize = 64;
/// Deepest nesting of distinct locks one thread may hold.
pub const MAX_HELD: usize = 16;

/// A lock class. Locks protecting the same kind of data share a class.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LockClass(pub u8);

/// An ordering violation: acquiring `acquiring` while holding `held`
/// reverses an order already observed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Violation {
    pub held: LockClass,
    pub acquiring: LockClass,
}

/// The global order graph: `edges[a]` has bit `b` once `a → b` was seen.
pub struct LockOrderGraph {
    edges: [AtomicU64; MAX_CLASSES],
}

/// The classes one thread holds, innermost last. Recursive acquisitions of
/// a class it already holds are not pushed (the kernel lock is recursive).
#[derive(Default)]
pub struct HeldLocks {
    stack: [u8; MAX_HELD],
    len: usize,
}

impl HeldLocks {
    pub const fn new() -> Self {
        Self { stack: [0; MAX_HELD], len: 0 }
    }

    pub fn holds(&self, class: LockClass) -> bool {
        self.stack[..self.len].contains(&class.0)
    }

    pub fn depth(&self) -> usize {
        self.len
    }
}

impl LockOrderGraph {
    #[cfg(not(loom))]
    pub const fn new() -> Self {
        #[allow(clippy::declare_interior_mutable_const)]
        const ZERO: AtomicU64 = AtomicU64::new(0);
        Self { edges: [ZERO; MAX_CLASSES] }
    }

    fn reaches(&self, from: u8, to: u8) -> bool {
        // Depth-first search over the bitset rows.
        let mut seen: u64 = 0;
        let mut frontier: u64 = 1 << from;
        while frontier != 0 {
            let node = frontier.trailing_zeros() as u8;
            frontier &= frontier - 1;
            if node == to {
                return true;
            }
            if seen & (1 << node) != 0 {
                continue;
            }
            seen |= 1 << node;
            frontier |= self.edges[node as usize].load(Ordering::Relaxed) & !seen;
        }
        false
    }

    /// Record that the thread with `held` acquires `class`. Returns the first
    /// violation found; the caller decides whether to panic.
    pub fn acquire(&self, held: &mut HeldLocks, class: LockClass) -> Result<(), Violation> {
        assert!((class.0 as usize) < MAX_CLASSES, "lock class out of range");
        if held.holds(class) {
            return Ok(());
        }
        for &outer in &held.stack[..held.len] {
            if outer == class.0 {
                continue;
            }
            // Adding outer → class closes a cycle iff class already reaches outer.
            if self.reaches(class.0, outer) {
                return Err(Violation { held: LockClass(outer), acquiring: class });
            }
            self.edges[outer as usize].fetch_or(1 << class.0, Ordering::Relaxed);
        }
        assert!(held.len < MAX_HELD, "too many nested kernel locks");
        held.stack[held.len] = class.0;
        held.len += 1;
        Ok(())
    }

    /// Record the release of `class` (any position: locks may be released
    /// out of order).
    pub fn release(&self, held: &mut HeldLocks, class: LockClass) {
        if let Some(pos) = held.stack[..held.len].iter().rposition(|&c| c == class.0) {
            held.stack.copy_within(pos + 1..held.len, pos);
            held.len -= 1;
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    const BKL: LockClass = LockClass(0);
    const PROC: LockClass = LockClass(1);
    const VFS: LockClass = LockClass(2);
    const PIPE: LockClass = LockClass(3);

    #[test]
    fn consistent_order_is_accepted() {
        let g = LockOrderGraph::new();
        let mut t = HeldLocks::new();
        for _ in 0..3 {
            g.acquire(&mut t, BKL).unwrap();
            g.acquire(&mut t, PROC).unwrap();
            g.acquire(&mut t, VFS).unwrap();
            g.release(&mut t, VFS);
            g.release(&mut t, PROC);
            g.release(&mut t, BKL);
        }
        assert_eq!(t.depth(), 0);
    }

    #[test]
    fn direct_inversion_is_reported() {
        let g = LockOrderGraph::new();
        let mut a = HeldLocks::new();
        g.acquire(&mut a, PROC).unwrap();
        g.acquire(&mut a, VFS).unwrap();
        g.release(&mut a, VFS);
        g.release(&mut a, PROC);
        let mut b = HeldLocks::new();
        g.acquire(&mut b, VFS).unwrap();
        assert_eq!(g.acquire(&mut b, PROC), Err(Violation { held: VFS, acquiring: PROC }));
    }

    #[test]
    fn transitive_inversion_is_reported() {
        let g = LockOrderGraph::new();
        let mut t = HeldLocks::new();
        g.acquire(&mut t, PROC).unwrap();
        g.acquire(&mut t, VFS).unwrap();
        g.release(&mut t, VFS);
        g.release(&mut t, PROC);
        g.acquire(&mut t, VFS).unwrap();
        g.acquire(&mut t, PIPE).unwrap();
        g.release(&mut t, PIPE);
        g.release(&mut t, VFS);
        // PROC → VFS → PIPE is established; PIPE then PROC closes the cycle.
        g.acquire(&mut t, PIPE).unwrap();
        assert_eq!(g.acquire(&mut t, PROC), Err(Violation { held: PIPE, acquiring: PROC }));
    }

    #[test]
    fn recursion_and_out_of_order_release() {
        let g = LockOrderGraph::new();
        let mut t = HeldLocks::new();
        g.acquire(&mut t, BKL).unwrap();
        g.acquire(&mut t, BKL).unwrap(); // recursive: not pushed twice
        g.acquire(&mut t, PROC).unwrap();
        assert_eq!(t.depth(), 2);
        g.release(&mut t, BKL);
        assert!(t.holds(PROC) && !t.holds(BKL));
        g.release(&mut t, PROC);
        assert_eq!(t.depth(), 0);
    }
}
