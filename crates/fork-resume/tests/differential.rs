//! Resume captures through generated code under Wasmtime and compare with the
//! uninstrumented program. `support/mod.rs` says how, and `scenarios.rs` has
//! more programs.
mod support;
use fork_resume::{Program, Site};
use support::{Fork, capture, engine, every_fork_position, fork_inside_generated_code, instrument};
use wasm_posix_program_abi::abi;
use wasmtime::{Error, Module, Result, bail, ensure, error::Context};

/// A loop whose body forks from either arm of an `if`, through a callee with
/// a shadow-stack frame, with operand carryovers in both functions and a
/// mutable global updated after the loop.
const LOOP_FIXTURE: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (global $runs (mut i32) (i32.const 0))
  (func $inner (param $x i32) (result i32) (local $fp i32)
    (global.set $sp (local.tee $fp (i32.sub (global.get $sp) (i32.const 32))))
    (i32.store (local.get $fp) (i32.add (local.get $x) (i32.const 5)))
    local.get $x
    i32.const 100
    i32.mul
    call $fork
    i32.add
    (i32.load (local.get $fp))
    i32.add
    (global.set $sp (i32.add (local.get $fp) (i32.const 32))))
  (func (export "run") (result i32) (local $i i32) (local $acc i32)
    (block $done
      (loop $again
        (local.set $acc
          (i32.add
            (local.get $acc)
            (i32.mul
              (i32.const 3)
              (if (result i32) (i32.and (local.get $i) (i32.const 1))
                (then (call $inner (local.get $i)))
                (else
                  (i32.add
                    (i32.const 1000)
                    (call $inner (i32.add (local.get $i) (i32.const 7)))))))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br_if $again (i32.lt_u (local.get $i) (i32.const 4)))))
    (i32.store (i32.const 512) (local.get $acc))
    (global.set $runs (i32.add (global.get $runs) (i32.const 1)))
    (global.get $runs)
    (i32.mul (i32.const 100000))
    (local.get $acc)
    i32.add))
"#;

/// Forks inside a `try_table` body and again after its catch lands, the
/// shape setjmp/longjmp lowers to, in a loop that re-enters the try.
const CATCH_FIXTURE: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (tag $jump (param i32 i64))
  (func $inner (param $x i32) (result i32)
    local.get $x
    i32.const 100
    i32.mul
    call $fork
    i32.add)
  (func (export "run") (result i32) (local $i i32) (local $acc i32) (local $r i32) (local $wide i64)
    (loop $again
      (block $caught (result i32 i64)
        (try_table (catch $jump $caught)
          (local.set $r (call $inner (i32.add (local.get $i) (i32.const 3))))
          (throw $jump
            (i32.add (local.get $r) (i32.const 1))
            (i64.extend_i32_u (i32.mul (local.get $r) (i32.const 3)))))
        unreachable)
      local.set $wide
      local.set $r
      (local.set $acc
        (i32.add
          (local.get $acc)
          (i32.add
            (i32.mul (local.get $r) (i32.const 2))
            (call $inner (i32.wrap_i64 (local.get $wide))))))
      ;; A second fork before the try is entered again, while the catch is
      ;; still the latest one.
      (local.set $acc (i32.add (local.get $acc) (call $inner (local.get $acc))))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $i) (i32.const 2))))
    (i32.store (i32.const 512) (local.get $acc))
    local.get $acc))
"#;

/// Keeps a typed function reference live across forks and calls it
/// afterwards. Restoring it narrows the decoded `funcref`.
const REFERENCE_FIXTURE: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (type $unary (func (param i32) (result i32)))
  (func $double (type $unary) (i32.mul (local.get 0) (i32.const 2)))
  (func $triple (type $unary) (i32.mul (local.get 0) (i32.const 3)))
  (elem declare func $double $triple)
  (func $inner (param $x i32) (result i32)
    local.get $x
    i32.const 100
    i32.mul
    call $fork
    i32.add)
  (func (export "run") (result i32) (local $f (ref null $unary)) (local $acc i32)
    (local.set $f
      (select (result (ref null $unary))
        (ref.func $double) (ref.func $triple) (i32.load (i32.const 600))))
    (local.set $acc (call $inner (i32.const 2)))
    (local.set $acc
      (i32.add (local.get $acc) (call_ref $unary (local.get $acc) (local.get $f))))
    (local.set $f (ref.func $triple))
    (local.set $acc (i32.add (local.get $acc) (call $inner (local.get $acc))))
    (local.set $acc
      (i32.add (local.get $acc) (call_ref $unary (local.get $acc) (local.get $f))))
    (i32.store (i32.const 512) (local.get $acc))
    local.get $acc))
"#;

/// Recurses 60 deep and forks at the bottom, then again on the way out at
/// depth 31. Each level calls the next through one of two sites, chosen by
/// its depth, so a site's next frame is sometimes itself and sometimes the
/// other site: more often than the generated code tests with comparisons.
const RECURSION_FIXTURE: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (func $maybe (param $n i32) (result i32)
    (if (result i32) (i32.eq (local.get $n) (i32.const 31))
      (then (i32.add (call $fork) (local.get $n)))
      (else (local.get $n))))
  (func $down (param $n i32) (result i32)
    (if (result i32) (i32.eqz (local.get $n))
      (then (call $fork))
      (else
        (if (result i32) (i32.rem_u (local.get $n) (i32.const 3))
          (then
            (i32.add
              (call $down (i32.sub (local.get $n) (i32.const 1)))
              (call $maybe (local.get $n))))
          (else
            (i32.xor
              (i32.mul (call $down (i32.sub (local.get $n) (i32.const 1))) (i32.const 3))
              (local.get $n)))))))
  (func (export "run") (result i32) (local $acc i32)
    (local.set $acc (call $down (i32.const 60)))
    (i32.store (i32.const 512) (local.get $acc))
    local.get $acc))
"#;

/// Leaves a function in every way after a fork: `return`, a conditional and
/// an unconditional branch to the function's own label, a tail call to a
/// function that forks too, and falling off the end. The function returns two
/// values and keeps `operands` more on the operand stack across the fork,
/// enough of which move to the shadow stack, where every way out has to give
/// the space back.
fn exits_fixture(operands: usize) -> String {
    format!(
        r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (func $tail (param $r i32) (param $sum i64) (result i32 i64)
    (i32.add (local.get $r) (i32.mul (call $fork) (i32.const 1000)))
    local.get $sum)
  (func $leave (param $way i32) (result i32 i64) (local $r i32) (local $sum i64)
    (i64.const 1)
    {push}
    (local.set $r (call $fork))
    {add}
    local.set $sum
    (if (i32.eqz (local.get $way))
      (then (return (local.get $r) (local.get $sum))))
    (i32.add (local.get $r) (i32.const 100))
    local.get $sum
    (br_if 0 (i32.eq (local.get $way) (i32.const 1)))
    drop
    drop
    (block $skip
      (br_if $skip (i32.ne (local.get $way) (i32.const 2)))
      (br 1 (i32.add (local.get $r) (i32.const 200)) (local.get $sum)))
    (if (i32.eq (local.get $way) (i32.const 3))
      (then (return_call $tail (local.get $r) (local.get $sum))))
    (i32.add (local.get $r) (i32.const 400))
    local.get $sum)
  (func (export "run") (result i32) (local $way i32) (local $acc i32) (local $sum i64)
    (loop $again
      (call $leave (local.get $way))
      (local.set $sum (i64.add (local.get $sum)))
      (local.set $acc (i32.add (i32.mul (local.get $acc) (i32.const 7))))
      (local.set $way (i32.add (local.get $way) (i32.const 1)))
      (br_if $again (i32.lt_u (local.get $way) (i32.const 5))))
    (i32.store (i32.const 512) (i32.wrap_i64 (local.get $sum)))
    local.get $acc))
"#,
        push = (0..operands)
            .map(|n| format!("(i64.extend_i32_u (i32.add (local.get $way) (i32.const {n})))"))
            .collect::<String>(),
        add = "i64.add ".repeat(operands),
    )
}

/// Keeps a function reference live across a fork whose type refers to a
/// recursion group, among types nothing in the resumed code uses.
const TYPES_FIXTURE: &str = r#"
(module
  (type $unused (func (param f64 f64) (result f32)))
  (type $nullary (func (result i32)))
  (import "kernel" "kernel_fork" (func $fork (type $nullary)))
  (rec
    (type $first (func (param (ref null $second)) (result i32)))
    (type $second (func (param (ref null $first)) (result i64))))
  (type $pair (func (param i64 f64)))
  (rec (type $alone (func (param f32))))
  (type $user (sub (func (param (ref null $first)) (result i32))))
  (type $narrow (sub $user (func (param (ref null $first)) (result i32))))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (func $answer (type $first) (i32.const 42))
  (func $ask (type $narrow) (call_ref $first (ref.null $second) (local.get 0)))
  (func $keep (type $unused) (f32.const 0))
  (elem declare func $answer $ask $keep)
  (func (export "run") (result i32) (local $f (ref null $user)) (local $acc i32)
    (local.set $f (ref.func $ask))
    (local.set $acc (call $fork))
    (local.set $acc
      (i32.add (local.get $acc) (call_ref $user (ref.func $answer) (local.get $f))))
    (i32.store (i32.const 512) (local.get $acc))
    local.get $acc))
"#;

/// Stores a constant right before a call without arguments, as the
/// instrumenter does to note which call a frame is in. `$once` has one such
/// call, so the instrumenter adds no note of its own there; `run` has two.
const CONSTANT_FIXTURE: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (func $once (result i32) (local $k i32) (local $r i32)
    (local.set $k (i32.const 5))
    (local.set $r (call $fork))
    (i32.add (i32.mul (local.get $r) (i32.const 100)) (local.get $k)))
  (func (export "run") (result i32) (local $k i32) (local $acc i32)
    (local.set $k (i32.const 7))
    (local.set $acc (call $once))
    (local.set $acc (i32.add (local.get $acc) (local.get $k)))
    (local.set $k (i32.const 9))
    (i32.mul (call $once) (local.get $k))
    (local.set $acc (i32.add (local.get $acc)))
    (i32.store (i32.const 512) (local.get $k))
    local.get $acc))
"#;

#[test]
fn loop_captures_resume_like_the_uninstrumented_program() -> Result<()> {
    every_fork_position(LOOP_FIXTURE, 4, &[2; 4])
}

#[test]
fn loop_forks_inside_generated_code_save_the_original_frames() -> Result<()> {
    for first in 0..3 {
        fork_inside_generated_code(LOOP_FIXTURE, 4, first)?;
    }
    Ok(())
}

#[test]
fn catch_captures_resume_like_the_uninstrumented_program() -> Result<()> {
    every_fork_position(CATCH_FIXTURE, 6, &[2; 6])
}

#[test]
fn catch_forks_inside_generated_code_save_the_original_frames() -> Result<()> {
    for first in 0..5 {
        fork_inside_generated_code(CATCH_FIXTURE, 6, first)?;
    }
    Ok(())
}

#[test]
fn reference_captures_resume_like_the_uninstrumented_program() -> Result<()> {
    every_fork_position(REFERENCE_FIXTURE, 2, &[2; 2])
}

#[test]
fn reference_forks_inside_generated_code_save_the_original_frames() -> Result<()> {
    fork_inside_generated_code(REFERENCE_FIXTURE, 2, 0)
}

#[test]
fn recursion_captures_resume_like_the_uninstrumented_program() -> Result<()> {
    // run, $down from 60 to 0; then run, $down from 60 to 31, $maybe.
    every_fork_position(RECURSION_FIXTURE, 2, &[62, 32])
}

#[test]
fn recursion_forks_inside_generated_code_save_the_original_frames() -> Result<()> {
    fork_inside_generated_code(RECURSION_FIXTURE, 2, 0)
}

#[test]
fn a_constant_stored_right_before_a_call_resumes_like_the_uninstrumented_program() -> Result<()> {
    every_fork_position(CONSTANT_FIXTURE, 2, &[2; 2])?;
    fork_inside_generated_code(CONSTANT_FIXTURE, 2, 0)
}

/// No operands to spill, and enough of them.
const EXIT_OPERANDS: [usize; 2] = [0, 40];

#[test]
fn every_way_out_of_a_function_resumes_like_the_uninstrumented_program() -> Result<()> {
    // Only a function that spills catches everything, to release the space.
    let handlers = |operands| -> Result<usize> {
        let bytes = instrument(&wat::parse_str(exits_fixture(operands))?)?;
        let mut handlers = 0;
        for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
            if let wasmparser::Payload::CodeSectionEntry(body) = payload? {
                for op in body.get_operators_reader()? {
                    if matches!(op?, wasmparser::Operator::TryTable { ref try_table }
                        if matches!(try_table.catches[..], [wasmparser::Catch::AllRef { .. }]))
                    {
                        handlers += 1;
                    }
                }
            }
        }
        Ok(handlers)
    };
    let [none, spilled] = EXIT_OPERANDS;
    assert_eq!(handlers(spilled)?, handlers(none)? + 1);
    for operands in EXIT_OPERANDS {
        every_fork_position(&exits_fixture(operands), 6, &[2; 6])?;
    }
    Ok(())
}

#[test]
fn every_way_out_forks_inside_generated_code_save_the_original_frames() -> Result<()> {
    for operands in EXIT_OPERANDS {
        for first in 0..5 {
            fork_inside_generated_code(&exits_fixture(operands), 6, first)?;
        }
    }
    Ok(())
}

#[test]
fn a_generated_module_declares_only_the_types_it_uses() -> Result<()> {
    every_fork_position(TYPES_FIXTURE, 1, &[1])?;
    let bytes = instrument(&wat::parse_str(TYPES_FIXTURE)?)?;
    let program = Program::parse(&bytes, 1 << 20).map_err(Error::from_anyhow)?;
    let site = program.sites().next().context("the program has no resume site")?;
    let generated = fork_resume::generate(&[(&program, &bytes[..])], &[site])
        .map_err(Error::from_anyhow)?
        .bytes;
    // Every recursion group, as text without the types' indices.
    let groups = |bytes: &[u8]| -> Result<Vec<String>> {
        for payload in wasmparser::Parser::new(0).parse_all(bytes) {
            if let wasmparser::Payload::TypeSection(reader) = payload? {
                return reader
                    .into_iter()
                    .map(|group| {
                        Ok(group?
                            .types()
                            .map(|ty| format!("{ty} "))
                            .collect::<String>())
                    })
                    .collect();
            }
        }
        bail!("the module has no type section")
    };
    let (shipped, declared) = (groups(&bytes)?, groups(&generated)?);
    let has = |groups: &[String], text: &str| groups.iter().any(|group| group.contains(text));
    for unused in ["(param f64 f64) (result f32)", "(param i64 f64)", "(param f32)"] {
        assert!(has(&shipped, unused), "{unused}: {shipped:?}");
        assert!(!has(&declared, unused), "{unused}: {declared:?}");
    }
    // The recursion group came whole, once.
    let whole = |groups: &[String]| {
        groups
            .iter()
            .filter(|group| group.matches("(func").count() == 2)
            .count()
    };
    assert_eq!((whole(&shipped), whole(&declared)), (1, 1), "{declared:?}");
    let distinct: std::collections::BTreeSet<_> = declared.iter().collect();
    assert_eq!(distinct.len(), declared.len(), "{declared:?}");
    Ok(())
}

/// A program source that records the ranges read from it.
struct Recording<'a> {
    bytes: &'a [u8],
    reads: std::cell::RefCell<Vec<std::ops::Range<usize>>>,
}

impl fork_resume::Source for Recording<'_> {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> anyhow::Result<()> {
        self.reads.borrow_mut().push(offset..offset + out.len());
        fork_resume::Source::read(self.bytes, offset, out)
    }
}

/// The contents of custom section `name`, and where the Code section's
/// contents start.
fn layout<'a>(bytes: &'a [u8], name: &str) -> Result<(&'a [u8], std::ops::Range<usize>)> {
    let mut data = None;
    let mut code = None;
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        match payload? {
            wasmparser::Payload::CustomSection(section) if section.name() == name => {
                data = Some(section.data());
            }
            wasmparser::Payload::CodeSectionStart { range, .. } => code = Some(range),
            _ => {}
        }
    }
    Ok((data.context("no such section")?, code.context("no code")?))
}

/// Indexing reads the program once, in order: the sections before the code
/// in whole windows, then only windows that hold body sizes, up to the
/// end of the Code section; generating reads only the body on the stack; and the
/// window size does not change what is generated.
#[test]
fn the_generator_reads_only_what_it_uses() -> Result<()> {
    for fixture in [
        LOOP_FIXTURE,
        CATCH_FIXTURE,
        REFERENCE_FIXTURE,
        RECURSION_FIXTURE,
    ] {
        let bytes = instrument(&wat::parse_str(fixture)?)?;
        let (capabilities, code) = layout(&bytes, abi::KANDELO_FORK_CAPABILITIES_SECTION)?;
        let (header, _) = layout(&bytes, abi::KANDELO_FORK_RESUME_HEADER_SECTION)?;
        let (map, _) = layout(&bytes, abi::KANDELO_FORK_RESUME_MAP_SECTION)?;
        let mut expected: Option<Vec<Vec<u8>>> = None;
        for window in [1, 61, 1 << 20] {
            let source = Recording {
                bytes: &bytes,
                reads: Default::default(),
            };
            let program =
                Program::load(&source, capabilities, header, map, window).map_err(Error::from_anyhow)?;
            let reads = source.reads.take();
            let mut next = 0;
            for read in &reads {
                // Before the code, reads are contiguous; in it, each read
                // starts at a body size and may skip the bodies between.
                ensure!(
                    read.start == next || (read.start > next && read.start >= code.start),
                    "indexing read {read:?} out of order"
                );
                ensure!(
                    read.start < code.start || read.len() <= window.max(5),
                    "window {window}: indexing read {read:?} is longer than a window"
                );
                next = read.end;
            }
            // The section parser reads whole windows, up to one past the
            // function count; the size walk stops at the Code section's end.
            let limit = code.end.max(code.start + 5 + window);
            ensure!(
                next <= limit,
                "window {window}: indexing read to {next}, past {limit}"
            );
            let mut generated = Vec::new();
            for site in program.sites().collect::<Vec<_>>() {
                let module = fork_resume::generate(&[(&program, &source)], &[site])
                    .map_err(Error::from_anyhow)?;
                let reads = source.reads.take();
                ensure!(
                    reads.len() == 1,
                    "site {site:?}: {} reads, expected one body",
                    reads.len()
                );
                generated.push(module.bytes);
            }
            match &expected {
                Some(expected) => {
                    ensure!(*expected == generated, "window {window} changed the output")
                }
                None => expected = Some(generated),
            }
        }
    }
    Ok(())
}

/// The generator finds a program's own sections by the start of each
/// section, wherever they are, and refuses a program that lacks one or has
/// one twice.
#[test]
fn a_programs_own_sections_are_found_without_reading_the_rest() -> Result<()> {
    let bytes = instrument(&wat::parse_str(LOOP_FIXTURE)?)?;
    let (map, _) = layout(&bytes, abi::KANDELO_FORK_RESUME_MAP_SECTION)?;
    let custom = |name: &str, contents: &[u8]| {
        let mut module = wasm_encoder::Module::new();
        module.section(&wasm_encoder::CustomSection {
            name: name.into(),
            data: contents.into(),
        });
        module.finish()[8..].to_vec()
    };
    // Sections with a long name and with long contents come before them.
    let mut padded = bytes[..8].to_vec();
    padded.extend(custom(&"n".repeat(1000), &[]));
    padded.extend(custom("padding", &vec![0; 1 << 20]));
    padded.extend(&bytes[8..]);
    for program in [&bytes, &padded] {
        let source = Recording {
            bytes: program,
            reads: Default::default(),
        };
        let sections = fork_resume::Sections::find(&source).map_err(Error::from_anyhow)?;
        ensure!(sections.map_length() == map.len(), "the resume map has another length");
        let read: usize = source.reads.take().iter().map(|read| read.len()).sum();
        ensure!(read < 4096, "finding the sections read {read} bytes");
    }
    let refused = |bytes: &[u8]| match fork_resume::Sections::find(bytes) {
        Ok(_) => String::new(),
        Err(error) => format!("{error:#}"),
    };
    let twice = [&bytes[..], &custom(abi::KANDELO_FORK_RESUME_MAP_SECTION, map)].concat();
    ensure!(refused(&twice).contains("duplicate"), "accepted two resume maps: {}", refused(&twice));
    ensure!(refused(&bytes[..8]).contains("has no"), "accepted a program without a resume map");
    ensure!(refused(&bytes[..bytes.len() - 1]).contains("past the end"), "accepted a cut program");
    Ok(())
}

/// A resume map written for other code is refused rather than generating
/// from the wrong bytes: here every body starts one `nop` later than the
/// map says.
#[test]
fn a_resume_map_that_does_not_match_the_code_is_refused() -> Result<()> {
    let bytes = instrument(&wat::parse_str(LOOP_FIXTURE)?)?;
    let (capabilities, _) = layout(&bytes, abi::KANDELO_FORK_CAPABILITIES_SECTION)?;
    let (header, _) = layout(&bytes, abi::KANDELO_FORK_RESUME_HEADER_SECTION)?;
    let (map, _) = layout(&bytes, abi::KANDELO_FORK_RESUME_MAP_SECTION)?;
    let moved = LOOP_FIXTURE
        .replace("(local $fp i32)\n", "(local $fp i32)\n    nop\n")
        .replace("(local $acc i32)\n", "(local $acc i32)\n    nop\n");
    ensure!(moved != LOOP_FIXTURE, "the fixture changed shape");
    let other = instrument(&wat::parse_str(&moved)?)?;
    let program = match Program::load(&other[..], capabilities, header, map, 1 << 20) {
        Ok(program) => program,
        // Refused while indexing.
        Err(_) => return Ok(()),
    };
    let sites: Vec<Site> = program.sites().collect();
    ensure!(!sites.is_empty(), "no sites");
    for &site in &sites {
        ensure!(
            fork_resume::generate(&[(&program, &other[..])], &[site]).is_err(),
            "site {site:?} generated from moved code"
        );
    }
    Ok(())
}

/// Safari runs modules with two memories since 27.3, and the other features
/// that programs need since 18.4. A program and its libraries have one.
#[test]
fn code_for_several_programs_imports_their_memory_once() -> Result<()> {
    let engine = engine();
    for fixture in [LOOP_FIXTURE, CATCH_FIXTURE] {
        let bytes = instrument(&wat::parse_str(fixture)?)?;
        let module = Module::new(&engine, &bytes)?;
        let capture = capture(&engine, &module, &[Fork::Unwind])?;
        let program = Program::parse(&bytes[..], 61).map_err(Error::from_anyhow)?;
        // The same frames again, as if a library had called the program.
        let sites = capture.sites();
        let both: Vec<_> = (0..2).flat_map(|program| sites.iter().map(move |&site| Site { program, ..site })).collect();
        let generated = fork_resume::generate(&[(&program, &bytes[..]), (&program, &bytes[..])], &both)
            .map_err(Error::from_anyhow)?;
        let mut memories = 0;
        for payload in wasmparser::Parser::new(0).parse_all(&generated.bytes) {
            if let wasmparser::Payload::ImportSection(imports) = payload? {
                for import in imports.into_imports() {
                    memories += u32::from(matches!(import?.ty, wasmparser::TypeRef::Memory(_)));
                }
            }
        }
        ensure!(memories == 1, "{memories} memories");
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all().difference(wasmparser::WasmFeatures::MULTI_MEMORY))
            .validate_all(&generated.bytes)?;
    }
    Ok(())
}

/// `$small` and `$large` call each other, and each forks.
fn split_fixture() -> String {
    let padding = "(local.set $x (i32.xor (i32.mul (local.get $x) (i32.const 123456789)) (i32.const 987654321)))".repeat(2000);
    format!(
        r#"(module
             (import "kernel" "kernel_fork" (func $fork (result i32)))
             (memory (export "memory") 1)
             (global (export "__stack_pointer") (mut i32) (i32.const 0x8000))
             (func $small (export "small") (param $x i32) (result i32)
               (if (local.get $x) (then (return (call $large (local.get $x)))))
               (call $fork))
             (func $large (param $x i32) (result i32)
               (local.set $x (call $small (local.get $x)))
               {padding}
               local.get $x))"#
    )
}

#[test]
fn a_stack_is_cut_at_its_large_functions() -> Result<()> {
    let bytes = instrument(&wat::parse_str(split_fixture())?)?;
    let program = Program::parse(&bytes[..], 61).map_err(Error::from_anyhow)?;
    let split = |sites: &[Site]| fork_resume::split(&[(&program, &bytes[..])], sites).map_err(Error::from_anyhow);
    // The sites by activation, then call: `$small` calls `$large` and the
    // fork, and `$large` calls `$small`.
    let all: Vec<Site> = program.sites().collect();
    let [calls, forks, large] = all[..] else { bail!("{all:?}") };
    ensure!(calls.ordinal == forks.ordinal && large.ordinal != calls.ordinal, "{all:?}");

    ensure!(split(&[forks])? == [0]);
    ensure!(split(&[large])? == [0]);
    ensure!(split(&[calls, forks])? == [0], "small frames stay together");
    ensure!(split(&[calls, calls, large, calls, large, forks, forks])? == [0, 2, 3, 4, 5]);
    ensure!(split(&[large, large, forks])? == [0, 1, 2]);
    // Every large frame takes an instance, so a deep recursion is not cut.
    ensure!(split(&vec![large; 32])?.len() == 32);
    ensure!(split(&vec![large; 33])? == [0]);
    Ok(())
}
