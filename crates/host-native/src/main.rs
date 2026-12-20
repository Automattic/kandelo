//! Dedicated kernel and guest threads, using the same shared mailbox as the
//! JavaScript hosts. This runner serves the capabilities exercised by the
//! smoke fixture and short, single-process build commands. Reaching any
//! unimplemented import fails the run.

use anyhow::{Context, Result, bail, ensure};
use runtime_core::cpu_time::CpuTime;
use runtime_core::kandelo_image_write::{
    Content, KandeloImageConfig, KandeloImageWriter, NoContent,
};
use runtime_core::vfsi_container::{self, ContainerSections};
use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wasm_posix_shared::{platform_limits, process_memory};

use wasm_posix_shared::{
    ABI_VERSION, ChannelStatus, Errno, ProcessMemoryAccess, Syscall,
    abi::{
        HOST_ADAPTER_MANIFEST_MAGIC, HOST_ADAPTER_MANIFEST_SIZE, HOST_ADAPTER_VERSION,
        HostAdapterManifest, WPK_FORK_EXCEPTION_IMPORT_ACTIVATION,
        WPK_FORK_EXPORT_MODULE_BOOTSTRAP, WPK_FORK_MODULE_STATE_IMPORT_TABLE_GENERATION_ADDR,
        WPK_FORK_REFERENCE_IMPORT_GC_TRANSIT, WPK_FORK_RESUME_IMPORT_TABLE,
        WPK_FORK_UNWIND_TAG_IMPORT_MODULE, WPK_FORK_UNWIND_TAG_IMPORT_NAME,
    },
    channel::*,
    clock, direct_entry, syscall_submit, wait_completion_wire as wait,
};
use wasmtime::{
    Caller, Config, Engine, Extern, ExternType, FuncType, Global, GlobalType, Linker, Module,
    Mutability, OptLevel, Ref, RefType, SharedMemory, Store, Table, TableType, Tag, TagType, Val,
    ValType,
};

const PAGE_BYTES: usize = process_memory::WASM_PAGE_SIZE as usize;
const LIMIT: Duration = Duration::from_secs(10);
const GUEST_WASM_STACK: usize = 32 << 20;
const GUEST_THREAD_STACK: usize = GUEST_WASM_STACK + (4 << 20);
const USAGE: &str = "usage: host-native image <rootfs.kandelo-disk> | run <kernel.wasm> <rootfs.kandelo-disk> <guest.wasm> | exec <kernel.wasm> <rootfs.kandelo-disk> <guest.wasm> [--env KEY=VALUE]... -- <argv0> [args...]";

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, path] if command == "image" => {
            let mut writer = KandeloImageWriter::mkfs(KandeloImageConfig::fixed(2 * 1024 * 1024))
                .map_err(|e| anyhow::anyhow!("create smoke image: {e:?}"))?;
            writer
                .create_file(writer.root(), b"probe", 0o644, Content::Bytes(b"kandelo\n"))
                .map_err(|e| anyhow::anyhow!("write smoke image: {e:?}"))?;
            writer
                .declare_deferred_section()
                .map_err(|e| anyhow::anyhow!("mark smoke image without deferred files: {e:?}"))?;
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
}

impl Startup {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut args = args.iter().map(|value| {
            value
                .to_str()
                .context("guest command metadata must be UTF-8")
        });
        let mut env = Vec::new();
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
        Ok(Self { argv, env })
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
    guest: SharedMemory,
    image: Vec<u8>,
    process: u32,
    clock_start: Instant,
    task_cpu: TaskCpu,
}

/// Estimate time for the runner's one guest channel using the same boundaries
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
            if pid == 0 || pid != host.process || tid != pid {
                return -(Errno::ESRCH as i32);
            }
            let CpuTime { user_ns, system_ns } = host.task_cpu.sample(Instant::now());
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
            if pid != host.process || memory_range(&host.guest, addr, len as usize).is_none() {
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
                if pid != host.process {
                    return -(Errno::ESRCH as i32);
                }
                let (from, from_addr, to, to_addr) = if read_guest {
                    (&host.guest, addr, &host.memory, u64::from(ptr))
                } else {
                    (&host.memory, u64::from(ptr), &host.guest, addr)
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
    let guest_module = Module::from_file(&guest_engine, guest_path)?;
    let guest_type = wasm_memory(&guest_module)?;
    ensure!(
        guest_type.is_shared() && !guest_type.is_64(),
        "native runner needs a wasm32 shared-memory guest"
    );
    let guest_mem = SharedMemory::new(&guest_engine, guest_type)?;
    let initial = guest_mem.data().len();
    let control = initial.max(process_memory::FALLBACK_BRK_BASE as usize);
    let channel = control + process_memory::MAIN_CHANNEL_PRIMARY_PAGE as usize * PAGE_BYTES;
    let heap_base = channel + MIN_CHANNEL_SIZE.div_ceil(PAGE_BYTES) * PAGE_BYTES;
    // The single smoke process can satisfy its tiny CRT allocation with an
    // already backed heap. A host supporting arbitrary guests must implement
    // memory growth and retirement for the whole engine address space.
    guest_mem.grow(((heap_base - initial) / PAGE_BYTES + 16) as u64)?;
    let channel = channel as u64;
    let mut store = Store::new(
        &engine,
        KernelHost {
            memory: kernel_mem.clone(),
            guest: guest_mem.clone(),
            image: image.to_vec(),
            process: 0,
            clock_start: Instant::now(),
            task_cpu: TaskCpu::default(),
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
    let load = kernel.get_typed_func::<(u32, u32), i32>(&mut store, "kernel_rootfs_load_image")?;
    let length = image.len() as u64;
    check(
        "load image",
        load.call(&mut store, (length as u32, (length >> 32) as u32))?,
    )?;
    let enable = kernel.get_typed_func::<i32, i32>(&mut store, "kernel_set_rootfs_enabled")?;
    check("enable rootfs", enable.call(&mut store, 1)?)?;
    let create = kernel.get_typed_func::<(), i32>(&mut store, "kernel_create_process")?;
    let pid = check("create process", create.call(&mut store, ())?)? as u32;
    store.data_mut().process = pid;
    let set_channel =
        kernel.get_typed_func::<(u32, u64), i32>(&mut store, "kernel_set_main_channel_addr")?;
    check(
        "register channel",
        set_channel.call(&mut store, (pid, channel))?,
    )?;
    for (label, address) in [
        ("kernel_set_brk_base", heap_base),
        ("kernel_set_mmap_base", heap_base),
        ("kernel_set_max_addr", guest_mem.data().len()),
    ] {
        let configure = kernel.get_typed_func::<(u32, u32), i32>(&mut store, label)?;
        check(
            label,
            configure.call(&mut store, (pid, address.try_into()?))?,
        )?;
    }
    let scratch = kernel
        .get_typed_func::<u32, u32>(&mut store, "kernel_alloc_scratch")?
        .call(&mut store, MIN_CHANNEL_SIZE as u32)?;
    ensure!(scratch != 0, "failed to allocate kernel channel scratch");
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

    let guest_memory = guest_mem.clone();
    let (guest_done, guest_result) = std::sync::mpsc::channel();
    let guest_thread = thread::Builder::new()
        .stack_size(GUEST_THREAD_STACK)
        .spawn(move || {
            let result = run_guest(
                &guest_engine,
                &guest_module,
                &submit_module,
                guest_memory,
                channel,
                startup,
            );
            let _ = guest_done.send(result);
        })?;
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
    let get_exit_status =
        kernel.get_typed_func::<u32, i32>(&mut store, "kernel_get_process_exit_status")?;
    let deadline = Instant::now() + LIMIT;
    let mut parked = 0;
    let scalar_io = [
        Syscall::Read,
        Syscall::Write,
        Syscall::Pread,
        Syscall::Pwrite,
    ]
    .map(|call| call as u32);
    loop {
        while atomic_status(&guest_mem, channel).load(Ordering::Acquire)
            != ChannelStatus::Pending as u32
        {
            if let Ok(result) = guest_result.try_recv() {
                result?;
                bail!("guest returned before publishing exit_group");
            }
            ensure!(Instant::now() < deadline, "guest did not publish a syscall");
            let _ = guest_mem.atomic_wait32(
                channel,
                ChannelStatus::Idle as u32,
                Some(Duration::from_millis(10)),
            )?;
        }
        store.data_mut().task_cpu.enter_kernel(Instant::now());
        let mut request = vec![0; MIN_CHANNEL_SIZE];
        request[SYSCALL_OFFSET..].copy_from_slice(&read(
            &guest_mem,
            channel + SYSCALL_OFFSET as u64,
            MIN_CHANNEL_SIZE - SYSCALL_OFFSET,
        )?);
        let number = u32_at(&request, SYSCALL_OFFSET);
        let flags = u32_at(&request, REQUEST_FLAGS_OFFSET);
        let via_guest_io = scalar_io.contains(&number);
        if flags & REQUEST_FLAG_OPAQUE_RECORD == 0 && !via_guest_io {
            stage_raw_request(&guest_mem, scratch, number, &mut request)?;
        }
        write(&kernel_mem, u64::from(scratch), &request)?;
        check("bind task", bind.call(&mut store, (pid, pid))?)
            .with_context(|| format!("dispatch guest syscall {number}"))?;
        if flags & REQUEST_FLAG_OPAQUE_RECORD != 0 {
            record.call(&mut store, (scratch, MIN_CHANNEL_SIZE as u32, pid))?;
        } else if via_guest_io {
            guest_io.call(&mut store, (scratch, MIN_CHANNEL_SIZE as u32, pid, 0))?;
        } else {
            raw.call(&mut store, (scratch, MIN_CHANNEL_SIZE as u32, pid, 0))?;
        }
        store.data_mut().task_cpu.leave_kernel(Instant::now());
        let result = read(&kernel_mem, u64::from(scratch), MIN_CHANNEL_SIZE)?;
        let mut value = i64_at(&result, RETURN_OFFSET);
        let mut errno = u32_at(&result, ERRNO_OFFSET);
        if errno == wait::PARKED_ERRNO {
            parked += 1;
            let generation = value as u64;
            loop {
                store.data_mut().task_cpu.enter_kernel(Instant::now());
                let found = check(
                    "drain wait",
                    drain.call(&mut store, (scratch, wait::RECORD_BYTES as u32, 1))?,
                )?;
                store.data_mut().task_cpu.leave_kernel(Instant::now());
                if found != 0 {
                    let completion = read(&kernel_mem, u64::from(scratch), wait::RECORD_BYTES)?;
                    ensure!(
                        i64_at(&completion, wait::GENERATION_OFFSET) as u64 == generation
                            && u32_at(&completion, wait::PID_OFFSET) == pid
                            && u32_at(&completion, wait::TID_OFFSET) == pid,
                        "completion did not match the parked request"
                    );
                    ensure!(
                        u32_at(&completion, wait::FLAGS_OFFSET) == 0,
                        "unsupported wait completion flags"
                    );
                    let returned =
                        i32::from_le_bytes(completion[wait::VALUE_OFFSET..][..4].try_into()?);
                    (value, errno) = if returned < 0 {
                        (-1, returned.unsigned_abs())
                    } else {
                        (i64::from(returned), 0)
                    };
                    break;
                }
                let remaining = next.call(&mut store, ())?;
                ensure!(
                    remaining >= 0 && Instant::now() < deadline,
                    "guest wait has no reachable deadline"
                );
                thread::sleep(
                    Duration::from_nanos(remaining as u64)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
        if flags & REQUEST_FLAG_OPAQUE_RECORD != 0 {
            write(
                &guest_mem,
                channel + DATA_OFFSET as u64,
                &result[DATA_OFFSET..],
            )?;
        }
        write(
            &guest_mem,
            channel + RETURN_OFFSET as u64,
            &value.to_le_bytes(),
        )?;
        write(
            &guest_mem,
            channel + ERRNO_OFFSET as u64,
            &errno.to_le_bytes(),
        )?;
        let exit_status = get_exit_status.call(&mut store, pid)?;
        let exiting = exit_status >= 0;
        let status = if exiting {
            ChannelStatus::Teardown
        } else {
            store.data_mut().task_cpu.guest_started = Some(Instant::now());
            ChannelStatus::Complete
        };
        atomic_status(&guest_mem, channel).store(status as u32, Ordering::Release);
        guest_mem.atomic_notify(channel, 1)?;
        if exiting {
            let result = guest_result
                .recv_timeout(LIMIT)
                .context("guest did not unwind after exit_group")?;
            match result {
                Err(error)
                    if error.downcast_ref::<wasmtime::Trap>()
                        == Some(&wasmtime::Trap::UnreachableCodeReached) => {}
                Err(error) => return Err(error),
                Ok(()) => bail!("guest returned after exit_group"),
            }
            guest_thread
                .join()
                .map_err(|_| anyhow::anyhow!("guest thread panicked"))?;
            return Ok(GuestExit {
                status: exit_status,
                parked,
            });
        }
    }
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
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

struct GuestHost {
    memory: SharedMemory,
    startup: Startup,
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
    startup: Startup,
) -> Result<()> {
    let mut store = Store::new(
        engine,
        GuestHost {
            memory: memory.clone(),
            startup,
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
