//! Grows the stack through stacker, which switches to heap-allocated stack
//! segments with psm. On Kandelo a switch must move the thread's stack
//! window with __stack_pointer; the SDK's psm port does, upstream psm does
//! not and raises SIGSEGV at the first switch.

/// Recurse with 32 KiB frames. With a 64 KiB red zone and 1 MiB segments,
/// 300 levels (about 9.6 MiB of frames) switch segments at least 9 times.
/// stacker moves only the linear-memory stack: every level still nests
/// WebAssembly calls on the engine's own stack, which is much smaller in a
/// browser worker than in Node (docs/future-improvements.md, "Engine
/// call-stack exhaustion is still uncatchable"); WebKit's ran out between
/// 400 and 1000 levels here. Large frames keep the nesting shallow while the
/// segments still switch many times.
fn depth(n: u64) -> u64 {
    stacker::maybe_grow(64 * 1024, 1024 * 1024, || {
        let frame = std::hint::black_box([n as u8; 32 * 1024]);
        if n == 0 {
            0
        } else {
            depth(n - 1) + u64::from(frame[32 * 1024 - 1] % 16 == 15)
        }
    })
}

fn main() {
    let levels: u64 = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(300);
    let grown = stacker::grow(1024 * 1024, || 7u32);
    // Levels n in 1..=levels whose low four bits are set.
    let marked = depth(levels);
    assert_eq!(marked, (levels + 1) / 16, "stack contents survived the switches");
    println!("grow={grown} depth({levels})={marked}");
    println!("STACKER DEMO OK");
}
