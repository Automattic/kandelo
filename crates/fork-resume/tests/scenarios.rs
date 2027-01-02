//! Programs whose saved frames generated code must resume as `differential.rs`
//! does: operands on the stack, branches, exception handlers and tail calls.
mod support;
use support::{every_fork_position, fork_inside_generated_code, instrument};
use wasm_posix_program_abi::abi;
use wasmtime::{Error, Result, error::Context};

/// What every program here starts with. `$fork` is a frame of its own.
const PRELUDE: &str = r#"
  (import "kernel" "kernel_fork" (func $kernel_fork (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (global $counter (mut i32) (i32.const 0))
  (func $fork (param i32) (result i32)
    (i32.add (local.get 0) (i32.mul (call $kernel_fork) (i32.const 100))))
"#;

/// Resume at each of `frames.len()` forks, which save so many frames, and fork
/// again from inside the generated code of each.
fn check(fixture: &str, frames: &[usize]) -> Result<()> {
    let forks = frames.len();
    every_fork_position(fixture, forks, frames).with_context(|| fixture.to_owned())?;
    for first in 0..forks - 1 {
        fork_inside_generated_code(fixture, forks, first)
            .with_context(|| format!("again after fork {first}: {fixture}"))?;
    }
    Ok(())
}

/// A program whose function `$work` has `body` and gets `argument`.
fn work(body: &str, argument: i32) -> String {
    format!(
        r#"(module {PRELUDE}
  (tag $source (param i32))
  (func $work (param i32) (result i32) (local i32 i64) {body})
  (func (export "run") (result i32)
    (i32.store (i32.const 512) (call $work (i32.const {argument})))
    (i32.add (i32.load (i32.const 512)) (i32.mul (global.get $counter) (i32.const 1000000)))))"#
    )
}

#[test]
fn nested_arms_loops_parameters_and_branch_tables_resume() -> Result<()> {
    let arms = "i64.const 7 i32.const 3 local.get 0 if (param i32) (result i32) \
                i32.const 0 local.set 0 i32.const 1 call $fork i32.add else \
                i32.const 1 local.set 0 i32.const 2 call $fork i32.add end \
                local.set 1 i32.wrap_i64 local.get 1 i32.add";
    let cases = [
        ("i32.const 1 call $fork i32.const 2 call $fork i32.add", 1, 2),
        (
            "i32.const 10 local.get 0 block (param i32) (result i32) \
             i32.const 1 call $fork i32.add end i32.add",
            3,
            1,
        ),
        // Two parameters of a block, consumed before the fork.
        (
            "i32.const 7 i32.const 11 block (param i32 i32) (result i32) \
             i32.add i32.const 1 call $fork i32.add end",
            0,
            1,
        ),
        // An address stays on the stack across the call, in a loop.
        (
            "loop $again i32.const 600 local.get 0 call $fork i32.store offset=12 \
             global.get $counter i32.const 600 i32.load offset=12 i32.add global.set $counter \
             local.get 0 i32.const 1 i32.sub local.tee 0 br_if $again end i32.const 5",
            2,
            2,
        ),
        (arms, 1, 1),
        (arms, 0, 1),
        (
            "block $exit loop $again i32.const 1 call $fork local.get 1 i32.add local.set 1 \
             local.get 0 i32.const 1 i32.sub local.tee 0 br_if $again end end local.get 1",
            3,
            3,
        ),
        (
            "block $outer i32.const 1 call $fork local.set 1 block i32.const 0 \
             br_table $outer $outer end i32.const 2 call $fork drop end \
             i32.const 3 call $fork local.get 1 i32.add",
            1,
            2,
        ),
        (
            "block $done (result i32) try_table (catch $source $done) \
             i32.const 1 call $fork throw $source end i32.const 0 end \
             i32.const 3 call $fork i32.add",
            1,
            2,
        ),
        (
            "i32.const 1 call $fork local.set 1 block i32.const 2 drop end \
             i32.const 3 call $fork local.get 1 i32.add",
            1,
            2,
        ),
        // Code after an unconditional exit.
        (
            "i32.const 1 call $fork return local.get 2 drop block local.get 2 drop end",
            1,
            1,
        ),
        ("i32.const 1 call $fork local.set 1 local.get 1 br 0", 3, 1),
    ];
    for (body, argument, forks) in cases {
        check(&work(body, argument), &vec![3; forks])?;
    }
    Ok(())
}

#[test]
fn a_deeply_nested_call_resumes() -> Result<()> {
    let depth = 1024;
    let body = format!(
        "{} i32.const 1 call $fork local.set 1 {} local.get 1",
        "block ".repeat(depth),
        "end ".repeat(depth)
    );
    check(&work(&body, 0), &[3])
}

/// Seventy operands stay on the stack across every one of forty calls, so
/// they move to the shadow stack.
#[test]
fn operands_in_scratch_storage_resume_at_every_call() -> Result<()> {
    let calls = "local.get 0 global.get $counter call $fork i32.add local.set 0 \
                 global.get $counter i32.const 1 i32.add global.set $counter ";
    let body = format!(
        "{} {} local.get 0 {}",
        "local.get 0 ".repeat(70),
        calls.repeat(40),
        "i32.add ".repeat(70)
    );
    let fixture = work(&body, 7);
    assert!(uses_scratch(&fixture)?);
    every_fork_position(&fixture, 40, &[3; 40])?;
    fork_inside_generated_code(&fixture, 40, 38)
}

/// Whether some function of `fixture` keeps saved values in memory.
fn uses_scratch(fixture: &str) -> Result<bool> {
    let bytes = instrument(&wat::parse_str(fixture)?)?;
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let wasmparser::Payload::CustomSection(section) = payload? {
            if section.name() == abi::KANDELO_FORK_RESUME_MAP_SECTION {
                let mut found = false;
                fork_resume::map::decode_each(section.data(), |activation, _, _| {
                    found |= activation.scratch.is_some();
                    Ok(())
                })
                .map_err(Error::from_anyhow)?;
                return Ok(found);
            }
        }
    }
    Err(wasmtime::format_err!("the program has no resume map"))
}

/// A loop around a switch of 65 cases, in a function of more than 2048
/// instructions. It keeps the locals it seldom uses in memory.
fn interpreter(cases: usize) -> String {
    let body = format!(
        "(local.set $a (i32.const 5)) (local.set $b (i64.const 6))
         (loop $again
           (block $case (br_table {} (local.get $n)))
           {}
           (local.set $acc
             (i32.add (i32.mul (local.get $acc) (i32.const 3)) (call $fork (local.get $a))))
           (local.set $acc (i32.add (local.get $acc) (i32.wrap_i64 (local.get $b))))
           (local.set $a (i32.add (local.get $a) (i32.const 1)))
           (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
         (local.get $acc)",
        "$case ".repeat(cases),
        "(drop (local.get $acc))".repeat(1024),
    );
    format!(
        r#"(module {PRELUDE}
  (func $interpret (param $n i32) (result i32)
    (local $a i32) (local $b i64) (local $acc i32) (local $c i32) (local $d i32) (local $e i32)
    (local.set $c (i32.const 1)) (local.set $d (i32.const 2)) (local.set $e (i32.const 3))
    {body})
  (func (export "run") (result i32) (local $result i32)
    (local.set $result (call $interpret (i32.const 3)))
    (i32.store (i32.const 512) (local.get $result))
    (local.get $result)))"#
    )
}

#[test]
fn a_large_interpreter_keeps_seldom_used_locals_in_memory() -> Result<()> {
    assert!(!uses_scratch(&interpreter(8))?);
    let fixture = interpreter(65);
    assert!(uses_scratch(&fixture)?);
    check(&fixture, &[3; 3])
}

/// Calls through a function reference and a table, and branches that test a
/// reference, with a reference on the stack across the first fork.
#[test]
fn typed_callees_and_reference_branches_resume() -> Result<()> {
    let fixture = format!(
        r#"(module {PRELUDE}
  (type $f (func (param i32) (result i32)))
  (table 1 funcref) (elem (i32.const 0) $helper)
  (func $helper (type $f) (i32.add (i32.const 3) (call $fork (local.get 0))))
  (func (export "run") (result i32) (local $sum i32) (local $callee (ref null $f))
    ref.func $helper
    i32.const 1 call $fork local.set $sum
    block $nonnull (param (ref $f)) (result (ref $f))
      br_on_non_null $nonnull unreachable
    end
    local.set $callee
    (call_ref $f (i32.const 2) (local.get $callee))
    (local.set $sum (i32.add (local.get $sum)))
    block $null
      ref.null func br_on_null $null drop unreachable
    end
    (call_indirect (type $f) (i32.const 3) (i32.const 0))
    (i32.add (local.get $sum))))"#
    );
    check(&fixture, &[2, 3, 3])
}

/// The same reference in two locals and a third that is null, a reference
/// parameter, and a typed one.
#[test]
fn reference_aliases_nulls_and_parameters_resume() -> Result<()> {
    let fixture = format!(
        r#"(module {PRELUDE}
  (type $f (func (param i32) (result i32)))
  (elem declare func $double $triple)
  (func $double (type $f) (i32.mul (local.get 0) (i32.const 2)))
  (func $triple (type $f) (i32.mul (local.get 0) (i32.const 3)))
  (func $body (param $any funcref) (param $typed (ref $f)) (result i32)
    (local $alias funcref) (local $none funcref) (local $sum i32)
    (local.set $alias (local.get $any))
    (local.set $none (ref.null func))
    (local.set $sum (call $fork (i32.const 1)))
    (local.set $sum
      (i32.add
        (call_ref $f (local.get $sum) (ref.cast (ref $f) (local.get $alias)))
        (call_ref $f (local.get $sum) (local.get $typed))))
    (local.set $sum
      (i32.add
        (i32.add (local.get $sum) (ref.is_null (local.get $none)))
        (call_ref $f (i32.const 7) (ref.cast (ref $f) (local.get $any)))))
    (local.set $alias (ref.null func))
    (local.set $sum (i32.add (local.get $sum) (call $fork (i32.const 2))))
    (i32.add (local.get $sum) (ref.is_null (local.get $alias))))
  (func (export "run") (result i32)
    (call $body (ref.func $double) (ref.func $triple))))"#
    );
    check(&fixture, &[3, 3])
}

/// A tail call removes its function's frame, so the frame below it on the
/// stack is that of whatever ran last in the chain. A function that spilled
/// operands gives the space back before its own tail call.
#[test]
fn tail_calls_leave_no_frame_and_no_scratch_storage() -> Result<()> {
    let arguments = "(i64.extend_i32_u (global.get $counter))".repeat(40);
    let parameters = "i64 ".repeat(40);
    let fixture = format!(
        r#"(module {PRELUDE}
  (type $unary (func (param i32) (result i32)))
  (table 1 funcref) (elem (i32.const 0) func $fork)
  (func $child (type $unary) (i32.add (call $fork (local.get 0)) (i32.const 7)))
  (func $direct (type $unary)
    (global.set $counter (i32.add (global.get $counter) (i32.const 1)))
    (if (i32.eqz (local.get 0)) (then (return_call $child (i32.const 3))))
    (return_call $direct (i32.sub (local.get 0) (i32.const 1))))
  (func $indirect (type $unary)
    (return_call_indirect (type $unary) (local.get 0) (i32.const 0)))
  (func $reference (type $unary)
    (return_call_ref $unary (local.get 0) (ref.func $fork)))
  (func $wide (param {parameters}) (result i32) (call $fork (i32.const 1)))
  (func $scratch (result i32)
    (global.set $counter (call $wide {arguments}))
    (return_call $fork (global.get $counter)))
  (func (export "run") (result i32) (local $sum i32)
    (local.set $sum (call $direct (i32.const 4)))
    (local.set $sum (i32.add (local.get $sum) (call $indirect (i32.const 5))))
    (local.set $sum (i32.add (local.get $sum) (call $reference (i32.const 6))))
    (local.set $sum (i32.add (local.get $sum) (call $scratch)))
    (i32.store (i32.const 512) (global.get $counter))
    (local.get $sum)))"#
    );
    assert!(uses_scratch(&fixture)?);
    check(&fixture, &[3, 2, 2, 4, 2])
}

/// Catches in one `try_table`, then, a loop iteration later, in another.
const SEQUENTIAL_REGIONS: &str = r#"
  (tag $a (param i32))
  (tag $b (param i32))

  (func $body
    (local $phase i32)
    (local $caught i32)
    (loop $again
      (block $skip_a
        (block $caught_a (result i32)
          (try_table (catch $a $caught_a)
            local.get $phase
            if
              i32.const 101
              throw $a
            else
              br $skip_a
            end
            unreachable)
          unreachable)
        local.set $caught
        i32.const 4096
        call $fork
        local.get $caught
        i32.add
        i32.store
        return)

      (block $skip_b
        (block $caught_b (result i32)
          (try_table (catch $b $caught_b)
            local.get $phase
            i32.eqz
            if
              i32.const 202
              throw $b
            else
              br $skip_b
            end
            unreachable)
          unreachable)
        drop)

      i32.const 1
      local.set $phase
      br $again))"#;

/// The outer of two nested regions catches again after the inner one did.
const NESTED_REGIONS: &str = r#"
  (tag $outer (param i32))
  (tag $inner (param i32))

  (func $body
    (local $phase i32)
    (local $caught i32)
    (loop $again
      (block $outer_handler
        (block $caught_outer (result i32)
          (try_table (catch $outer $caught_outer)
            i32.const 301
            throw $outer
            unreachable)
          unreachable)
        local.set $caught

        local.get $phase
        if
          i32.const 4096
          call $fork
          local.get $caught
          i32.add
          i32.store
          return
        end

        (block $caught_inner (result i32)
          (try_table (catch $inner $caught_inner)
            i32.const 302
            throw $inner
            unreachable)
          unreachable)
        drop)

      i32.const 1
      local.set $phase
      br $again))"#;

/// One `try_table` catches through another arm in the next iteration.
const LOOP_REENTERED_ARMS: &str = r#"
  (tag $a (param i32))
  (tag $b (param i32))

  (func $body
    (local $phase i32)
    (local $caught i32)
    (loop $again
      (block $caught (result i32)
        (try_table (catch $a $caught) (catch $b $caught)
          local.get $phase
          if
            i32.const 401
            throw $a
          else
            i32.const 402
            throw $b
          end
          unreachable)
        unreachable)
      local.set $caught

      local.get $phase
      if
        i32.const 4096
        call $fork
        local.get $caught
        i32.add
        i32.store
        return
      end

      i32.const 1
      local.set $phase
      br $again))"#;

/// The inner region's catch is the latest.
const NESTED_INNER_LATEST: &str = r#"
  (tag $outer (param i32))
  (tag $inner (param i32))

  (func $body
    (local $outer_value i32)
    (local $inner_value i32)
    (block $caught_outer (result i32)
      (try_table (catch $outer $caught_outer)
        i32.const 501
        throw $outer
        unreachable)
      unreachable)
    local.set $outer_value
    (block $caught_inner (result i32)
      (try_table (catch $inner $caught_inner)
        i32.const 502
        throw $inner
        unreachable)
      unreachable)
    local.set $inner_value
    i32.const 4096
    call $fork
    local.get $outer_value
    i32.add
    local.get $inner_value
    i32.add
    i32.store)"#;

/// The fork follows the block that both ways out of a handler merge in.
const MERGED_NORMAL_AFTER_CATCH: &str = r#"
  (tag $caught (param i32))

  (func $body
    (local $caught_value i32)
    (block $handler (result i32)
      (try_table (catch $caught $handler)
        i32.const 601
        throw $caught
        unreachable)
      unreachable)
    local.set $caught_value

    ;; Both the catch and normal predecessor have left their structured
    ;; region before this ordinary merged suffix.
    (block $merged
      nop)
    i32.const 4096
    call $fork
    local.get $caught_value
    i32.add
    i32.store)"#;

/// A frame saves the payload of the latest catch only. The handler's own locals
/// hold what it needs of any other.
#[test]
fn a_fork_after_several_catches_resumes() -> Result<()> {
    for body in [
        SEQUENTIAL_REGIONS,
        NESTED_REGIONS,
        LOOP_REENTERED_ARMS,
        NESTED_INNER_LATEST,
        MERGED_NORMAL_AFTER_CATCH,
    ] {
        let fixture = format!(
            r#"(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (memory (export "memory") 4)
  (global (export "__stack_pointer") (mut i32) (i32.const 0x8000))
{body}
  (func (export "run") (result i32)
    (call $body)
    (i32.load (i32.const 4096))))"#
        );
        check(&fixture, &[2])?;
    }
    Ok(())
}
