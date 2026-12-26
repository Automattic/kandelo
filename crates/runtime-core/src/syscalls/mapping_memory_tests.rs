//! What a mapping does to the memory of its process.

use super::*;
use crate::process::test_host::GuestMemoryHost;
use wasm_posix_shared::mmap::{MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, PROT_READ, PROT_WRITE};

const PAGE: usize = 65536;
const ANONYMOUS: u32 = MAP_PRIVATE | MAP_ANONYMOUS;

/// A process whose memory ends where its heap begins, at page 4, and may grow
/// to page 20.
fn process() -> (Process, GuestMemoryHost) {
    let mut proc = Process::new(1);
    proc.memory.set_brk_base(4 * PAGE);
    proc.memory.set_mmap_base(4 * PAGE);
    proc.memory.set_max_addr(20 * PAGE);
    (proc, GuestMemoryHost::new(0, 4 * PAGE))
}

fn map(proc: &mut Process, host: &mut GuestMemoryHost, addr: usize, pages: usize, flags: u32) -> Result<usize, Errno> {
    sys_mmap(proc, host, addr, pages * PAGE - 100, PROT_READ | PROT_WRITE, flags, -1, 0)
}

#[test]
fn a_mapping_grows_the_memory_and_new_pages_are_not_cleared_again() {
    let (mut proc, mut host) = process();
    assert_eq!(map(&mut proc, &mut host, 0, 2, ANONYMOUS), Ok(4 * PAGE));
    assert_eq!(host.memory.len(), 6 * PAGE);
    assert!(host.cleared.is_empty());
}

#[test]
fn a_mapping_over_used_pages_is_cleared_and_only_there() {
    let (mut proc, mut host) = process();
    let at = map(&mut proc, &mut host, 0, 2, ANONYMOUS).unwrap();
    host.memory[at..].fill(7);
    sys_munmap(&mut proc, &mut host, at, 2 * PAGE).unwrap();
    // One page more than the memory has.
    assert_eq!(map(&mut proc, &mut host, 0, 3, ANONYMOUS), Ok(at));
    assert_eq!(host.cleared, [(at as u64, 2 * PAGE as u64)]);
    assert_eq!(host.memory.len(), 7 * PAGE);
    assert!(host.memory[at..].iter().all(|&byte| byte == 0));
}

#[test]
fn a_fixed_mapping_replaces_what_was_there() {
    let (mut proc, mut host) = process();
    let at = map(&mut proc, &mut host, 0, 3, ANONYMOUS).unwrap();
    host.memory[at..].fill(7);
    assert_eq!(map(&mut proc, &mut host, at + PAGE, 1, ANONYMOUS | MAP_FIXED), Ok(at + PAGE));
    assert_eq!(host.cleared, [((at + PAGE) as u64, PAGE as u64)]);
}

#[test]
fn memory_that_cannot_grow_leaves_no_mapping_behind() {
    let (mut proc, mut host) = process();
    host.grow_limit = Some(6 * PAGE as u64);
    assert_eq!(map(&mut proc, &mut host, 0, 3, ANONYMOUS), Err(Errno::ENOMEM));
    let at = map(&mut proc, &mut host, 0, 1, ANONYMOUS).unwrap();
    host.memory[at..].fill(7);
    // A fixed mapping that fails leaves the old one and its bytes.
    assert_eq!(map(&mut proc, &mut host, at, 3, ANONYMOUS | MAP_FIXED), Err(Errno::ENOMEM));
    assert_eq!(proc.memory.mappings().iter().map(|m| (m.addr, m.len)).collect::<alloc::vec::Vec<_>>(), [(at, PAGE)]);
    assert!(host.memory[at..at + PAGE].iter().all(|&byte| byte == 7));
}

#[test]
fn mremap_keeps_the_bytes_and_clears_the_rest() {
    let (mut proc, mut host) = process();
    let at = map(&mut proc, &mut host, 0, 2, ANONYMOUS).unwrap();
    host.memory[at..].fill(7);
    // In place, over a page that something else used before.
    let used = map(&mut proc, &mut host, 0, 1, ANONYMOUS).unwrap();
    host.memory[used..].fill(9);
    sys_munmap(&mut proc, &mut host, used, PAGE).unwrap();
    assert_eq!(sys_mremap(&mut proc, &mut host, at, 2 * PAGE, 3 * PAGE, 0, 0), Ok(at));
    assert!(host.memory[at..at + 2 * PAGE].iter().all(|&byte| byte == 7));
    assert!(host.memory[at + 2 * PAGE..at + 3 * PAGE].iter().all(|&byte| byte == 0));
    // Moved, because the next page is taken.
    map(&mut proc, &mut host, 0, 1, ANONYMOUS).unwrap();
    let moved = sys_mremap(&mut proc, &mut host, at, 3 * PAGE, 5 * PAGE, 1, 0).unwrap();
    assert_eq!(moved, at + 4 * PAGE);
    assert!(host.memory[moved..moved + 2 * PAGE].iter().all(|&byte| byte == 7));
    assert!(host.memory[moved + 2 * PAGE..moved + 5 * PAGE].iter().all(|&byte| byte == 0));
}

#[test]
fn mremap_that_cannot_grow_changes_nothing() {
    let (mut proc, mut host) = process();
    let at = map(&mut proc, &mut host, 0, 2, ANONYMOUS).unwrap();
    host.memory[at..].fill(7);
    host.grow_limit = Some(host.memory.len() as u64);
    for flags in [0, 1] {
        assert_eq!(sys_mremap(&mut proc, &mut host, at, 2 * PAGE, 4 * PAGE, flags, 0), Err(Errno::ENOMEM));
    }
    assert_eq!(proc.memory.mappings().iter().map(|m| (m.addr, m.len)).collect::<alloc::vec::Vec<_>>(), [(at, 2 * PAGE)]);
    assert!(host.memory[at..].iter().all(|&byte| byte == 7));
}

#[test]
fn brk_grows_the_memory_or_stays() {
    let (mut proc, mut host) = process();
    host.grow_limit = Some(6 * PAGE as u64);
    assert_eq!(sys_brk(&mut proc, &mut host, 5 * PAGE + 1), 5 * PAGE + 1);
    assert!(host.memory.len() > 5 * PAGE);
    assert_eq!(sys_brk(&mut proc, &mut host, 7 * PAGE), 5 * PAGE + 1);
    assert_eq!(sys_brk(&mut proc, &mut host, 0), 5 * PAGE + 1);
}
