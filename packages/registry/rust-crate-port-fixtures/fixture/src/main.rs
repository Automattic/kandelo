//! Registry libc and psm, which the SDK's Cargo replaces with its Kandelo
//! ports. psm switches to heap-allocated stacks; on Kandelo every switch
//! must move the thread's stack window, or the first one raises SIGSEGV.
use std::alloc::{Layout, alloc, dealloc};

/// Recurse with 32 KiB frames; levels whose low four bits are set are marked.
/// Each level is also a WebAssembly call on the engine's own stack, which
/// is about 1 MiB in a browser worker, so the recursion stays shallow and
/// the frames carry the stack depth (docs/rust-target.md).
fn depth(n: u32) -> u32 {
    let frame = std::hint::black_box([n as u8; 32 * 1024]);
    if n == 0 { 0 } else { depth(n - 1) + u32::from(frame[32 * 1024 - 1] % 16 == 15) }
}

/// Marked levels in depth(levels): n in 1..=levels with n % 16 == 15.
fn marks(levels: u32) -> u32 {
    (levels + 1) / 16
}

fn on_heap_stack<R>(size: usize, callback: impl FnOnce() -> R) -> R {
    let layout = Layout::from_size_align(size, 4096).unwrap();
    let base = unsafe { alloc(layout) };
    assert!(!base.is_null());
    let result = unsafe { psm::on_stack(base, size, callback) };
    unsafe { dealloc(base, layout) };
    result
}

fn main() {
    assert!(unsafe { libc::getpid() } > 0);
    // About 4 MiB and 1 MiB of frames on heap segments sized for
    // unoptimized builds, around a nested switch.
    let marked = on_heap_stack(16 << 20, || {
        let inner = on_heap_stack(4 << 20, || depth(32));
        depth(128) + inner
    });
    assert_eq!(marked, marks(128) + marks(32));
    println!("psm stack switches kept {marked} marks");
    println!("CRATE PORTS OK");
}
