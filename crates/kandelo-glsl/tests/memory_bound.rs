//! The front end's heap use on hostile input is bounded (plan review
//! focus 1; ruling E6).
//!
//! A counting global allocator measures the peak heap bytes live while
//! `check_shader` runs, above what was live before it started. Each
//! hostile 1 MiB source must stay within a fixed multiple of its size,
//! and a macro-expansion bomb within a fixed absolute budget. The
//! allocator also refuses any allocation that would take the live total
//! past [`HARD_CAP`], so a regression fails this test (the process aborts
//! with "memory allocation failed") instead of exhausting the machine.
//!
//! This binary holds one `#[test]`, so nothing else allocates while it
//! measures.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use kandelo_glsl::{Stage, check_shader};

const HARD_CAP: usize = 512 << 20;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        if live > HARD_CAP {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            return std::ptr::null_mut();
        }
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Peak heap bytes above the starting level while `check_shader` runs, and
/// whether the shader failed.
fn peak_during(src: &str) -> (usize, bool) {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let check = check_shader(Stage::Fragment, &[src]);
    let failed = check.failed.is_some();
    drop(check);
    (PEAK.load(Ordering::Relaxed) - base, failed)
}

const MIB: usize = 1 << 20;

/// A 1 MiB source of distinct identifiers, which the interner must hold.
fn distinct_identifiers() -> String {
    let mut s = String::with_capacity(MIB);
    let mut i = 0usize;
    while s.len() < MIB - 16 {
        s.push_str(&format!("v{i} "));
        i += 1;
    }
    s
}

/// `head`, then `item` repeated to make about 1 MiB, then `tail`.
fn sized(head: &str, item: &str, tail: &str) -> String {
    let n = (MIB - head.len() - tail.len()) / item.len();
    format!("{head}{}{tail}", item.repeat(n))
}

#[test]
fn hostile_sources_have_bounded_heap() {
    // Each 1 MiB shape and the bound on its peak heap, as a multiple of
    // its size. A token is 16 bytes, and a source of one-byte tokens makes
    // one token per byte; a vector's growth can briefly hold its old and
    // new buffers (3x its contents). The parser keeps the tokens while it
    // builds the tree: `{}` repeated is a token per byte plus a 56-byte
    // statement per two bytes, which peaks at 58x when the statement
    // vector last grows (measured 2026-11-28). The multiple is a
    // regression guard, not a target.
    let shapes: Vec<(&str, String)> = vec![
        ("one-byte tokens", ";".repeat(MIB)),
        ("identifiers and spaces", "x ".repeat(MIB / 2)),
        ("distinct identifiers", distinct_identifiers()),
        ("one huge identifier", "x".repeat(MIB)),
        ("invalid characters", "@".repeat(MIB)),
        ("comment", format!("/*{}*/", "*".repeat(MIB - 4))),
        (
            "nested parentheses",
            format!("{}1{}", "(".repeat(MIB / 2), ")".repeat(MIB / 2)),
        ),
        // Valid syntax, so the parser builds a tree for all of it (the
        // semantic phase would reject the undeclared names later).
        ("many statements", sized("void main() {", "x=y;", "}")),
        ("many declarations", sized("", "float a;", "")),
        ("one wide call", sized("float a = f(b", ",b", ");")),
        ("many blocks", sized("void main() {", "{}", "}")),
        // Valid shaders, so the semantic checker builds its tables for
        // all of it.
        ("many distinct declarations", {
            let mut s = String::from("precision mediump float;");
            let mut i = 0usize;
            while s.len() < MIB - 16 {
                s.push_str(&format!("float v{i};"));
                i += 1;
            }
            s.push_str("void main(){}");
            s
        }),
        (
            "many checked statements",
            sized(
                "precision mediump float; void main() { float x;",
                "x=x;",
                "}",
            ),
        ),
        (
            "one folded constant chain",
            sized(
                "precision mediump float; const float k = 1.0",
                "+1.0",
                "; void main() {}",
            ),
        ),
        // Ruling E7: chains are flat lists, however long.
        ("one operator chain", sized("float a = 1.0", "+1.0", ";")),
        (
            "one else-if chain",
            sized("void main() { if (a) ;", " else if (a) ;", " }"),
        ),
    ];
    let mut report = String::new();
    let mut over = Vec::new();
    for (name, src) in &shapes {
        let (peak, _) = peak_during(src);
        let ratio = peak as f64 / src.len() as f64;
        report.push_str(&format!(
            "  {name}: {peak} bytes peak, {ratio:.1}x the source\n"
        ));
        if ratio > 64.0 {
            over.push(*name);
        }
    }

    // Macro-replacement bombs: a few hundred bytes of source that would
    // expand to 10^8 tokens, or copy a 1 MiB identifier many times. Each
    // must fail to compile within the expansion budget
    // (MAX_EXPANDED_TOKENS tokens of 16 bytes, with the same growth slack).
    let budget = 64 * kandelo_glsl::MAX_EXPANDED_TOKENS;
    let bombs: Vec<(&str, String)> = vec![
        (
            "function-like multiplication",
            format!(
                "#define A(x) {}\n#define B(x) {}\nB(A(A(A(A(A(1))))))\n",
                "x ".repeat(10),
                "x ".repeat(1000)
            ),
        ),
        (
            "copied huge identifier",
            format!(
                "#define F(x) x x x x x x x x x x\nF(F(F(F(F(F(F({})))))))\n",
                "y".repeat(MIB)
            ),
        ),
        ("object-like doubling", {
            let mut s = String::from("#define A0 x x\n");
            for i in 1..=40 {
                s.push_str(&format!("#define A{i} A{} A{}\n", i - 1, i - 1));
            }
            s.push_str("A40\n");
            s
        }),
    ];
    for (name, src) in &bombs {
        let (peak, failed) = peak_during(src);
        report.push_str(&format!(
            "  {name}: {peak} bytes peak from {} bytes of source\n",
            src.len()
        ));
        if !failed {
            over.push(*name);
            report.push_str("    (compiled, expected a compile error)\n");
        }
        if peak > budget + 64 * src.len() {
            over.push(*name);
        }
    }

    // Uncharged-work shapes (Task 2 review): under 1 MiB each, they cost
    // quadratic time if a name without '(' copies its macro, or an empty
    // argument is free. Each must end, compiled or failed, within the
    // time bound, measured here in the unoptimized build.
    let work: Vec<(&str, String)> = vec![
        (
            "function-like names without '('",
            format!(
                "#define F() {}\n{}\n",
                "x ".repeat(250_000),
                "F ".repeat(250_000)
            ),
        ),
        (
            "empty arguments",
            format!(
                "#define F(x) {}\n{}\n",
                "x ".repeat(250_000),
                "F()".repeat(80_000)
            ),
        ),
    ];
    for (name, src) in work {
        // On a thread, so a regression fails at the bound rather than
        // running for hours (the stray thread ends with the process).
        let len = src.len();
        let (send, receive) = std::sync::mpsc::channel();
        let start = std::time::Instant::now();
        std::thread::spawn(move || send.send(peak_during(&src).0));
        match receive.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(peak) => {
                report.push_str(&format!(
                    "  {name}: {peak} bytes peak, {:?} from {len} bytes of source\n",
                    start.elapsed()
                ));
                if peak > budget + 64 * len {
                    over.push(name);
                }
            }
            Err(_) => {
                report.push_str(&format!("  {name}: still running after 10 s\n"));
                over.push(name);
                break;
            }
        }
    }
    println!("heap peaks:\n{report}");
    assert!(over.is_empty(), "over the bound: {over:?}\n{report}");
}
