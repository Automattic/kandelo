//! `fork` and `vfork` on the guest's side (`docs/fork-instrumentation.md`).
//!
//! A program that forks was instrumented to save its stack. `kernel_fork`
//! starts that: every function saves its frame here and returns to its caller.
//! Then the parent asks the kernel, and both processes go on from the saved
//! frames, with code that `crates/fork-resume` generates for exactly this
//! stack. The child runs in a new store, on a copy of the memory or, for
//! `vfork`, on the memory itself.
//!
//! This is for C programs in wasm32 that keep no references across a fork.
//! Others trap at the import that would save one.

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use fork_resume::Site;
use wasm_posix_shared::abi::{self, extended_syscalls::SYS_EXIT_GROUP, host_intercepted::{SYS_FORK, SYS_VFORK}};
use wasm_posix_shared::process_memory::FORK_SAVE_BUFFER_SIZE;
use wasm_posix_shared::program_extensions::fork_resume_v1;
use wasm_posix_shared::{Errno, Syscall, fork_contract, mmap};
use wasmtime::{
    AsContextMut, Caller, Extern, Func, FuncType, Global, GlobalType, Instance, Linker, Module,
    Mutability, Ref, Store, ThrownException, Val, ValType,
};

use crate::{GuestHost, PAGE_BYTES, custom_section, read, system_call, u32_at, write};

const CHUNK_MAGIC: &[u8; 4] = b"KFCH";
const NODE_MAGIC: &[u8; 4] = b"KFCN";
const NODE_COMMITTED: u16 = 2;
/// The header of a chunk, and where its words are.
const CHUNK_HEADER: u32 = 32;
const CHUNK_NEXT: u32 = 16;
const CHUNK_CAPACITY: u32 = 20;
const CHUNK_USED: u32 = 24;
/// In the first chunk: the last frame that was saved, which is the outermost.
const CHUNK_LAST: u32 = 28;
const NODE_HEADER: u32 = abi::WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET;
const NODE_PREVIOUS: u32 = abi::WPK_FORK_RESUME_NODE_PREVIOUS_OFFSET;

/// What a program says about its forks.
pub struct Program {
    bytes: Vec<u8>,
    /// How much of the first chunk the program uses for its globals.
    prefix: u32,
    /// The room its largest frame takes.
    largest: u32,
}

impl Program {
    /// `None` for a program that cannot fork.
    pub fn read(bytes: &[u8]) -> Result<Option<Arc<Self>>> {
        let Some(format) = custom_section(bytes, abi::WPK_FORK_LINKED_FRAME_FORMAT_SECTION)? else {
            return Ok(None);
        };
        let header = custom_section(bytes, abi::WPK_FORK_RESUME_HEADER_SECTION)?
            .context("the program resumes its forks by replay, which this host cannot do")?;
        ensure!(format.len() == 24 && format[8] == 4, "unknown format of saved frames");
        let largest = fork_resume::map::header_largest_payload(header)?;
        Ok(Some(Arc::new(Self {
            bytes: bytes.to_vec(),
            prefix: u32_at(format, 20),
            largest: (NODE_HEADER + largest).next_multiple_of(8),
        })))
    }
}

/// The forks of one guest thread.
pub struct Forks {
    program: Arc<Program>,
    channel: u32,
    channel_base: Global,
    /// Set once it exists.
    pub instance: Option<Instance>,
    saving: Option<Saving>,
}

/// A stack that is being saved.
#[derive(Clone, Copy)]
struct Saving {
    mode: u32,
    /// The first chunk, and the one with room.
    root: u32,
    chunk: u32,
    /// The last frame that was saved.
    last: u32,
    /// There is no memory for more frames. The one that found out took the
    /// room that was kept for it, and the fork fails there.
    exhausted: bool,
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
    pub fn new(program: Arc<Program>, channel: u32, channel_base: Global) -> Self {
        Self { program, channel, channel_base, instance: None, saving: None }
    }
}

fn forks(host: &mut GuestHost) -> Result<&mut Forks> {
    host.forks.as_mut().context("the program cannot fork")
}

fn word(host: &GuestHost, address: u32) -> Result<u32> {
    Ok(u32_at(&read(&host.memory, address.into(), 4)?, 0))
}

fn put(host: &GuestHost, address: u32, value: u32) -> Result<()> {
    write(&host.memory, address.into(), &value.to_le_bytes())
}

pub fn link(linker: &mut Linker<GuestHost>) -> Result<()> {
    linker.func_wrap("kernel", "kernel_fork", |mut caller: Caller<'_, GuestHost>, mode: u32| {
        begin(&mut caller, mode).map_err(wasmtime::Error::from_anyhow)
    })?;
    let module = fork_resume_v1::MODULE;
    linker.func_wrap(module, fork_resume_v1::FRAME_RESERVE, |mut caller: Caller<'_, GuestHost>, size: u32| {
        reserve(&mut caller, size).map_err(wasmtime::Error::from_anyhow)
    })?;
    linker.func_wrap(module, fork_resume_v1::FRAME_COMMIT, |mut caller: Caller<'_, GuestHost>, payload: u32| {
        commit(caller.data_mut(), payload).map_err(wasmtime::Error::from_anyhow)
    })?;
    linker.func_wrap(module, fork_resume_v1::RESUME_IN_PLACE, |mut caller: Caller<'_, GuestHost>| {
        resume_in_place(&mut caller).map_err(wasmtime::Error::from_anyhow)
    })?;
    Ok(())
}

/// `kernel_fork`: the callers save their frames once this returns.
fn begin(caller: &mut Caller<'_, GuestHost>, mode: u32) -> Result<i32> {
    let forks = forks(caller.data_mut())?;
    let (prefix, channel) = (forks.program.prefix, forks.channel);
    let Some(root) = map_chunk(caller, 0, prefix)? else { return Ok(-(Errno::ENOMEM as i32)) };
    self::forks(caller.data_mut())?.saving =
        Some(Saving { mode, root, chunk: root, last: 0, exhausted: false });
    put(caller.data(), channel - FORK_SAVE_BUFFER_SIZE, root + CHUNK_HEADER)?;
    control(caller, abi::WPK_FORK_EXPORT_UNWIND_BEGIN, Some(root + CHUNK_HEADER))?;
    Ok(0)
}

/// Map memory for `content` bytes and one frame more. `None` if there is none.
fn map_chunk(caller: &mut Caller<'_, GuestHost>, root: u32, content: u32) -> Result<Option<u32>> {
    let used = (CHUNK_HEADER + content).next_multiple_of(8);
    let largest = forks(caller.data_mut())?.program.largest;
    let capacity = (used + largest).next_multiple_of(PAGE_BYTES as u32);
    let arguments = [
        0, capacity.into(), (mmap::PROT_READ | mmap::PROT_WRITE).into(),
        (mmap::MAP_PRIVATE | mmap::MAP_ANONYMOUS).into(), -1, 0,
    ];
    let mapped = system_call(&mut *caller, Syscall::Mmap as u32, arguments)?;
    if mapped < 0 && mapped > -4096 {
        return Ok(None);
    }
    let chunk = mapped as u32;
    let mut header = [0; CHUNK_HEADER as usize];
    header[..4].copy_from_slice(CHUNK_MAGIC);
    header[4] = 1;
    // The first frame of a later chunk is counted when it is reserved.
    let used = if root == 0 { used } else { CHUNK_HEADER };
    let root = if root == 0 { chunk } else { root };
    for (at, value) in [(8, root), (CHUNK_CAPACITY, capacity), (CHUNK_USED, used)] {
        header[at as usize..][..4].copy_from_slice(&value.to_le_bytes());
    }
    write(&caller.data().memory, chunk.into(), &header)?;
    Ok(Some(chunk))
}

/// Room for a frame of `size` bytes. Bit 0 is set if it is the last one.
fn reserve(caller: &mut Caller<'_, GuestHost>, size: u32) -> Result<u32> {
    let forks = forks(caller.data_mut())?;
    let largest = forks.program.largest;
    let mut saving = forks.saving.context("a frame was saved outside a fork")?;
    let bytes = (NODE_HEADER + size).next_multiple_of(8);
    let host = caller.data();
    let (capacity, used) = (word(host, saving.chunk + CHUNK_CAPACITY)?, word(host, saving.chunk + CHUNK_USED)?);
    if used + bytes + largest > capacity {
        match map_chunk(caller, saving.root, bytes)? {
            Some(chunk) => {
                put(caller.data(), saving.chunk + CHUNK_NEXT, chunk)?;
                saving.chunk = chunk;
            }
            None => saving.exhausted = true,
        }
    }
    let host = caller.data();
    let used = word(host, saving.chunk + CHUNK_USED)?;
    let node = saving.chunk + used;
    write(&host.memory, node.into(), NODE_MAGIC)?;
    put(host, node + 4, 1 | 1 << 16)?;
    put(host, node + NODE_PREVIOUS, saving.last)?;
    put(host, node + 12, size)?;
    put(host, node + 16, bytes)?;
    put(host, saving.chunk + CHUNK_USED, used + bytes)?;
    self::forks(caller.data_mut())?.saving = Some(saving);
    Ok(node + NODE_HEADER | u32::from(saving.exhausted))
}

fn commit(host: &mut GuestHost, payload: u32) -> Result<()> {
    let saving = forks(host)?.saving.as_mut().context("a frame was saved outside a fork")?;
    saving.last = payload - NODE_HEADER;
    let Saving { root, last, .. } = *saving;
    write(&host.memory, u64::from(last) + 6, &NODE_COMMITTED.to_le_bytes())?;
    put(host, root + CHUNK_LAST, last)
}

/// Whether `error` is a thread that has saved its stack to fork.
fn has_saved(host: &GuestHost, error: &anyhow::Error) -> bool {
    host.forks.as_ref().is_some_and(|forks| forks.saving.is_some())
        && error.downcast_ref::<ThrownException>().is_some()
}

/// What `result` leaves to do: as long as the thread forks, ask the kernel and
/// go on from the saved stack.
pub fn go_on(store: &mut Store<GuestHost>, mut result: Result<()>) -> Result<()> {
    while result.as_ref().is_err_and(|error| has_saved(store.data(), error)) {
        let (stack, value) = ask(&mut *store)?;
        let entry = resume(&mut *store, stack, stack, value, true)?;
        result = run(store, entry);
    }
    result
}

fn run(store: &mut Store<GuestHost>, entry: Func) -> Result<()> {
    // What the outermost function returns, a thread's exit value at most,
    // is of no use here.
    let mut results = vec![Val::I32(0); entry.ty(&store).results().len()];
    Ok(entry.call(store, &[], &mut results)?)
}

/// Run a child from its parent's saved stack.
pub fn run_child(store: &mut Store<GuestHost>, child: &Child) -> Result<()> {
    let prefix = forks(store.data_mut())?.program.prefix;
    if let Some(own) = child.prefix {
        let globals = read(&store.data().memory, child.continuation.into(), prefix as usize)?;
        write(&store.data().memory, own.into(), &globals)?;
    }
    let globals = child.prefix.unwrap_or(child.continuation);
    let entry = resume(&mut *store, child.continuation, globals, 0, child.prefix.is_none())?;
    let result = run(store, entry);
    go_on(store, result)?;
    ensure!(child.in_thread, "a forked program returned from its start");
    // The child's only thread is done.
    system_call(store, SYS_EXIT_GROUP, [0; 6])?;
    bail!("a program went on after its exit")
}

/// The stack is saved: fork. Returns that stack and what the call returns.
fn ask(mut store: impl AsContextMut<Data = GuestHost>) -> Result<(u32, i32)> {
    control(&mut store, abi::WPK_FORK_EXPORT_UNWIND_END, None)?;
    let mut context = store.as_context_mut();
    let forks = forks(context.data_mut())?;
    let saving = forks.saving.take().context("nothing was saved")?;
    let prefix = forks.program.prefix;
    let value = if saving.exhausted {
        -(Errno::ENOMEM as i32)
    } else if saving.mode == fork_contract::MODE_VFORK {
        system_call(&mut store, SYS_VFORK, [prefix.into(), 0, 0, 0, 0, 0])? as i32
    } else {
        system_call(&mut store, SYS_FORK, [0; 6])? as i32
    };
    Ok((saving.root + CHUNK_HEADER, value))
}

/// The frame that was just saved ends the stack: its callers did not save
/// theirs. It calls what this leaves in the program's table.
fn resume_in_place(caller: &mut Caller<'_, GuestHost>) -> Result<()> {
    let (stack, value) = ask(&mut *caller)?;
    let entry = resume(&mut *caller, stack, stack, value, true)?;
    let table = export(&mut *caller, fork_resume_v1::IN_PLACE_TABLE)?.into_table();
    let table = table.context("the program has no table for a resume in place")?;
    Ok(table.set(caller, 0, Ref::Func(Some(entry)))?)
}

/// The function that goes on from the saved `stack`, where the call that forked
/// returns `value`. `globals` has the program's globals, and `owned` says that
/// the stack is no one else's.
fn resume(
    mut store: impl AsContextMut<Data = GuestHost>, stack: u32, globals: u32, value: i32, owned: bool,
) -> Result<Func> {
    control(&mut store, abi::WPK_FORK_EXPORT_REWIND_BEGIN, Some(globals))?;
    control(&mut store, abi::WPK_FORK_EXPORT_REWIND_END, None)?;
    let mut store = store.as_context_mut();
    let forks = forks(store.data_mut())?;
    let (program, channel, base) = (forks.program.clone(), forks.channel, forks.channel_base);
    // The globals name the channel of the thread that forked.
    base.set(&mut store, Val::I32(channel as i32))?;

    let host = store.data();
    let root = stack - CHUNK_HEADER;
    let outermost = word(host, root + CHUNK_LAST)?;
    let (mut sites, mut node) = (Vec::new(), outermost);
    while node != 0 {
        let payload = node + NODE_HEADER;
        sites.push(Site { program: 0, ordinal: word(host, payload)?, call: word(host, payload + 4)? });
        node = word(host, node + NODE_PREVIOUS)?;
    }
    let bytes = &program.bytes[..];
    let index = fork_resume::Program::parse(bytes, PAGE_BYTES)?;
    let generated = fork_resume::generate(&[(&index, bytes)], &sites)?;
    let module = Module::new(store.engine(), &generated.bytes)?;

    let leaf = FuncType::new(store.engine(), [], [ValType::I32]);
    let leaf = Func::new(&mut store, leaf, move |mut caller: Caller<'_, GuestHost>, _, results| {
        // Every frame has been read.
        if owned {
            unmap(&mut caller, root).map_err(wasmtime::Error::from_anyhow)?;
        }
        results[0] = Val::I32(value);
        Ok(())
    });
    let functions = export(&mut store, abi::WPK_FORK_RESUME_FUNCTIONS_EXPORT)?.into_table();
    let functions = functions.context("the program has no table of its functions")?;
    let (own, cursor) = (fork_resume::program_module(0), fork_resume::cursor_import(0));
    let mut imports = Vec::new();
    for import in module.imports() {
        let name = import.name();
        imports.push(if import.module() == own {
            match name.strip_prefix(abi::WPK_FORK_RESUME_FUNCTION_IMPORT_PREFIX) {
                Some(slot) => {
                    let function = functions.get(&mut store, slot.parse()?).context("no such function")?;
                    Extern::Func(*function.as_func().flatten().context("an empty function slot")?)
                }
                None => export(&mut store, name)?,
            }
        } else if name == abi::WPK_FORK_RESUME_GENERATED_LEAF_IMPORT {
            leaf.into()
        } else {
            let initial = match name {
                _ if name == cursor => outermost as i32,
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

/// Give back the chunks of a stack.
fn unmap(caller: &mut Caller<'_, GuestHost>, root: u32) -> Result<()> {
    let mut chunk = root;
    while chunk != 0 {
        let host = caller.data();
        let (next, capacity) = (word(host, chunk + CHUNK_NEXT)?, word(host, chunk + CHUNK_CAPACITY)?);
        let result = system_call(&mut *caller, Syscall::Munmap as u32, [chunk.into(), capacity.into(), 0, 0, 0, 0])?;
        ensure!(result == 0, "a saved stack could not be unmapped: {result}");
        chunk = next;
    }
    Ok(())
}

fn export(mut store: impl AsContextMut<Data = GuestHost>, name: &str) -> Result<Extern> {
    let mut store = store.as_context_mut();
    let instance = forks(store.data_mut())?.instance.context("the program has not started")?;
    instance.get_export(store, name).with_context(|| format!("the program does not export {name}"))
}

/// Call an export that moves the program between running and saving.
fn control(mut store: impl AsContextMut<Data = GuestHost>, name: &str, address: Option<u32>) -> Result<()> {
    let function = export(&mut store, name)?.into_func().context("a control export is no function")?;
    let arguments: Vec<Val> = address.iter().map(|&address| Val::I32(address as i32)).collect();
    Ok(function.call(store, &arguments, &mut [])?)
}
