//! Dedicated kernel and guest threads, using the same shared mailbox as the
//! JavaScript hosts. This runner serves the capabilities exercised by the
//! smoke fixture and short, single-process build commands, which may have
//! threads (`tasks`). Reaching any unimplemented import fails the run.

mod deferred;
mod directories;
mod disk;
mod tasks;

use anyhow::{Context, Result, bail, ensure};
use runtime_core::cpu_time::CpuTime;
use runtime_core::kandelo_image_write::{
    Content, KandeloImageConfig, KandeloImageWriter, NoContent,
};
use runtime_core::vfsi_container::{self, ContainerSections};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tasks::{Event, Launch, Parked, Tasks};
use wasm_posix_shared::disk_contract::{OPEN_CONVERT_IMAGE, OPEN_UPGRADE, OPEN_UPGRADE_DEVELOPMENT};
use wasm_posix_shared::{
    platform_limits, process_layout_contract, process_memory, thread_slot_contract,
};

use wasm_posix_shared::{
    ABI_VERSION, Errno, ProcessMemoryAccess, Syscall, WasmStat,
    abi::{
        HOST_ADAPTER_MANIFEST_MAGIC, HOST_ADAPTER_MANIFEST_SIZE, HOST_ADAPTER_VERSION,
        HostAdapterManifest, WPK_FORK_EXCEPTION_IMPORT_ACTIVATION,
        WPK_FORK_EXPORT_MODULE_BOOTSTRAP, WPK_FORK_MODULE_STATE_IMPORT_TABLE_GENERATION_ADDR,
        WPK_FORK_REFERENCE_IMPORT_GC_TRANSIT, WPK_FORK_RESUME_IMPORT_TABLE,
        WPK_FORK_UNWIND_TAG_IMPORT_MODULE, WPK_FORK_UNWIND_TAG_IMPORT_NAME,
        extended_syscalls::SYS_CLONE,
    },
    channel::*,
    clock, direct_entry,
    mmap::MAP_ANONYMOUS,
    mode, syscall_submit, wait_completion_wire as wait,
};
use wasmtime::{
    Caller, Config, Engine, Extern, ExternType, FuncType, Global, GlobalType, Linker, MemoryType,
    Module, Mutability, OptLevel, Ref, RefType, SharedMemory, Store, Table, TableType, Tag,
    TagType, Val, ValType,
};

const PAGE_BYTES: usize = process_memory::WASM_PAGE_SIZE as usize;
/// The kernel opens the program this runner starts as this file.
const PROGRAM_HANDLE: i64 = 1000;
const LIMIT: Duration = Duration::from_secs(10);
const GUEST_WASM_STACK: usize = 32 << 20;
const GUEST_THREAD_STACK: usize = GUEST_WASM_STACK + (4 << 20);
const USAGE: &str = "usage: host-native image <rootfs.kandelo-disk> | run <kernel.wasm> <rootfs.kandelo-disk> <guest.wasm> | exec <kernel.wasm> <rootfs.kandelo-disk> <guest.wasm> [--env KEY=VALUE]... [--mount <guest path>=<directory>]... [--image-sha256 <digest>] [--deferred-files <directory> [--break-first-try]] [--saved-computer <directory> [--older-journal | --upgrade] [--compact]] -- <argv0> [args...]";

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, path] if command == "image" => {
            let mut writer = KandeloImageWriter::mkfs(KandeloImageConfig::fixed(2 * 1024 * 1024))
                .map_err(|e| anyhow::anyhow!("create smoke image: {e:?}"))?;
            writer
                .create_file(writer.root(), b"probe", 0o644, Content::Bytes(b"kandelo\n"))
                .map_err(|e| anyhow::anyhow!("write smoke image: {e:?}"))?;
            let text = b"not in the image\n";
            let digest = Sha256::digest(text);
            writer
                .create_deferred_file(
                    writer.root(),
                    b"deferred",
                    0o644,
                    text.len() as u64,
                    0,
                    b"",
                    b"deferred.txt",
                    &digest,
                    b"",
                )
                .map_err(|e| anyhow::anyhow!("name a deferred file: {e:?}"))?;
            writer
                .declare_deferred_section()
                .map_err(|e| anyhow::anyhow!("mark the deferred files of the smoke image: {e:?}"))?;
            let body = writer
                .finish()
                .and_then(|image| image.to_vec(&NoContent))
                .map_err(|e| anyhow::anyhow!("serialize smoke image: {e:?}"))?;
            let image = vfsi_container::wrap(
                &body,
                &ContainerSections {
                    lazy_json: b"",
                    archive_json: None,
                    metadata_json: None,
                    kernel_lazy: None,
                },
            )
            .map_err(|e| anyhow::anyhow!("wrap smoke image: {e:?}"))?;
            std::fs::write(path, image)?;
        }
        [command, kernel, image, guest] if command == "run" => {
            let result = run(
                Path::new(kernel),
                &std::fs::read(image)?,
                Path::new(guest),
                Startup::default(),
            )?;
            ensure!(
                result.status == 0,
                "fixture exited with status {}",
                result.status
            );
            ensure!(
                result.parked > 0,
                "fixture completed without exercising kernel-owned parking"
            );
            println!(
                "Wasmtime guest exited successfully after {} kernel-owned wait(s)",
                result.parked
            );
        }
        [command, kernel, image, guest, startup @ ..] if command == "exec" => {
            let result = run(
                Path::new(kernel),
                &std::fs::read(image)?,
                Path::new(guest),
                Startup::parse(startup)?,
            )?;
            io::stdout().flush()?;
            io::stderr().flush()?;
            std::process::exit(result.status);
        }
        _ => bail!(USAGE),
    }
    Ok(())
}

#[derive(Default)]
struct Startup {
    argv: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    /// Guest path and directory of this machine.
    mounts: Vec<(String, PathBuf)>,
    /// The SHA-256 digest the image must have, as little-endian words.
    image_sha256: Option<[u32; 8]>,
    deferred: deferred::Source,
    /// The directory of a saved computer, which gets the guest's changes.
    saved: Option<PathBuf>,
    /// How it opens (`disk_contract`), when not in the usual way.
    open: Option<u32>,
    /// Compact its disk after the guest.
    compact: bool,
}

impl Startup {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut args = args.iter().map(|value| {
            value
                .to_str()
                .context("guest command metadata must be UTF-8")
        });
        let mut env = Vec::new();
        let mut mounts = Vec::new();
        let mut image_sha256 = None;
        let mut deferred = deferred::Source::default();
        let mut saved = None;
        let mut open = None;
        let mut compact = false;
        loop {
            match args.next().transpose()? {
                Some("--") => break,
                Some("--env") => {
                    let entry = args.next().transpose()?.context("missing --env value")?;
                    ensure!(
                        entry
                            .split_once('=')
                            .is_some_and(|(key, _)| !key.is_empty()),
                        "expected --env KEY=VALUE"
                    );
                    env.push(entry.as_bytes().to_vec());
                }
                Some("--image-sha256") => {
                    let digest = args.next().transpose()?.context("missing --image-sha256 value")?;
                    ensure!(digest.len() == 64 && digest.is_ascii(), "expected a SHA-256 digest");
                    let mut words = [0; 8];
                    for (word, hex) in words.iter_mut().zip(digest.as_bytes().chunks_exact(8)) {
                        let hex = std::str::from_utf8(hex)?;
                        *word = u32::from_str_radix(hex, 16)?.swap_bytes();
                    }
                    image_sha256 = Some(words);
                }
                Some("--deferred-files") => {
                    let directory = args.next().transpose()?;
                    let directory = directory.context("missing --deferred-files value")?;
                    deferred.directory = Some(PathBuf::from(directory));
                }
                Some("--saved-computer") => {
                    let directory = args.next().transpose()?;
                    saved = Some(PathBuf::from(directory.context("missing --saved-computer value")?));
                }
                Some("--older-journal") => open = Some(0),
                Some("--upgrade") => open = Some(OPEN_UPGRADE | OPEN_UPGRADE_DEVELOPMENT),
                Some("--compact") => compact = true,
                Some("--break-first-try") => deferred.break_first = true,
                Some("--mount") => {
                    let entry = args.next().transpose()?.context("missing --mount value")?;
                    let (path, directory) = entry
                        .split_once('=')
                        .filter(|(path, _)| path.len() > 1 && path.starts_with('/'))
                        .context("expected --mount /GUEST/PATH=DIRECTORY")?;
                    mounts.push((path.to_owned(), PathBuf::from(directory)));
                }
                _ => bail!(USAGE),
            }
        }
        let argv = args
            .map(|arg| Ok(arg?.as_bytes().to_vec()))
            .collect::<Result<Vec<_>>>()?;
        ensure!(!argv.is_empty(), "guest command requires argv0");
        ensure!(
            argv.len() <= platform_limits::PROCESS_STARTUP_MAX_ARGV_COUNT,
            "too many guest arguments"
        );
        ensure!(
            env.len() <= platform_limits::PROCESS_STARTUP_MAX_ENVP_COUNT,
            "too many guest environment entries"
        );
        let mut size = (argv.len() + env.len() + 2) * size_of::<u32>();
        for entry in argv.iter().chain(&env) {
            ensure!(
                entry.len() <= platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES,
                "guest argument or environment entry is too large"
            );
            size += entry.len() + 1;
        }
        ensure!(
            size <= platform_limits::ARG_MAX_BYTES,
            "guest startup metadata exceeds ARG_MAX"
        );
        Ok(Self { argv, env, mounts, image_sha256, deferred, saved, open, compact })
    }
}

fn wasm_memory(module: &Module) -> Result<wasmtime::MemoryType> {
    module
        .imports()
        .find_map(|import| match import.ty() {
            ExternType::Memory(memory) if import.module() == "env" && import.name() == "memory" => {
                Some(memory)
            }
            _ => None,
        })
        .context("missing env.memory import")
}

/// Access the engine's shared bytes without producing slices that promise
/// exclusive access. The kernel runs serially, and the guest does not touch
/// request or result bytes while it has yielded the channel to the pump.
fn read(memory: &SharedMemory, addr: u64, size: usize) -> Result<Vec<u8>> {
    let range = memory_range(memory, addr, size).context("shared memory read out of range")?;
    Ok(range
        .iter()
        .map(|byte| unsafe { AtomicU8::from_ptr(byte.get()).load(Ordering::Relaxed) })
        .collect())
}

fn write(memory: &SharedMemory, addr: u64, bytes: &[u8]) -> Result<()> {
    let range =
        memory_range(memory, addr, bytes.len()).context("shared memory write out of range")?;
    write_range(range, bytes);
    Ok(())
}

fn write_range(range: &[std::cell::UnsafeCell<u8>], bytes: &[u8]) {
    for (dst, &value) in range.iter().zip(bytes) {
        unsafe { AtomicU8::from_ptr(dst.get()).store(value, Ordering::Relaxed) };
    }
}

fn memory_range(
    memory: &SharedMemory,
    addr: u64,
    size: usize,
) -> Option<&[std::cell::UnsafeCell<u8>]> {
    let start = usize::try_from(addr).ok()?;
    memory.data().get(start..start.checked_add(size)?)
}

fn atomic_status(memory: &SharedMemory, channel: u64) -> &AtomicU32 {
    // SAFETY: the channel starts on a Wasm page. Its status word is aligned
    // and always accessed atomically, including in the guest's libc.
    let byte = &memory.data()[channel as usize + STATUS_OFFSET];
    unsafe { AtomicU32::from_ptr(byte.get().cast()) }
}

struct KernelHost {
    memory: SharedMemory,
    /// The process's memory, which is made once the kernel knows its program.
    guest: Option<SharedMemory>,
    /// The file behind `PROGRAM_HANDLE`.
    program: Vec<u8>,
    image: Vec<u8>,
    directories: directories::Directories,
    deferred: deferred::Deferred,
    disk: disk::Disk,
    process: u32,
    clock_start: Instant,
    /// By thread id.
    task_cpu: BTreeMap<u32, TaskCpu>,
}

/// Estimate time for one guest thread using the same boundaries
/// as the JavaScript hosts. A parked request owns neither running interval.
#[derive(Default)]
struct TaskCpu {
    total: CpuTime,
    guest_started: Option<Instant>,
    kernel_started: Option<Instant>,
}

impl TaskCpu {
    fn enter_kernel(&mut self, now: Instant) {
        if let Some(start) = self.guest_started.take() {
            self.total.user_ns = self.total.user_ns.saturating_add(elapsed_ns(start, now));
        }
        self.kernel_started = Some(now);
    }

    fn sample(&self, now: Instant) -> CpuTime {
        let in_kernel = self
            .kernel_started
            .map_or(0, |start| elapsed_ns(start, now));
        self.total.saturating_add(CpuTime::new(0, in_kernel))
    }

    fn leave_kernel(&mut self, now: Instant) {
        self.total = self.sample(now);
        self.kernel_started = None;
    }
}

fn elapsed_ns(start: Instant, end: Instant) -> u64 {
    u64::try_from(end.duration_since(start).as_nanos()).unwrap_or(u64::MAX)
}

fn link_kernel(
    engine: &Engine,
    module: &Module,
    store: &mut Store<KernelHost>,
) -> Result<wasmtime::Instance> {
    let mut linker = Linker::new(engine);
    let memory = store.data().memory.clone();
    linker.define(&mut *store, "env", "memory", memory)?;
    linker.func_wrap("env", "host_is_thread_worker", || -> i32 { 0 })?;
    linker.func_wrap(
        "env",
        "host_read",
        |handle: i64, _ptr: u32, _len: u32| -> i32 {
            if handle == 0 {
                0
            } else {
                -(Errno::EBADF as i32)
            }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_write",
        |caller: Caller<'_, KernelHost>, handle: i64, ptr: u32, len: u32| -> i32 {
            let Ok(bytes) = read(&caller.data().memory, u64::from(ptr), len as usize) else {
                return -(Errno::EFAULT as i32);
            };
            let written = match handle {
                1 => io::stdout().lock().write_all(&bytes),
                2 => io::stderr().lock().write_all(&bytes),
                _ => return -(Errno::EBADF as i32),
            };
            match written {
                Ok(()) => len as i32,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => -(Errno::EPIPE as i32),
                Err(_) => -(Errno::EIO as i32),
            }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_image_read",
        |caller: Caller<'_, KernelHost>, ptr: u32, len: u32, lo: u32, hi: u32| -> i32 {
            let host = caller.data();
            let offset = (u64::from(hi) << 32) | u64::from(lo);
            let Ok(start) = usize::try_from(offset) else {
                return 0;
            };
            let bytes = host.image.get(start..).unwrap_or_default();
            let bytes = &bytes[..bytes.len().min(len as usize)];
            match write(&host.memory, u64::from(ptr), bytes) {
                Ok(()) => bytes.len() as i32,
                Err(_) => -(Errno::EFAULT as i32),
            }
        },
    )?;
    link_program_file(&mut linker)?;
    directories::link(&mut linker)?;
    deferred::link(&mut linker)?;
    disk::link(&mut linker)?;
    linker.func_wrap(
        "env",
        "host_getrandom",
        |caller: Caller<'_, KernelHost>, ptr: u32, len: u32| -> wasmtime::Result<i32> {
            let mut bytes = vec![0; len as usize];
            File::open("/dev/urandom")?.read_exact(&mut bytes)?;
            Ok(match write(&caller.data().memory, u64::from(ptr), &bytes) {
                Ok(()) => len as i32,
                Err(_) => -(Errno::EFAULT as i32),
            })
        },
    )?;
    linker.func_wrap(
        "env",
        "host_clock_gettime",
        |caller: Caller<'_, KernelHost>, id: u32, sec: u32, nsec: u32| -> i32 {
            let host = caller.data();
            let elapsed = match id {
                clock::CLOCK_REALTIME => match SystemTime::now().duration_since(UNIX_EPOCH) {
                    Ok(elapsed) => elapsed,
                    Err(_) => return -(Errno::EOVERFLOW as i32),
                },
                clock::CLOCK_MONOTONIC => host.clock_start.elapsed(),
                _ => return -(Errno::EINVAL as i32),
            };
            if write(
                &host.memory,
                u64::from(sec),
                &(elapsed.as_secs() as i64).to_le_bytes(),
            )
            .is_err()
                || write(
                    &host.memory,
                    u64::from(nsec),
                    &i64::from(elapsed.subsec_nanos()).to_le_bytes(),
                )
                .is_err()
            {
                return -(Errno::EFAULT as i32);
            }
            0
        },
    )?;
    linker.func_wrap(
        "env",
        "host_task_cpu_time",
        |caller: Caller<'_, KernelHost>,
         pid: u32,
         tid: u32,
         user_ptr: u32,
         system_ptr: u32|
         -> i32 {
            let host = caller.data();
            let Some(user) = memory_range(&host.memory, u64::from(user_ptr), 8) else {
                return -(Errno::EFAULT as i32);
            };
            let Some(system) = memory_range(&host.memory, u64::from(system_ptr), 8) else {
                return -(Errno::EFAULT as i32);
            };
            let Some(cpu) = host.task_cpu.get(&tid).filter(|_| pid == host.process) else {
                return -(Errno::ESRCH as i32);
            };
            let CpuTime { user_ns, system_ns } = cpu.sample(Instant::now());
            write_range(user, &user_ns.to_le_bytes());
            write_range(system, &system_ns.to_le_bytes());
            0
        },
    )?;
    linker.func_wrap(
        "env",
        "host_proc_validate_range",
        |caller: Caller<'_, KernelHost>, pid: u32, addr: u64, len: u32, access: u32| -> i32 {
            if access != ProcessMemoryAccess::Read as u32
                && access != ProcessMemoryAccess::Write as u32
            {
                return -(Errno::EINVAL as i32);
            }
            // The smoke guest uses linear Wasm memory with the same bounds
            // for reads and writes.
            let host = caller.data();
            let guest = host.guest.as_ref().filter(|_| pid == host.process);
            if guest.is_none_or(|guest| memory_range(guest, addr, len as usize).is_none()) {
                return -(Errno::EFAULT as i32);
            }
            0
        },
    )?;
    for (name, read_guest) in [
        ("host_proc_read_bytes", true),
        ("host_proc_write_bytes", false),
    ] {
        linker.func_wrap(
            "env",
            name,
            move |caller: Caller<'_, KernelHost>, pid: u32, addr: u64, ptr: u32, len: u32| -> i32 {
                let host = caller.data();
                let Some(guest) = host.guest.as_ref().filter(|_| pid == host.process) else {
                    return -(Errno::ESRCH as i32);
                };
                let (from, from_addr, to, to_addr) = if read_guest {
                    (guest, addr, &host.memory, u64::from(ptr))
                } else {
                    (&host.memory, u64::from(ptr), guest, addr)
                };
                match read(from, from_addr, len as usize)
                    .and_then(|bytes| write(to, to_addr, &bytes))
                {
                    Ok(()) => 0,
                    Err(_) => -(Errno::EFAULT as i32),
                }
            },
        )?;
    }
    linker.define_unknown_imports_as_traps(module)?;
    Ok(linker.instantiate(store, module)?)
}

/// Let the kernel read the program this runner starts, which is a file here
/// and in no file system of the guest. Every other handle is one of
/// `directories`.
fn link_program_file(linker: &mut Linker<KernelHost>) -> Result<()> {
    linker.func_wrap(
        "env",
        "host_fstat",
        |caller: Caller<'_, KernelHost>, handle: i64, out: u32| -> i32 {
            if handle != PROGRAM_HANDLE {
                return directories::fstat(&caller, handle, out);
            }
            let host = caller.data();
            let mut stat = [0u8; size_of::<WasmStat>()];
            let mode = mode::S_IFREG | 0o555;
            stat[offset_of!(WasmStat, st_mode)..][..4].copy_from_slice(&mode.to_le_bytes());
            let size = host.program.len() as u64;
            stat[offset_of!(WasmStat, st_size)..][..8].copy_from_slice(&size.to_le_bytes());
            match write(&host.memory, out.into(), &stat) {
                Ok(()) => 0,
                Err(_) => -(Errno::EFAULT as i32),
            }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_pread",
        |caller: Caller<'_, KernelHost>,
         handle: i64,
         out: u32,
         len: u32,
         lo: u32,
         hi: i32|
         -> i32 {
            if handle != PROGRAM_HANDLE {
                return directories::pread(&caller, handle, out, len, lo, hi);
            }
            let host = caller.data();
            let start = (i64::from(hi) << 32 | i64::from(lo)) as usize;
            let bytes = host.program.get(start..).unwrap_or_default();
            let bytes = &bytes[..bytes.len().min(len as usize)];
            match write(&host.memory, out.into(), bytes) {
                Ok(()) => bytes.len() as i32,
                Err(_) => -(Errno::EFAULT as i32),
            }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_close",
        |mut caller: Caller<'_, KernelHost>, handle: i64| -> i32 {
            if handle == PROGRAM_HANDLE {
                return 0;
            }
            directories::close(&mut caller, handle)
        },
    )?;
    Ok(())
}

/// Grow the guest's memory to `end` if it is smaller.
fn cover(memory: &SharedMemory, end: u64) -> Result<()> {
    let pages = end.div_ceil(PAGE_BYTES as u64);
    let size = memory.size();
    if pages > size {
        memory.grow(pages - size)?;
    }
    Ok(())
}

fn check(label: &str, result: i32) -> Result<i32> {
    ensure!(result >= 0, "{label} returned {result}");
    Ok(result)
}

struct GuestExit {
    status: i32,
    parked: usize,
}

fn run(kernel_path: &Path, image: &[u8], guest_path: &Path, startup: Startup) -> Result<GuestExit> {
    let mut config = Config::new();
    config
        .wasm_threads(true)
        .shared_memory(true)
        .wasm_exceptions(true)
        // Each command builds an engine and runs once. Favor startup cost.
        .cranelift_opt_level(OptLevel::None);
    let engine = Engine::new(&config)?;
    let kernel_module = Module::from_file(&engine, kernel_path)?;
    let kernel_mem = SharedMemory::new(&engine, wasm_memory(&kernel_module)?)?;
    // Keep the kernel's stack limit. A separate guest thread can support the
    // same large interpreter startup recursion as the Node build worker.
    let guest_engine = Engine::new(
        config
            .async_stack_size(GUEST_THREAD_STACK)
            .max_wasm_stack(GUEST_WASM_STACK),
    )?;
    let guest_bytes = std::fs::read(guest_path)?;
    let guest_module = Module::new(&guest_engine, &guest_bytes)?;
    let mut store = Store::new(
        &engine,
        KernelHost {
            memory: kernel_mem.clone(),
            guest: None,
            program: guest_bytes,
            image: image.to_vec(),
            directories: Default::default(),
            deferred: deferred::Deferred::new(startup.deferred.clone()),
            disk: disk::Disk::new(startup.saved.clone().unwrap_or_default()),
            process: 0,
            clock_start: Instant::now(),
            task_cpu: BTreeMap::new(),
        },
    );
    let kernel = link_kernel(&engine, &kernel_module, &mut store)?;
    let abi = kernel
        .get_typed_func::<(), u32>(&mut store, "__abi_version")?
        .call(&mut store, ())?;
    ensure!(
        abi == ABI_VERSION,
        "kernel ABI {abi} differs from runner ABI {ABI_VERSION}"
    );
    let manifest_len = kernel
        .get_typed_func::<(), u32>(&mut store, "kernel_host_adapter_manifest_len")?
        .call(&mut store, ())?;
    ensure!(
        manifest_len == u32::from(HOST_ADAPTER_MANIFEST_SIZE),
        "unexpected kernel host manifest size {manifest_len}"
    );
    let manifest_ptr = kernel
        .get_typed_func::<(), u32>(&mut store, "kernel_host_adapter_manifest_ptr")?
        .call(&mut store, ())?;
    let manifest = read(&kernel_mem, u64::from(manifest_ptr), manifest_len as usize)?;
    ensure!(
        u32_at(&manifest, 0) == HOST_ADAPTER_MANIFEST_MAGIC,
        "wrong kernel host manifest magic"
    );
    let adapter = u32_at(
        &manifest,
        core::mem::offset_of!(HostAdapterManifest, required_host_adapter_version),
    );
    ensure!(
        adapter == HOST_ADAPTER_VERSION,
        "kernel host ABI {adapter} differs from runner ABI {HOST_ADAPTER_VERSION}"
    );
    let scratch = kernel
        .get_typed_func::<u32, u32>(&mut store, "kernel_alloc_scratch")?
        .call(&mut store, MIN_CHANNEL_SIZE as u32)?;
    ensure!(scratch != 0, "failed to allocate kernel channel scratch");
    let mut roots = Vec::new();
    for (path, directory) in &startup.mounts {
        let handle = store.data_mut().directories.mount(directory)?;
        roots.extend(handle.to_le_bytes());
        roots.extend(path.as_bytes());
        roots.push(0);
    }
    ensure!(roots.len() <= MIN_CHANNEL_SIZE, "too many mounts");
    write(&kernel_mem, scratch.into(), &roots)?;
    let mount = kernel.get_typed_func::<(u32, u32), i32>(
        &mut store,
        "kernel_rootfs_set_foreign_mount_roots",
    )?;
    check("mount directories", mount.call(&mut store, (scratch, roots.len() as u32))?)?;
    let saved = (startup.saved.is_some(), startup.compact);
    let length = image.len() as u64;
    if let Some(expected) = &startup.image_sha256 {
        let [a, b, c, d, e, f, g, h] = *expected;
        let words = (length as u32, (length >> 32) as u32, a, b, c, d, e, f, g, h);
        let intact = kernel
            .get_typed_func::<(u32, u32, u32, u32, u32, u32, u32, u32, u32, u32), i32>(
                &mut store,
                "kernel_rootfs_check_image",
            )?
            .call(&mut store, words)?;
        ensure!(check("check image", intact)? == 1, "the image is damaged");
    }
    let serve_tmp = kernel.get_typed_func::<i32, i32>(&mut store, "kernel_set_tmpfs_enabled")?;
    check("enable tmpfs", serve_tmp.call(&mut store, 1)?)?;
    if startup.saved.is_some() {
        disk::open(&mut store, &kernel, scratch, startup.open.unwrap_or(OPEN_CONVERT_IMAGE))?;
    } else {
        let load =
            kernel.get_typed_func::<(u32, u32), i32>(&mut store, "kernel_rootfs_load_image")?;
        check(
            "load image",
            load.call(&mut store, (length as u32, (length >> 32) as u32))?,
        )?;
        let enable = kernel.get_typed_func::<i32, i32>(&mut store, "kernel_set_rootfs_enabled")?;
        check("enable rootfs", enable.call(&mut store, 1)?)?;
    }
    let create = kernel.get_typed_func::<(), i32>(&mut store, "kernel_create_process")?;
    let pid = check("create process", create.call(&mut store, ())?)? as u32;
    store.data_mut().process = pid;
    // The kernel's syscall submit module supplies the guest's
    // `kandelo.syscall-submit.v1` or `.v2` import (run_guest). Compiled for
    // the guest engine, which runs it on the guest's memory.
    let submit_ptr = kernel
        .get_typed_func::<(), u32>(&mut store, "kernel_syscall_submit_module32_ptr")?
        .call(&mut store, ())?;
    let submit_len = kernel
        .get_typed_func::<(), u32>(&mut store, "kernel_syscall_submit_module32_len")?
        .call(&mut store, ())?;
    let submit_module = Module::new(
        &guest_engine,
        read(&kernel_mem, u64::from(submit_ptr), submit_len as usize)?,
    )?;

    // The kernel reads the program and says what memory it needs.
    let name = b"program";
    write(&kernel_mem, scratch.into(), name)?;
    let attach = kernel.get_typed_func::<(u32, i64, u32, u32), i32>(
        &mut store,
        "kernel_process_attach_exe_handle",
    )?;
    check(
        "attach program",
        attach.call(
            &mut store,
            (pid, PROGRAM_HANDLE, scratch, name.len() as u32),
        )?,
    )?;
    const LAYOUT: u32 = process_layout_contract::RECORD_BYTES;
    let lay_out = kernel.get_typed_func::<(u32, u32, u32, u32, u32), i32>(
        &mut store,
        "kernel_host_program_layout",
    )?;
    let limits = (
        process_memory::DEFAULT_MAX_PAGES,
        process_memory::DEFAULT_THREAD_SLOTS,
    );
    check(
        "lay out program",
        lay_out.call(&mut store, (pid, limits.0, limits.1, scratch, LAYOUT))?,
    )?;
    let layout = read(&kernel_mem, scratch.into(), LAYOUT as usize)?;
    let field = |index: usize| u64_at(&layout, index * 8);
    ensure!(field(0) == 4, "native runner needs a wasm32 guest");
    let guest_type = MemoryType::shared(field(1).try_into()?, field(2).try_into()?);
    let guest_mem = SharedMemory::new(&guest_engine, guest_type)?;
    store.data_mut().guest = Some(guest_mem.clone());
    let channel = field(3);
    let set_channel =
        kernel.get_typed_func::<(u32, u64), i32>(&mut store, "kernel_set_main_channel_addr")?;
    check(
        "register channel",
        set_channel.call(&mut store, (pid, channel))?,
    )?;

    let mut tasks = Tasks::new(Guest {
        engine: guest_engine,
        module: guest_module,
        submit_module,
        memory: guest_mem.clone(),
    });
    store.data_mut().task_cpu.insert(pid, TaskCpu::default());
    tasks.start_main(pid, channel, startup)?;
    let bind = kernel.get_typed_func::<(u32, u32), i32>(&mut store, "kernel_set_current_tid")?;
    let raw =
        kernel.get_typed_func::<(u32, u32, u32, i64), i32>(&mut store, "kernel_handle_channel")?;
    let guest_io =
        kernel.get_typed_func::<(u32, u32, u32, i64), i32>(&mut store, "kernel_handle_guest_io")?;
    let record = kernel
        .get_typed_func::<(u32, u32, u32), i32>(&mut store, "kernel_handle_channel_record")?;
    let drain = kernel
        .get_typed_func::<(u32, u32, u32), i32>(&mut store, "kernel_drain_wait_completions")?;
    let next = kernel.get_typed_func::<(), i64>(&mut store, "kernel_wait_next_timeout_ns")?;
    let create_thread = kernel
        .get_typed_func::<(u32, u32, u64, u32, u32), i32>(&mut store, "kernel_thread_create")?;
    let launch_failed =
        kernel.get_typed_func::<(u32, u32, u32), i32>(&mut store, "kernel_thread_launch_failed")?;
    let thread_exit =
        kernel.get_typed_func::<(u32, u32, u32), i64>(&mut store, "kernel_thread_exit")?;
    let give_back =
        kernel.get_typed_func::<(u32, u32), i32>(&mut store, "kernel_give_back_thread_slot")?;
    let get_exit_status =
        kernel.get_typed_func::<u32, i32>(&mut store, "kernel_get_process_exit_status")?;
    let deadline = Instant::now() + LIMIT;
    let retry_token =
        kernel.get_typed_func::<(u32, u32, u32), i64>(&mut store, "kernel_blocking_retry_token")?;
    let release_retry =
        kernel.get_typed_func::<(u32, u32, i64), i32>(&mut store, "kernel_blocking_retry_release")?;
    let mut parked = 0;
    // Threads whose call needs a deferred file, with the token that names what
    // the call works on: those still waiting, and those to try again.
    let mut waiting: Vec<(u32, i64)> = Vec::new();
    let mut again = Vec::new();
    let scalar_io = [
        Syscall::Read,
        Syscall::Write,
        Syscall::Pread,
        Syscall::Pwrite,
    ]
    .map(|call| call as u32);
    loop {
        if deferred::run(&mut store, &kernel, scratch)? {
            again.append(&mut waiting);
        }
        // What the last kernel entry finished for any thread.
        loop {
            let found = check(
                "drain wait",
                drain.call(&mut store, (scratch, wait::RECORD_BYTES as u32, 1))?,
            )?;
            if found == 0 {
                break;
            }
            let completion = read(&kernel_mem, u64::from(scratch), wait::RECORD_BYTES)?;
            ensure!(
                u32_at(&completion, wait::PID_OFFSET) == pid
                    && u32_at(&completion, wait::FLAGS_OFFSET) == 0,
                "unsupported wait completion"
            );
            let tid = u32_at(&completion, wait::TID_OFFSET);
            let request = tasks.unpark(tid, u64_at(&completion, wait::GENERATION_OFFSET))?;
            let returned = i32::from_le_bytes(completion[wait::VALUE_OFFSET..][..4].try_into()?);
            answer(
                &guest_mem,
                tasks.channel(tid)?,
                returned,
                request.data.as_deref(),
            )?;
            cpu(&mut store, tid).guest_started = Some(Instant::now());
            tasks.answer(tid)?;
        }

        let status = get_exit_status.call(&mut store, pid)?;
        if status >= 0 {
            tasks.tear_down()?;
            while !tasks.is_empty() {
                let event = tasks.events().recv_timeout(LIMIT);
                match event.context("a guest thread did not unwind after exit_group")? {
                    Event::Request(_) => {}
                    Event::Ended(tid, result) => {
                        // It was made to trap where it waited.
                        if let Err(error) = result
                            && error.downcast_ref::<wasmtime::Trap>()
                                != Some(&wasmtime::Trap::UnreachableCodeReached)
                        {
                            return Err(error);
                        }
                        tasks.ended(tid)?;
                    }
                }
            }
            if saved.0 {
                let sync =
                    kernel.get_typed_func::<(), i32>(&mut store, "kernel_rootfs_sync_persistence")?;
                check("save the disk", sync.call(&mut store, ())?)?;
                disk::pump(&mut store, &kernel, scratch)?;
                if saved.1 {
                    disk::compact(&mut store, &kernel, scratch)?;
                }
            }
            return Ok(GuestExit { status, parked });
        }

        let left = deadline.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "guest did not finish in time");
        let timeout = match u64::try_from(next.call(&mut store, ())?) {
            Ok(due) => left.min(Duration::from_nanos(due)),
            Err(_) => left,
        };
        let timeout = store
            .data()
            .deferred
            .alarm()
            .map_or(timeout, |due| timeout.min(due));
        let retry = again.pop();
        let event = match retry {
            Some((tid, _)) => Ok(Event::Request(tid)),
            None => tasks.events().recv_timeout(timeout),
        };
        let token = retry.map_or(0, |(_, token)| token);
        let tid = match event {
            Ok(Event::Request(tid)) => tid,
            Ok(Event::Ended(tid, result)) => {
                result.with_context(|| format!("guest thread {tid} failed"))?;
                ensure!(tid != pid, "guest returned before publishing exit_group");
                // The kernel clears the thread's word and wakes who joins it.
                let word = thread_exit.call(&mut store, (pid, tid, 1))?;
                ensure!(word >= 0, "thread {tid} exit returned {word}");
                store.data_mut().task_cpu.remove(&tid);
                if let Some(slot) = tasks.ended(tid)? {
                    check(
                        "give back thread slot",
                        give_back.call(&mut store, (pid, slot))?,
                    )?;
                }
                continue;
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => bail!("every guest thread is gone"),
        };

        let channel = tasks.channel(tid)?;
        cpu(&mut store, tid).enter_kernel(Instant::now());
        let mut request = vec![0; MIN_CHANNEL_SIZE];
        request[SYSCALL_OFFSET..].copy_from_slice(&read(
            &guest_mem,
            channel + SYSCALL_OFFSET as u64,
            MIN_CHANNEL_SIZE - SYSCALL_OFFSET,
        )?);
        let number = u32_at(&request, SYSCALL_OFFSET);
        let flags = u32_at(&request, REQUEST_FLAGS_OFFSET);
        check("bind task", bind.call(&mut store, (pid, tid))?)
            .with_context(|| format!("dispatch guest syscall {number}"))?;
        if number == SYS_CLONE {
            const LENGTH: u32 = thread_slot_contract::LAUNCH_RECORD_BYTES;
            let mut returned =
                create_thread.call(&mut store, (pid, tid, channel, scratch, LENGTH))?;
            if returned == 0 {
                let launch = Launch::decode(&read(&kernel_mem, scratch.into(), LENGTH as usize)?)?;
                returned = match tasks.start_thread(&launch) {
                    Ok(()) => {
                        let cpu = TaskCpu {
                            guest_started: Some(Instant::now()),
                            ..Default::default()
                        };
                        store.data_mut().task_cpu.insert(launch.tid, cpu);
                        launch.tid as i32
                    }
                    Err(error) => {
                        eprintln!(
                            "host-native: thread {} did not start: {error:#}",
                            launch.tid
                        );
                        check(
                            "undo clone",
                            launch_failed.call(&mut store, (pid, launch.tid, 0))?,
                        )?;
                        -(Errno::ENOMEM as i32)
                    }
                };
            }
            answer(&guest_mem, channel, returned, None)?;
        } else {
            let via_guest_io = scalar_io.contains(&number);
            let is_record = flags & REQUEST_FLAG_OPAQUE_RECORD != 0;
            let mapping = (number == Syscall::Mmap as u32)
                .then(|| mapping_length(&request))
                .flatten();
            if !is_record && !via_guest_io {
                stage_raw_request(&guest_mem, scratch, number, &mut request)?;
            }
            write(&kernel_mem, u64::from(scratch), &request)?;
            let length = MIN_CHANNEL_SIZE as u32;
            if is_record {
                record.call(&mut store, (scratch, length, pid))?;
            } else if via_guest_io {
                guest_io.call(&mut store, (scratch, length, pid, token))?;
            } else {
                raw.call(&mut store, (scratch, length, pid, token))?;
            }
            let result = read(&kernel_mem, u64::from(scratch), MIN_CHANNEL_SIZE)?;
            let value = i64_at(&result, RETURN_OFFSET);
            let errno = u32_at(&result, ERRNO_OFFSET);
            let data = is_record.then(|| result[DATA_OFFSET..].to_vec());
            if errno == wait::PARKED_ERRNO {
                parked += 1;
                cpu(&mut store, tid).leave_kernel(Instant::now());
                tasks.park(
                    tid,
                    Parked {
                        generation: value as u64,
                        data,
                    },
                )?;
                continue;
            }
            if errno == Errno::EAGAIN as u32 && !is_record && store.data().deferred.busy {
                let token = match token {
                    0 => retry_token.call(&mut store, (pid, tid, number))?,
                    known => known,
                };
                ensure!(token >= 0, "syscall {number} cannot be tried again: {token}");
                cpu(&mut store, tid).leave_kernel(Instant::now());
                waiting.push((tid, token));
                continue;
            }
            if token > 0 {
                check(
                    "release retry",
                    release_retry.call(&mut store, (pid, tid, token))?,
                )?;
            }
            // The kernel gave out addresses. Those that the guest used before
            // still have their old bytes.
            if number == Syscall::Brk as u32 && errno == 0 {
                cover(&guest_mem, value as u64)?;
            }
            if let (Some(length), 0) = (mapping, errno) {
                cover(&guest_mem, value as u64 + length as u64)?;
                let range = memory_range(&guest_mem, value as u64, length)
                    .context("the kernel mapped memory the guest does not have")?;
                write_range(range, &vec![0; length]);
            }
            write_answer(&guest_mem, channel, value, errno, data.as_deref())?;
        }
        let cpu = cpu(&mut store, tid);
        cpu.leave_kernel(Instant::now());
        if get_exit_status.call(&mut store, pid)? < 0 {
            self::cpu(&mut store, tid).guest_started = Some(Instant::now());
            tasks.answer(tid)?;
        }
    }
}

fn cpu(store: &mut Store<KernelHost>, tid: u32) -> &mut TaskCpu {
    store.data_mut().task_cpu.entry(tid).or_default()
}

/// The bytes an anonymous `mmap` asks for, in whole Wasm pages.
fn mapping_length(request: &[u8]) -> Option<usize> {
    let argument = |index: usize| i64_at(request, ARGS_OFFSET + index * ARG_SIZE);
    (argument(3) as u32 & MAP_ANONYMOUS != 0)
        .then(|| (argument(1) as u32 as usize).next_multiple_of(PAGE_BYTES))
}

/// Put a call's result, or its negated errno, in the guest's channel.
fn answer(memory: &SharedMemory, channel: u64, returned: i32, data: Option<&[u8]>) -> Result<()> {
    if returned < 0 {
        write_answer(memory, channel, -1, returned.unsigned_abs(), data)
    } else {
        write_answer(memory, channel, i64::from(returned), 0, data)
    }
}

fn write_answer(
    memory: &SharedMemory,
    channel: u64,
    value: i64,
    errno: u32,
    data: Option<&[u8]>,
) -> Result<()> {
    if let Some(data) = data {
        write(memory, channel + DATA_OFFSET as u64, data)?;
    }
    write(memory, channel + RETURN_OFFSET as u64, &value.to_le_bytes())?;
    write(memory, channel + ERRNO_OFFSET as u64, &errno.to_le_bytes())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    i64_at(bytes, offset) as u64
}

fn i64_at(bytes: &[u8], offset: usize) -> i64 {
    i64::from_le_bytes(bytes[offset..][..8].try_into().unwrap())
}

fn stage_raw_request(
    memory: &SharedMemory,
    scratch: u32,
    number: u32,
    request: &mut [u8],
) -> Result<()> {
    if number == Syscall::Open as u32 || number == Syscall::Openat as u32 {
        let argument = usize::from(number == Syscall::Openat as u32);
        let slot = ARGS_OFFSET + argument * ARG_SIZE;
        let addr = i64_at(request, slot) as u64;
        let len = memory
            .data()
            .len()
            .saturating_sub(addr as usize)
            .min(DATA_SIZE);
        let bytes = read(memory, addr, len)?;
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .context("unterminated guest path")?;
        request[DATA_OFFSET..=DATA_OFFSET + end].copy_from_slice(&bytes[..=end]);
        let ptr = i64::from(scratch) + DATA_OFFSET as i64;
        request[slot..slot + ARG_SIZE].copy_from_slice(&ptr.to_le_bytes());
    }
    Ok(())
}

/// Everything a thread of the guest needs to run its program.
#[derive(Clone)]
struct Guest {
    engine: Engine,
    module: Module,
    submit_module: Module,
    memory: SharedMemory,
}

enum Start {
    Main(Startup),
    Thread {
        /// An index into the program's function table.
        function: u32,
        argument: u32,
        stack: u32,
        tls: u32,
        thread_pointer: u32,
    },
}

impl Guest {
    fn run(&self, channel: u64, start: Start) -> Result<()> {
        run_guest(
            &self.engine,
            &self.module,
            &self.submit_module,
            self.memory.clone(),
            channel,
            start,
        )
    }
}

struct GuestHost {
    memory: SharedMemory,
    startup: Startup,
    /// Whether the thread left through `kernel_exit`.
    exited: bool,
}

fn startup_entry(
    memory: &SharedMemory,
    entries: &[Vec<u8>],
    index: u32,
    ptr: u32,
    capacity: i32,
) -> i32 {
    let Some(entry) = entries.get(index as usize) else {
        return -(Errno::EINVAL as i32);
    };
    if capacity < 0 {
        return -(Errno::EINVAL as i32);
    }
    let length = entry.len() as i32;
    if capacity == 0 {
        return length;
    }
    if capacity < length {
        return -(Errno::ERANGE as i32);
    }
    if ptr == 0 || write(memory, u64::from(ptr), entry).is_err() {
        return -(Errno::EFAULT as i32);
    }
    length
}

fn run_guest(
    engine: &Engine,
    module: &Module,
    submit_module: &Module,
    memory: SharedMemory,
    channel: u64,
    start: Start,
) -> Result<()> {
    let (startup, thread) = match start {
        Start::Main(startup) => (startup, None),
        Start::Thread {
            function,
            argument,
            stack,
            tls,
            thread_pointer,
        } => (
            Startup::default(),
            Some((function, argument, stack, tls, thread_pointer)),
        ),
    };
    let mut store = Store::new(
        engine,
        GuestHost {
            memory: memory.clone(),
            startup,
            exited: false,
        },
    );
    let mut linker = Linker::new(engine);
    linker.define(&mut store, "env", "memory", memory.clone())?;
    link_process_objects(engine, module, &mut store, &mut linker)?;
    let base = Global::new(
        &mut store,
        GlobalType::new(ValType::I32, Mutability::Var),
        Val::I32(channel.try_into()?),
    )?;
    linker.define(&mut store, "env", "__channel_base", base)?;
    linker.func_wrap(
        "kernel",
        "kernel_get_argc",
        |caller: Caller<'_, GuestHost>| -> i32 { caller.data().startup.argv.len() as i32 },
    )?;
    linker.func_wrap(
        "kernel",
        "kernel_environ_count",
        |caller: Caller<'_, GuestHost>| -> i32 { caller.data().startup.env.len() as i32 },
    )?;
    for (name, argv) in [("kernel_argv_read", true), ("kernel_environ_get", false)] {
        linker.func_wrap(
            "kernel",
            name,
            move |caller: Caller<'_, GuestHost>, index: u32, ptr: u32, capacity: i32| -> i32 {
                let host = caller.data();
                let entries = if argv {
                    &host.startup.argv
                } else {
                    &host.startup.env
                };
                startup_entry(&host.memory, entries, index, ptr, capacity)
            },
        )?;
    }
    for name in ["kernel_get_secure_exec", "kernel_is_fork_child"] {
        linker.func_wrap("kernel", name, || -> i32 { 0 })?;
    }
    // The syscall glue bounds each channel wait and calls this after a
    // timeout so a JavaScriptCore VM can finish a collection; Wasmtime needs
    // no safepoint, so a negative answer makes every later wait unbounded
    // (libc/glue/channel_syscall.c). Undefined, it trapped any syscall that
    // waited 100 ms, which a loaded build machine reaches.
    linker.func_wrap("kernel", "kernel_heap_safepoint", || -> i64 { -1 })?;
    use wasm_posix_shared::program_extensions::{
        clock_v1, stat_cache_v1, syscall_submit_v1, syscall_submit_v2,
    };
    // The kernel's submit module on the guest's memory. This runner has no
    // in-thread kernel, and Wasmtime needs no heap safepoints, so the guest
    // gets the channel export with unbounded waits; the module's host
    // functions are defined only to instantiate it and are never called.
    let mut submit_linker = Linker::new(engine);
    submit_linker.define(
        &mut store,
        syscall_submit::MEMORY_MODULE,
        syscall_submit::MEMORY_NAME,
        memory.clone(),
    )?;
    submit_linker.func_wrap(
        syscall_submit::HOST_MODULE,
        syscall_submit::HOST_HEAP_SAFEPOINT,
        || -> i64 { -1 },
    )?;
    submit_linker.func_wrap(
        syscall_submit::HOST_MODULE,
        syscall_submit::HOST_DIRECT,
        |_channel: i64| -> i32 { direct_entry::FALLBACK },
    )?;
    let submit = submit_linker
        .instantiate(&mut store, submit_module)?
        .get_func(&mut store, syscall_submit::export(false, false))
        .context("syscall submit module lacks its channel export")?;
    linker.define(
        &mut store,
        syscall_submit_v1::MODULE,
        syscall_submit_v1::IMPORT,
        submit,
    )?;
    linker.define(
        &mut store,
        syscall_submit_v2::MODULE,
        syscall_submit_v2::IMPORT,
        submit,
    )?;
    let submit_request = submit.typed::<(i32, i32, i32), i32>(&store)?;
    linker.func_wrap(
        "kernel",
        "kernel_clone",
        move |mut caller: Caller<'_, GuestHost>,
              function: u32,
              stack: u32,
              flags: u32,
              argument: u32,
              parent_tid: u32,
              tls: u32,
              child_tid: u32|
              -> wasmtime::Result<i32> {
            let memory = caller.data().memory.clone();
            let request = [flags, stack, parent_tid, tls, child_tid, 0];
            write_clone(&memory, channel, request, [function, argument])
                .map_err(wasmtime::Error::from_anyhow)?;
            submit_request.call(&mut caller, (channel as i32, 0, 0))?;
            let result =
                read(&memory, channel, DATA_OFFSET).map_err(wasmtime::Error::from_anyhow)?;
            Ok(match u32_at(&result, ERRNO_OFFSET) {
                0 => i64_at(&result, RETURN_OFFSET) as i32,
                errno => -(errno as i32),
            })
        },
    )?;
    if thread.is_some() {
        // Ends only the thread. The pump tells the kernel when it is gone.
        linker.func_wrap(
            "kernel",
            "kernel_exit",
            |mut caller: Caller<'_, GuestHost>, _status: i32| -> wasmtime::Result<()> {
                caller.data_mut().exited = true;
                Err(wasmtime::Error::msg("the thread has exited"))
            },
        )?;
    }
    linker.func_wrap(
        clock_v1::MODULE,
        clock_v1::IMPORT,
        |_output: i32, _clock_id: i32, flags: i32| -> i32 {
            if flags != 0 {
                return -(Errno::EINVAL as i32);
            }
            -(Errno::ENOSYS as i32)
        },
    )?;
    linker.func_wrap(
        stat_cache_v1::MODULE,
        stat_cache_v1::IMPORT,
        |_path: i32, _output: i32, _request: i32| -> i32 { 0 },
    )?;
    linker.define_unknown_imports_as_traps(module)?;
    let instance = linker.instantiate(&mut store, module)?;
    if let Some((function, argument, stack, tls, thread_pointer)) = thread {
        // The shared memory already holds the program's data, which the start
        // function sees. The rest is this thread's own.
        let set_up = |store: &mut Store<GuestHost>, name: &str, value: u32| -> Result<()> {
            Ok(instance
                .get_typed_func::<u32, ()>(&mut *store, name)?
                .call(store, value)?)
        };
        set_up(&mut store, "__wasm_init_tls", tls)?;
        instance
            .get_global(&mut store, "__stack_pointer")
            .context("a threaded program must export __stack_pointer")?
            .set(&mut store, Val::I32((stack & !15) as i32))?;
        set_up(&mut store, "__wasm_thread_init", thread_pointer)?;
        let entry = instance
            .get_table(&mut store, "__indirect_function_table")
            .and_then(|table| table.get(&mut store, function.into()))
            .and_then(|entry| entry.as_func().flatten().copied())
            .context("the thread's start routine is not a function")?;
        let returned = entry.typed::<u32, u32>(&store)?.call(&mut store, argument);
        return if store.data().exited {
            Ok(())
        } else {
            Ok(returned.map(|_| ())?)
        };
    }
    // Fork instrumentation moves the module's start function, which copies
    // its data segments into memory, into this export, and the JavaScript
    // hosts call it before the program runs
    // (host/src/fork-activation-registry.ts). Without it, an instrumented
    // program ran with zeroed static data.
    if let Some(bootstrap) = instance.get_func(&mut store, WPK_FORK_EXPORT_MODULE_BOOTSTRAP) {
        bootstrap.typed::<(), ()>(&store)?.call(&mut store, ())?;
    }
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;
    Ok(start.call(&mut store, ())?)
}

/// Put a `clone` in the channel, as `kernel_clone` in
/// host/src/worker-main.ts does.
fn write_clone(
    memory: &SharedMemory,
    channel: u64,
    arguments: [u32; ARGS_COUNT],
    start: [u32; 2],
) -> Result<()> {
    write(
        memory,
        channel + SYSCALL_OFFSET as u64,
        &SYS_CLONE.to_le_bytes(),
    )?;
    write(memory, channel + REQUEST_FLAGS_OFFSET as u64, &[0; 4])?;
    for (index, value) in arguments.into_iter().enumerate() {
        let slot = channel + (ARGS_OFFSET + index * ARG_SIZE) as u64;
        write(memory, slot, &u64::from(value).to_le_bytes())?;
    }
    for (index, value) in start.into_iter().enumerate() {
        write(
            memory,
            channel + (DATA_OFFSET + index * 4) as u64,
            &value.to_le_bytes(),
        )?;
    }
    Ok(())
}

fn link_process_objects(
    engine: &Engine,
    module: &Module,
    store: &mut Store<GuestHost>,
    linker: &mut Linker<GuestHost>,
) -> Result<()> {
    for import in module.imports() {
        let name = import.name();
        let namespace = import.module();
        let binding = match (namespace, name, import.ty()) {
            ("env", "__c_longjmp" | "__cpp_exception", ExternType::Tag(_)) => {
                let ty = TagType::new(FuncType::new(engine, [ValType::I32], []));
                Extern::Tag(Tag::new(&mut *store, &ty)?)
            }
            (
                WPK_FORK_UNWIND_TAG_IMPORT_MODULE,
                WPK_FORK_UNWIND_TAG_IMPORT_NAME,
                ExternType::Tag(_),
            ) => {
                let ty = TagType::new(FuncType::new(engine, [], []));
                Extern::Tag(Tag::new(&mut *store, &ty)?)
            }
            (
                "env",
                WPK_FORK_REFERENCE_IMPORT_GC_TRANSIT | WPK_FORK_RESUME_IMPORT_TABLE,
                ExternType::Table(_),
            ) => {
                let element = if name == WPK_FORK_REFERENCE_IMPORT_GC_TRANSIT {
                    RefType::ANYREF
                } else {
                    RefType::FUNCREF
                };
                let initial = Ref::null(element.heap_type());
                Extern::Table(Table::new(
                    &mut *store,
                    TableType::new(element, 1, None),
                    initial,
                )?)
            }
            ("env", WPK_FORK_EXCEPTION_IMPORT_ACTIVATION, ExternType::Global(_)) => {
                Extern::Global(Global::new(
                    &mut *store,
                    GlobalType::new(ValType::I32, Mutability::Const),
                    Val::I32(0),
                )?)
            }
            ("env", WPK_FORK_MODULE_STATE_IMPORT_TABLE_GENERATION_ADDR, ExternType::Global(_)) => {
                Extern::Global(Global::new(
                    &mut *store,
                    GlobalType::new(ValType::I64, Mutability::Const),
                    Val::I64(0),
                )?)
            }
            _ => continue,
        };
        linker.define(&mut *store, namespace, name, binding)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_time_excludes_startup_and_time_parked() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let time = |user: u64, system: u64| CpuTime::new(user * 1_000_000, system * 1_000_000);
        let mut cpu = TaskCpu::default();

        cpu.enter_kernel(at(10));
        assert_eq!(cpu.sample(at(12)), time(0, 2));
        cpu.leave_kernel(at(13));
        cpu.guest_started = Some(at(14));

        cpu.enter_kernel(at(20));
        cpu.leave_kernel(at(22));
        assert_eq!(cpu.sample(at(100)), time(6, 5));

        cpu.enter_kernel(at(100));
        assert_eq!(cpu.sample(at(101)), time(6, 6));
        cpu.leave_kernel(at(102));
        cpu.guest_started = Some(at(103));

        cpu.enter_kernel(at(107));
        assert_eq!(cpu.sample(at(109)), time(10, 9));
    }
}
