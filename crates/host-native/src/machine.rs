//! One machine: its kernel, its programs, and the pump that serves them.
//!
//! The kernel decides which programs run, what memory they get and when they
//! end (`runtime_core::program_control`). This makes what only an engine can
//! make, as `host/src/program-launcher.ts` does for JavaScript.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use runtime_core::memory::sync_force;
use wasm_posix_shared::abi::{
    HOST_ADAPTER_MANIFEST_MAGIC, HOST_ADAPTER_MANIFEST_SIZE, HOST_ADAPTER_VERSION,
    HostAdapterManifest, extended_syscalls::SYS_CLONE, host_intercepted::{SYS_EXECVE, SYS_EXECVEAT, SYS_SPAWN},
};
use wasm_posix_shared::program_control::{Record, effect, fact};
use wasm_posix_shared::{
    ABI_VERSION, Errno, Syscall, channel::*, flags, process_layout_contract, process_memory,
    process_metadata_contract as metadata, thread_slot_contract, wait_completion_wire as wait,
};
use wasmtime::{
    Config, Engine, Instance, MemoryType, Module, OptLevel, SharedMemory, Store, Trap, WasmParams,
    WasmResults,
};

use crate::programs::Programs;
use crate::tasks::{Event, Launch, Parked, Start, Tasks};
use crate::{
    GUEST_THREAD_STACK, GUEST_WASM_STACK, Guest, GuestExit, KernelHost, LIMIT, PROGRAM_HANDLE,
    Startup, TaskCpu, answer, check, i64_at, link_kernel, read, stage_raw_request, u32_at, u64_at,
    wasm_memory, write, write_answer,
};

const LAYOUT_BYTES: u32 = process_layout_contract::RECORD_BYTES;

/// A program that runs, or whose threads have not all left it yet.
struct Program {
    /// The number of its memory (`Programs::make_memory`).
    memory: u64,
    guest: Guest,
    /// It ran its last instruction, because its process ended or because it
    /// was replaced.
    over: bool,
    /// The program that takes its place (`execve`).
    next: Option<Box<Prepared>>,
}

/// A program that the kernel launches and has not committed yet.
struct Prepared {
    program: Program,
    channel: u64,
    startup: Startup,
}

pub struct Machine {
    store: Store<KernelHost>,
    kernel: Instance,
    memory: SharedMemory,
    /// Kernel memory for one request and its answer.
    scratch: u32,
    engine: Engine,
    submit_module: Module,
    control: Programs,
    tasks: Tasks,
    /// By process.
    programs: BTreeMap<u32, Program>,
    /// By the number the kernel gave each.
    launches: BTreeMap<u64, Prepared>,
    parked: usize,
}

impl Machine {
    pub fn boot(kernel_path: &Path, image: &[u8], memory_pages: u32) -> Result<Self> {
        let mut config = Config::new();
        config
            .wasm_threads(true)
            .shared_memory(true)
            .wasm_exceptions(true)
            // Each command builds an engine and runs once. Favor startup cost.
            .cranelift_opt_level(OptLevel::None);
        let kernel_engine = Engine::new(&config)?;
        let kernel_module = Module::from_file(&kernel_engine, kernel_path)?;
        let memory = SharedMemory::new(&kernel_engine, wasm_memory(&kernel_module)?)?;
        // Keep the kernel's stack limit. A separate guest thread can support the
        // same large interpreter startup recursion as the Node build worker.
        let engine = Engine::new(
            config.async_stack_size(GUEST_THREAD_STACK).max_wasm_stack(GUEST_WASM_STACK),
        )?;
        let mut store = Store::new(
            &kernel_engine,
            KernelHost {
                memory: memory.clone(),
                guests: BTreeMap::new(),
                program: Vec::new(),
                image: image.to_vec(),
                clock_start: Instant::now(),
                task_cpu: BTreeMap::new(),
            },
        );
        let kernel = link_kernel(&kernel_engine, &kernel_module, &mut store)?;
        check_versions(&mut store, &kernel, &memory)?;
        let length = image.len() as u64;
        let halves = (length as u32, (length >> 32) as u32);
        check("load image", call(&mut store, &kernel, "kernel_rootfs_load_image", halves)?)?;
        check("enable rootfs", call(&mut store, &kernel, "kernel_set_rootfs_enabled", 1)?)?;
        let scratch: u32 =
            call(&mut store, &kernel, "kernel_alloc_scratch", MIN_CHANNEL_SIZE as u32)?;
        ensure!(scratch != 0, "failed to allocate kernel channel scratch");
        // The kernel's syscall submit module supplies the guest's
        // `kandelo.syscall-submit.v1` or `.v2` import (run_guest). Compiled for
        // the guest engine, which runs it on the guest's memory.
        let submit: u32 = call(&mut store, &kernel, "kernel_syscall_submit_module32_ptr", ())?;
        let length: u32 = call(&mut store, &kernel, "kernel_syscall_submit_module32_len", ())?;
        let submit_module = Module::new(&engine, read(&memory, submit.into(), length as usize)?)?;
        let control =
            Programs::new(&mut store, &kernel, memory.clone(), scratch, memory_pages)?;
        Ok(Self {
            store,
            kernel,
            memory,
            scratch,
            engine,
            submit_module,
            control,
            tasks: Tasks::new(),
            programs: BTreeMap::new(),
            launches: BTreeMap::new(),
            parked: 0,
        })
    }

    fn call<P: WasmParams, R: WasmResults>(&mut self, name: &str, arguments: P) -> Result<R> {
        call(&mut self.store, &self.kernel, name, arguments)
    }

    /// `check` a call whose result is a value or a negated errno.
    fn checked<P: WasmParams>(&mut self, name: &str, arguments: P) -> Result<i32> {
        let result = self.call(name, arguments)?;
        check(name, result)
    }

    // ── Programs ────────────────────────────────────────────────────────────

    /// Run the program in the host's file `path` until it ends.
    pub fn run(&mut self, path: &Path, startup: Startup) -> Result<GuestExit> {
        let bytes = std::fs::read(path)?;
        let module = Module::new(&self.engine, &bytes)?;
        self.store.data_mut().program = bytes;
        let pid = self.checked("kernel_create_process", ())? as u32;
        // The kernel reads the program and says what memory it needs.
        let name = b"program";
        write(&self.memory, self.scratch.into(), name)?;
        self.checked(
            "kernel_process_attach_exe_handle",
            (pid, PROGRAM_HANDLE, self.scratch, name.len() as u32),
        )?;
        let limits = (process_memory::DEFAULT_MAX_PAGES, process_memory::DEFAULT_THREAD_SLOTS);
        self.checked(
            "kernel_host_program_layout",
            (pid, limits.0, limits.1, self.scratch, LAYOUT_BYTES),
        )?;
        let prepared = self
            .make_program(module, startup)?
            .map_err(|errno| anyhow::anyhow!("no memory for the program (errno {})", errno as u32))?;
        self.start(pid, prepared)?;
        self.serve(pid)
    }

    /// Make a program's memory, with the layout that is in the scratch.
    fn make_program(
        &mut self, module: Module, startup: Startup,
    ) -> Result<Result<Prepared, Errno>> {
        let layout = read(&self.memory, self.scratch.into(), LAYOUT_BYTES as usize)?;
        let field = |index: usize| u64_at(&layout, index * 8);
        if field(0) != 4 {
            eprintln!("host-native: a guest must be wasm32");
            return Ok(Err(Errno::ENOEXEC));
        }
        let kind = MemoryType::shared(field(1).try_into()?, field(2).try_into()?);
        let mut in_use = 0;
        for program in self.programs.values() {
            in_use += u32::try_from(program.guest.memory.size())?;
        }
        let made = self.control.make_memory(&mut self.store, &self.engine, kind, in_use)?;
        Ok(made.map(|(number, memory)| Prepared {
            program: Program {
                memory: number,
                guest: Guest {
                    engine: self.engine.clone(),
                    module,
                    submit_module: self.submit_module.clone(),
                    memory,
                },
                over: false,
                next: None,
            },
            channel: field(3),
            startup,
        }))
    }

    /// Run a program that the kernel has committed as process `pid`.
    fn start(&mut self, pid: u32, Prepared { program, channel, startup }: Prepared) -> Result<()> {
        self.checked("kernel_set_main_channel_addr", (pid, channel))?;
        let host = self.store.data_mut();
        host.guests.insert(pid, program.guest.memory.clone());
        host.task_cpu.insert((pid, pid), TaskCpu::default());
        self.tasks.start(pid, pid, &program.guest, channel, None, Start::Main(startup))?;
        self.programs.insert(pid, program);
        Ok(())
    }

    /// Do what the kernel wants for the programs it launches.
    fn launch(&mut self) -> Result<()> {
        let mut effects = VecDeque::from(self.control.poll(&mut self.store)?);
        while let Some(Record { kind, program, task: pid, a, b, c }) = effects.pop_front() {
            let done = |kind, a| Record { kind, program, a, ..Record::default() };
            let fact = match kind {
                effect::CHILD => continue,
                // Everything is in the image that the kernel has.
                effect::AWAIT_CONTENT => {
                    Record { b: Errno::EIO as u32, ..done(fact::CONTENT, 1) }
                }
                effect::TRY_IMAGE => bail!("this host has no memory groups"),
                effect::PREPARE => {
                    ensure!(c == 0, "this host has no memory groups");
                    let errno = match self.prepare(pid, b, a)? {
                        Ok(prepared) => {
                            self.launches.insert(program, prepared);
                            0
                        }
                        Err(errno) => errno as u32,
                    };
                    done(fact::PREPARED, errno)
                }
                effect::START => {
                    let prepared = self.launches.remove(&program).context("nothing to start")?;
                    if c == 0 {
                        self.start(pid, prepared)?;
                    } else {
                        // Its memory goes first, once no thread is in there.
                        let old = self.programs.get_mut(&pid).context("no program to replace")?;
                        old.over = true;
                        old.next = Some(Box::new(prepared));
                        // The commit detached what it shared.
                        self.checked("kernel_shared_mapping_release_process", (pid, 0, 0))?;
                        self.tasks.tear_down(pid)?;
                    }
                    continue;
                }
                effect::DROP => {
                    if let Some(Prepared { program, .. }) = self.launches.remove(&program) {
                        self.control.memory_ended(&mut self.store, program.memory, &program.guest)?;
                    }
                    continue;
                }
                _ => bail!("this host cannot do effect {kind}"),
            };
            effects.extend(self.control.tell(&mut self.store, fact)?);
        }
        Ok(())
    }

    /// Compile what exec target `target` of `pid` holds, and make its memory.
    fn prepare(&mut self, pid: u32, request: u32, target: u32) -> Result<Result<Prepared, Errno>> {
        let startup = Startup {
            argv: self.startup_entries(pid, request, metadata::KIND_ARGV)?,
            env: self.startup_entries(pid, request, metadata::KIND_ENVIRONMENT)?,
            ..Startup::default()
        };
        let size: i64 = self.call("kernel_exec_target_size", (pid, target))?;
        let mut bytes = Vec::with_capacity(usize::try_from(size).context("program size")?);
        while (bytes.len() as i64) < size {
            let read_bytes = self.checked(
                "kernel_exec_target_read",
                (pid, target, bytes.len() as u64, self.scratch, MIN_CHANNEL_SIZE as u32),
            )?;
            ensure!(read_bytes > 0, "the program is shorter than its size");
            bytes.extend(read(&self.memory, self.scratch.into(), read_bytes as usize)?);
        }
        let Ok(module) = Module::new(&self.engine, &bytes) else { return Ok(Err(Errno::ENOEXEC)) };
        let limits = (process_memory::DEFAULT_MAX_PAGES, process_memory::DEFAULT_THREAD_SLOTS);
        let layout: i32 = self.call(
            "kernel_exec_target_layout",
            (pid, target, limits.0, limits.1, self.scratch, LAYOUT_BYTES),
        )?;
        if layout < 0 {
            return Ok(Err(Errno::from_u32(layout.unsigned_abs()).unwrap_or(Errno::EIO)));
        }
        self.make_program(module, startup)
    }

    fn startup_entries(&mut self, pid: u32, request: u32, kind: u32) -> Result<Vec<Vec<u8>>> {
        let mut entries = Vec::new();
        loop {
            let place = (pid, request, kind, entries.len() as u32, self.scratch, MIN_CHANNEL_SIZE as u32);
            match self.call::<_, i32>("kernel_exec_request_read", place)? {
                length @ 0.. => entries.push(read(&self.memory, self.scratch.into(), length as usize)?),
                end if end == -(Errno::EINVAL as i32) => return Ok(entries),
                error => bail!("reading a startup entry returned {error}"),
            }
        }
    }

    // ── The pump ────────────────────────────────────────────────────────────

    /// Serve every program until `root` has ended.
    fn serve(&mut self, root: u32) -> Result<GuestExit> {
        let deadline = Instant::now() + LIMIT;
        loop {
            self.notice_exits()?;
            self.answer_waits()?;
            if self.programs.get(&root).is_none_or(|program| program.over && program.next.is_none()) {
                let status = self.call("kernel_get_process_exit_status", root)?;
                self.stop()?;
                return Ok(GuestExit { status, parked: self.parked });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "guest did not finish in time");
            let due: i64 = self.call("kernel_wait_next_timeout_ns", ())?;
            let timeout =
                u64::try_from(due).map_or(left, |due| left.min(Duration::from_nanos(due)));
            match self.tasks.events().recv_timeout(timeout) {
                Ok(Event::Request(tid)) => self.serve_call(tid)?,
                Ok(Event::Ended(tid, result)) => self.thread_ended(tid, result)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("every guest thread is gone"),
            }
        }
    }

    /// Publish what ended, and make its threads leave the guest.
    fn notice_exits(&mut self) -> Result<()> {
        let running: Vec<u32> =
            self.programs.iter().filter(|(_, program)| !program.over).map(|(&pid, _)| pid).collect();
        for pid in running {
            if self.call::<_, i32>("kernel_get_process_exit_status", pid)? >= 0 {
                self.programs.get_mut(&pid).context("a program ended twice")?.over = true;
                self.checked("kernel_shared_mapping_release_process", (pid, 1, 1))?;
                // Its parent can wait for it from here on.
                self.checked("kernel_publish_process_exit", pid)?;
                self.tasks.tear_down(pid)?;
            }
        }
        Ok(())
    }

    /// Answer the calls that the last kernel entry finished, for any thread.
    fn answer_waits(&mut self) -> Result<()> {
        loop {
            let found = self.checked(
                "kernel_drain_wait_completions",
                (self.scratch, wait::RECORD_BYTES as u32, 1),
            )?;
            if found == 0 {
                return Ok(());
            }
            let completion = read(&self.memory, self.scratch.into(), wait::RECORD_BYTES)?;
            ensure!(u32_at(&completion, wait::FLAGS_OFFSET) == 0, "unsupported wait completion");
            let (pid, tid) =
                (u32_at(&completion, wait::PID_OFFSET), u32_at(&completion, wait::TID_OFFSET));
            let request = self.tasks.unpark(tid, u64_at(&completion, wait::GENERATION_OFFSET))?;
            let returned = i32::from_le_bytes(completion[wait::VALUE_OFFSET..][..4].try_into()?);
            let (memory, channel) = self.tasks.channel(tid)?;
            answer(&memory, channel, returned, request.data.as_deref())?;
            self.cpu(pid, tid).guest_started = Some(Instant::now());
            self.tasks.answer(tid)?;
        }
    }

    fn cpu(&mut self, pid: u32, tid: u32) -> &mut TaskCpu {
        self.store.data_mut().task_cpu.entry((pid, tid)).or_default()
    }

    fn park(&mut self, pid: u32, tid: u32, generation: u64, data: Option<Vec<u8>>) -> Result<()> {
        self.parked += 1;
        self.cpu(pid, tid).leave_kernel(Instant::now());
        self.tasks.park(tid, Parked { generation, data })
    }

    fn serve_call(&mut self, tid: u32) -> Result<()> {
        let pid = self.tasks.process(tid)?;
        if self.programs[&pid].over {
            return Ok(());
        }
        let (guest, channel) = self.tasks.channel(tid)?;
        self.cpu(pid, tid).enter_kernel(Instant::now());
        let mut request = vec![0; MIN_CHANNEL_SIZE];
        request[SYSCALL_OFFSET..].copy_from_slice(&read(
            &guest, channel + SYSCALL_OFFSET as u64, MIN_CHANNEL_SIZE - SYSCALL_OFFSET,
        )?);
        let number = u32_at(&request, SYSCALL_OFFSET);
        self.checked("kernel_set_current_tid", (pid, tid))
            .with_context(|| format!("dispatch guest syscall {number}"))?;
        if number == SYS_CLONE {
            let returned = self.clone_thread(pid, tid, channel)?;
            answer(&guest, channel, returned, None)?;
        } else if [SYS_SPAWN, SYS_EXECVE, SYS_EXECVEAT].contains(&number) {
            let argument = |index: usize| u64_at(&request, ARGS_OFFSET + index * ARG_SIZE);
            let wait: i64 = if number == SYS_SPAWN {
                self.call(
                    "kernel_launch_spawn",
                    (pid, tid, argument(0), argument(1), argument(2), argument(3), argument(4)),
                )?
            } else {
                let at = number == SYS_EXECVEAT;
                let list = usize::from(at);
                let directory = if at { argument(0) as i32 } else { flags::AT_FDCWD };
                let options = if at { argument(4) as u32 } else { 0 };
                self.call(
                    "kernel_launch_exec",
                    (pid, tid, directory, argument(list), argument(list + 1), argument(list + 2), options),
                )?
            };
            if wait >= 0 {
                self.park(pid, tid, wait as u64, None)?;
                return self.launch();
            }
            answer(&guest, channel, wait as i32, None)?;
        } else if !self.ordinary_call(pid, tid, &guest, channel, number, request)? {
            return Ok(());
        }
        self.cpu(pid, tid).leave_kernel(Instant::now());
        if self.call::<_, i32>("kernel_get_process_exit_status", pid)? < 0 {
            self.cpu(pid, tid).guest_started = Some(Instant::now());
            self.tasks.answer(tid)?;
        }
        Ok(())
    }

    /// Returns false if the kernel keeps the call until it can finish it.
    fn ordinary_call(
        &mut self, pid: u32, tid: u32, guest: &SharedMemory, channel: u64, number: u32, mut request: Vec<u8>,
    ) -> Result<bool> {
        const SCALAR_IO: [Syscall; 4] =
            [Syscall::Read, Syscall::Write, Syscall::Pread, Syscall::Pwrite];
        let via_guest_io = SCALAR_IO.iter().any(|&call| call as u32 == number);
        let is_record = u32_at(&request, REQUEST_FLAGS_OFFSET) & REQUEST_FLAG_OPAQUE_RECORD != 0;
        if !is_record && !via_guest_io {
            stage_raw_request(guest, self.scratch, number, &mut request)?;
        }
        // What processes share is copied between their memories around each call.
        self.checked("kernel_shared_mapping_sync_process", (pid, sync_force::ENTRY))?;
        write(&self.memory, self.scratch.into(), &request)?;
        let length = MIN_CHANNEL_SIZE as u32;
        let _: i32 = if is_record {
            self.call("kernel_handle_channel_record", (self.scratch, length, pid))?
        } else {
            let name = if via_guest_io { "kernel_handle_guest_io" } else { "kernel_handle_channel" };
            self.call(name, (self.scratch, length, pid, 0i64))?
        };
        let result = read(&self.memory, self.scratch.into(), MIN_CHANNEL_SIZE)?;
        let value = i64_at(&result, RETURN_OFFSET);
        let errno = u32_at(&result, ERRNO_OFFSET);
        let data = is_record.then(|| result[DATA_OFFSET..].to_vec());
        if errno == wait::PARKED_ERRNO {
            self.park(pid, tid, value as u64, data)?;
            return Ok(false);
        }
        self.checked("kernel_shared_mapping_sync_process", (pid, sync_force::COMPLETION))?;
        write_answer(guest, channel, value, errno, data.as_deref())?;
        Ok(true)
    }

    fn clone_thread(&mut self, pid: u32, tid: u32, channel: u64) -> Result<i32> {
        const LENGTH: u32 = thread_slot_contract::LAUNCH_RECORD_BYTES;
        let returned =
            self.call("kernel_thread_create", (pid, tid, channel, self.scratch, LENGTH))?;
        if returned != 0 {
            return Ok(returned);
        }
        let launch = Launch::decode(&read(&self.memory, self.scratch.into(), LENGTH as usize)?)?;
        match self.tasks.start_thread(pid, &self.programs[&pid].guest, &launch) {
            Ok(()) => {
                self.cpu(pid, launch.tid).guest_started = Some(Instant::now());
                Ok(launch.tid as i32)
            }
            Err(error) => {
                eprintln!("host-native: thread {} did not start: {error:#}", launch.tid);
                self.checked("kernel_thread_launch_failed", (pid, launch.tid, 0))?;
                Ok(-(Errno::ENOMEM as i32))
            }
        }
    }

    /// A thread has left the guest.
    fn thread_ended(&mut self, tid: u32, result: Result<()>) -> Result<()> {
        let pid = self.tasks.process(tid)?;
        if self.programs[&pid].over {
            // It was made to trap where it waited.
            if let Err(error) = result
                && error.downcast_ref::<Trap>() != Some(&Trap::UnreachableCodeReached)
            {
                return Err(error);
            }
            self.tasks.ended(tid)?;
            self.store.data_mut().task_cpu.remove(&(pid, tid));
            if !self.tasks.any_of(pid) {
                self.store.data_mut().guests.remove(&pid);
                let old = self.programs.remove(&pid).context("a program ended twice")?;
                self.control.memory_ended(&mut self.store, old.memory, &old.guest)?;
                if let Some(next) = old.next {
                    // If its process ended meanwhile, `notice_exits` finds out.
                    self.start(pid, *next)?;
                }
            }
            return Ok(());
        }
        result.with_context(|| format!("guest thread {tid} failed"))?;
        ensure!(tid != pid, "guest returned before publishing exit_group");
        // The kernel clears the thread's word and wakes who joins it.
        let word: i64 = self.call("kernel_thread_exit", (pid, tid, 1))?;
        ensure!(word >= 0, "thread {tid} exit returned {word}");
        self.store.data_mut().task_cpu.remove(&(pid, tid));
        if let Some(slot) = self.tasks.ended(tid)? {
            self.checked("kernel_give_back_thread_slot", (pid, slot))?;
        }
        Ok(())
    }

    /// The first program ended, and the machine with it.
    fn stop(&mut self) -> Result<()> {
        let left: Vec<u32> = self.programs.keys().copied().collect();
        for pid in left {
            let program = self.programs.get_mut(&pid).context("a program is gone")?;
            program.over = true;
            if let Some(next) = program.next.take() {
                self.control.memory_ended(&mut self.store, next.program.memory, &next.program.guest)?;
            }
            self.tasks.tear_down(pid)?;
        }
        while !self.programs.is_empty() {
            let event = self.tasks.events().recv_timeout(LIMIT);
            match event.context("a guest thread did not unwind after exit_group")? {
                Event::Request(_) => {}
                Event::Ended(tid, result) => self.thread_ended(tid, result)?,
            }
        }
        Ok(())
    }
}

fn call<P: WasmParams, R: WasmResults>(
    store: &mut Store<KernelHost>, kernel: &Instance, name: &str, arguments: P,
) -> Result<R> {
    let export = kernel.get_typed_func::<P, R>(&mut *store, name)?;
    Ok(export.call(store, arguments)?)
}

fn check_versions(
    store: &mut Store<KernelHost>, kernel: &Instance, memory: &SharedMemory,
) -> Result<()> {
    let abi: u32 = call(store, kernel, "__abi_version", ())?;
    ensure!(abi == ABI_VERSION, "kernel ABI {abi} differs from runner ABI {ABI_VERSION}");
    let length: u32 = call(store, kernel, "kernel_host_adapter_manifest_len", ())?;
    ensure!(
        length == u32::from(HOST_ADAPTER_MANIFEST_SIZE),
        "unexpected kernel host manifest size {length}"
    );
    let manifest: u32 = call(store, kernel, "kernel_host_adapter_manifest_ptr", ())?;
    let manifest = read(memory, manifest.into(), length as usize)?;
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
    Ok(())
}
