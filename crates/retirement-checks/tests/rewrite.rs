//! Rewritten modules validate, behave as before while the thread is not
//! retired, and trap promptly once it is.
use retirement_checks::{Base, Plan, Skip};
use std::time::{Duration, Instant};
use kandelo_shared::retirement::{CHECKS_PER_WAIT, IMPORT_CHANNEL, IMPORT_MEMORY, IMPORT_MODULE, WORD_OFFSET};
use wasmtime::{
    Config, Engine, Global, GlobalType, Linker, Module, Mutability, SharedMemory, Store, Trap, Val,
    ValType,
};

const CHANNEL: u32 = 65536;
const ADDRESS: Base = Base::Address {
    channel: CHANNEL as u64,
    memory64: false,
};
const IMPORT: Base = Base::Import { memory64: false };

fn rewrite(wasm: &[u8], base: &Base) -> Result<Vec<u8>, Skip> {
    let plan = Plan::new(wasm, base).unwrap()?;
    let mut out = Vec::new();
    plan.write(wasm, &mut out).unwrap();
    assert_eq!(out.len(), plan.output_length());
    assert_eq!(plan.skipped(), 0);
    wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
        .validate_all(&out)
        .unwrap_or_else(|error| panic!("{error}\n{}", wasmprinter(&out)));
    Ok(out)
}

fn wasmprinter(wasm: &[u8]) -> String {
    format!("{wasm:02x?}")
}

fn program(functions: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
          (import "env" "memory" (memory 1 16 shared))
          (import "env" "__channel_base" (global $channel (mut i32)))
          (table 4 funcref)
          {functions})"#
    ))
    .unwrap()
}

struct Run {
    store: Store<()>,
    memory: SharedMemory,
    instance: wasmtime::Instance,
}

fn start(wasm: &[u8]) -> Run {
    let mut config = Config::new();
    config
        .wasm_threads(true)
        .shared_memory(true)
        .wasm_tail_call(true);
    let engine = Engine::new(&config).unwrap();
    let mut store = Store::new(&engine, ());
    let memory = SharedMemory::new(&engine, wasmtime::MemoryType::shared(1, 16)).unwrap();
    memory.grow(3).unwrap();
    word(&memory, CHANNEL as usize + WORD_OFFSET).store(CHANNEL, SET);
    let mut linker = Linker::new(&engine);
    linker
        .define(&store, "env", "memory", memory.clone())
        .unwrap();
    linker
        .define(&store, IMPORT_MODULE, IMPORT_MEMORY, memory.clone())
        .unwrap();
    for (module, name, mutability) in [
        ("env", "__channel_base", Mutability::Var),
        (IMPORT_MODULE, IMPORT_CHANNEL, Mutability::Const),
    ] {
        let global = Global::new(
            &mut store,
            GlobalType::new(ValType::I32, mutability),
            Val::I32(CHANNEL as i32),
        )
        .unwrap();
        linker.define(&store, module, name, global).unwrap();
    }
    let module = Module::new(&engine, wasm).unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    Run {
        store,
        memory,
        instance,
    }
}

fn word(memory: &SharedMemory, address: usize) -> &std::sync::atomic::AtomicU32 {
    let cell = &memory.data()[address..address + 4];
    // SAFETY: the address is aligned and inside the shared memory.
    unsafe { &*(cell.as_ptr() as *const std::sync::atomic::AtomicU32) }
}

const SET: std::sync::atomic::Ordering = std::sync::atomic::Ordering::SeqCst;

/// Call `name`, retire the thread after it started, and expect it to trap.
fn retire(wasm: &[u8], name: &str) -> Duration {
    let mut run = start(wasm);
    let memory = run.memory.clone();
    let host = std::thread::spawn(move || {
        // The guest says it runs by storing here.
        while word(&memory, 0).load(SET) == 0 {
            std::thread::yield_now();
        }
        word(&memory, CHANNEL as usize + WORD_OFFSET).store(0, SET);
        Instant::now()
    });
    let function = run
        .instance
        .get_typed_func::<(), ()>(&mut run.store, name)
        .unwrap();
    let error = function.call(&mut run.store, ()).unwrap_err();
    assert_eq!(
        error.downcast_ref::<Trap>(),
        Some(&Trap::UnreachableCodeReached),
        "{error}"
    );
    host.join().unwrap().elapsed()
}

const READY: &str = "(i32.atomic.store (i32.const 0) (i32.const 1))";

#[test]
fn a_retired_thread_leaves_loops_and_endless_calls() {
    let wasm = program(&format!(
        r#"
        (type $void (func))
        (elem (i32.const 0) $indirect_tail $a $b)
        (func (export "loop") {READY} (loop $l (br $l)))
        (func (export "nested") (local i32 i64) {READY}
          (loop $outer (block (loop $inner (br_if $inner (i32.eqz (i32.const 0))))) (br $outer)))
        (func $tail (export "tail") {READY} (return_call $tail))
        (func $a (export "mutual") {READY} (return_call $b))
        (func $b (return_call $a))
        (func $indirect_tail (export "indirect") {READY}
          (return_call_indirect (type $void) (i32.const 0)))
        (func $fib (param i32) (result i32)
          (if (result i32) (i32.lt_u (local.get 0) (i32.const 2)) (then (i32.const 1))
            (else (i32.add (call $fib (i32.sub (local.get 0) (i32.const 1)))
                           (call $fib (i32.sub (local.get 0) (i32.const 2)))))))
        (func (export "recursion") {READY} (drop (call $fib (i32.const 200))))
        (type $unary (func (param i32) (result i32)))
        (func $fib2 (param i32) (result i32)
          (if (result i32) (i32.lt_u (local.get 0) (i32.const 2)) (then (i32.const 1))
            (else (i32.add
              (call_indirect (type $unary) (i32.sub (local.get 0) (i32.const 1)) (i32.const 3))
              (call_indirect (type $unary) (i32.sub (local.get 0) (i32.const 2)) (i32.const 3))))))
        (elem (i32.const 3) $fib2)
        (func (export "indirect_recursion") {READY} (drop (call $fib2 (i32.const 200))))
        (func $both (param i32) (local $twice i32)
          (if (i32.eqz (local.get 0)) (then (return)))
          (loop $l (call $both (i32.sub (local.get 0) (i32.const 1)))
            (br_if $l (local.tee $twice (i32.eqz (local.get $twice))))))
        (func (export "recursion_in_loop") {READY} (call $both (i32.const 200)))
        (func (export "after_loop") (local i32) {READY}
          (loop $l (br_if $l (i32.lt_u (local.tee 0 (i32.add (local.get 0) (i32.const 1))) (i32.const 9))))
          (block (loop $l (br $l))))
        "#
    ));
    for base in [Base::ChannelGlobal, ADDRESS] {
        let out = rewrite(&wasm, &base).unwrap();
        for name in [
            "loop",
            "nested",
            "tail",
            "mutual",
            "indirect",
            "recursion",
            "indirect_recursion",
            "recursion_in_loop",
            "after_loop",
        ] {
            retire(&out, name);
        }
    }
}

/// The rewritten functions' instructions, without the final `end`.
fn instructions(wasm: &[u8]) -> Vec<Vec<String>> {
    let mut functions = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        if let wasmparser::Payload::CodeSectionEntry(body) = payload.unwrap() {
            let mut all: Vec<_> = body
                .get_operators_reader()
                .unwrap()
                .into_iter()
                .map(|op| format!("{:?}", op.unwrap()))
                .collect();
            all.pop();
            functions.push(all);
        }
    }
    functions
}

/// No engine test here can show this: whether an engine moves the load is
/// its own choice (`write_loop_check`).
#[test]
fn each_check_in_a_loop_loads_from_the_address_the_last_one_loaded() {
    let wasm = program("(func (local i64) (loop $a (loop $b (br_if $a (i32.const 0)))) (loop))");
    let load = format!("offset: {WORD_OFFSET}, memory: 0");
    for base in [Base::ChannelGlobal, ADDRESS] {
        let out = instructions(&rewrite(&wasm, &base).unwrap()).remove(0);
        let check = |at: usize| {
            assert!(out[at].starts_with("Loop"), "{out:#?}");
            assert_eq!(out[at + 1], "LocalGet { local_index: 1 }");
            assert!(out[at + 2].starts_with("I32Load {") && out[at + 2].contains(&load));
            assert_eq!(out[at + 3], "LocalTee { local_index: 1 }");
            assert_eq!(out[at + 4], "I32Eqz");
            assert!(out[at + 5].starts_with("If") && out[at + 6] == "Unreachable");
            assert!(waits(&out[at + 8..at + 8 + COUNT]), "{out:#?}");
        };
        // The channel is read before each outermost loop, not in one.
        assert_eq!(out[1], "LocalSet { local_index: 1 }");
        check(2);
        check(10 + COUNT);
        let sets = out.iter().filter(|op| op.starts_with("LocalSet")).count();
        assert_eq!(sets, 2);
        check(out.len() - 9 - COUNT);
    }
}

/// How many instructions count a check and now and then wait for no time.
const COUNT: usize = 16;

fn waits(ops: &[String]) -> bool {
    let names: Vec<_> = ops.iter().map(|op| op.split(' ').next().unwrap()).collect();
    names
        == [
            "GlobalGet",
            "I32Const",
            "I32Add",
            "GlobalSet",
            "GlobalGet",
            "I32Const",
            "I32And",
            "I32Eqz",
            "If",
            "I32Const",
            "I32Const",
            "I32Load",
            "I64Const",
            "MemoryAtomicWait32",
            "Drop",
            "End",
        ]
        && ops[5] == format!("I32Const {{ value: {} }}", CHECKS_PER_WAIT - 1)
        && ops[12] == "I64Const { value: 0 }"
}

#[test]
fn only_calls_that_may_close_a_cycle_outside_loops_are_checked() {
    let wasm = program(
        r#"
        (type $void (func))
        (func $leaf)
        (func $once (call $leaf) (call $later))
        (func $later (call $leaf))
        (func $self (call $self))
        (func $tail (return_call $tail))
        (func $table (call_indirect (type $void) (i32.const 0)))
        (func $table_in_loop (loop (call_indirect (type $void) (i32.const 0)) (call $table_in_loop)))
        "#,
    );
    let out = instructions(&rewrite(&wasm, &Base::ChannelGlobal).unwrap());
    let count = |function: usize, op: &str| {
        let ops = out[function].iter();
        ops.filter(|text| text.split(' ').next() == Some(op))
            .count()
    };
    for function in 0..out.len() {
        let expected = usize::from(function >= 3);
        assert_eq!(count(function, "Unreachable"), expected, "{function}");
        // A tail call may become a loop, where an ordinary load could move.
        let atomic = usize::from(function == 4);
        assert_eq!(count(function, "I32AtomicLoad"), atomic, "{function}");
        // One more load is of the word that the thread waits on.
        assert_eq!(
            count(function, "I32Load"),
            2 * expected - atomic,
            "{function}"
        );
        assert_eq!(
            count(function, "MemoryAtomicWait32"),
            expected,
            "{function}"
        );
    }
}

#[test]
fn a_side_module_checks_its_calls_to_other_modules() {
    let wat = |dylink: &str| {
        wat::parse_str(format!(
            r#"(module {dylink} (import "env" "memory" (memory 1 16 shared))
              (import "env" "other" (func $other)) (func (call $other)))"#
        ))
        .unwrap()
    };
    assert_eq!(rewrite(&wat(""), &ADDRESS), Err(Skip::Nothing));
    let out = rewrite(&wat(r#"(@custom "dylink.0" "")"#), &ADDRESS).unwrap();
    assert!(instructions(&out)[0].contains(&"Unreachable".to_string()));
}

/// A host that forgets to store the address finds out at once.
#[test]
fn a_channel_without_its_address_traps() {
    let out = rewrite(
        &program(r#"(func (export "f") (loop))"#),
        &Base::ChannelGlobal,
    )
    .unwrap();
    for (stored, runs) in [(CHANNEL, true), (0, false)] {
        let mut run = start(&out);
        word(&run.memory, CHANNEL as usize + WORD_OFFSET).store(stored, SET);
        let f = run
            .instance
            .get_typed_func::<(), ()>(&mut run.store, "f")
            .unwrap();
        assert_eq!(f.call(&mut run.store, ()).is_ok(), runs);
    }
}

#[test]
fn a_retired_thread_leaves_atomic_waits() {
    let wasm = program(&format!(
        r#"
        (func (export "wait32") {READY}
          (drop (memory.atomic.wait32 offset=8 (i32.const 0) (i32.const 0) (i64.const -1))))
        (func (export "wait64") {READY}
          (drop (memory.atomic.wait64 offset=16 (i32.const 0) (i64.const 0) (i64.const -1))))
        (func (export "in_loop") {READY}
          (loop $l (drop (memory.atomic.wait32 offset=8 (i32.const 0) (i32.const 0) (i64.const -1))) (br $l)))
        (func (export "long") {READY}
          (drop (memory.atomic.wait32 offset=8 (i32.const 0) (i32.const 0) (i64.const 0x7fffffffffffffff))))
        "#
    ));
    let out = rewrite(&wasm, &Base::ChannelGlobal).unwrap();
    for name in ["wait32", "wait64", "in_loop", "long"] {
        // No notification is sent: the thread looks again by itself.
        assert!(retire(&out, name) < Duration::from_secs(5));
    }
}

#[test]
fn waits_keep_their_results() {
    let wasm = program(
        r#"
        (func (export "wait32") (param i32 i64) (result i32)
          (memory.atomic.wait32 offset=8 (i32.const 0) (local.get 0) (local.get 1)))
        (func (export "wait64") (param i64 i64) (result i32)
          (memory.atomic.wait64 offset=16 (i32.const 0) (local.get 0) (local.get 1)))
        "#,
    );
    let mut run = start(&rewrite(&wasm, &Base::ChannelGlobal).unwrap());
    let wait32 = run
        .instance
        .get_typed_func::<(i32, i64), i32>(&mut run.store, "wait32")
        .unwrap();
    let wait64 = run
        .instance
        .get_typed_func::<(i64, i64), i32>(&mut run.store, "wait64")
        .unwrap();
    // The value differs.
    assert_eq!(wait32.call(&mut run.store, (7, -1)).unwrap(), 1);
    assert_eq!(wait64.call(&mut run.store, (7, -1)).unwrap(), 1);
    // Timeouts shorter and longer than a slice.
    for timeout in [0, 5_000_000, 250_000_000] {
        let begin = Instant::now();
        assert_eq!(wait32.call(&mut run.store, (0, timeout)).unwrap(), 2);
        assert!(begin.elapsed() >= Duration::from_nanos(timeout as u64));
        assert_eq!(wait64.call(&mut run.store, (0, timeout)).unwrap(), 2);
    }
    // A wake after more than one slice.
    let memory = run.memory.clone();
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        while memory.atomic_notify(8, 1).unwrap() == 0 {
            std::thread::yield_now();
        }
    });
    assert_eq!(wait32.call(&mut run.store, (0, -1)).unwrap(), 0);
    waker.join().unwrap();
}

#[test]
fn a_running_program_computes_the_same() {
    let source = r#"
        (func $collatz (export "run") (param i32) (result i32) (local $steps i32)
          (loop $next (result i32)
            (if (result i32) (i32.le_u (local.get 0) (i32.const 1))
              (then (local.get $steps))
              (else
                (local.set $steps (i32.add (local.get $steps) (i32.const 1)))
                (local.set 0 (if (result i32) (i32.and (local.get 0) (i32.const 1))
                  (then (i32.add (i32.mul (local.get 0) (i32.const 3)) (i32.const 1)))
                  (else (i32.shr_u (local.get 0) (i32.const 1)))))
                (br $next)))))"#;
    let wasm = program(source);
    let expected = start(&wasm);
    let changed = start(&rewrite(&wasm, &Base::ChannelGlobal).unwrap());
    let call = |mut run: Run| {
        let f = run
            .instance
            .get_typed_func::<i32, i32>(&mut run.store, "run")
            .unwrap();
        (1..500)
            .map(|n| f.call(&mut run.store, n).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(call(expected), call(changed));
}

#[test]
fn a_new_import_serves_a_module_without_globals_of_its_own() {
    let wasm = wat::parse_str(format!(
        r#"(module
          (import "env" "memory" (memory 1 16 shared))
          (import "env" "__channel_base" (global $other (mut i32)))
          (func (export "loop") (global.set $other (i32.const 5)) {READY} (loop $l (br $l))))"#
    ))
    .unwrap();
    retire(&rewrite(&wasm, &IMPORT).unwrap(), "loop");
}

/// The import takes the first own global's index, and that one moves.
#[test]
fn an_imported_channel_leaves_the_modules_own_globals_working() {
    let module = |globals: &str, more: &str| {
        wat::parse_str(format!(
            r#"(module
              (import "env" "memory" (memory 1 16 shared))
              (import "env" "__channel_base" (global $other (mut i32)))
              {globals}
              (func (export "loop") {READY} (loop $l (br $l)))
              {more})"#
        ))
        .unwrap()
    };
    // Without a check of its own, a function still names the moved global.
    let count = r#"
        (export "first" (global $first)) (export "last" (global $last)) (export "again" (global $first))
        (elem (table 0) (i32.const 0) func $count) (table 1 funcref)
        (data (i32.const 8) "x") (data "passive")
        (func $count (export "count") (result i32)
          (global.set $first (i32.add (global.get $first) (i32.const 1)))
          (i32.add (i32.mul (global.get $first) (i32.const 100)) (global.get $last)))"#;
    for (globals, first, last) in [
        (
            "(global $first (mut i32) (i32.const 4)) (global (mut i64) (i64.const 9)) (global $last i32 (i32.const 7))",
            4,
            7,
        ),
        (
            "(global $first (mut i32) (i32.const 4)) (global $last i32 (i32.const 7))",
            4,
            7,
        ),
    ] {
        let out = rewrite(&module(globals, count), &IMPORT).unwrap();
        let mut run = start(&out);
        let count = run
            .instance
            .get_typed_func::<(), i32>(&mut run.store, "count")
            .unwrap();
        assert_eq!(
            count.call(&mut run.store, ()).unwrap(),
            (first + 1) * 100 + last
        );
        for (name, value) in [("first", first + 1), ("again", first + 1), ("last", last)] {
            let global = run.instance.get_global(&mut run.store, name).unwrap();
            assert_eq!(global.get(&mut run.store).i32(), Some(value), "{name}");
        }
        retire(&out, "loop");
    }
    // An index that takes two bytes where it took one.
    let many = "(global $first (mut i32) (i32.const 4))".to_string()
        + &"(global i32 (i32.const 0))".repeat(200)
        + "(global $last i32 (i32.const 7))";
    let mut run = start(&rewrite(&module(&many, count), &IMPORT).unwrap());
    let count = run
        .instance
        .get_typed_func::<(), i32>(&mut run.store, "count")
        .unwrap();
    assert_eq!(count.call(&mut run.store, ()).unwrap(), 507);

    let refused = module(
        "(global $first i32 (i32.const 4)) (global i32 (global.get $first))",
        "",
    );
    assert!(Plan::new(refused.as_slice(), &IMPORT).is_err());
}

#[test]
fn a_module_without_a_memory_imports_it() {
    let ready = "(func (export \"loop\") (call $ready) (loop $l (br $l)))";
    for (imports, bases) in [
        // The memory joins an Import section, or needs a new one.
        (
            "(import \"env\" \"ready\" (func $ready))",
            [ADDRESS, IMPORT],
        ),
        ("(func $ready)", [ADDRESS, IMPORT]),
    ] {
        let wasm = wat::parse_str(format!("(module {imports} {ready})")).unwrap();
        for base in bases {
            let out = rewrite(&wasm, &base).unwrap();
            if !imports.starts_with("(import") {
                let mut run = start(&out);
                word(&run.memory, CHANNEL as usize + WORD_OFFSET).store(0, SET);
                let run_loop = run
                    .instance
                    .get_typed_func::<(), ()>(&mut run.store, "loop")
                    .unwrap();
                assert!(run_loop.call(&mut run.store, ()).is_err());
            }
        }
        assert_eq!(
            rewrite(&wasm, &Base::ChannelGlobal),
            Err(Skip::NoChannelBase)
        );
        for base in [
            Base::Address {
                channel: 1 << 33,
                memory64: true,
            },
            Base::Import { memory64: true },
        ] {
            rewrite(&wasm, &base).unwrap();
        }
    }
}

#[test]
fn memory64_programs_use_their_pointer_width() {
    let wasm = wat::parse_str(
        r#"(module
          (import "env" "memory" (memory i64 1 16 shared))
          (import "env" "__channel_base" (global (mut i64)))
          (func $f (loop $l (br $l)) (call $f) (return_call $f))
          (func (drop (memory.atomic.wait32 (i64.const 8) (i32.const 0) (i64.const -1)))))"#,
    )
    .unwrap();
    // `rewrite` validates the result.
    rewrite(&wasm, &Base::ChannelGlobal).unwrap();
    rewrite(
        &wasm,
        &Base::Address {
            channel: 1 << 33,
            memory64: true,
        },
    )
    .unwrap();
}

#[test]
fn modules_that_need_nothing_are_left_alone() {
    let skip = |wat: &str| rewrite(&wat::parse_str(wat).unwrap(), &Base::ChannelGlobal);
    assert_eq!(
        skip(r#"(module (import "env" "memory" (memory 1 1 shared)) (func (loop)))"#),
        Err(Skip::NoChannelBase)
    );
    assert_eq!(skip("(module)"), Err(Skip::Nothing));
    assert_eq!(
        rewrite(&program("(func (nop))"), &Base::ChannelGlobal),
        Err(Skip::Nothing)
    );
}

/// A program in a memory group has safe points already. It only counts them,
/// whatever its host asked for and wherever its name for the group is.
#[test]
fn a_program_in_a_memory_group_only_waits() {
    let by_import = r#"(module (import "kandelo.memory-group.v3" "memory" (memory 1 2 shared))
        (import "env" "__channel_base" (global (mut i32)))
        (global $own (mut i32) (i32.const 3))
        (func $f (export "f") (result i32)
          (loop $l (br_if $l (i32.const 0))) (if (i32.const 0) (then (drop (call $f))))
          (drop (memory.atomic.wait32 (i32.const 8) (i32.const 1) (i64.const -1)))
          (global.get $own)))"#;
    let section = kandelo_program_abi::program_extensions::memory_group_v3::SECTION;
    let by_section = by_import
        .replace("kandelo.memory-group.v3", "env")
        .replacen(
            "(global.get $own)))",
            &format!("(global.get $own)) (@custom \"{section}\" (after last) \"\"))"),
            1,
        );
    for module in [by_import, &by_section] {
        let wasm = wat::parse_str(module).unwrap();
        for base in [Base::ChannelGlobal, ADDRESS, IMPORT, Base::Grouped] {
            let out = rewrite(&wasm, &base).unwrap();
            let ops = &instructions(&out)[0];
            assert!(!ops.contains(&"Unreachable".to_string()));
            let waits = ops.iter().filter(|op| op.starts_with("MemoryAtomicWait32"));
            // Before the loop, before the call, and the program's own.
            assert_eq!(waits.count(), 3);
            assert!(
                !out.windows(IMPORT_MODULE.len())
                    .any(|name| name == IMPORT_MODULE.as_bytes())
            );
        }
    }
    // Code that a host made for such a program does not name its group.
    let made = wat::parse_str(
        r#"(module (import "program" "memory" (memory 1 2 shared)) (func (loop $l (br $l))))"#,
    );
    let out = rewrite(&made.unwrap(), &Base::Grouped).unwrap();
    assert!(!instructions(&out)[0].contains(&"Unreachable".to_string()));
}

/// The waits change nothing for a thread that nobody retires, however often
/// it comes to one. Its own globals keep their places before the counter.
#[test]
fn a_program_goes_on_after_its_waits() {
    let rounds = 5 * CHECKS_PER_WAIT + 7;
    for globals in [
        "",
        "(global $own (export \"own\") (mut i32) (i32.const 40))",
    ] {
        let own = if globals.is_empty() {
            "(i32.const 0)"
        } else {
            "(global.get $own)"
        };
        let wasm = program(&format!(
            r#"{globals}
            (func (export "loop") (result i32) (local i32)
              (loop $l (br_if $l (i32.lt_u
                (local.tee 0 (i32.add (local.get 0) (i32.const 1))) (i32.const {rounds}))))
              (i32.add (local.get 0) {own}))
            (func $down (param i32) (result i32)
              (if (result i32) (i32.eqz (local.get 0)) (then {own})
                (else (return_call $down (i32.sub (local.get 0) (i32.const 1))))))
            (func (export "tail") (result i32) (call $down (i32.const {rounds})))"#
        ));
        for base in [Base::ChannelGlobal, ADDRESS, IMPORT] {
            let mut run = start(&rewrite(&wasm, &base).unwrap());
            let own = if globals.is_empty() { 0 } else { 40 };
            for (name, result) in [("loop", rounds as i32 + own), ("tail", own)] {
                let f = run
                    .instance
                    .get_typed_func::<(), i32>(&mut run.store, name)
                    .unwrap();
                assert_eq!(f.call(&mut run.store, ()).unwrap(), result, "{name}");
            }
        }
    }
}

#[test]
fn a_module_whose_memory_is_not_shared_is_refused() {
    let wasm = wat::parse_str(
        r#"(module (import "env" "memory" (memory 1))
          (import "env" "__channel_base" (global (mut i32))) (func (loop)))"#,
    )
    .unwrap();
    assert!(Plan::new(wasm.as_slice(), &Base::ChannelGlobal).is_err());
}

#[test]
fn only_compilation_hints_are_dropped_outside_the_code() {
    let mut wasm = program("(func (export \"f\") (loop))");
    let custom = |name: &str, data: &[u8]| {
        let mut section = vec![0, (1 + name.len() + data.len()) as u8, name.len() as u8];
        section.extend_from_slice(name.as_bytes());
        section.extend_from_slice(data);
        section
    };
    // Before the code: right after the header.
    let hint = custom("metadata.code.branch_hint", &[0]);
    let kept = custom("producers-like", &[1, 2, 3]);
    wasm.splice(8..8, hint.iter().chain(&kept).copied());
    wasm.extend(custom("after", &[9]));
    let out = rewrite(&wasm, &Base::ChannelGlobal).unwrap();
    let contains = |needle: &[u8]| out.windows(needle.len()).any(|bytes| bytes == needle);
    assert!(!contains(&hint));
    assert!(contains(&kept) && contains(&custom("after", &[9])));
}

#[test]
fn malformed_modules_are_refused_without_panicking() {
    let wasm = program(
        "(global $g (export \"g\") (mut i32) (i32.const 1)) (data (i32.const 0) \"x\")
         (func (export \"f\") (local i32) (global.set $g (i32.const 2)) (loop (br 0)) (call 0))",
    );
    for length in 0..wasm.len() {
        let _ = Plan::new(&wasm[..length], &Base::ChannelGlobal);
    }
    for at in 8..wasm.len() {
        for value in [0, 0x7f, 0x80, 0xff, wasm[at].wrapping_add(1)] {
            let mut changed = wasm.clone();
            changed[at] = value;
            for base in [Base::ChannelGlobal, IMPORT] {
                if let Ok(Ok(plan)) = Plan::new(changed.as_slice(), &base) {
                    let mut out = Vec::new();
                    plan.write(changed.as_slice(), &mut out).unwrap();
                }
            }
        }
    }
}
