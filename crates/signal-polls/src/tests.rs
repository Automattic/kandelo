use super::*;
use wasm_posix_program_abi::program_extensions::signal_poll_v1::WORD_OFFSET;
use wasmtime::{Config, Engine, Extern, Global, GlobalType, Instance, Mutability, SharedMemory, Store, Tag, Val, ValType};

/// Where the test's channel is.
const CHANNEL: usize = 0;

/// A program around `body`. Its poll counts itself at address 65536 and sets
/// the word again, as libc's does.
fn program(body: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
          (import "env" "memory" (memory 2 2 shared))
          (import "env" "__channel_base" (global $channel (mut i32)))
          (import "env" "__c_longjmp" (tag $longjmp (param i32)))
          (import "kandelo.syscall-submit.v2" "__kandelo_syscall_submit_v2"
            (func $submit (param i32 i32 i32) (result i32)))
          (func $poll (export "__kandelo_signal_poll")
            (i32.store (i32.const 65536) (i32.add (i32.load (i32.const 65536)) (i32.const 1)))
            (i32.store offset={WORD_OFFSET} (global.get $channel) (global.get $channel)))
          (func $__wasm_setjmp (param i32 i32 i32))
          {body})"#
    ))
    .unwrap()
}

/// Call `f(argument)`. `asked` says whether a poll is asked for before the
/// call. Returns the result and how often the program polled.
fn run(module: &[u8], argument: i32, asked: bool) -> (i32, i32) {
    let mut config = Config::new();
    config.wasm_exceptions(true).wasm_threads(true).shared_memory(true).wasm_tail_call(true).wasm_function_references(true);
    let engine = Engine::new(&config).unwrap();
    let module = wasmtime::Module::new(&engine, module).unwrap();
    let mut store = Store::new(&engine, ());
    let memory = SharedMemory::new(&engine, wasmtime::MemoryType::shared(2, 2)).unwrap();
    let write = |at: usize, value: i32| {
        for (offset, byte) in value.to_le_bytes().into_iter().enumerate() {
            unsafe { *memory.data()[at + offset].get() = byte };
        }
    };
    // Never zero in a real program, so the channel is at 16 here.
    let base = CHANNEL as i32 + 16;
    write(base as usize + WORD_OFFSET, if asked { 0 } else { base });
    let global = Global::new(&mut store, GlobalType::new(ValType::I32, Mutability::Var), Val::I32(base)).unwrap();
    let imports: Vec<Extern> = module
        .imports()
        .map(|import| match import.ty() {
            wasmtime::ExternType::Memory(_) => memory.clone().into(),
            wasmtime::ExternType::Global(_) => global.into(),
            wasmtime::ExternType::Tag(ty) => Tag::new(&mut store, &ty).unwrap().into(),
            wasmtime::ExternType::Func(ty) => {
                wasmtime::Func::new(&mut store, ty, |_, _, results| {
                    results[0] = Val::I32(0);
                    Ok(())
                })
                .into()
            }
            other => panic!("{other:?}"),
        })
        .collect();
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    let f = instance.get_typed_func::<i32, i32>(&mut store, "f").unwrap();
    let result = f.call(&mut store, argument).unwrap();
    let count = (0..4).map(|at| unsafe { *memory.data()[65536 + at].get() }).collect::<Vec<_>>();
    (result, i32::from_le_bytes(count.try_into().unwrap()))
}

/// The program with polls behaves as without, whether one fires or not.
#[track_caller]
fn same(body: &str, arguments: &[i32], polls: usize) {
    let plain = program(body);
    let polled = add_polls(&plain).unwrap();
    assert_eq!(polled.polls, polls, "{}", wasmprinter::print_bytes(&polled.module).unwrap());
    assert_eq!(polled.outside_setjmp, [""; 0]);
    for &argument in arguments {
        let (expected, _) = run(&plain, argument, false);
        assert_eq!(run(&polled.module, argument, false), (expected, 0), "{argument}");
        assert_eq!(run(&polled.module, argument, true), (expected, 1), "{argument}");
    }
}

#[test]
fn branches_still_reach_their_blocks_from_nested_loops() {
    same(
        r#"(func (export "f") (param $n i32) (result i32) (local $i i32) (local $sum i32)
          (block $out
            (loop $outer
              (block $skip (block $next (block $leave
                (br_table $next $skip $leave (i32.rem_u (local.get $i) (i32.const 3))))
                (br_if $out (i32.gt_u (local.get $i) (i32.const 40))))
                (local.set $sum (i32.add (local.get $sum) (i32.const 100)))
                (loop $inner
                  (local.set $sum (i32.add (local.get $sum) (local.get $i)))
                  (br_if $out (i32.gt_u (local.get $sum) (i32.const 100000)))
                  (br_if $inner (i32.lt_u (local.get $sum) (i32.mul (local.get $i) (i32.const 50))))))
              (local.set $i (i32.add (local.get $i) (i32.const 1)))
              (br_if $outer (i32.lt_u (local.get $i) (local.get $n)))))
          (local.get $sum))"#,
        &[1, 2, 7, 60],
        2,
    );
}

#[test]
fn loops_give_and_take_values() {
    same(
        r#"(func (export "f") (param $n i32) (result i32) (local $i i32)
          (i32.const 5)
          (loop $typed (param i32) (result i32)
            (i32.add (i32.const 3))
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br_if $typed (i32.lt_u (local.get $i) (local.get $n))))
          (loop $gives (result i32)
            (local.set $i (i32.sub (local.get $i) (i32.const 1)))
            (br_if $gives (i32.gt_s (local.get $i) (i32.const 0)))
            (i32.mul (local.get $n) (i32.const 1000)))
          (i32.add))"#,
        &[1, 4],
        2,
    );
}

#[test]
fn exceptions_land_where_they_did() {
    same(
        r#"(tag $t (param i32))
        (func (export "f") (param $n i32) (result i32) (local $sum i32)
          (loop $again
            (block $caught (result i32)
              (try_table (catch $t $caught)
                (loop $count
                  (local.set $sum (i32.add (local.get $sum) (i32.const 1)))
                  (br_if $count (i32.rem_u (local.get $sum) (i32.const 7)))
                  (throw $t (local.get $sum))))
              (unreachable))
            (br_if $again (i32.lt_u (local.get $n))))
          (local.get $sum))"#,
        &[1, 30],
        2,
    );
}

#[test]
fn every_kind_of_endless_call_is_polled() {
    // Recursion, a call through a table, and a tail call, each once.
    for (body, polls) in [
        (r#"(func $f (export "f") (param i32) (result i32)
              (if (result i32) (i32.eqz (local.get 0)) (then (i32.const 1))
                (else (i32.add (i32.const 1) (call $f (i32.sub (local.get 0) (i32.const 1)))))))"#, 1),
        (r#"(table funcref (elem $f)) (type $t (func (param i32) (result i32)))
            (func $f (export "f") (type $t)
              (if (result i32) (i32.eqz (local.get 0)) (then (i32.const 1))
                (else (call_indirect (type $t) (i32.sub (local.get 0) (i32.const 1)) (i32.const 0)))))"#, 1),
        (r#"(func $f (export "f") (param i32) (result i32)
              (if (i32.eqz (local.get 0)) (then (return (i32.const 9))))
              (return_call $f (i32.sub (local.get 0) (i32.const 1))))"#, 1),
    ] {
        same(body, &[3, 50], polls);
    }
}

#[test]
fn a_program_that_only_computes_hears_of_a_signal() {
    // The poll's count ends the loop.
    let polled = add_polls(&program(
        r#"(func (export "f") (param i32) (result i32)
          (loop $wait (br_if $wait (i32.eqz (i32.load (i32.const 65536)))))
          (i32.const 7))"#,
    ))
    .unwrap();
    assert_eq!(run(&polled.module, 0, true), (7, 1));
}

#[test]
fn what_uses_the_channel_is_not_polled() {
    let source = program(
        r#"(func $marshal (param $n i32) (loop $copy
            (br_if $copy (local.tee $n (i32.sub (local.get $n) (i32.const 1))))))
          (func $syscall (param $n i32) (result i32)
            (call $marshal (local.get $n))
            (loop $restart (br_if $restart (call $submit (i32.const 0) (i32.const 0) (i32.const 0))))
            (i32.const 3))
          (func $start (local $i i32) (loop $init
            (br_if $init (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 9)))))
          (start $start)
          (func (export "f") (param i32) (result i32) (call $syscall (local.get 0)))"#,
    );
    let polled = add_polls(&source).unwrap();
    assert_eq!(polled.polls, 0);
    assert_eq!(run(&polled.module, 5, true), (3, 0));
}

#[test]
fn a_poll_that_siglongjmp_could_not_leave_is_not_added() {
    let body = |before: &str, inside: &str, after: &str| {
        program(&format!(
            r#"(func $waits (export "f") (param $n i32) (result i32)
              (call $__wasm_setjmp (i32.const 0) (i32.const 0) (i32.const 0))
              {before}
              (block $landed (result i32)
                (try_table (result i32) (catch $longjmp $landed) {inside} (i32.const 1)))
              {after})"#
        ))
    };
    let busy = "(loop $busy (br_if $busy (i32.eqz (local.get $n))))";
    let polled = add_polls(&body("", busy, "")).unwrap();
    assert_eq!((polled.polls, polled.outside_setjmp), (1, vec![]));
    for (before, after) in [(busy, ""), ("", busy)] {
        let polled = add_polls(&body(before, "", after)).unwrap();
        assert_eq!((polled.polls, polled.outside_setjmp), (0, vec!["waits".to_string()]));
    }
    // Without any block where a longjmp could land.
    let polled = add_polls(&program(&format!(
        r#"(func $waits (export "f") (param $n i32) (result i32)
          (call $__wasm_setjmp (i32.const 0) (i32.const 0) (i32.const 0)) {busy} (i32.const 1))"#
    )))
    .unwrap();
    assert_eq!((polled.polls, polled.outside_setjmp), (0, vec!["waits".to_string()]));
}

#[test]
fn memory64_programs_have_wide_words() {
    let polled = add_polls(
        &wat::parse_str(
            r#"(module (import "env" "memory" (memory i64 2 2 shared))
              (import "env" "__channel_base" (global (mut i64)))
              (func (export "__kandelo_signal_poll"))
              (func (loop (br 0))))"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(polled.polls, 1);
    let text = wasmprinter::print_bytes(&polled.module).unwrap();
    assert!(text.contains(&format!("i64.load offset={WORD_OFFSET}")), "{text}");
}

#[test]
fn a_program_without_libc_is_refused() {
    for (module, why) in [
        (r#"(module (memory 1) (func (loop (br 0))))"#, "__channel_base"),
        (r#"(module (import "env" "memory" (memory 1)) (import "env" "__channel_base" (global (mut i32))))"#, "__kandelo_signal_poll"),
        (r#"(module (memory 1) (@custom "linking" ""))"#, "relocatable"),
    ] {
        let error = add_polls(&wat::parse_str(module).unwrap()).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
}

#[test]
fn code_offsets_follow_their_instructions() {
    let source = program(r#"(func (export "f") (param i32) (result i32) (loop $l (br_if $l (i32.const 0))) (i32.const 1234567))"#);
    let polled = add_polls(&source).unwrap();
    let constant = |module: &[u8]| {
        let wanted = [0x41, 0x87, 0xad, 0xcb, 0x00];
        module.windows(wanted.len()).position(|bytes| bytes == wanted).unwrap() as u64
    };
    assert_eq!(polled.offsets.translate(constant(&source)), constant(&polled.module));
}

/// Compilers put the body of a function with `setjmp` in a loop, which goes
/// round when a `longjmp` arrives.
#[test]
fn a_loop_that_only_longjmp_repeats_is_not_reported() {
    let body = |after: &str| {
        program(&format!(
            r#"(func $leaves (param i32) (throw $longjmp (i32.const 1)))
            (func $waits (export "f") (param $n i32) (result i32)
              (call $__wasm_setjmp (i32.const 0) (i32.const 0) (i32.const 0))
              (loop $again
                (block $landed (result i32)
                  (if (i32.eqz (local.get $n)) (then (return (i32.const 1))))
                  (try_table (catch $longjmp $landed) (call $leaves (local.get $n)))
                  {after})
                (drop)
                (br $again))
              (unreachable))"#
        ))
    };
    for (after, reported) in [
        ("(return (i32.const 2))", false),
        ("(unreachable)", false),
        // These go round without one.
        ("(br $again)", true),
        ("(i32.const 3)", true),
        ("(br_if $again (local.get $n)) (return (i32.const 2))", true),
        ("(block $b (br_table $b $again (local.get $n))) (return (i32.const 2))", true),
        ("(if (local.get $n) (then (return (i32.const 2)))) (i32.const 3)", true),
        ("(if (local.get $n) (then (return (i32.const 2))) (else (unreachable))) (i32.const 3)", false),
        ("(loop $own (br_if $own (local.get $n))) (return (i32.const 2))", true),
    ] {
        let polled = add_polls(&body(after)).unwrap();
        assert_eq!((polled.polls, polled.outside_setjmp.len()), (0, usize::from(reported)), "{after}");
    }
}
