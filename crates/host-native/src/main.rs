//! Dedicated kernel and guest threads, using the same shared mailbox as the
//! JavaScript hosts. This runner serves the capabilities exercised by the
//! smoke fixtures and short build commands, which may have threads (`tasks`)
//! and may spawn other programs of their image (`machine`). Reaching any
//! unimplemented import fails the run.

mod deferred;
mod directories;
mod disk;
mod forks;
mod machine;
mod programs;
mod tasks;
mod user;

use anyhow::{Context, Result, bail, ensure};
use runtime_core::cpu_time::CpuTime;
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use machine::Machine;
use tasks::Start;
use wasm_posix_shared::{platform_limits, process_memory};

use wasm_posix_shared::{
    Errno, ProcessMemoryAccess, Syscall, WasmStat,
    abi::{
        self,
        WPK_FORK_EXCEPTION_IMPORT_ACTIVATION,
        WPK_FORK_EXPORT_MODULE_BOOTSTRAP, WPK_FORK_MODULE_STATE_IMPORT_TABLE_GENERATION_ADDR,
        WPK_FORK_REFERENCE_IMPORT_GC_TRANSIT, WPK_FORK_RESUME_IMPORT_TABLE,
        WPK_FORK_UNWIND_TAG_IMPORT_MODULE, WPK_FORK_UNWIND_TAG_IMPORT_NAME,
        extended_syscalls::SYS_CLONE,
    },
    channel::*,
    clock, direct_entry, ioctl_contract,
    mode, syscall_submit,
};
use wasmtime::{
    AsContextMut, Caller, Engine, Extern, ExternType, FuncType, Global, GlobalType, Linker,
    Module, Mutability, Ref, RefType, SharedMemory, Store, Table, TableType, Tag,
    TagType, TypedFunc, Val, ValType,
};

const PAGE_BYTES: usize = process_memory::WASM_PAGE_SIZE as usize;
/// The kernel opens the program this runner starts as this file.
const PROGRAM_HANDLE: i64 = 1000;
/// When a guest counts as hanging. An unoptimized runner compiles programs
/// within this, and a busy machine makes that many times slower.
const LIMIT: Duration = Duration::from_secs(60);
const GUEST_WASM_STACK: usize = 32 << 20;
const GUEST_THREAD_STACK: usize = GUEST_WASM_STACK + (4 << 20);
const USAGE: &str = "usage: host-native image <rootfs.kandelo-disk> [<program.wasm>] | run <kernel.wasm> <rootfs.kandelo-disk> <guest.wasm> | exec <kernel.wasm> <rootfs.kandelo-disk> <guest.wasm> [--memory-pages N] [--env KEY=VALUE]... [--mount <guest path>=<directory>]... [--image-sha256 <digest>] [--deferred-files <directory> [--break-first-try]] [--saved-computer <directory> [--compact]] [--paste TEXT]... [--key CODE]... [--click X,Y]... -- <argv0> [args...]";

/// A volume in memory.
#[derive(Default)]
struct Volume(Vec<u8>);

impl PositionedStorage for &mut Volume {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.len() as u64)
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        bytes.copy_from_slice(self.0.get(offset as usize..).and_then(|rest| rest.get(..bytes.len())).ok_or(Errno::EIO)?);
        Ok(())
    }
    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let end = offset as usize + bytes.len();
        self.0.resize(self.0.len().max(end), 0);
        self.0[offset as usize..end].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }
    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.resize(length as usize, 0);
        Ok(())
    }
}

/// An image with `/probe`, `/program` if there is one, and `/deferred`, whose
/// bytes are elsewhere.
fn smoke_image(program: Option<&[u8]>) -> Result<Vec<u8>, Errno> {
    let mut none = |_: rootfs::ByteReq, _: &mut [u8]| Err(Errno::EIO);
    rootfs::write_file_at(b"/probe", 0, b"kandelo\n", 0o644, true, &mut none)?;
    let text = b"not in the image\n";
    let digest = Sha256::digest(text);
    rootfs::insert_lazy_file(
        b"/deferred", 0, b"", text.len() as u64, 0o644, 0, 0, 100, b"deferred.txt", &digest, b"",
    )?;
    if let Some(program) = program {
        rootfs::write_file_at(b"/program", 0, program, 0o755, true, &mut none)?;
    }
    let mut image = Volume::default();
    rootfs::export_volume(&mut image, None, none)?;
    Ok(image.0)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, path, program @ ..] if command == "image" && program.len() < 2 => {
            let program = program.first().map(std::fs::read).transpose()?;
            let image = smoke_image(program.as_deref())
                .map_err(|e| anyhow::anyhow!("build the smoke image: {e:?}"))?;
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

struct Startup {
    argv: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    /// What all programs of the machine may have together.
    memory_pages: u32,
    /// Guest path and directory of this machine.
    mounts: Vec<(String, PathBuf)>,
    /// The SHA-256 digest the image must have, as little-endian words.
    image_sha256: Option<[u32; 8]>,
    deferred: deferred::Source,
    /// The directory of a saved computer, which gets the guest's changes.
    saved: Option<PathBuf>,
    /// Compact its disk after the guest.
    compact: bool,
    /// What this host's user does while the guest runs, in order.
    user: VecDeque<user::Action>,
}

impl Default for Startup {
    fn default() -> Self {
        Self {
            argv: Vec::new(),
            env: Vec::new(),
            memory_pages: process_memory::DEFAULT_MAX_PAGES,
            mounts: Vec::new(),
            image_sha256: None,
            deferred: deferred::Source::default(),
            saved: None,
            compact: false,
            user: VecDeque::new(),
        }
    }
}

impl Startup {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut args = args.iter().map(|value| {
            value
                .to_str()
                .context("guest command metadata must be UTF-8")
        });
        let mut env = Vec::new();
        let mut memory_pages = process_memory::DEFAULT_MAX_PAGES;
        let mut user = VecDeque::new();
        let mut mounts = Vec::new();
        let mut image_sha256 = None;
        let mut deferred = deferred::Source::default();
        let mut saved = None;
        let mut compact = false;
        loop {
            match args.next().transpose()? {
                Some("--") => break,
                Some("--memory-pages") => {
                    let pages = args.next().transpose()?.context("missing --memory-pages value")?;
                    memory_pages = pages.parse().context("expected --memory-pages N")?;
                }
                Some(option @ ("--paste" | "--key" | "--click")) => {
                    let value = args.next().transpose()?.context("missing value of an action")?;
                    user.push_back(user::Action::parse(option, value)?);
                }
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
        Ok(Self { argv, env, memory_pages, mounts, image_sha256, deferred, saved, compact, user })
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
    /// The memory of every process that runs a program.
    guests: BTreeMap<u32, SharedMemory>,
    /// The file behind `PROGRAM_HANDLE`.
    program: Vec<u8>,
    image: Vec<u8>,
    directories: directories::Directories,
    deferred: deferred::Deferred,
    disk: disk::Disk,
    clock_start: Instant,
    /// By process and thread.
    task_cpu: BTreeMap<(u32, u32), TaskCpu>,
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
            let Some(cpu) = host.task_cpu.get(&(pid, tid)) else {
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
            let guest = host.guests.get(&pid);
            if guest.is_none_or(|guest| memory_range(guest, addr, len as usize).is_none()) {
                return -(Errno::EFAULT as i32);
            }
            0
        },
    )?;
    linker.func_wrap(
        "env",
        "host_proc_grow_memory",
        |caller: Caller<'_, KernelHost>, pid: u32, end: u64| -> i64 {
            let host = caller.data();
            let Some(guest) = host.guests.get(&pid) else {
                return -(Errno::ESRCH as i64);
            };
            let before = guest.data_size() as i64;
            match cover(guest, end) {
                Ok(()) => before,
                Err(_) => -(Errno::ENOMEM as i64),
            }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_proc_clear_memory",
        |caller: Caller<'_, KernelHost>, pid: u32, addr: u64, len: u64| -> i32 {
            let host = caller.data();
            let guest = host.guests.get(&pid);
            let Some(range) = guest.and_then(|guest| memory_range(guest, addr, len as usize))
            else {
                return -(Errno::EFAULT as i32);
            };
            write_range(range, &vec![0; len as usize]);
            0
        },
    )?;
    // This host answers every call through `kernel_drain_wait_completions`.
    linker.func_wrap("env", "host_publish_wait_completion", |_: i32, _: u64, _: i64, _: u32| -> i32 {
        -(Errno::ENOSYS as i32)
    })?;
    linker.func_wrap(
        "env",
        "host_proc_copy_memory",
        |caller: Caller<'_, KernelHost>, pid: u32, from: u64, to: u64, len: u64| -> i32 {
            let host = caller.data();
            let Some(guest) = host.guests.get(&pid) else {
                return -(Errno::ESRCH as i32);
            };
            let copied = read(guest, from, len as usize).and_then(|bytes| write(guest, to, &bytes));
            if copied.is_ok() { 0 } else { -(Errno::EFAULT as i32) }
        },
    )?;
    linker.func_wrap(
        "env",
        "host_proc_compare_bytes",
        |caller: Caller<'_, KernelHost>, pid: u32, addr: u64, ptr: u32, len: u32| -> i32 {
            let host = caller.data();
            let Some(guest) = host.guests.get(&pid) else {
                return -(Errno::ESRCH as i32);
            };
            match (read(guest, addr, len as usize), read(&host.memory, ptr.into(), len as usize)) {
                (Ok(theirs), Ok(ours)) => i32::from(theirs != ours),
                _ => -(Errno::EFAULT as i32),
            }
        },
    )?;
    // This host does not prove that no thread of a process runs.
    linker.func_wrap("env", "host_proc_quiescent_epoch", |_pid: u32| -> i64 { -1 })?;
    for (name, read_guest) in [
        ("host_proc_read_bytes", true),
        ("host_proc_write_bytes", false),
    ] {
        linker.func_wrap(
            "env",
            name,
            move |caller: Caller<'_, KernelHost>, pid: u32, addr: u64, ptr: u32, len: u32| -> i32 {
                let host = caller.data();
                let Some(guest) = host.guests.get(&pid) else {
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
    // This host has no GPU, so nothing waits for a kick, and no display that must
    // know its master.
    linker.func_wrap("env", "host_kgpu_kick", || {})?;
    linker.func_wrap("env", "host_kms_set_master", |_pid: i32, _file: i64, _lease: i64| {})?;
    linker.func_wrap("env", "host_kms_drop_master", |_pid: i32, _file: i64, _lease: i64| -> i32 { 0 })?;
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
    Machine::boot(kernel_path, image, &startup)?.run(guest_path, startup)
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

/// Lend the kernel the argument of an ioctl. Returns where the guest's copy is,
/// for the answer.
fn stage_ioctl(
    memory: &SharedMemory,
    scratch: u32,
    number: u32,
    request: &mut [u8],
) -> Result<Option<(u64, usize)>> {
    use ioctl_contract::{IoctlArgKind, request_contract};
    if number != Syscall::Ioctl as u32 {
        return Ok(None);
    }
    let slot = |index: usize| ARGS_OFFSET + index * ARG_SIZE;
    let Some(contract) = request_contract(i64_at(request, slot(1)) as u32)
        .filter(|contract| contract.arg_kind == IoctlArgKind::Pointer)
    else {
        return Ok(None);
    };
    let size = contract.wasm32_size.context("an ioctl without a wasm32 layout")?;
    let address = i64_at(request, slot(2)) as u64;
    let bytes = read(memory, address, size as usize)?;
    request[DATA_OFFSET..][..bytes.len()].copy_from_slice(&bytes);
    let lent = i64::from(scratch) + DATA_OFFSET as i64;
    request[slot(2)..][..ARG_SIZE].copy_from_slice(&lent.to_le_bytes());
    request[slot(3)..][..ARG_SIZE].copy_from_slice(&i64::from(size).to_le_bytes());
    Ok(Some((address, bytes.len())))
}

/// Everything a thread of the guest needs to run its program.
#[derive(Clone)]
struct Guest {
    engine: Engine,
    module: Module,
    submit_module: Module,
    memory: SharedMemory,
    /// What it needs to fork, if it can.
    forks: Option<Arc<forks::Program>>,
}

impl Guest {
    fn run(&self, channel: u64, start: Start) -> Result<()> {
        run_guest(self, channel, start)
    }
}

struct GuestHost {
    memory: SharedMemory,
    startup: Startup,
    /// Whether the thread left through `kernel_exit`.
    exited: bool,
    channel: u64,
    /// The export of the syscall submit module that sends what is in the
    /// channel.
    submit: Option<TypedFunc<(i32, i32, i32), i32>>,
    forks: Option<forks::Forks>,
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

fn run_guest(guest: &Guest, channel: u64, start: Start) -> Result<()> {
    let Guest { engine, module, submit_module, memory, forks } = guest;
    let mut child = None;
    let (startup, thread) = match start {
        Start::Main(startup) => (startup, None),
        Start::Forked(start) => {
            child = Some(start);
            (Startup::default(), None)
        }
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
            channel,
            submit: None,
            forks: None,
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
    if let Some(program) = forks {
        store.data_mut().forks = Some(forks::Forks::new(program.clone(), channel.try_into()?, base)?);
        forks::link(&mut linker)?;
    }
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
    store.data_mut().submit = Some(submit.typed(&store)?);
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
            // `__clone` reads its start routine from the data area.
            let memory = caller.data().memory.clone();
            let mut start = [0; 8];
            start[..4].copy_from_slice(&function.to_le_bytes());
            start[4..].copy_from_slice(&argument.to_le_bytes());
            let arguments = [flags, stack, parent_tid, tls, child_tid, 0].map(i64::from);
            write(&memory, channel + DATA_OFFSET as u64, &start)
                .and_then(|()| system_call(&mut caller, SYS_CLONE, arguments))
                .map(|result| result as i32)
                .map_err(wasmtime::Error::from_anyhow)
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
    if let Some(forks) = &mut store.data_mut().forks {
        forks.instance = Some(instance);
    }
    if thread.is_some() {
        // The memory has everything already, but the tables are new.
        let fill_tables = instance.get_func(&mut store, abi::WPK_FORK_EXPORT_MODULE_THREAD_BOOTSTRAP);
        if let Some(fill_tables) = fill_tables {
            fill_tables.typed::<(), ()>(&store)?.call(&mut store, ())?;
        }
    }
    if let Some(child) = child {
        return forks::run_child(&mut store, &child);
    }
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
        let returned = forks::go_on(&mut store, returned.map(drop).map_err(Into::into));
        return if store.data().exited { Ok(()) } else { returned };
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
    let returned = start.call(&mut store, ()).map_err(Into::into);
    forks::go_on(&mut store, returned)
}

/// Make a system call from the host's side of a guest thread. Returns its
/// result or a negated errno.
fn system_call(
    mut store: impl AsContextMut<Data = GuestHost>, number: u32, arguments: [i64; ARGS_COUNT],
) -> Result<i64> {
    let mut store = store.as_context_mut();
    let (memory, channel) = (store.data().memory.clone(), store.data().channel);
    write(&memory, channel + SYSCALL_OFFSET as u64, &number.to_le_bytes())?;
    write(&memory, channel + REQUEST_FLAGS_OFFSET as u64, &[0; 4])?;
    for (index, value) in arguments.into_iter().enumerate() {
        write(&memory, channel + (ARGS_OFFSET + index * ARG_SIZE) as u64, &value.to_le_bytes())?;
    }
    let submit = store.data().submit.clone().context("the thread has not started")?;
    submit.call(&mut store, (channel as i32, 0, 0))?;
    let result = read(&memory, channel, DATA_OFFSET)?;
    Ok(match u32_at(&result, ERRNO_OFFSET) {
        0 => i64_at(&result, RETURN_OFFSET),
        errno => -i64::from(errno),
    })
}

/// The contents of the program's custom section `name`, if it has one.
fn custom_section<'a>(program: &'a [u8], name: &str) -> Result<Option<&'a [u8]>> {
    for payload in wasmparser::Parser::new(0).parse_all(program) {
        if let wasmparser::Payload::CustomSection(section) = payload?
            && section.name() == name
        {
            return Ok(Some(section.data()));
        }
    }
    Ok(None)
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
