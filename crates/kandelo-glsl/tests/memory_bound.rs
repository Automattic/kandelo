//! The front end's heap use on hostile input is bounded (plan review
//! focus 1; ruling E6).
//!
//! A counting global allocator measures the peak heap bytes live while
//! `check_shader` runs, above what was live before it started. Each
//! hostile 1 MiB source must stay within a fixed multiple of its size,
//! and a macro-expansion bomb within a fixed absolute budget. The
//! allocator also refuses any allocation that would take the live total
//! past [`HARD_CAP`], so a regression fails this test (the process aborts
//! with "memory allocation failed") instead of exhausting the computer.
//!
//! This binary holds one `#[test]`, so nothing else allocates while it
//! measures.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use kandelo_glsl::{Stage, Version, check_shader};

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
    let check = check_shader(Stage::Fragment, Version::V100, &[src]);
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
    struct_and_lookup_costs(&mut report, &mut over);
    println!("heap peaks:\n{report}");
    assert!(over.is_empty(), "over the bound: {over:?}\n{report}");
}

/// `struct S0 { float x; };` then `levels` more structures, each with
/// `fan_out` fields of the one before, and `per_level` after each.
fn nested_structs(levels: usize, fan_out: usize, per_level: impl Fn(usize) -> String) -> String {
    let mut s = String::from("precision mediump float; struct S0 { float x; };");
    s.push_str(&per_level(0));
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    for k in 1..=levels {
        s.push_str(&format!(
            " struct S{k} {{ S{} {}; }};",
            k - 1,
            names[..fan_out].join(", ")
        ));
        s.push_str(&per_level(k));
    }
    s
}

/// Task 3 review: nested named structures, wide structures and many
/// overloads, which once cost exponential heap, time or stack, or
/// quadratic time, from small sources. Each runs on a thread with a
/// 1 MiB stack and must end, compiled or failed, within its time bound
/// (in this unoptimized build) and within the folding budget plus 64x its
/// size. Every shape gets 10 s, so a slow CI runner does not flake. The
/// quadratic ones (wide structures, many overloads) took 0.5 s and 0.65 s
/// here on 2026-11-28, and 5.9 s and more than 3 s with linear lookups:
/// at 10 s this bound catches only a regression worse than that one.
fn struct_and_lookup_costs(report: &mut String, over: &mut Vec<&'static str>) {
    let fold_budget = 3 * kandelo_glsl::fold::MAX_FOLDED_COMPONENTS * 8;
    let deep = 16_000;
    let shapes: Vec<(&'static str, u64, String)> = vec![
        // Each level doubles the constant: 2^30 components from ~2 KB.
        (
            "doubling nested constants",
            10,
            nested_structs(30, 2, |k| match k {
                0 => String::from(" const S0 c0 = S0(1.0);"),
                k => format!(" const S{k} c{k} = S{k}(c{j}, c{j});", j = k - 1),
            }),
        ),
        // One 4,096-component constant named by many declarators.
        ("declarators naming a large constant", 10, {
            let mut s = nested_structs(12, 2, |k| match k {
                0 => String::from(" const S0 c0 = S0(1.0);"),
                k => format!(" const S{k} c{k} = S{k}(c{j}, c{j});", j = k - 1),
            });
            s.push_str(" const S12 x0 = c12");
            let mut i = 1;
            while s.len() < MIB - 32 {
                s.push_str(&format!(", x{i} = c12"));
                i += 1;
            }
            s.push_str("; void main() {}");
            s
        }),
        // 8^12 nested fields behind one local declaration.
        ("fan-out structure walk", 10, {
            let mut s = nested_structs(12, 8, |_| String::new());
            s.push_str(" void main() { S12 v; }");
            s
        }),
        // 16,000 levels of nesting, and a field of the deepest constant.
        ("deep structure chain", 10, {
            let mut s = nested_structs(deep, 1, |k| match k {
                0 => String::from(" const S0 c0 = S0(1.0);"),
                k => format!(" const S{k} c{k} = S{k}(c{});", k - 1),
            });
            s.push_str(&format!(
                " const S{} d = c{deep}.a; void main() {{}}",
                deep - 1
            ));
            s
        }),
        ("many fields", 10, {
            let mut s = String::from("precision mediump float; struct S {");
            let mut n = 0;
            while s.len() < MIB / 2 {
                s.push_str(&format!(" float f{n};"));
                n += 1;
            }
            s.push_str(" }; void main() { S s; float y;");
            while s.len() < MIB - 32 {
                s.push_str(&format!(" y = s.f{};", n - 1));
            }
            s.push_str(" }");
            s
        }),
        ("many overloads", 10, {
            const PARAMS: usize = 16;
            let sig = |i: usize, float: &str, int: &str| -> String {
                (0..PARAMS)
                    .map(|b| if i >> b & 1 == 1 { int } else { float })
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let mut s = String::from("precision mediump float;");
            let mut n = 0;
            while s.len() < MIB / 2 {
                s.push_str(&format!(" void f({});", sig(n, "float", "int")));
                n += 1;
            }
            s.push_str(" void main() {");
            while s.len() < MIB - 64 {
                s.push_str(&format!(" f({});", sig(n - 1, "1.0", "1")));
            }
            s.push_str(" }");
            s
        }),
    ];
    for (name, seconds, src) in shapes {
        let len = src.len();
        let (send, receive) = std::sync::mpsc::channel();
        let start = std::time::Instant::now();
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let _ = send.send(peak_during(&src));
            })
            .unwrap();
        match receive.recv_timeout(std::time::Duration::from_secs(seconds)) {
            Ok((peak, failed)) => {
                let verdict = if failed { "failed" } else { "compiled" };
                report.push_str(&format!(
                    "  {name}: {verdict}, {peak} bytes peak, {:?} from {len} bytes of source\n",
                    start.elapsed()
                ));
                if peak > fold_budget + 64 * len {
                    over.push(name);
                }
            }
            Err(_) => {
                report.push_str(&format!("  {name}: still running after {seconds} s\n"));
                over.push(name);
                return;
            }
        }
    }
}
