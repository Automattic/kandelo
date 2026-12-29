//! Every growth of the kernel's own linear memory.
//!
//! The kernel's allocator grows it, for the kernel's own data. A guest
//! address needs no kernel memory: a process has its own.
//!
//! [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] With the
//! in-thread kernel, other Workers instantiate the kernel module (and its
//! bridge) on this memory while it may grow. On JavaScriptCore builds without
//! WebKit 2bde8cfd8ecd an instance records the memory's size before it
//! registers on the memory; a grow in between leaves it with a stale, smaller
//! cached size. The grow gate keeps the two apart: an instantiating Worker
//! counts itself in the gate while no grow is in progress, and a grow waits
//! until no instantiation is counted. Only Workers on JavaScriptCore count
//! themselves; elsewhere the count stays zero and a grow checks one word.

use core::sync::atomic::{AtomicU32, Ordering};

/// Bit 31: a grow is in progress. Bits 0-30: instantiations in progress.
static GROW_GATE: AtomicU32 = AtomicU32::new(0);
const GROWING: u32 = 1 << 31;

/// Address of the grow gate word, for Workers that instantiate on this memory.
#[unsafe(no_mangle)]
pub extern "C" fn kernel_memory_grow_gate_addr() -> usize {
    &GROW_GATE as *const AtomicU32 as usize
}

/// Grow the kernel memory by `pages`. Returns the previous size in pages, or
/// `usize::MAX` when the memory cannot grow, as `memory.grow` does.
pub fn grow(pages: usize) -> usize {
    if pages == 0 {
        return grow_raw(0);
    }
    // Close the gate to new instantiations, then wait out those in progress.
    // Grows normally run with the kernel lock held; the gate does not rely on
    // it and admits one grow at a time.
    let mut state = GROW_GATE.load(Ordering::Acquire);
    loop {
        if state & GROWING != 0 {
            wait(&GROW_GATE, state);
            state = GROW_GATE.load(Ordering::Acquire);
            continue;
        }
        match GROW_GATE.compare_exchange(state, state | GROWING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => break,
            Err(now) => state = now,
        }
    }
    state |= GROWING;
    while state & !GROWING != 0 {
        wait(&GROW_GATE, state);
        state = GROW_GATE.load(Ordering::Acquire);
    }
    let previous = grow_raw(pages);
    GROW_GATE.fetch_and(!GROWING, Ordering::AcqRel);
    // Instantiations that found the gate closed wait for it to open.
    wake(&GROW_GATE);
    previous
}

/// How many pages the memory has now.
pub fn pages() -> usize {
    grow_raw(0)
}

#[cfg(target_arch = "wasm32")]
fn grow_raw(pages: usize) -> usize {
    core::arch::wasm32::memory_grow(0, pages)
}

#[cfg(target_arch = "wasm64")]
fn grow_raw(pages: usize) -> usize {
    core::arch::wasm64::memory_grow(0, pages)
}

#[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
fn wait(word: &AtomicU32, expected: u32) {
    // Bounded on JavaScriptCore like every other kernel wait.
    <crate::wasm_api::direct::KernelFutex as crate::kernel_sync::Futex>::wait(word, expected);
}

#[cfg(all(feature = "direct-entry", target_arch = "wasm32"))]
fn wake(word: &AtomicU32) {
    <crate::wasm_api::direct::KernelFutex as crate::kernel_sync::Futex>::wake(word, u32::MAX);
}

// Without the in-thread kernel no other Worker instantiates on this memory,
// so the count is always zero and these are never reached.
#[cfg(not(all(feature = "direct-entry", target_arch = "wasm32")))]
fn wait(_word: &AtomicU32, _expected: u32) {}

#[cfg(not(all(feature = "direct-entry", target_arch = "wasm32")))]
fn wake(_word: &AtomicU32) {}
