//! How much memory generating takes. The generator runs in a Wasm memory with
//! a fixed maximum (`host/src/shared/fork-resume-budget.ts`) and traps beyond it, and
//! then the program can't fork. This file has one test: other tests would
//! count too.
use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::OsStr;
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use fork_instrument::{Options, ResumeMode, pipeline};
use fork_resume::{Program, Site};

struct Counting;
static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: passes every request on to the system's allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = USED.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(used, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const CALLS: usize = 24;

/// A large function that calls itself from many places, as an interpreter's
/// loop does, and forks from one more.
fn interpreter() -> Vec<u8> {
    let mut body = String::new();
    for call in 0..CALLS {
        write!(body, "(local.set $x (call $run (local.get $x)))").unwrap();
        for step in 0..500 {
            write!(body, "(local.set $x (i32.xor (i32.add (local.get $x) (i32.const {step})) (i32.const {call})))").unwrap();
        }
    }
    let text = format!(
        r#"(module
             (import "kernel" "kernel_fork" (func $fork (result i32)))
             (memory (export "memory") 4)
             (global (export "__stack_pointer") (mut i32) (i32.const 0x8000))
             (func $run (export "run") (param $x i32) (result i32)
               (if (i32.eqz (local.get $x)) (then (return (call $fork))))
               {body}
               local.get $x))"#
    );
    let settings = pipeline::Settings {
        optimize: "none",
        wasm_opt: OsStr::new("wasm-opt"),
        keep_names: false,
        debug_map: false,
        debug_map_if_present: false,
        output_bytes: 1 << 30,
        original: None,
        require_facts: false,
    };
    let options = Options {
        resume: ResumeMode::OnDemand,
        ..Default::default()
    };
    pipeline::run(&wat::parse_str(text).unwrap(), &options, settings)
        .unwrap()
        .bytes()
        .to_vec()
}

#[test]
fn a_stack_of_large_frames_needs_little_more_than_its_code() {
    let bytes = interpreter();
    let program = Program::parse(&bytes, 1 << 20).unwrap();
    let sites: Vec<Site> = program.sites().collect();
    assert!(sites.len() >= CALLS, "{} sites", sites.len());
    // What generating for `sites` takes at its peak, and the code's length.
    let generate = |sites: &[Site]| {
        let before = USED.load(Relaxed);
        PEAK.store(before, Relaxed);
        let code = fork_resume::generate(&[(&program, &bytes[..])], sites)
            .unwrap()
            .bytes
            .len();
        (PEAK.load(Relaxed) - before, code)
    };
    let (one, _) = sites.iter().map(|site| generate(&[*site])).max().unwrap();
    let (all, code) = generate(&sites);
    println!(
        "one frame {one}, {} frames {all}, for {code} bytes of code",
        sites.len()
    );
    assert!(
        all < one + 6 * code,
        "{all} bytes for {code} bytes of code, and {one} for one frame"
    );
}
