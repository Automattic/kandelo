//! Resume on-demand captures through generated code under Wasmtime and
//! compare with the uninstrumented program.
//!
//! Each scenario gives `kernel_fork` a schedule: return a value, or start an
//! unwind. A capture is resumed in a fresh instance that holds a copy of the
//! capturing instance's memory, the way a fork child does. Generated code
//! must produce the same results, memory effects and shadow-stack balance as
//! the uninstrumented program given the same fork results, and a fork taken
//! from inside generated code must save the same frames as the shipped body
//! saves at that point.
use std::ffi::OsStr;

use fork_instrument::{Options, ResumeMode, pipeline};
use fork_resume::{Program, Site};
use wasm_posix_program_abi::abi;
use wasm_posix_program_abi::program_extensions::fork_resume_v1;
use wasmtime::{
    Caller, Config, Engine, Error, Extern, ExternType, Func, FuncType, Global, GlobalType,
    Instance, Memory, Module, Mutability, Ref, Result, Store, Table, Tag, Val, ValType, bail,
    ensure, error::Context, format_err,
};

const ROOT: i32 = 0x1_0000;
/// Where the test hands out linked frame nodes.
const NODES: u32 = 0x3_0000;
const NODE_HEADER: u32 = abi::WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET;
const SP_INIT: i32 = 0x8000;
const RESULT_ADDR: usize = 512;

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

#[derive(Clone, Copy, Debug)]
enum Fork {
    Return(i32),
    Unwind,
}

#[derive(Default)]
struct Host {
    schedule: Vec<Fork>,
    forks: usize,
    /// Reserved frames in reservation order (innermost first): payload, size.
    frames: Vec<(u32, u32)>,
    commits: usize,
    next_node: u32,
    /// The last node reserved, which the next one links to, as the host's
    /// linked frame chain does.
    last_node: u32,
    leaf: i32,
    /// Finished reference vectors, by ordinal, and ones being built.
    vectors: Vec<Vec<i32>>,
    building: Vec<Vec<i32>>,
    /// The program instance. Host imports look exports up here, not on the
    /// caller: generated code calls some imports directly.
    program: Option<Instance>,
}

fn engine() -> Engine {
    let mut config = Config::new();
    config.wasm_exceptions(true);
    config.wasm_function_references(true);
    config.wasm_gc(true);
    Engine::new(&config).expect("engine")
}

fn zero(ty: &ValType) -> Val {
    match ty {
        ValType::I32 => Val::I32(0),
        ValType::I64 => Val::I64(0),
        ValType::F32 => Val::F32(0),
        ValType::F64 => Val::F64(0),
        ValType::V128 => Val::V128(0u128.into()),
        ValType::Ref(r) => Val::null_ref(r.heap_type()),
    }
}

fn call_export(caller: &mut Caller<'_, Host>, name: &str, args: &[Val]) -> Result<()> {
    let func = program_export(caller, name)?
        .into_func()
        .with_context(|| format!("{name} is not a function"))?;
    func.call(&mut *caller, args, &mut [])
}

fn program_export(caller: &mut Caller<'_, Host>, name: &str) -> Result<Extern> {
    let program = caller
        .data()
        .program
        .context("program is not instantiated")?;
    program
        .get_export(&mut *caller, name)
        .with_context(|| format!("program does not export {name}"))
}

/// Which function a reference denotes. WHY: Wasmtime gives each instance
/// that imports a function its own `VMFuncRef` copy, so a `ref.func` of an
/// import in generated code and the program's catalog entry for the same
/// function have different raw pointers. A copy keeps the callee's entry
/// point and instance context (`array_call` at offset 0 and `vmctx` at
/// offset 24 of Wasmtime 48's `VMFuncRef`); compare those.
fn function_identity(caller: &mut Caller<'_, Host>, func: &Func) -> (usize, usize) {
    let raw = func.to_raw(&mut *caller).cast::<usize>();
    // SAFETY: `raw` points at a live `VMFuncRef` owned by this store, which
    // is at least four words long.
    unsafe { (raw.read(), raw.add(3).read()) }
}

fn catalog(caller: &mut Caller<'_, Host>) -> Result<Table> {
    program_export(caller, fork_instrument::FUNCTION_CATALOG_EXPORT)?
        .into_table()
        .context("function catalog is not a table")
}

fn host_function(store: &mut Store<Host>, module: &str, name: &str, ty: FuncType) -> Func {
    let module = module.to_string();
    let name = name.to_string();
    Func::new(
        &mut *store,
        ty.clone(),
        move |mut caller, params, results| {
            match (module.as_str(), name.as_str()) {
                ("kernel", "kernel_fork") => {
                    let host = caller.data_mut();
                    let action = *host
                        .schedule
                        .get(host.forks)
                        .context("fork beyond the schedule")?;
                    host.forks += 1;
                    results[0] = Val::I32(match action {
                        Fork::Return(value) => value,
                        Fork::Unwind => {
                            call_export(
                                &mut caller,
                                abi::WPK_FORK_EXPORT_UNWIND_BEGIN,
                                &[Val::I32(ROOT)],
                            )?;
                            0
                        }
                    });
                }
                (fork_resume_v1::MODULE, fork_resume_v1::FRAME_RESERVE) => {
                    let size = params[0].unwrap_i32() as u32;
                    let host = caller.data_mut();
                    let node = host.next_node;
                    let payload = node + NODE_HEADER;
                    let previous = host.last_node;
                    host.next_node += (NODE_HEADER + size + 15) & !15;
                    host.last_node = node;
                    host.frames.push((payload, size));
                    results[0] = Val::I32(payload as i32);
                    // Hand out zeroed storage, so frames compare only the bytes
                    // the program wrote; a resumed instance inherits the earlier
                    // capture's frames.
                    let memory = program_export(&mut caller, "memory")?
                        .into_memory()
                        .context("memory export is not a memory")?;
                    let data = memory.data_mut(&mut caller);
                    data[node as usize..(payload + size) as usize].fill(0);
                    let link = (node + abi::WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET) as usize;
                    data[link..link + 4].copy_from_slice(&previous.to_le_bytes());
                }
                (fork_resume_v1::MODULE, fork_resume_v1::FRAME_COMMIT) => {
                    caller.data_mut().commits += 1
                }
                // A minimal reference vector and funcref codec: functions are
                // encoded by their position in the program's function catalog.
                ("env", "__wpk_fork_ref_vector_begin") => {
                    let host = caller.data_mut();
                    host.building.push(Vec::new());
                    results[0] = Val::I32(host.building.len() as i32 - 1);
                }
                ("env", "__wpk_fork_ref_vector_append") => {
                    let handle = params[0].unwrap_i32() as usize;
                    let value = params[1].unwrap_i32();
                    caller.data_mut().building[handle].push(value);
                }
                ("env", "__wpk_fork_ref_vector_finish") => {
                    let handle = params[0].unwrap_i32() as usize;
                    let host = caller.data_mut();
                    let vector = std::mem::take(&mut host.building[handle]);
                    host.vectors.push(vector);
                    results[0] = Val::I32(host.vectors.len() as i32 - 1);
                }
                ("env", "__wpk_fork_ref_vector_get") => {
                    let vector = params[0].unwrap_i32() as usize;
                    let position = params[1].unwrap_i32() as usize;
                    results[0] = Val::I32(
                        *caller
                            .data()
                            .vectors
                            .get(vector)
                            .and_then(|v| v.get(position))
                            .context("reference vector entry out of range")?,
                    );
                }
                ("env", "__wpk_fork_ref_encode_funcref") => {
                    let catalog = catalog(&mut caller)?;
                    results[0] = Val::I32(match params[0].unwrap_funcref() {
                        None => -1,
                        Some(func) => {
                            let identity = function_identity(&mut caller, func);
                            let size = catalog.size(&caller);
                            let mut found = None;
                            for index in 0..size {
                                let entry =
                                    catalog.get(&mut caller, index).context("catalog entry")?;
                                if let Some(Some(entry)) = entry.as_func() {
                                    if function_identity(&mut caller, entry) == identity {
                                        found = Some(index as i32);
                                        break;
                                    }
                                }
                            }
                            found.context("funcref is not in the function catalog")?
                        }
                    });
                }
                ("env", "__wpk_fork_ref_decode_funcref") => {
                    let index = params[0].unwrap_i32();
                    results[0] = if index < 0 {
                        Val::FuncRef(None)
                    } else {
                        let catalog = catalog(&mut caller)?;
                        let entry = catalog
                            .get(&mut caller, index as u64)
                            .context("catalog entry")?;
                        Val::FuncRef(entry.as_func().flatten().copied())
                    };
                }
                _ => {
                    for (result, ty) in results.iter_mut().zip(ty.results()) {
                        *result = zero(&ty);
                    }
                }
            }
            Ok(())
        },
    )
}

/// Instantiate `module` with host imports for everything it imports.
fn instantiate(store: &mut Store<Host>, module: &Module) -> Result<Instance> {
    let mut imports = Vec::new();
    for import in module.imports() {
        // An on-demand program reads no frame back: it imports frame storage
        // from `kandelo.fork-resume.v1` and none of the replay imports.
        ensure!(
            !matches!(
                (import.module(), import.name()),
                (
                    "env",
                    abi::WPK_FORK_FRAME_IMPORT_RESERVE
                        | abi::WPK_FORK_FRAME_IMPORT_COMMIT
                        | abi::WPK_FORK_FRAME_IMPORT_NEXT
                        | abi::WPK_FORK_FRAME_IMPORT_PEEK
                ) | (_, "__kandelo_fork_resume_peek_v1")
            ),
            "on-demand program imports the replay import {}.{}",
            import.module(),
            import.name()
        );
        imports.push(match import.ty() {
            ExternType::Func(ty) => host_function(store, import.module(), import.name(), ty).into(),
            ExternType::Tag(ty) => Tag::new(&mut *store, &ty)?.into(),
            ExternType::Global(ty) => {
                let value = zero(ty.content());
                Global::new(&mut *store, ty, value)?.into()
            }
            ExternType::Table(ty) => {
                let element = Ref::null(ty.element().heap_type());
                Table::new(&mut *store, ty, element)?.into()
            }
            ExternType::Memory(ty) => Memory::new(&mut *store, ty)?.into(),
        });
    }
    let instance = Instance::new(&mut *store, module, &imports)?;
    store.data_mut().program = Some(instance);
    Ok(instance)
}

fn new_store(engine: &Engine, schedule: &[Fork]) -> Store<Host> {
    Store::new(
        engine,
        Host {
            schedule: schedule.to_vec(),
            next_node: NODES,
            // Ordinal zero stays unused, so a frame without references
            // (zero at payload offset 12) never names a vector.
            vectors: vec![Vec::new()],
            ..Default::default()
        },
    )
}

fn memory(store: &mut Store<Host>, instance: Instance) -> Memory {
    instance.get_memory(&mut *store, "memory").expect("memory")
}

fn stack_pointer(store: &mut Store<Host>, instance: Instance) -> i32 {
    instance
        .get_global(&mut *store, "__stack_pointer")
        .expect("stack pointer")
        .get(&mut *store)
        .unwrap_i32()
}

fn fork_state(store: &mut Store<Host>, instance: Instance) -> Result<i32> {
    instance
        .get_typed_func::<(), i32>(&mut *store, abi::WPK_FORK_EXPORT_STATE)?
        .call(&mut *store, ())
}

/// What a run returns and leaves behind.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    result: i32,
    stored: i32,
    stack_pointer: i32,
}

fn outcome(store: &mut Store<Host>, instance: Instance, result: i32) -> Outcome {
    let memory = memory(store, instance);
    let bytes = &memory.data(&*store)[RESULT_ADDR..RESULT_ADDR + 4];
    Outcome {
        result,
        stored: i32::from_le_bytes(bytes.try_into().unwrap()),
        stack_pointer: stack_pointer(store, instance),
    }
}

/// The uninstrumented program with every fork returning the given values.
fn reference(engine: &Engine, input: &[u8], results: &[i32]) -> Result<Outcome> {
    let schedule: Vec<Fork> = results.iter().map(|&r| Fork::Return(r)).collect();
    let mut store = new_store(engine, &schedule);
    let module = Module::new(engine, input)?;
    let instance = instantiate(&mut store, &module)?;
    let result = instance
        .get_typed_func::<(), i32>(&mut store, "run")?
        .call(&mut store, ())?;
    ensure!(
        store.data().forks == results.len(),
        "reference run forked an unexpected number of times"
    );
    Ok(outcome(&mut store, instance, result))
}

fn instrument(input: &[u8]) -> Result<Vec<u8>> {
    let options = Options {
        resume: ResumeMode::OnDemand,
        ..Default::default()
    };
    let artifact = pipeline::run(
        input,
        &options,
        pipeline::Settings {
            optimize: "none",
            wasm_opt: OsStr::new("wasm-opt"),
            keep_names: false,
            debug_map: false,
            debug_map_if_present: false,
            output_bytes: 1 << 30,
            original: None,
            require_facts: false,
        },
    )
    .map_err(Error::from_anyhow)?;
    Ok(artifact.bytes().to_vec())
}

/// A finished unwind: the capturing instance's memory and its frames,
/// outermost first, as (payload, size).
struct Capture {
    memory: Vec<u8>,
    frames: Vec<(u32, u32)>,
    vectors: Vec<Vec<i32>>,
    /// Vectors from `first_vector` on were made by this capture.
    first_vector: usize,
}

impl Capture {
    fn sites(&self) -> Vec<Site> {
        self.frames
            .iter()
            .map(|&(payload, _)| {
                let at = |offset: u32| {
                    let start = (payload + offset) as usize;
                    u32::from_le_bytes(self.memory[start..start + 4].try_into().unwrap())
                };
                Site {
                    program: 0,
                    ordinal: at(0),
                    call: at(4),
                }
            })
            .collect()
    }
    /// Each frame's payload, with a reference-vector ordinal made by this
    /// capture replaced by the vector's contents, so captures made in
    /// different instances compare equal.
    fn payloads(&self) -> Vec<(Vec<u8>, Option<Vec<i32>>)> {
        self.frames
            .iter()
            .map(|&(payload, size)| {
                let mut bytes = self.memory[payload as usize..(payload + size) as usize].to_vec();
                let ordinal = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
                let vector =
                    (ordinal >= self.first_vector && ordinal < self.vectors.len()).then(|| {
                        bytes[12..16].fill(0xff);
                        self.vectors[ordinal].clone()
                    });
                (bytes, vector)
            })
            .collect()
    }
}

/// Finish an unwind that `run` started, or fail if it returned normally.
fn finish_unwind(
    store: &mut Store<Host>,
    instance: Instance,
    run: Result<()>,
    first_vector: usize,
) -> Result<Capture> {
    let error = match run {
        Ok(()) => bail!("run returned instead of unwinding"),
        Err(error) => error,
    };
    ensure!(
        error.downcast_ref::<wasmtime::ThrownException>().is_some(),
        "fork did not unwind: {error:?}"
    );
    ensure!(
        fork_state(store, instance)? == 1,
        "fork state is not unwinding"
    );
    ensure!(
        store.data().commits == store.data().frames.len(),
        "unwind left reserved frames uncommitted"
    );
    instance
        .get_typed_func::<(), ()>(&mut *store, abi::WPK_FORK_EXPORT_UNWIND_END)?
        .call(&mut *store, ())?;
    let memory = memory(store, instance).data(&*store).to_vec();
    let mut frames = std::mem::take(&mut store.data_mut().frames);
    store.data_mut().commits = 0;
    store.data_mut().last_node = 0;
    frames.reverse();
    ensure!(!frames.is_empty(), "unwind saved no frames");
    let vectors = store.data().vectors.clone();
    Ok(Capture {
        memory,
        frames,
        vectors,
        first_vector,
    })
}

/// Run the instrumented program in a fresh instance until it unwinds.
fn capture(engine: &Engine, module: &Module, schedule: &[Fork]) -> Result<Capture> {
    let mut store = new_store(engine, schedule);
    let instance = instantiate(&mut store, module)?;
    let run = instance
        .get_typed_func::<(), i32>(&mut store, "run")?
        .call(&mut store, ())
        .map(drop);
    finish_unwind(&mut store, instance, run, 1)
}

/// Resume `capture` in a fresh instance through generated code. The leaf
/// returns `leaf`; later forks follow `schedule`. Returns the outcome, or
/// the capture of a further unwind.
///
/// Resumes twice, with code for the whole stack and with code for each frame
/// apart, which must do the same.
fn resume(
    engine: &Engine,
    bytes: &[u8],
    module: &Module,
    capture: &Capture,
    leaf: i32,
    schedule: &[Fork],
) -> Result<std::result::Result<Outcome, Capture>> {
    let resume = |part| resume_in_parts(engine, bytes, module, capture, leaf, schedule, part);
    let whole = resume(capture.frames.len())?;
    match (&whole, resume(1)?) {
        (Ok(whole), Ok(apart)) => assert_eq!(*whole, apart),
        (Err(whole), Err(apart)) => {
            assert_eq!(whole.sites(), apart.sites());
            assert_eq!(whole.payloads(), apart.payloads());
        }
        _ => bail!("only one resume unwound"),
    }
    Ok(whole)
}

/// [`resume`] with one generated module for every `part` frames.
fn resume_in_parts(
    engine: &Engine,
    bytes: &[u8],
    module: &Module,
    capture: &Capture,
    leaf: i32,
    schedule: &[Fork],
    part: usize,
) -> Result<std::result::Result<Outcome, Capture>> {
    let mut store = new_store(engine, schedule);
    store.data_mut().leaf = leaf;
    store.data_mut().vectors = capture.vectors.clone();
    let child = instantiate(&mut store, module)?;
    let memory = memory(&mut store, child);
    memory.data_mut(&mut store)[..capture.memory.len()].copy_from_slice(&capture.memory);
    // Restore the fork-time globals and return to normal state.
    child
        .get_typed_func::<i32, ()>(&mut store, abi::WPK_FORK_EXPORT_REWIND_BEGIN)?
        .call(&mut store, ROOT)?;
    child
        .get_typed_func::<(), ()>(&mut store, abi::WPK_FORK_EXPORT_REWIND_END)?
        .call(&mut store, ())?;

    // A small window makes indexing read the program in many pieces.
    let program = Program::parse(bytes, 61).map_err(Error::from_anyhow)?;
    let sites = capture.sites();

    let functions = child
        .get_table(&mut store, abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT)
        .context("program exports no function table")?;
    // The continuations walk the chain from the outermost frame's node.
    let cursor = Global::new(
        &mut store,
        GlobalType::new(ValType::I32, Mutability::Var),
        Val::I32((capture.frames[0].0 - NODE_HEADER) as i32),
    )?;
    let leaf_type = FuncType::new(engine, [], [ValType::I32]);
    let mut entry = Func::new(&mut store, leaf_type, |caller, _, results| {
        results[0] = Val::I32(caller.data().leaf);
        Ok(())
    });
    let program_module = fork_resume::program_module(0);
    let cursor_import = fork_resume::cursor_import(0);
    // Innermost first: each part is the leaf of the one before it.
    for sites in sites.chunks(part).rev() {
        let generated = fork_resume::generate(&[(&program, bytes)], sites).map_err(Error::from_anyhow)?;
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(&generated.bytes)
            .context("generated module does not validate")?;
        let resume_module = Module::new(engine, &generated.bytes)?;
        let depth = Global::new(
            &mut store,
            GlobalType::new(ValType::I32, Mutability::Var),
            Val::I32(0),
        )?;
        let mut imports: Vec<Extern> = Vec::new();
        for import in resume_module.imports() {
            imports.push(match (import.module(), import.name()) {
                (abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE, name) if name == cursor_import => {
                    cursor.into()
                }
                (
                    abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
                    abi::WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT,
                ) => depth.into(),
                (
                    abi::WPK_FORK_RESUME_GENERATED_RESUME_MODULE,
                    abi::WPK_FORK_RESUME_GENERATED_LEAF_IMPORT,
                ) => entry.into(),
                (module, name) if module == program_module => {
                    if let Some(index) = name.strip_prefix(abi::WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX)
                    {
                        let index: u64 = index.parse()?;
                        let element = functions.get(&mut store, index).context("function index")?;
                        Extern::Func(*element.unwrap_func().context("null function")?)
                    } else {
                        child
                            .get_export(&mut store, name)
                            .with_context(|| format!("program does not export {name}"))?
                    }
                }
                (module, name) => bail!("unexpected generated import {module}.{name}"),
            });
        }
        entry = Instance::new(&mut store, &resume_module, &imports)?
            .get_func(&mut store, abi::WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT)
            .context("generated module exports no entry")?;
    }
    let outer = entry.typed::<(), i32>(&store)?;
    match outer.call(&mut store, ()) {
        Ok(result) => {
            ensure!(
                fork_state(&mut store, child)? == 0,
                "resume left a fork state"
            );
            Ok(Ok(outcome(&mut store, child, result)))
        }
        Err(error) => finish_unwind(&mut store, child, Err(error), capture.vectors.len()).map(Err),
    }
}

/// Every fork position in turn: capture there, resume, and compare.
/// `frames` is the saved stack's depth at each fork.
fn every_fork_position(fixture: &str, forks: usize, frames: &[usize]) -> Result<()> {
    let engine = engine();
    let input = wat::parse_str(fixture)?;
    let bytes = instrument(&input)?;
    let module = Module::new(&engine, &bytes)?;
    let results: Vec<i32> = (0..forks as i32).map(|n| 11 + n).collect();
    let expected = reference(&engine, &input, &results)?;
    for fork in 0..forks {
        let mut schedule: Vec<Fork> = results[..fork].iter().map(|&r| Fork::Return(r)).collect();
        schedule.push(Fork::Unwind);
        let saved = capture(&engine, &module, &schedule)?;
        ensure!(
            saved.frames.len() == frames[fork],
            "expected {} frames, saved {}",
            frames[fork],
            saved.frames.len()
        );
        let later: Vec<Fork> = results[fork + 1..]
            .iter()
            .map(|&r| Fork::Return(r))
            .collect();
        let resumed = resume(&engine, &bytes, &module, &saved, results[fork], &later)?
            .map_err(|_| format_err!("resume unwound unexpectedly"))?;
        assert_eq!(resumed, expected, "fork {fork}");
        assert_eq!(resumed.stack_pointer, SP_INIT, "fork {fork}");
    }
    Ok(())
}

/// Capture at fork `first`, resume, and fork again at the next fork from
/// inside generated code. That capture must save what the shipped body saves
/// at the same point, and must resume too.
fn fork_inside_generated_code(fixture: &str, forks: usize, first: usize) -> Result<()> {
    let engine = engine();
    let input = wat::parse_str(fixture)?;
    let bytes = instrument(&input)?;
    let module = Module::new(&engine, &bytes)?;
    let results: Vec<i32> = (0..forks as i32).map(|n| 21 + n).collect();
    let returns = |range: std::ops::Range<usize>| -> Vec<Fork> {
        results[range].iter().map(|&r| Fork::Return(r)).collect()
    };

    let mut schedule = returns(0..first);
    schedule.push(Fork::Unwind);
    let saved = capture(&engine, &module, &schedule)?;
    let second = match resume(
        &engine,
        &bytes,
        &module,
        &saved,
        results[first],
        &[Fork::Unwind],
    )? {
        Err(capture) => capture,
        Ok(outcome) => bail!("second fork did not unwind: {outcome:?}"),
    };
    let mut schedule = returns(0..first + 1);
    schedule.push(Fork::Unwind);
    let direct = capture(&engine, &module, &schedule)?;
    assert_eq!(
        second.sites(),
        direct.sites(),
        "first capture at fork {first}"
    );
    assert_eq!(
        second.payloads(),
        direct.payloads(),
        "first capture at fork {first}"
    );

    let resumed = resume(
        &engine,
        &bytes,
        &module,
        &second,
        results[first + 1],
        &returns(first + 2..forks),
    )?
    .map_err(|_| format_err!("resume unwound unexpectedly"))?;
    assert_eq!(
        resumed,
        reference(&engine, &input, &results)?,
        "first capture at fork {first}"
    );
    Ok(())
}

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
        let (capabilities, code) = layout(&bytes, abi::WPK_FORK_CAPABILITIES_SECTION)?;
        let (header, _) = layout(&bytes, abi::WPK_FORK_RESUME_HEADER_SECTION)?;
        let (map, _) = layout(&bytes, abi::WPK_FORK_RESUME_MAP_SECTION)?;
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
    let (map, _) = layout(&bytes, abi::WPK_FORK_RESUME_MAP_SECTION)?;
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
    let twice = [&bytes[..], &custom(abi::WPK_FORK_RESUME_MAP_SECTION, map)].concat();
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
    let (capabilities, _) = layout(&bytes, abi::WPK_FORK_CAPABILITIES_SECTION)?;
    let (header, _) = layout(&bytes, abi::WPK_FORK_RESUME_HEADER_SECTION)?;
    let (map, _) = layout(&bytes, abi::WPK_FORK_RESUME_MAP_SECTION)?;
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

/// A program that loads side modules through `__wasm_dlopen` and forks in
/// a module initializer. The staged loader's generated driver runs the
/// initializer, so it is on that fork's stack.
const LOADER_FIXTURE: &str = r#"
(module
  (import "kernel" "kernel_fork" (func $fork (result i32)))
  (import "env" "__wasm_dlopen" (func $open (param i32 i32) (result i32)))
  (memory (export "memory") 4)
  (global $sp (export "__stack_pointer") (mut i32) (i32.const 0x8000))
  (global $forked (mut i32) (i32.const 0))
  (table (export "__indirect_function_table") 2 funcref)
  (elem (i32.const 1) func $initializer)
  (func $initializer (export "initializer")
    call $fork
    global.set $forked)
  (func (export "__wasm_posix_signal_checkpoint"))
  (func (export "run") (result i32)
    (call $open (i32.const 64) (i32.const 32))
    global.get $forked
    i32.add))
"#;

/// The staged loader's driver resumes on demand like a source activation:
/// the resume map lists it, and its sites generate.
#[test]
fn the_staged_loader_driver_has_resume_sites() -> Result<()> {
    let bytes = instrument(&wat::parse_str(LOADER_FIXTURE)?)?;
    let (capabilities, _) = layout(&bytes, abi::WPK_FORK_CAPABILITIES_SECTION)?;
    let (header, _) = layout(&bytes, abi::WPK_FORK_RESUME_HEADER_SECTION)?;
    let (map, _) = layout(&bytes, abi::WPK_FORK_RESUME_MAP_SECTION)?;
    let program =
        Program::load(&bytes[..], capabilities, header, map, 1 << 20).map_err(Error::from_anyhow)?;
    let sites: Vec<Site> = program.sites().collect();
    let mut ordinals: Vec<u32> = sites.iter().map(|site| site.ordinal).collect();
    ordinals.sort_unstable();
    ordinals.dedup();
    // `run` and the initializer are ordinals 0 and 1; the driver's follows
    // every source activation's.
    ensure!(ordinals == [0, 1, 2], "resume sites at ordinals {ordinals:?}");
    for site in sites {
        let module = fork_resume::generate(&[(&program, &bytes[..])], &[site])
            .map_err(Error::from_anyhow)?;
        wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
            .validate_all(&module.bytes)
            .with_context(|| format!("site {site:?} generated an invalid module"))?;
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
