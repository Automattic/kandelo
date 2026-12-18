//! SDK foreign-memory execution contract. No allocation or lifecycle authority.
pub const MODULE: &str = "kandelo.host-memory.v3";
pub const VERSION: u32 = 3;
pub const BOUNDS: i32 = -1;
pub const PROTECTION: i32 = -2;
pub const METADATA: i32 = -3;
pub const BUSY: i32 = -4;
pub const PUBLICATION_FAILED: i32 = -5;
/// The kernel had no free frame for a copy-on-write break.
pub const NO_MEMORY: i32 = -6;
/// Rights bit beside read (1) and write (2): the access needs a frame only
/// this image names, so a copy-on-write page breaks first. Atomic wait and
/// notify use it with read rights. Write rights imply it.
pub const PRIVATE: u32 = 4;
// Internal `entry` result: the page is a copy-on-write alias and this access
// must break it. Never returned to a caller.
const ALIASED: i32 = i32::MIN;

use crate::program_extensions::memory_group_v3 as L;

/// Operations on an already bound foreign memory. This interface supplies no
/// admission, allocation, image ownership or reclamation authority.
pub trait Memory {
    fn bytes(&self) -> u64;
    fn load(&self, address: u32) -> u32;
    fn store(&mut self, address: u32, value: u32);
    fn compare_exchange(&mut self, address: u32, expected: u32, value: u32) -> u32;
    fn wait_value(&mut self, address: u32, expected: u32);
    fn wake(&mut self, address: u32, count: u32);
    /// Ask the kernel to break copy-on-write at the page holding virtual
    /// `address`, under the target image's own admission. The kernel picks
    /// the frame and rewrites the image's entries before this returns. The
    /// result is the physical address for `address`, or a negative result
    /// code (`PROTECTION`, `NO_MEMORY`, `BUSY` or `METADATA`).
    fn break_copy_on_write(&mut self, address: u32) -> i64;
}

/// Wait on the exact task's kernel-owned fork gate. No allocation, commit or
/// lifecycle decision is made here: only the kernel can publish the outcome.
pub fn wait_fork_replay(memory: &mut impl Memory, replica: u32) -> i32 {
    if replica < L::PAGE_BYTES
        || replica % L::PAGE_BYTES != 0
        || u64::from(replica) + u64::from(L::REPLICA_BYTES) > memory.bytes()
        || memory.load(replica + L::REPLICA_MAGIC_OFFSET) != L::REPLICA_MAGIC
    {
        return METADATA;
    }
    loop {
        if memory.load(replica + L::REPLICA_RUN) != 1 {
            return PROTECTION;
        }
        match memory.load(replica + L::REPLICA_FORK_REPLAY) {
            L::REPLAY_COMMITTED => return 0,
            L::REPLAY_CANCELLED => return PROTECTION,
            L::REPLAY_PENDING => {
                memory.wait_value(replica + L::REPLICA_FORK_REPLAY, L::REPLAY_PENDING)
            }
            L::REPLAY_PAUSED => {
                let epoch = memory.load(replica + L::REPLICA_REQUEST);
                if epoch != 0 {
                    memory.store(replica + L::REPLICA_ACK, epoch);
                    memory.wake(replica + L::REPLICA_ACK, u32::MAX);
                    memory.wait_value(replica + L::REPLICA_REQUEST, epoch);
                }
            }
            _ => return METADATA,
        }
    }
}

pub fn length(memory: &impl Memory, root: u32, maximum: u32) -> i64 {
    if root < L::PAGE_BYTES
        || root % L::PAGE_BYTES != 0
        || maximum == 0
        || maximum > 65536
        || u64::from(root) + u64::from(L::ROOT_HEADER_BYTES) + u64::from(maximum) * 4
            > memory.bytes()
    {
        return i64::from(METADATA);
    }
    let pages = memory.load(root);
    if pages > maximum {
        return i64::from(METADATA);
    }
    i64::from(pages) * i64::from(L::PAGE_BYTES)
}

#[inline(always)]
fn entry(memory: &impl Memory, root: u32, address: u64, rights: u32) -> Result<u32, i32> {
    let pte =
        memory.load(root + L::ROOT_HEADER_BYTES + (address / u64::from(L::PAGE_BYTES)) as u32 * 4);
    let frame = pte & 0xffff0000;
    // Bit 2 marks a copy-on-write alias; bits 3-15 are reserved and a set bit
    // there is page-table corruption.
    if pte & 0xfff8 != 0 {
        return Err(METADATA);
    }
    let required = rights & 3;
    if pte & required != required || frame == 0 {
        return Err(PROTECTION);
    }
    if u64::from(frame) + u64::from(L::PAGE_BYTES) > memory.bytes() {
        return Err(METADATA);
    }
    // A store, wait or notify on an aliased frame must first break the
    // alias, so it lands in (or sleeps on) a frame only this image names.
    if pte & 4 != 0 && rights & (2 | PRIVATE) != 0 {
        return Err(ALIASED);
    }
    Ok(frame + (address % u64::from(L::PAGE_BYTES)) as u32)
}

pub fn check(
    memory: &impl Memory,
    root: u32,
    maximum: u32,
    mut address: u64,
    mut bytes: u64,
    rights: u32,
) -> i32 {
    let limit = length(memory, root, maximum);
    if limit < 0 {
        return limit as i32;
    }
    if address > limit as u64 || bytes > limit as u64 - address {
        return BOUNDS;
    }
    if !valid_rights(rights) {
        return METADATA;
    }
    while bytes != 0 {
        // An aliased page grants the rights; the access itself breaks it.
        if let Err(error @ (BOUNDS | PROTECTION | METADATA)) = entry(memory, root, address, rights) {
            return error;
        }
        let count = bytes.min(u64::from(L::PAGE_BYTES) - address % u64::from(L::PAGE_BYTES));
        address += count;
        bytes -= count;
    }
    0
}

fn valid_rights(rights: u32) -> bool {
    rights & 3 != 0 && rights <= (3 | PRIVATE)
}

/// Give every page of the range a frame only this image names, before a
/// write, atomic read-modify-write, wait or notify. Each copy-on-write page
/// the rights must break is broken through `Memory::break_copy_on_write`,
/// and then the whole range is translated again: a break may wait, and a
/// fork meanwhile may alias a page this pass already passed. Returns 0 once
/// a full pass needs no break. Then `span` translates the range, as long as
/// the caller does not wait first. Reads never need this.
pub fn private(
    memory: &mut impl Memory,
    root: u32,
    maximum: u32,
    address: u64,
    bytes: u64,
    rights: u32,
) -> i32 {
    'pass: loop {
        let limit = length(memory, root, maximum);
        if limit < 0 {
            return limit as i32;
        }
        if address > limit as u64 || bytes > limit as u64 - address {
            return BOUNDS;
        }
        if !valid_rights(rights) {
            return METADATA;
        }
        let (mut at, mut remaining) = (address, bytes);
        while remaining != 0 {
            match entry(memory, root, at, rights) {
                Ok(_) => {}
                Err(ALIASED) => {
                    let page = at - at % u64::from(L::PAGE_BYTES);
                    let physical = memory.break_copy_on_write(page as u32);
                    if physical < 0 {
                        return match physical as i32 {
                            code @ (PROTECTION | NO_MEMORY | BUSY) if i64::from(code) == physical => code,
                            _ => METADATA,
                        };
                    }
                    // The kernel rewrote this image's entries before it
                    // answered. A sibling's fork, munmap or remap may have
                    // changed the entry again since, so the next pass
                    // translates it afresh rather than trusting the answer:
                    // an unmapped page then faults, an aliased one breaks
                    // again. Only a malformed answer is corruption.
                    if physical > i64::from(u32::MAX) || physical % i64::from(L::PAGE_BYTES) != 0 {
                        return METADATA;
                    }
                    continue 'pass;
                }
                Err(error) => return error,
            }
            let count = remaining.min(u64::from(L::PAGE_BYTES) - at % u64::from(L::PAGE_BYTES));
            at += count;
            remaining -= count;
        }
        return 0;
    }
}

/// The caller preflights the full transfer. Recheck each selected span; zero
/// asks it to revalidate instead of using a stale or incomplete translation.
/// An aliased page that the rights would break also answers zero: write,
/// wait and notify call `private` first.
pub fn span(
    memory: &impl Memory,
    root: u32,
    maximum: u32,
    address: u64,
    bytes: u64,
    rights: u32,
) -> u64 {
    let limit = length(memory, root, maximum);
    if limit < 0
        || address > limit as u64
        || bytes > limit as u64 - address
        || bytes == 0
        || !valid_rights(rights)
    {
        return 0;
    }
    let first = match entry(memory, root, address, rights) {
        Ok(first) => first,
        Err(_) => return 0,
    };
    let mut count = bytes.min(u64::from(L::PAGE_BYTES) - address % u64::from(L::PAGE_BYTES));
    while count < bytes {
        let next = match entry(memory, root, address + count, rights) {
            Ok(next) => next,
            Err(_) => return 0,
        };
        if u64::from(next) != u64::from(first) + count {
            break;
        }
        count += (bytes - count).min(u64::from(L::PAGE_BYTES));
    }
    if count > u64::from(u32::MAX) {
        return 0;
    }
    (count << 32) | u64::from(first)
}

fn validate_queue(memory: &impl Memory) -> i32 {
    let mut previous = 0;
    let mut count = 0;
    let mut at = memory.load(L::WAIT_HEADER + 4);
    let capacity = (L::PAGE_BYTES - L::WAIT_NODES) / L::WAIT_NODE_BYTES;
    while at != 0 {
        if at < L::WAIT_NODES
            || at >= L::PAGE_BYTES
            || (at - L::WAIT_NODES) % L::WAIT_NODE_BYTES != 0
            || count >= capacity
            || memory.load(at) != L::WAIT_WAITING
        {
            return METADATA;
        }
        count += 1;
        previous = at;
        at = memory.load(at + 4);
    }
    let allocated = memory.load(L::WAIT_HEADER + 16);
    if memory.load(L::WAIT_HEADER + 8) != previous || allocated > capacity || allocated < count {
        METADATA
    } else {
        0
    }
}

pub fn unlock(memory: &mut impl Memory) {
    memory.store(L::WAIT_HEADER, 0);
    memory.wake(L::WAIT_HEADER, 1);
}

/// Validate the entire FIFO before publishing any bytes or selecting a waiter.
/// The callback reports failure as data, so Rust releases its own queue lock;
/// a JavaScript exception must not unwind through a Rust extern boundary.
pub fn notify(
    memory: &mut impl Memory,
    address: u32,
    count: u32,
    nonblocking: bool,
    publish: impl FnOnce() -> bool,
) -> i64 {
    if memory.bytes() < u64::from(L::PAGE_BYTES)
        || address % 4 != 0
        || u64::from(address) + 4 > memory.bytes()
    {
        return i64::from(BOUNDS);
    }
    loop {
        if memory.compare_exchange(L::WAIT_HEADER, 0, 1) == 0 {
            break;
        }
        if nonblocking {
            return i64::from(BUSY);
        }
        memory.wait_value(L::WAIT_HEADER, 1);
    }
    let valid = validate_queue(memory);
    if valid != 0 {
        unlock(memory);
        return i64::from(valid);
    }
    if !publish() {
        unlock(memory);
        return i64::from(PUBLICATION_FAILED);
    }
    let mut previous = 0;
    let mut woken = 0;
    let mut at = memory.load(L::WAIT_HEADER + 4);
    while at != 0 {
        let next = memory.load(at + 4);
        if woken < count && memory.load(at + 8) == address {
            memory.store(
                if previous != 0 {
                    previous + 4
                } else {
                    L::WAIT_HEADER + 4
                },
                next,
            );
            if memory.load(L::WAIT_HEADER + 8) == at {
                memory.store(L::WAIT_HEADER + 8, previous);
            }
            memory.store(at, L::WAIT_NOTIFIED);
            memory.wake(at, 1);
            woken += 1;
        } else {
            previous = at;
        }
        at = next;
    }
    unlock(memory);
    // Engine listeners observe the payload word but do not count as guest FIFO
    // waiters. Returning guest helpers retain ownership of node recycling.
    memory.wake(address, count);
    i64::from(woken)
}

#[cfg(test)]
mod tests {
    extern crate alloc;
    use self::alloc::{vec, vec::Vec};
    use super::*;

    struct Bytes {
        words: Vec<u32>,
        wakes: Vec<(u32, u32)>,
        wait_actions: Vec<(u32, u32, Vec<(u32, u32)>)>,
        /// Plays the kernel's break: (root, next free frame), or a refusal.
        kernel: Option<(u32, u32)>,
        refusal: Option<i64>,
        /// Every page a break was asked for, and an entry to store after
        /// each answer (a fork aliasing the new frame again meanwhile).
        breaks: Vec<u32>,
        realias: Vec<Option<(u32, u32)>>,
    }
    impl Bytes {
        fn new(pages: u32) -> Self {
            Self {
                words: vec![0; pages as usize * L::PAGE_BYTES as usize / 4],
                wakes: Vec::new(),
                wait_actions: Vec::new(),
                kernel: None,
                refusal: None,
                breaks: Vec::new(),
                realias: Vec::new(),
            }
        }
        fn node(&mut self, at: u32, next: u32, address: u32) {
            self.store(at, L::WAIT_WAITING);
            self.store(at + 4, next);
            self.store(at + 8, address);
        }
    }
    impl Memory for Bytes {
        fn bytes(&self) -> u64 {
            self.words.len() as u64 * 4
        }
        fn load(&self, at: u32) -> u32 {
            self.words[at as usize / 4]
        }
        fn store(&mut self, at: u32, value: u32) {
            self.words[at as usize / 4] = value;
        }
        fn compare_exchange(&mut self, at: u32, expected: u32, value: u32) -> u32 {
            let old = self.load(at);
            if old == expected {
                self.store(at, value);
            }
            old
        }
        fn wait_value(&mut self, address: u32, expected: u32) {
            assert!(
                !self.wait_actions.is_empty(),
                "unit fixture must not park without a native completion"
            );
            let (wanted, value, changes) = self.wait_actions.remove(0);
            assert_eq!((address, expected), (wanted, value));
            assert_eq!(self.load(address), expected);
            for (at, value) in changes {
                self.store(at, value);
            }
        }
        fn wake(&mut self, at: u32, count: u32) {
            self.wakes.push((at, count));
        }
        fn break_copy_on_write(&mut self, address: u32) -> i64 {
            self.breaks.push(address);
            if let Some(refusal) = self.refusal {
                return refusal;
            }
            let (root, frame) = self.kernel.expect("unit fixture must not break without a kernel");
            let slot = root + L::ROOT_HEADER_BYTES + address / L::PAGE_BYTES * 4;
            let pte = self.load(slot);
            assert_eq!(pte & 4, 4, "the access asked to break a private page");
            let (old, new) = (pte & 0xffff0000, frame * L::PAGE_BYTES);
            for word in 0..L::PAGE_BYTES / 4 {
                let value = self.load(old + word * 4);
                self.store(new + word * 4, value);
            }
            self.store(slot, new | pte & 3);
            self.kernel = Some((root, frame + 1));
            if !self.realias.is_empty() {
                if let Some((at, entry)) = self.realias.remove(0) {
                    self.store(at, entry);
                }
            }
            i64::from(new)
        }
    }

    #[test]
    fn fork_replay_wait_obeys_commit_cancel_stop_and_exact_control_bounds() {
        let mut memory = Bytes::new(3);
        let replica = L::PAGE_BYTES;
        assert_eq!(wait_fork_replay(&mut memory, replica), METADATA);
        memory.store(replica + L::REPLICA_MAGIC_OFFSET, L::REPLICA_MAGIC);
        memory.store(replica + L::REPLICA_RUN, 1);
        memory.store(replica + L::REPLICA_FORK_REPLAY, L::REPLAY_COMMITTED);
        assert_eq!(wait_fork_replay(&mut memory, replica), 0);
        memory.store(replica + L::REPLICA_FORK_REPLAY, L::REPLAY_CANCELLED);
        assert_eq!(wait_fork_replay(&mut memory, replica), PROTECTION);
        memory.store(replica + L::REPLICA_FORK_REPLAY, 9);
        assert_eq!(wait_fork_replay(&mut memory, replica), METADATA);
        memory.store(replica + L::REPLICA_RUN, 0);
        memory.store(replica + L::REPLICA_FORK_REPLAY, L::REPLAY_COMMITTED);
        assert_eq!(wait_fork_replay(&mut memory, replica), PROTECTION);
        assert_eq!(wait_fork_replay(&mut memory, replica + 4), METADATA);
        assert_eq!(wait_fork_replay(&mut memory, u32::MAX), METADATA);
    }
    #[test]
    fn fork_replay_wait_acknowledges_pause_then_resumes_without_a_lost_gate_wake() {
        let mut memory = Bytes::new(3);
        let replica = L::PAGE_BYTES;
        memory.store(replica + L::REPLICA_MAGIC_OFFSET, L::REPLICA_MAGIC);
        memory.store(replica + L::REPLICA_RUN, 1);
        memory.store(replica + L::REPLICA_FORK_REPLAY, L::REPLAY_PAUSED);
        memory.store(replica + L::REPLICA_REQUEST, 7);
        memory.wait_actions.push((
            replica + L::REPLICA_REQUEST,
            7,
            vec![
                (replica + L::REPLICA_REQUEST, 0),
                (replica + L::REPLICA_FORK_REPLAY, L::REPLAY_PENDING),
            ],
        ));
        memory.wait_actions.push((
            replica + L::REPLICA_FORK_REPLAY,
            L::REPLAY_PENDING,
            vec![(replica + L::REPLICA_FORK_REPLAY, L::REPLAY_COMMITTED)],
        ));
        assert_eq!(wait_fork_replay(&mut memory, replica), 0);
        assert_eq!(memory.load(replica + L::REPLICA_ACK), 7);
        assert_eq!(memory.wakes, vec![(replica + L::REPLICA_ACK, u32::MAX)]);
        assert!(memory.wait_actions.is_empty());
    }
    #[test]
    fn translation_keeps_the_unsigned_memory32_boundary_and_full_span_rights() {
        let mut memory = Bytes::new(8);
        let root = L::PAGE_BYTES;
        memory.store(root, 65536);
        let last = 0x1_0000_0000u64;
        for (page, physical) in [(65534, 6 * L::PAGE_BYTES), (65535, 7 * L::PAGE_BYTES)] {
            memory.store(root + L::ROOT_HEADER_BYTES + page * 4, physical | 3);
        }
        assert_eq!(
            check(
                &memory,
                root,
                65536,
                last - 2 * u64::from(L::PAGE_BYTES),
                2 * u64::from(L::PAGE_BYTES),
                3
            ),
            0
        );
        assert_eq!(
            span(
                &memory,
                root,
                65536,
                last - 2 * u64::from(L::PAGE_BYTES),
                2 * u64::from(L::PAGE_BYTES),
                3
            ),
            (u64::from(2 * L::PAGE_BYTES) << 32) | u64::from(6 * L::PAGE_BYTES)
        );
        assert_eq!(check(&memory, root, 65536, last, 0, 1), 0);
        assert_eq!(check(&memory, root, 65536, last, 1, 1), BOUNDS);
        assert_eq!(check(&memory, root, 65536, u64::MAX, 1, 1), BOUNDS);
        memory.store(
            root + L::ROOT_HEADER_BYTES + 65535 * 4,
            7 * L::PAGE_BYTES | 1,
        );
        assert_eq!(
            check(
                &memory,
                root,
                65536,
                last - 2 * u64::from(L::PAGE_BYTES),
                2 * u64::from(L::PAGE_BYTES),
                2
            ),
            PROTECTION
        );
    }

    #[test]
    fn copy_on_write_entries_grant_rights_but_translate_writes_only_after_a_break() {
        let mut memory = Bytes::new(8);
        let root = L::PAGE_BYTES;
        memory.store(root, 1);
        let slot = root + L::ROOT_HEADER_BYTES;
        let frame = 6 * L::PAGE_BYTES;
        memory.store(slot, frame | 4 | 3);
        // The page grants every right; a write preflight is not a write.
        for rights in [1, 2, 3, 1 | PRIVATE] {
            assert_eq!(check(&memory, root, 1, 0, 8, rights), 0);
        }
        assert_eq!(
            span(&memory, root, 1, 0, 8, 1),
            (8u64 << 32) | u64::from(frame)
        );
        // A write, wait or notify must not translate to the shared frame.
        for rights in [2, 3, 1 | PRIVATE] {
            assert_eq!(span(&memory, root, 1, 0, 8, rights), 0);
        }
        assert_eq!(check(&memory, root, 1, 0, 8, PRIVATE), METADATA);
        assert_eq!(check(&memory, root, 1, 0, 8, 8 | 1), METADATA);
        memory.store(slot, frame | 8 | 3);
        assert_eq!(check(&memory, root, 1, 0, 8, 1), METADATA);
    }

    fn aliased(pages: u32) -> (Bytes, u32) {
        let mut memory = Bytes::new(16);
        let root = L::PAGE_BYTES;
        memory.store(root, pages);
        for page in 0..pages {
            memory.store(root + L::ROOT_HEADER_BYTES + page * 4, (4 + page) * L::PAGE_BYTES | 4 | 3);
        }
        memory.kernel = Some((root, 10));
        (memory, root)
    }

    #[test]
    fn a_write_breaks_then_translates_to_the_returned_frame_and_reads_never_break() {
        let (mut memory, root) = aliased(1);
        let old = 4 * L::PAGE_BYTES;
        memory.store(old + 8, 0x1234);
        // Reads translate to the shared frame and ask nothing.
        assert_eq!(private(&mut memory, root, 1, 8, 4, 1), 0);
        assert_eq!(span(&memory, root, 1, 8, 4, 1), (4u64 << 32) | u64::from(old + 8));
        assert!(memory.breaks.is_empty());
        // A write breaks once, then translates into the kernel's new frame.
        assert_eq!(private(&mut memory, root, 1, 8, 4, 2), 0);
        assert_eq!(memory.breaks, [0]);
        let new = 10 * L::PAGE_BYTES;
        assert_eq!(memory.load(root + L::ROOT_HEADER_BYTES), new | 3);
        assert_eq!(span(&memory, root, 1, 8, 4, 2), (4u64 << 32) | u64::from(new + 8));
        assert_eq!(memory.load(new + 8), 0x1234);
        // The page is private now: a second write asks nothing.
        assert_eq!(private(&mut memory, root, 1, 8, 4, 3), 0);
        assert_eq!(memory.breaks, [0]);
    }

    #[test]
    fn wait_and_notify_break_read_only_aliases_but_stores_still_need_write_rights() {
        let (mut memory, root) = aliased(1);
        let slot = root + L::ROOT_HEADER_BYTES;
        memory.store(slot, 4 * L::PAGE_BYTES | 4 | 1);
        assert_eq!(private(&mut memory, root, 1, 0, 4, 2), PROTECTION);
        assert!(memory.breaks.is_empty());
        assert_eq!(private(&mut memory, root, 1, 0, 4, 1 | PRIVATE), 0);
        assert_eq!(memory.breaks, [0]);
        assert_eq!(memory.load(slot), 10 * L::PAGE_BYTES | 1);
    }

    #[test]
    fn a_write_only_alias_breaks_for_a_store_and_keeps_its_rights() {
        let (mut memory, root) = aliased(1);
        let slot = root + L::ROOT_HEADER_BYTES;
        memory.store(slot, 4 * L::PAGE_BYTES | 4 | 2);
        assert_eq!(check(&memory, root, 1, 0, 4, 2), 0);
        assert_eq!(private(&mut memory, root, 1, 0, 4, 2), 0);
        assert_eq!(memory.breaks, [0]);
        assert_eq!(memory.load(slot), 10 * L::PAGE_BYTES | 2);
        assert_eq!(span(&memory, root, 1, 0, 4, 2), (4u64 << 32) | u64::from(10 * L::PAGE_BYTES));
        // A read or a wait still needs read rights.
        assert_eq!(check(&memory, root, 1, 0, 4, 1), PROTECTION);
    }

    #[test]
    fn a_split_write_breaks_each_page_and_retranslates_after_a_fork_realiases() {
        let (mut memory, root) = aliased(2);
        let first = root + L::ROOT_HEADER_BYTES;
        // While the second page's break waits, a fork aliases the first
        // page's new frame again; the pass must start over and break it.
        memory.realias = vec![None, Some((first, 10 * L::PAGE_BYTES | 4 | 3))];
        let address = u64::from(L::PAGE_BYTES) - 2;
        assert_eq!(private(&mut memory, root, 2, address, 4, 2), 0);
        assert_eq!(memory.breaks, [0, L::PAGE_BYTES, 0]);
        assert_eq!(memory.load(first), 12 * L::PAGE_BYTES | 3);
        assert_eq!(memory.load(first + 4), 11 * L::PAGE_BYTES | 3);
        assert_ne!(span(&memory, root, 2, address, 4, 2), 0);
    }

    #[test]
    fn a_refused_break_reports_its_code_and_writes_nothing() {
        for (refusal, code) in [(i64::from(NO_MEMORY), NO_MEMORY), (i64::from(PROTECTION), PROTECTION),
            (i64::from(BUSY), BUSY), (-99, METADATA), (i64::from(u32::MAX) * -4, METADATA)] {
            let (mut memory, root) = aliased(1);
            memory.refusal = Some(refusal);
            assert_eq!(private(&mut memory, root, 1, 0, 4, 2), code);
            assert_eq!(memory.load(root + L::ROOT_HEADER_BYTES), 4 * L::PAGE_BYTES | 4 | 3);
        }
        // A malformed answer is corruption.
        let (mut memory, root) = aliased(1);
        memory.kernel = None;
        memory.refusal = Some(i64::from(10 * L::PAGE_BYTES + 4));
        assert_eq!(private(&mut memory, root, 1, 0, 4, 2), METADATA);
        assert_eq!(memory.breaks, [0]);
    }

    #[test]
    fn a_mapping_change_while_a_break_waits_retranslates_instead_of_failing() {
        // A sibling's munmap lands after the kernel answered: the page is
        // gone, so the store faults as it would have without the break.
        let (mut memory, root) = aliased(1);
        let slot = root + L::ROOT_HEADER_BYTES;
        memory.realias.push(Some((slot, 0)));
        assert_eq!(private(&mut memory, root, 1, 0, 4, 2), PROTECTION);
        assert_eq!(memory.breaks, [0]);
        // A sibling's remap names another aliased frame: break that one.
        let (mut memory, root) = aliased(1);
        memory.realias.push(Some((slot, 6 * L::PAGE_BYTES | 4 | 3)));
        assert_eq!(private(&mut memory, root, 1, 0, 4, 2), 0);
        assert_eq!(memory.breaks, [0, 0]);
        assert_eq!(memory.load(slot), 11 * L::PAGE_BYTES | 3);
        // A sibling's remap names a private frame: use it, no second break.
        let (mut memory, root) = aliased(1);
        memory.realias.push(Some((slot, 6 * L::PAGE_BYTES | 3)));
        assert_eq!(private(&mut memory, root, 1, 0, 4, 2), 0);
        assert_eq!(memory.breaks, [0]);
        assert_eq!(span(&memory, root, 1, 0, 4, 2), (4u64 << 32) | u64::from(6 * L::PAGE_BYTES));
    }

    #[test]
    fn corrupt_later_fifo_node_prevents_earlier_wake_and_publication() {
        let mut memory = Bytes::new(1);
        let first = L::WAIT_NODES;
        memory.node(first, first + 1, 128);
        memory.store(L::WAIT_HEADER + 4, first);
        memory.store(L::WAIT_HEADER + 8, first);
        memory.store(L::WAIT_HEADER + 16, 1);
        assert_eq!(
            notify(&mut memory, 128, 1, true, || panic!(
                "must preflight the full queue"
            )),
            i64::from(METADATA)
        );
        assert_eq!(memory.load(first), L::WAIT_WAITING);
        assert_eq!(memory.load(L::WAIT_HEADER), 0);
        assert_eq!(memory.wakes, [(L::WAIT_HEADER, 1)]);
    }

    #[test]
    fn fifo_selection_and_failed_callback_retain_exact_lock_ownership() {
        let mut memory = Bytes::new(1);
        let first = L::WAIT_NODES;
        let second = first + L::WAIT_NODE_BYTES;
        let third = second + L::WAIT_NODE_BYTES;
        memory.node(first, second, 128);
        memory.node(second, third, 132);
        memory.node(third, 0, 128);
        memory.store(L::WAIT_HEADER + 4, first);
        memory.store(L::WAIT_HEADER + 8, third);
        memory.store(L::WAIT_HEADER + 16, 3);
        memory.store(L::WAIT_HEADER, 1);
        assert_eq!(
            notify(&mut memory, 128, 1, true, || panic!("peer owns the lock")),
            i64::from(BUSY)
        );
        assert_eq!(memory.load(L::WAIT_HEADER), 1);
        assert!(memory.wakes.is_empty());
        memory.store(L::WAIT_HEADER, 0);
        assert_eq!(
            notify(&mut memory, 128, 1, true, || false),
            i64::from(PUBLICATION_FAILED)
        );
        assert_eq!(memory.load(L::WAIT_HEADER), 0);
        assert_eq!(memory.load(first), L::WAIT_WAITING);
        assert_eq!(notify(&mut memory, 128, 1, true, || true), 1);
        assert_eq!(memory.load(first), L::WAIT_NOTIFIED);
        assert_eq!(memory.load(second), L::WAIT_WAITING);
        assert_eq!(memory.load(third), L::WAIT_WAITING);
        assert_eq!(memory.load(L::WAIT_HEADER + 4), second);
        assert_eq!(memory.load(L::WAIT_HEADER + 8), third);
        assert!(memory.wakes.contains(&(first, 1)));
        assert!(!memory.wakes.contains(&(third, 1)));
    }
}
