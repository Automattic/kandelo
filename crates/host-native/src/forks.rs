//! `fork` and `vfork` on the guest's side (`docs/fork-instrumentation.md`).
//!
//! `crates/process-runtime` keeps what a thread saves of its stack and says
//! what to do next; this does it with Wasmtime. Then the parent asks the
//! kernel, and both processes go on from the saved frames, with code that
//! `crates/fork-resume` generates for exactly this stack. The child runs in a
//! new store, on a copy of the memory or, for `vfork`, on the memory itself.
//!
//! This is for programs in wasm32 that keep no references across a fork.
//! Others trap at the import that would save one.

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use fork_resume::Site;
use process_runtime::{Error, Frame, Kind, Module as ProgramModule, Operation, OutOfBounds, Phase, Step, Width};
use sha2::{Digest, Sha256};
use wasm_posix_shared::abi::{self, extended_syscalls::SYS_EXIT_GROUP, host_intercepted::{SYS_FORK, SYS_VFORK}};
use wasm_posix_shared::program_extensions::{fork_functions_v1, fork_resume_v1};
use wasm_posix_shared::{Errno, Syscall, fork_contract, mmap};
use wasm_artifact::read_custom_section;
use wasmtime::{
    AsContext, AsContextMut, Caller, Extern, Func, FuncType, Global, GlobalType, Instance, Linker, Module,
    Mutability, Ref, Store, ThrownException, Val, ValType,
};

use crate::{GuestHost, PAGE_BYTES, read, system_call, u32_at, write};

/// The program itself. This host loads no libraries.
const PROGRAM: u32 = 0;

/// What a program says about its forks.
pub struct Program {
    bytes: Vec<u8>,
    identity: [u8; 32],
    module: ProgramModule,
}

impl Program {
    /// `None` for a program that cannot fork.
    pub fn read(bytes: &[u8]) -> Result<Option<Arc<Self>>> {
        let Some(format) = read_custom_section(bytes, abi::WPK_FORK_LINKED_FRAME_FORMAT_SECTION) else {
            return Ok(None);
        };
        let header = read_custom_section(bytes, abi::WPK_FORK_RESUME_HEADER_SECTION)
            .context("the program resumes its forks by replay, which this host cannot do")?;
        ensure!(format.len() == 24 && format[8] == 4, "unknown format of saved frames");
        Ok(Some(Arc::new(Self {
            bytes: bytes.to_vec(),
            identity: Sha256::digest(bytes).into(),
            module: ProgramModule {
                id: PROGRAM,
                prefix: u32_at(format, 20),
                largest_frame: Some(fork_resume::map::header_largest_payload(header)?),
            },
        })))
    }
}

/// The forks of one guest thread.
pub struct Forks {
    program: Arc<Program>,
    channel_base: Global,
    /// Set once it exists.
    pub instance: Option<Instance>,
    /// `None` only while [`with`] uses it.
    state: Option<Box<process_runtime::Forks>>,
    mode: u32,
}

/// Where the child of a fork goes on.
pub struct Child {
    /// The saved stack.
    pub continuation: u32,
    /// Whether the stack begins in a thread's start routine.
    pub in_thread: bool,
    /// Where a `vfork` child has room for its own copy of the globals.
    pub prefix: Option<u32>,
}

impl Forks {
    pub fn new(program: Arc<Program>, channel: u32, channel_base: Global) -> Result<Self> {
        let mut state = Box::new(process_runtime::Forks::new(Width::W32, channel.into()));
        state.add_module(program.module)?;
        Ok(Self { program, channel_base, instance: None, state: Some(state), mode: fork_contract::MODE_FORK })
    }
}

fn forks(host: &mut GuestHost) -> Result<&mut Forks> {
    host.forks.as_mut().context("the program cannot fork")
}

/// The memory of the program in `store`, and system calls of its thread.
struct Memory<'a, S>(&'a mut S);

impl<S: AsContextMut<Data = GuestHost>> process_runtime::Program for Memory<'_, S> {
    fn read(&self, at: u64, into: &mut [u8]) -> Result<(), OutOfBounds> {
        let bytes = read(&self.0.as_context().data().memory, at, into.len()).map_err(|_| OutOfBounds(at))?;
        into.copy_from_slice(&bytes);
        Ok(())
    }

    fn write(&mut self, at: u64, from: &[u8]) -> Result<(), OutOfBounds> {
        write(&self.0.as_context().data().memory, at, from).map_err(|_| OutOfBounds(at))
    }

    fn map(&mut self, bytes: u64) -> Result<u64, Errno> {
        let access = mmap::PROT_READ | mmap::PROT_WRITE;
        let kind = mmap::MAP_PRIVATE | mmap::MAP_ANONYMOUS;
        self.call(Syscall::Mmap, [0, bytes as i64, access.into(), kind.into(), -1, 0])
    }

    fn unmap(&mut self, at: u64, bytes: u64) -> Result<(), Errno> {
        self.call(Syscall::Munmap, [at as i64, bytes as i64, 0, 0, 0, 0]).map(drop)
    }
}

impl<S: AsContextMut<Data = GuestHost>> Memory<'_, S> {
    fn call(&mut self, number: Syscall, arguments: [i64; 6]) -> Result<u64, Errno> {
        let result = system_call(&mut *self.0, number as u32, arguments).map_err(|_| Errno::EIO)?;
        if (-4095..0).contains(&result) {
            return Err(Errno::from_u32(-result as u32).unwrap_or(Errno::EIO));
        }
        Ok(result as u64)
    }
}

/// Use the state of the thread's forks together with its memory.
fn with<S: AsContextMut<Data = GuestHost>, T>(
    store: &mut S, act: impl FnOnce(&mut process_runtime::Forks, &mut Memory<S>) -> Result<T, Error>,
) -> Result<T> {
    let state = forks(store.as_context_mut().data_mut())?.state.take();
    let mut state = state.context("a fork's state is used twice at once")?;
    let result = act(&mut state, &mut Memory(store));
    forks(store.as_context_mut().data_mut())?.state = Some(state);
    Ok(result?)
}

/// Do an operation, step by step.
fn run(store: &mut impl AsContextMut<Data = GuestHost>, operation: Operation) -> Result<()> {
    let program = forks(store.as_context_mut().data_mut())?.program.clone();
    let memory = store.as_context().data().memory.clone();
    with(store, |state, _| state.begin(operation))?;
    let mut answer = 0;
    loop {
        answer = match with(store, |state, memory| state.step(memory, answer))? {
            Step::Done => return Ok(()),
            Step::Call { module: _, export, argument } => call(store, export.name(), argument)?,
            Step::WriteIdentity { module: _, at } => {
                write(&memory, at, &program.identity)?;
                0
            }
            Step::CheckIdentity { module: _, at } => (read(&memory, at, 32)? == program.identity).into(),
            // This host has none: the imports that would save one trap.
            Step::References(_) => 0,
            // A child gets the same imports as every program.
            Step::AddRecords => 0,
        };
    }
}

/// Call an export of the program that saves or restores it, and return its
/// state afterwards.
fn call(store: &mut impl AsContextMut<Data = GuestHost>, name: &str, argument: u64) -> Result<u32> {
    let function = function(store, name)?;
    let arguments = vec![Val::I32(argument as i32); function.ty(&*store).params().len()];
    function.call(&mut *store, &arguments, &mut [])?;
    let mut state = [Val::I32(0)];
    self::function(store, abi::WPK_FORK_EXPORT_STATE)?.call(&mut *store, &[], &mut state)?;
    Ok(state[0].unwrap_i32() as u32)
}

pub fn link(linker: &mut Linker<GuestHost>) -> Result<()> {
    type Guest<'a> = Caller<'a, GuestHost>;
    fn trap<T>(result: Result<T>) -> wasmtime::Result<T> {
        result.map_err(wasmtime::Error::from_anyhow)
    }
    fn kind(number: u32) -> Result<Kind, Error> {
        let kind = u16::try_from(number).ok().and_then(Kind::new);
        kind.ok_or(Error::Errno(Errno::EINVAL))
    }

    linker.func_wrap("kernel", "kernel_fork", |mut guest: Guest, mode: u32| trap(begin(&mut guest, mode)))?;
    let module = fork_resume_v1::MODULE;
    linker.func_wrap(module, fork_resume_v1::FRAME_RESERVE, |mut guest: Guest, size: u32| {
        trap(with(&mut guest, |state, memory| state.reserve_frame(memory, PROGRAM, size.into())).map(|at| at as u32))
    })?;
    linker.func_wrap(module, fork_resume_v1::FRAME_COMMIT, |mut guest: Guest, at: u32| {
        trap(with(&mut guest, |state, memory| state.commit_frame(memory, PROGRAM, at.into())))
    })?;
    linker.func_wrap(module, fork_resume_v1::RESUME_IN_PLACE, |mut guest: Guest| trap(resume_in_place(&mut guest)))?;

    let module = abi::WPK_FORK_MODULE_STATE_IMPORT_MODULE;
    linker.func_wrap(
        module,
        abi::WPK_FORK_MODULE_STATE_IMPORT_RECORD_RESERVE,
        |mut guest: Guest, number: u32, id: u32, owner: u32, size: u32| {
            trap(with(&mut guest, |state, memory| {
                state.reserve_record(memory, kind(number)?, id, owner, size.into()).map(|at| at as u32)
            }))
        },
    )?;
    linker.func_wrap(module, abi::WPK_FORK_MODULE_STATE_IMPORT_RECORD_COMMIT, |mut guest: Guest, at: u32| {
        trap(with(&mut guest, |state, memory| state.commit_record(memory, at.into())))
    })?;
    linker.func_wrap(
        module,
        abi::WPK_FORK_MODULE_STATE_IMPORT_RECORD_FIND,
        |mut guest: Guest, number: u32, id: u32, owner: u32, ordinal: u32| {
            trap(with(&mut guest, |state, memory| {
                state.find_record(memory, kind(number)?, id, owner, ordinal).map(|at| at as u32)
            }))
        },
    )?;
    linker.func_wrap(
        module,
        abi::WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_MARK,
        |mut guest: Guest, owner: u32, first: u64, count: u64| {
            trap(with(&mut guest, |state, _| state.mark_table(PROGRAM, owner, first, count)))
        },
    )?;
    linker.func_wrap(module, abi::WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_COUNT, |mut guest: Guest, owner: u32| {
        trap(with(&mut guest, |state, _| Ok(state.changed_pages(PROGRAM, owner))))
    })?;
    linker.func_wrap(
        module,
        abi::WPK_FORK_MODULE_STATE_IMPORT_TABLE_DIRTY_PAGE,
        |mut guest: Guest, owner: u32, ordinal: u32| {
            trap(with(&mut guest, |state, _| state.changed_page(PROGRAM, owner, ordinal)))
        },
    )?;
    linker.func_wrap(module, abi::WPK_FORK_MODULE_STATE_IMPORT_TABLE_STATE_OWNED, |mut guest: Guest, owner: u32| {
        trap(with(&mut guest, |state, _| Ok(u32::from(state.saves_table(PROGRAM, owner)))))
    })?;
    Ok(())
}

/// `kernel_fork`: the callers save their frames once this returns.
fn begin(caller: &mut Caller<'_, GuestHost>, mode: u32) -> Result<i32> {
    forks(caller.data_mut())?.mode = mode;
    match run(caller, Operation::Save) {
        Ok(()) => Ok(0),
        Err(error) => match error.downcast_ref() {
            Some(Error::Errno(errno)) => Ok(-(*errno as i32)),
            _ => Err(error),
        },
    }
}

/// Whether `error` is a thread that has saved its stack to fork.
fn has_saved(host: &GuestHost, error: &anyhow::Error) -> bool {
    let state = host.forks.as_ref().and_then(|forks| forks.state.as_ref());
    state.is_some_and(|state| state.phase() == Phase::Saving) && error.downcast_ref::<ThrownException>().is_some()
}

/// What `result` leaves to do: as long as the thread forks, ask the kernel and
/// go on from the saved stack.
pub fn go_on(store: &mut Store<GuestHost>, mut result: Result<()>) -> Result<()> {
    while result.as_ref().is_err_and(|error| has_saved(store.data(), error)) {
        let entry = ask(&mut *store)?;
        result = enter(store, entry);
    }
    result
}

fn enter(store: &mut Store<GuestHost>, entry: Func) -> Result<()> {
    // What the outermost function returns, a thread's exit value at most,
    // is of no use here.
    let mut results = vec![Val::I32(0); entry.ty(&store).results().len()];
    Ok(entry.call(store, &[], &mut results)?)
}

/// Run a child from its parent's saved stack.
pub fn run_child(store: &mut Store<GuestHost>, child: &Child) -> Result<()> {
    let prefix = forks(store.data_mut())?.program.module.prefix;
    let own = child.prefix.map(|at| (at.into(), prefix.into()));
    run(store, Operation::ResumeChild { stack: child.continuation.into(), own })?;
    let frames = frames(store)?;
    let entry = resume(store, &frames, 0)?;
    let result = enter(store, entry);
    go_on(store, result)?;
    ensure!(child.in_thread, "a forked program returned from its start");
    // The child's only thread is done.
    system_call(store, SYS_EXIT_GROUP, [0; 6])?;
    bail!("a program went on after its exit")
}

/// The stack is saved: fork. Returns the function that goes on from it.
fn ask(store: &mut impl AsContextMut<Data = GuestHost>) -> Result<Func> {
    run(store, Operation::Seal)?;
    let frames = frames(store)?;
    let value = if forks(store.as_context_mut().data_mut())?.mode == fork_contract::MODE_VFORK {
        let prefix = with(store, |state, _| state.prefix_bytes())?;
        system_call(&mut *store, SYS_VFORK, [prefix as i64, 0, 0, 0, 0, 0])? as i32
    } else {
        system_call(&mut *store, SYS_FORK, [0; 6])? as i32
    };
    run(store, Operation::Resume { failed: value < 0 })?;
    resume(store, &frames, value)
}

/// The frame that was just saved ends the stack: its callers did not save
/// theirs. It calls what this leaves in the program's table.
fn resume_in_place(caller: &mut Caller<'_, GuestHost>) -> Result<()> {
    let entry = match with(caller, |state, _| Ok(state.exhausted()))? {
        Some(errno) => {
            run(caller, Operation::ResumeExhausted)?;
            let frames = frames(caller)?;
            resume(caller, &frames, -(errno as i32))?
        }
        None => ask(caller)?,
    };
    let table = export(caller, fork_resume_v1::IN_PLACE_TABLE)?.into_table();
    let table = table.context("the program has no table for a resume in place")?;
    Ok(table.set(caller, 0, Ref::Func(Some(entry)))?)
}

/// The saved stack, from the outermost frame.
fn frames(store: &mut impl AsContextMut<Data = GuestHost>) -> Result<Vec<Frame>> {
    let (mut all, mut some) = (Vec::new(), [Frame::default(); 64]);
    loop {
        match with(store, |state, memory| state.read_frames(memory, &mut some))? {
            0 => return Ok(all),
            count => all.extend_from_slice(&some[..count]),
        }
    }
}

/// The function that goes on from the saved `frames`, where the call that
/// forked returns `value`.
fn resume(store: &mut impl AsContextMut<Data = GuestHost>, frames: &[Frame], value: i32) -> Result<Func> {
    let mut store = store.as_context_mut();
    let channel = store.data().channel;
    let forks = forks(store.data_mut())?;
    let (program, base) = (forks.program.clone(), forks.channel_base);
    // The globals name the channel of the thread that forked.
    base.set(&mut store, Val::I32(channel as i32))?;

    let outermost = frames.first().context("a fork saved no frames")?.at as u32;
    let sites: Vec<_> =
        frames.iter().map(|frame| Site { program: 0, ordinal: frame.function, call: frame.call }).collect();
    let bytes = &program.bytes[..];
    let index = fork_resume::Program::parse(bytes, PAGE_BYTES)?;
    let generated = fork_resume::generate(&[(&index, bytes)], &sites)?;
    let module = Module::new(store.engine(), &generated.bytes)?;

    let leaf = FuncType::new(store.engine(), [], [ValType::I32]);
    let leaf = Func::new(&mut store, leaf, move |mut caller: Caller<'_, GuestHost>, _, results| {
        // Every frame has been read.
        run(&mut caller, Operation::Finish).map_err(wasmtime::Error::from_anyhow)?;
        results[0] = Val::I32(value);
        Ok(())
    });
    // Programs built before `fork_functions_v1` have a table.
    let lookup = match export(&mut store, fork_functions_v1::LOOKUP).ok().and_then(Extern::into_func) {
        Some(lookup) => Ok(lookup.typed::<u32, Option<Func>>(&store)?),
        None => Err(export(&mut store, abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT)?
            .into_table()
            .context("the program has no lookup of its functions")?),
    };
    let (own, cursor) = (fork_resume::program_module(0), fork_resume::cursor_import(0));
    let mut imports = Vec::new();
    for import in module.imports() {
        let name = import.name();
        imports.push(if import.module() == own {
            match name.strip_prefix(abi::WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX) {
                Some(slot) => {
                    let function = match &lookup {
                        Ok(lookup) => lookup.call(&mut store, slot.parse()?)?,
                        Err(table) => {
                            table.get(&mut store, slot.parse()?).and_then(|entry| entry.as_func().flatten().copied())
                        }
                    };
                    function.context("no such function")?.into()
                }
                None => export(&mut store, name)?,
            }
        } else if name == abi::WPK_FORK_RESUME_GENERATED_LEAF_IMPORT {
            leaf.into()
        } else {
            let initial = match name {
                _ if name == cursor => (outermost - abi::WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET) as i32,
                abi::WPK_FORK_RESUME_GENERATED_DEPTH_IMPORT => 0,
                _ => bail!("generated code imports {}.{name}", import.module()),
            };
            let kind = GlobalType::new(ValType::I32, Mutability::Var);
            Global::new(&mut store, kind, Val::I32(initial))?.into()
        });
    }
    let instance = Instance::new(&mut store, &module, &imports)?;
    instance
        .get_func(&mut store, abi::WPK_FORK_RESUME_GENERATED_ENTRY_EXPORT)
        .context("generated code has no entry")
}

fn export(store: &mut impl AsContextMut<Data = GuestHost>, name: &str) -> Result<Extern> {
    let mut store = store.as_context_mut();
    let instance = forks(store.data_mut())?.instance.context("the program has not started")?;
    instance.get_export(store, name).with_context(|| format!("the program does not export {name}"))
}

fn function(store: &mut impl AsContextMut<Data = GuestHost>, name: &str) -> Result<Func> {
    export(store, name)?.into_func().with_context(|| format!("{name} is no function"))
}
