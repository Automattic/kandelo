//! One machine: its kernel, its programs, and the pump that serves them.
//!
//! The kernel decides which programs run, what memory they get and when they
//! end (`runtime_core::program_control`). This makes what only an engine can
//! make, as `host/src/program-launcher.ts` does for JavaScript.

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use wasm_posix_shared::abi::{
    HOST_ADAPTER_MANIFEST_MAGIC, HOST_ADAPTER_MANIFEST_SIZE, HOST_ADAPTER_VERSION,
    HostAdapterManifest, HostProcessFailure, WasmIndirectCallTrap, extended_syscalls::SYS_CLONE, serve_call, worker_left, host_intercepted::{SYS_EXECVE, SYS_EXECVEAT, SYS_FORK, SYS_SPAWN, SYS_VFORK},
};
use wasm_posix_shared::computer_start_wire as wire;
use wasm_posix_shared::program_control::{Record, effect, fact};
use wasm_posix_shared::{
    ABI_VERSION, Errno, channel::*, flags, fork_contract, fork_launch_contract, pcm, process_layout_contract, process_memory,
    program_start_contract,
    process_metadata_contract as metadata, thread_slot_contract, wait_completion_wire as wait,
    wakeup_event_wire, wasi,
};
use wasmtime::{
    Config, Engine, ExternType, Instance, MemoryType, Module, OptLevel, SharedMemory, Store, Trap, WasmParams,
    WasmResults,
};

use crate::links::{self, Links, News, Session};
use crate::programs::Programs;
use crate::tasks::{Event, Held, Launch, Parked, Start, Tasks};
use crate::user::{Action, Kernel, User};
use crate::{
    deferred, disk, forks, GUEST_THREAD_STACK, GUEST_WASM_STACK, Guest, GuestExit, KernelHost, LIMIT, PROGRAM_HANDLE,
    Startup, answer, check, i64_at, link_kernel, read, u32_at, u64_at,
    wasm_memory, write, write_answer,
};

const LAYOUT_BYTES: u32 = process_layout_contract::RECORD_BYTES;

/// Compiling the kernel takes seconds of processor time. A caller that starts
/// many machines names a directory of its own in `KANDELO_COMPILED_KERNELS`,
/// and only the first machine compiles.
fn compile_kernel(engine: &Engine, wasm: &[u8]) -> Result<Module> {
    let Some(directory) = std::env::var_os("KANDELO_COMPILED_KERNELS") else {
        return Ok(Module::new(engine, wasm)?);
    };
    let compiled = Path::new(&directory).join(format!("{:x}", Sha256::digest(wasm)));
    if compiled.exists() {
        // SAFETY: Only the lines below write here, and they rename a file into
        // place when it is complete. Wasmtime refuses code that another version
        // of it made, or one with other settings.
        return Ok(unsafe { Module::deserialize_file(engine, compiled) }?);
    }
    let module = Module::new(engine, wasm)?;
    let part = compiled.with_extension(std::process::id().to_string());
    std::fs::write(&part, module.serialize()?)?;
    std::fs::rename(part, compiled)?;
    Ok(module)
}

/// A program that runs, or whose threads have not all left it yet.
struct Program {
    memory: Memory,
    guest: Guest,
    /// It ran its last instruction, because its process ended or because it
    /// was replaced.
    over: bool,
    /// The program that takes its place (`execve`).
    next: Option<Box<Prepared>>,
}

enum Memory {
    /// Its number (`Programs::make_memory`).
    Own(u64),
    /// Its parent's, which waits in `vfork`: the number of that launch.
    Lent(u64),
}

/// A program that the kernel launches and has not committed yet.
struct Prepared {
    program: Program,
    channel: u64,
    start: Start,
}

pub struct Machine {
    store: Store<KernelHost>,
    kernel: Instance,
    memory: SharedMemory,
    /// Kernel memory for one request and its answer.
    scratch: u32,
    engine: Engine,
    submit_module: Module,
    /// Compiled when the first WASI program starts.
    wasi_module: Option<Module>,
    control: Programs,
    tasks: Tasks,
    /// By process.
    programs: BTreeMap<u32, Program>,
    /// Where the main thread of each process has its channel.
    main_channels: BTreeMap<u32, u64>,
    /// By the number the kernel gave each.
    launches: BTreeMap<u64, Prepared>,
    parked: usize,
    /// Launches of programs that are in a deferred file.
    awaited: Vec<Record>,
    saved: bool,
    compact: bool,
    user: User,
    /// When the guest has to be done.
    deadline: Instant,
}

impl Machine {
    pub fn boot(kernel_path: &Path, image: &[u8], startup: &Startup) -> Result<Self> {
        let mut config = Config::new();
        config
            .wasm_threads(true)
            .shared_memory(true)
            .wasm_exceptions(true)
            // Each command builds an engine and runs once. Favor startup cost.
            .cranelift_opt_level(OptLevel::None);
        let kernel_engine = Engine::new(&config)?;
        let kernel_file = std::fs::read(kernel_path)?;
        let kernel_module = compile_kernel(&kernel_engine, &kernel_file)?;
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
                directories: Default::default(),
                deferred: deferred::Deferred::new(startup.deferred.clone()),
                disk: disk::Disk::new(startup.saved.clone().unwrap_or_default()),
                links: Default::default(),
                clock_start: Instant::now(),
            },
        );
        let kernel = link_kernel(&kernel_engine, &kernel_module, &mut store)?;
        check_versions(&mut store, &kernel, &memory)?;
        let scratch: u32 =
            call(&mut store, &kernel, "kernel_alloc_scratch", MIN_CHANNEL_SIZE as u32)?;
        ensure!(scratch != 0, "failed to allocate kernel channel scratch");
        let mut roots = Vec::new();
        for (path, directory) in &startup.mounts {
            let handle = store.data_mut().directories.mount(directory)?;
            roots.extend(handle.to_le_bytes());
            // Programs can write to every directory that the user names.
            roots.extend(0u32.to_le_bytes());
            roots.extend(path.as_bytes());
            roots.push(0);
        }
        ensure!(roots.len() <= MIN_CHANNEL_SIZE, "too many mounts");
        write(&memory, scratch.into(), &roots)?;
        let mounted = call(
            &mut store, &kernel, "kernel_rootfs_set_foreign_mount_roots", (scratch, roots.len() as u32),
        )?;
        check("mount directories", mounted)?;
        if startup.saved.is_some() {
            disk::lock(&mut store.data_mut().disk)?;
        }
        start(&mut store, &kernel, &memory, scratch, &kernel_file, image.len() as u64, &startup)?;
        drop(kernel_file);
        // The kernel's syscall submit module supplies the guest's
        // `kandelo.syscall-submit.v1` or `.v2` import (run_guest). Compiled for
        // the guest engine, which runs it on the guest's memory.
        let submit_module =
            carried_module(&mut store, &kernel, &memory, &engine, "kernel_syscall_submit_module32")?;
        let control =
            Programs::new(&mut store, &kernel, memory.clone(), scratch, startup.memory_pages)?;
        Ok(Self {
            store,
            kernel,
            memory,
            scratch,
            engine,
            submit_module,
            wasi_module: None,
            control,
            tasks: Tasks::new(),
            programs: BTreeMap::new(),
            main_channels: BTreeMap::new(),
            launches: BTreeMap::new(),
            parked: 0,
            awaited: Vec::new(),
            saved: startup.saved.is_some(),
            compact: startup.compact,
            user: User::default(),
            deadline: Instant::now(),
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

    fn user(&mut self) -> (&mut User, Kernel<'_>) {
        let kernel = Kernel {
            store: &mut self.store,
            instance: &self.kernel,
            memory: &self.memory,
            scratch: self.scratch,
        };
        (&mut self.user, kernel)
    }

    // ── Programs ────────────────────────────────────────────────────────────

    /// Run the program in the host's file `path` until it ends.
    pub fn run(&mut self, path: &Path, mut startup: Startup) -> Result<GuestExit> {
        self.user.actions = core::mem::take(&mut startup.user);
        if let Some(session) = startup.session.take() {
            self.begin_session(session)?;
        }
        let bytes = std::fs::read(path)?;
        let module = Module::new(&self.engine, &bytes)?;
        let forks = forks::Program::read(&bytes)?;
        self.store.data_mut().program = bytes;
        let pid = self.checked("kernel_create_process", ())? as u32;
        if self.user.actions.iter().any(|action| matches!(action, Action::Input(..))) {
            self.checked("kernel_install_host_stdin_pipe", pid)?;
        }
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
            .make_program(module, forks, Start::Main(startup))?
            .map_err(|errno| anyhow::anyhow!("no memory for the program (errno {})", errno as u32))?;
        self.start(pid, prepared)?;
        self.serve(pid)
    }

    /// Make a program's memory, with the layout that is in the scratch.
    fn make_program(
        &mut self, module: Module, forks: Option<Arc<forks::Program>>, start: Start,
    ) -> Result<Result<Prepared, Errno>> {
        let layout = read(&self.memory, self.scratch.into(), LAYOUT_BYTES as usize)?;
        let field = |index: usize| u64_at(&layout, index * 8);
        if field(0) != 4 {
            eprintln!("host-native: a guest must be wasm32");
            return Ok(Err(Errno::ENOEXEC));
        }
        let kind = MemoryType::shared(field(1).try_into()?, field(2).try_into()?);
        let wasi_module = self.wasi_module(&module)?;
        Ok(self.make_memory(kind)?.map(|(number, memory)| Prepared {
            program: Program {
                memory: Memory::Own(number),
                guest: Guest {
                    engine: self.engine.clone(),
                    module,
                    submit_module: self.submit_module.clone(),
                    wasi_module,
                    memory,
                    forks,
                },
                over: false,
                next: None,
            },
            channel: field(3),
            start,
        }))
    }

    /// The kernel's WASI module, if `program` needs it.
    fn wasi_module(&mut self, program: &Module) -> Result<Option<Module>> {
        if !program.imports().any(|import| import.module() == wasi::PROGRAM_MODULE) {
            return Ok(None);
        }
        // The kernel cannot reach a memory that the program brings.
        wasm_memory(program)?;
        if self.wasi_module.is_none() {
            let Self { store, kernel, memory, engine, .. } = self;
            self.wasi_module =
                Some(carried_module(store, kernel, memory, engine, "kernel_wasi_module32")?);
        }
        Ok(self.wasi_module.clone())
    }

    fn make_memory(&mut self, kind: MemoryType) -> Result<Result<(u64, SharedMemory), Errno>> {
        let mut in_use = 0;
        for program in self.programs.values() {
            if let Memory::Own(_) = program.memory {
                in_use += u32::try_from(program.guest.memory.size())?;
            }
        }
        self.control.make_memory(&mut self.store, &self.engine, kind, in_use)
    }

    /// Make the child of process `parent` that launch `number` is for. It
    /// starts where its parent waits, once the kernel lets it.
    fn fork(&mut self, number: u64, pid: u32, parent: u32, mode: u32) -> Result<Result<Prepared, Errno>> {
        const LENGTH: u32 = fork_launch_contract::RECORD_BYTES;
        self.checked("kernel_fork_launch", (number, self.scratch, LENGTH))?;
        let launch = read(&self.memory, self.scratch.into(), LENGTH as usize)?;
        let field = |index: usize| u64_at(&launch, index * 8);
        let mut guest = self.programs[&parent].guest.clone();
        let mut child = forks::Child {
            continuation: field(0).try_into()?,
            in_thread: field(1) != 0,
            prefix: None,
        };
        let (memory, channel) = if mode == fork_contract::MODE_VFORK {
            let page = |number: u32| field(4) + u64::from(number) * u64::from(process_memory::WASM_PAGE_SIZE);
            let channel = page(process_memory::THREAD_SLOT_CHANNEL_PRIMARY_PAGE);
            let save = channel - u64::from(process_memory::FORK_SAVE_BUFFER_SIZE);
            // The first word there is for its own forks.
            child.prefix = Some((save + 16).try_into()?);
            (Memory::Lent(number), channel)
        } else {
            let source = guest.memory.clone();
            let kind = guest.module.imports().find_map(|import| match import.ty() {
                ExternType::Memory(memory) => memory.maximum(),
                _ => None,
            });
            let maximum = kind.context("a guest without a memory")?.try_into()?;
            let (number, memory) =
                match self.make_memory(MemoryType::shared(source.size().try_into()?, maximum))? {
                    Ok(made) => made,
                    Err(errno) => return Ok(Err(errno)),
                };
            // Its other threads may write meanwhile, as they may in any fork.
            for page in 0..source.size() as u64 {
                let at = page * u64::from(process_memory::WASM_PAGE_SIZE);
                write(&memory, at, &read(&source, at, process_memory::WASM_PAGE_SIZE as usize)?)?;
            }
            guest.memory = memory;
            (Memory::Own(number), self.main_channels[&parent])
        };
        // Nothing of its parent's request is left there.
        write(&guest.memory, channel, &[0; MIN_CHANNEL_SIZE])?;
        // It has what its parent shares.
        self.store.data_mut().guests.insert(pid, guest.memory.clone());
        self.take_memory(pid, channel, parent)?;
        let program = Program { memory, guest, over: false, next: None };
        Ok(Ok(Prepared { program, channel, start: Start::Forked(child) }))
    }

    /// Nothing uses the memory of `program` any more.
    fn memory_gone(&mut self, program: &Program) -> Result<()> {
        match program.memory {
            Memory::Own(number) => self.control.memory_ended(&mut self.store, number, &program.guest),
            Memory::Lent(launch) => {
                let fact = Record { kind: fact::RETURNED, program: launch, a: 1, ..Record::default() };
                let effects = self.control.tell(&mut self.store, fact)?;
                self.perform(effects)
            }
        }
    }

    /// Give process `pid` the memory of its program. A process that has ended
    /// needs none, and the kernel drops the program next.
    fn take_memory(&mut self, pid: u32, channel: u64, parent: u32) -> Result<()> {
        const LENGTH: u32 = program_start_contract::RECORD_BYTES;
        self.checked("kernel_program_take_memory", (pid, channel, 0u64, parent, self.scratch, LENGTH))?;
        Ok(())
    }

    /// Run a program that the kernel has committed as process `pid`.
    fn start(&mut self, pid: u32, Prepared { program, channel, start }: Prepared) -> Result<()> {
        if let Start::Main(_) = start {
            self.take_memory(pid, channel, 0)?;
        }
        self.main_channels.insert(pid, channel);
        let host = self.store.data_mut();
        host.guests.insert(pid, program.guest.memory.clone());
        self.tasks.start(pid, pid, &program.guest, channel, None, start)?;
        self.programs.insert(pid, program);
        Ok(())
    }

    /// Do what the kernel wants for the programs it launches.
    fn launch(&mut self) -> Result<()> {
        let effects = self.control.poll(&mut self.store)?;
        self.perform(effects)
    }

    fn perform(&mut self, effects: Vec<Record>) -> Result<()> {
        let mut effects = VecDeque::from(effects);
        // Of the launch that made the last child.
        let mut parent = 0;
        while let Some(Record { kind, program, task: pid, a, b, c }) = effects.pop_front() {
            let done = |kind, a| Record { kind, program, a, ..Record::default() };
            let fact = match kind {
                effect::CHILD => {
                    parent = a;
                    continue;
                }
                effect::FORK => {
                    let errno = match self.fork(program, pid, parent, a)? {
                        Ok(prepared) => {
                            self.launches.insert(program, prepared);
                            0
                        }
                        Err(errno) => errno as u32,
                    };
                    done(fact::PREPARED, errno)
                }
                effect::AWAIT_CONTENT => {
                    if self.store.data().deferred.busy {
                        self.awaited.push(done(fact::CONTENT, 1));
                        continue;
                    }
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
                        self.tasks.tear_down(pid)?;
                    }
                    continue;
                }
                effect::DROP => {
                    if let Some(Prepared { program, start, .. }) = self.launches.remove(&program) {
                        if let Start::Forked(_) = start {
                            self.store.data_mut().guests.remove(&pid);
                        }
                        self.memory_gone(&program)?;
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
        let forks = forks::Program::read(&bytes)?;
        let limits = (process_memory::DEFAULT_MAX_PAGES, process_memory::DEFAULT_THREAD_SLOTS);
        let layout: i32 = self.call(
            "kernel_exec_target_layout",
            (pid, target, limits.0, limits.1, self.scratch, LAYOUT_BYTES),
        )?;
        if layout < 0 {
            return Ok(Err(Errno::from_u32(layout.unsigned_abs()).unwrap_or(Errno::EIO)));
        }
        self.make_program(module, forks, Start::Main(startup))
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

    // ── The session ─────────────────────────────────────────────────────────

    /// Start or join a session. A joiner has its address afterwards.
    fn begin_session(&mut self, session: Session) -> Result<()> {
        match session {
            Session::Host(socket) => {
                self.checked("kernel_session_host", ())?;
                // Others first have to start, and to compile their kernel.
                self.deadline += 30 * LIMIT;
                Links::listen(&socket, self.tasks.sender())
            }
            Session::Join(socket) => {
                let stream = UnixStream::connect(socket).context("the socket of the session")?;
                let link = self.store.data_mut().links.add(stream, self.tasks.sender())?;
                let (max_payload, max_tcp_data) = links::LIMITS;
                self.checked("kernel_session_join", (link, max_payload, max_tcp_data))?;
                loop {
                    let room = (self.scratch, MIN_CHANNEL_SIZE as u32);
                    let length = self.checked("kernel_session_snapshot", room)?;
                    let snapshot = read(&self.memory, self.scratch.into(), length as usize)?;
                    let snapshot = String::from_utf8(snapshot)?;
                    if snapshot.contains(r#""state":"joined""#) {
                        self.checked("kernel_session_publish_names", ())?;
                        return Ok(());
                    }
                    ensure!(snapshot.contains(r#""state":"joining""#), "did not join: {snapshot}");
                    match self.tasks.events().recv_timeout(LIMIT)? {
                        Event::Link(news) => self.link(news)?,
                        _ => bail!("a guest ran before the session"),
                    }
                }
            }
        }
    }

    fn link(&mut self, news: News) -> Result<()> {
        match news {
            News::Arrived(stream) => {
                self.deadline = Instant::now() + LIMIT;
                let link = self.store.data_mut().links.add(stream, self.tasks.sender())?;
                let (max_payload, max_tcp_data) = links::LIMITS;
                self.checked("kernel_session_attach", (link, max_payload, max_tcp_data))?;
            }
            News::Frame { link, kind, frame } => {
                write(&self.memory, self.scratch.into(), &frame)?;
                self.checked("kernel_link_frame", (link, kind, self.scratch, frame.len() as u32))?;
            }
            News::Closed(link) => {
                let reason = b"the other machine is gone";
                write(&self.memory, self.scratch.into(), reason)?;
                self.checked("kernel_link_closed", (link, self.scratch, reason.len() as u32))?;
            }
        }
        Ok(())
    }

    // ── The pump ────────────────────────────────────────────────────────────

    /// Serve every program until `root` has ended.
    fn serve(&mut self, root: u32) -> Result<GuestExit> {
        self.deadline = self.deadline.max(Instant::now()) + LIMIT;
        loop {
            if deferred::run(&mut self.store, &self.kernel, self.scratch)? {
                for fact in core::mem::take(&mut self.awaited) {
                    let effects = self.control.tell(&mut self.store, fact)?;
                    self.perform(effects)?;
                }
                // They may have asked for more.
                continue;
            }
            self.answer_waits()?;
            if self.saved {
                disk::tend(&mut self.store, &self.kernel, self.scratch)?;
            }
            let (user, kernel) = self.user();
            user.take_notices(kernel)?;
            if self.programs.get(&root).is_none_or(|program| program.over && program.next.is_none()) {
                let status = self.call("kernel_get_process_exit_status", root)?;
                ensure!(self.user.is_done(), "the guest exited before the user was done");
                self.stop()?;
                if self.saved {
                    self.checked("kernel_rootfs_sync_persistence", ())?;
                    disk::pump(&mut self.store, &self.kernel, self.scratch)?;
                    if self.compact {
                        disk::compact(&mut self.store, &self.kernel, self.scratch)?;
                    }
                }
                return Ok(GuestExit { status, parked: self.parked });
            }
            if self.store.data().deferred.pending() {
                continue;
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "guest did not finish in time; {}", self.tasks.describe());
            let due: i64 = self.call("kernel_wait_next_timeout_ns", ())?;
            let timeout =
                u64::try_from(due).map_or(left, |due| left.min(Duration::from_nanos(due)));
            let alarm = self.store.data().deferred.alarm();
            let timeout = alarm.map_or(timeout, |due| timeout.min(due));
            match self.tasks.events().recv_timeout(timeout) {
                Ok(Event::Request(tid)) => self.serve_call(tid)?,
                Ok(Event::Ended(tid, result)) => self.thread_ended(tid, result)?,
                Ok(Event::Link(news)) => self.link(news)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("every guest thread is gone"),
            }
        }
    }

    /// Process `pid` ended. Make its threads leave the guest.
    fn process_ended(&mut self, pid: u32) -> Result<()> {
        // It can end before it has a program here, and while exec replaces it.
        let Some(program) = self.programs.get_mut(&pid) else { return Ok(()) };
        let next = program.next.take();
        if !core::mem::replace(&mut program.over, true) {
            self.tasks.tear_down(pid)?;
        }
        next.map_or(Ok(()), |next| self.memory_gone(&next.program))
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
            let flags = u32_at(&completion, wait::FLAGS_OFFSET);
            ensure!(
                flags & !(wait::FLAG_CONTINUED | wait::FLAG_ENDED | wait::FLAG_CANCELLED) == 0,
                "unsupported wait completion"
            );
            let (pid, tid) =
                (u32_at(&completion, wait::PID_OFFSET), u32_at(&completion, wait::TID_OFFSET));
            if flags & wait::FLAG_ENDED != 0 {
                self.process_ended(pid)?;
                continue;
            }
            let request = self.tasks.unpark(tid, u64_at(&completion, wait::GENERATION_OFFSET))?;
            if flags & wait::FLAG_CONTINUED != 0 {
                match request.held.context("a thread went on that was not held")? {
                    Held::Request => self.serve_call(tid)?,
                    Held::Answer => self.let_go_after_wait(pid, tid)?,
                }
                continue;
            }
            let returned = i32::from_le_bytes(completion[wait::VALUE_OFFSET..][..4].try_into()?);
            let (memory, channel) = self.tasks.channel(tid)?;
            answer(&memory, channel, returned)?;
            self.let_go_after_wait(pid, tid)?;
        }
    }

    /// Let the thread go on with what others wrote to shared memory meanwhile.
    fn let_go_after_wait(&mut self, pid: u32, tid: u32) -> Result<()> {
        let settled: u32 = self.call("kernel_settle_wakeup_events", pid)?;
        ensure!(settled & wakeup_event_wire::SETTLED_NOT_SHARED == 0, "process {pid} lost what it shares");
        self.let_go(pid, tid)
    }

    fn park(&mut self, tid: u32, generation: u64) -> Result<()> {
        self.parked += 1;
        self.tasks.park(tid, Parked { generation, held: None })
    }

    /// Whether the thread may not go on now, because its process is stopped.
    fn hold(&mut self, pid: u32, tid: u32, at: Held) -> Result<bool> {
        let generation = self.call::<_, i64>("kernel_hold_if_stopped", (pid, tid))? as u64;
        if generation != 0 {
            self.tasks.park(tid, Parked { generation, held: Some(at) })?;
        }
        Ok(generation != 0)
    }

    /// Let the thread see the answer that is in its channel.
    fn let_go(&mut self, pid: u32, tid: u32) -> Result<()> {
        if self.hold(pid, tid, Held::Answer)? {
            return Ok(());
        }
        self.tasks.answer(tid)
    }

    fn serve_call(&mut self, tid: u32) -> Result<()> {
        let pid = self.tasks.process(tid)?;
        if self.programs[&pid].over {
            return Ok(());
        }
        if self.hold(pid, tid, Held::Request)? {
            return Ok(());
        }
        let (guest, channel) = self.tasks.channel(tid)?;
        let mut request = vec![0; MIN_CHANNEL_SIZE];
        request[SYSCALL_OFFSET..].copy_from_slice(&read(
            &guest, channel + SYSCALL_OFFSET as u64, MIN_CHANNEL_SIZE - SYSCALL_OFFSET,
        )?);
        let number = u32_at(&request, SYSCALL_OFFSET);
        if number == SYS_CLONE {
            let returned = self.clone_thread(pid, tid, channel)?;
            answer(&guest, channel, returned)?;
        } else if [SYS_SPAWN, SYS_EXECVE, SYS_EXECVEAT, SYS_FORK, SYS_VFORK].contains(&number) {
            let argument = |index: usize| u64_at(&request, ARGS_OFFSET + index * ARG_SIZE);
            let wait: i64 = if number == SYS_SPAWN {
                self.call(
                    "kernel_launch_spawn",
                    (pid, tid, argument(0), argument(1), argument(2), argument(3), argument(4)),
                )?
            } else if number == SYS_FORK || number == SYS_VFORK {
                let vfork = number == SYS_VFORK;
                let mode = if vfork { fork_contract::MODE_VFORK } else { fork_contract::MODE_FORK };
                self.call("kernel_launch_fork", (pid, tid, mode, argument(0), argument(1)))?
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
                self.park(tid, wait as u64)?;
                return self.launch();
            }
            answer(&guest, channel, wait as i32)?;
        } else if !self.ordinary_call(pid, tid, &guest, channel, &request)? {
            return Ok(());
        }
        // -1 while the process lives. One that ended may already be reaped.
        if self.call::<_, i32>("kernel_get_process_exit_status", pid)? == -1 {
            self.let_go(pid, tid)?;
        }
        Ok(())
    }

    /// Returns false if the kernel keeps the call until it can finish it.
    fn ordinary_call(
        &mut self, pid: u32, tid: u32, guest: &SharedMemory, channel: u64, request: &[u8],
    ) -> Result<bool> {
        let flags = u32_at(request, REQUEST_FLAGS_OFFSET);
        let is_record = flags & REQUEST_FLAG_OPAQUE_RECORD != 0;
        const CANCEL: u32 = REQUEST_FLAG_CANCELLATION_POINT | REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED;
        write(&self.memory, self.scratch.into(), request)?;
        let options = serve_call::SETTLE
            | if is_record { serve_call::RECORD } else { 0 }
            | if flags & CANCEL == CANCEL { serve_call::CANCEL_WAKES } else { 0 };
        let served: i32 = self.call("kernel_serve_call", (self.scratch, MIN_CHANNEL_SIZE as u32, pid, tid, options))?;
        ensure!(served >= 0, "serve guest syscall {}: {served}", u32_at(request, SYSCALL_OFFSET));
        let result = read(&self.memory, self.scratch.into(), MIN_CHANNEL_SIZE)?;
        let value = i64_at(&result, RETURN_OFFSET);
        let errno = u32_at(&result, ERRNO_OFFSET);
        if errno == wait::PARKED_ERRNO {
            self.park(tid, value as u64)?;
            let (user, kernel) = self.user();
            user.act(kernel)?;
            return Ok(false);
        }
        write_answer(guest, channel, value, errno, is_record.then_some(&result[DATA_OFFSET..]))?;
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
                Ok(launch.tid as i32)
            }
            Err(error) => {
                eprintln!("host-native: thread {} did not start: {error:#}", launch.tid);
                self.checked("kernel_thread_launch_failed", (pid, launch.tid))?;
                self.checked("kernel_give_back_thread_slot", (pid, launch.slot, 1))?;
                Ok(-(Errno::ENOMEM as i32))
            }
        }
    }

    /// A thread has left the guest.
    fn thread_ended(&mut self, tid: u32, result: Result<()>) -> Result<()> {
        let pid = self.tasks.process(tid)?;
        if !self.programs[&pid].over {
            self.judge_end(pid, tid, result)?;
        }
        if self.programs[&pid].over {
            self.tasks.ended(tid)?;
            if !self.tasks.any_of(pid) {
                self.store.data_mut().guests.remove(&pid);
                let old = self.programs.remove(&pid).context("a program ended twice")?;
                self.memory_gone(&old)?;
                if let Some(next) = old.next {
                    self.start(pid, *next)?;
                }
            }
            return Ok(());
        }
        if let Some(slot) = self.tasks.ended(tid)? {
            self.checked("kernel_give_back_thread_slot", (pid, slot, 1))?;
        }
        Ok(())
    }

    /// Tell the kernel how thread `tid` left the program that `pid` runs, and end
    /// the program if that was a failure.
    fn judge_end(&mut self, pid: u32, tid: u32, result: Result<()>) -> Result<()> {
        if result.is_ok() && tid != pid {
            // The kernel clears the thread's word and wakes who joins it.
            let word: i64 = self.call("kernel_thread_exit", (pid, tid, 1))?;
            ensure!(word >= 0, "thread {tid} exit returned {word}");
            return Ok(());
        }
        let failure = result.as_ref().err().map(|error| failure_of(error));
        let cause = failure.map_or(0, |(cause, _)| cause as u32);
        if self.checked("kernel_worker_left", (pid, tid, cause, 0u32))? != worker_left::FAILED {
            return Ok(());
        }
        match &result {
            Ok(()) => eprintln!("host-native: process {pid} returned without an exit"),
            Err(error) => eprintln!("host-native: thread {tid} of process {pid} failed: {error:#}"),
        }
        let (cause, trap) = failure.unwrap_or((HostProcessFailure::WorkerLost, 0));
        self.checked("kernel_mark_process_failed", (pid, cause as u32, trap))?;
        self.process_ended(pid)
    }

    /// The first program ended, and the machine with it.
    fn stop(&mut self) -> Result<()> {
        let left: Vec<u32> = self.programs.keys().copied().collect();
        for pid in left {
            let program = self.programs.get_mut(&pid).context("a program is gone")?;
            program.over = true;
            if let Some(next) = program.next.take() {
                self.memory_gone(&next.program)?;
            }
            self.tasks.tear_down(pid)?;
        }
        while !self.programs.is_empty() {
            let event = self.tasks.events().recv_timeout(LIMIT);
            match event.context("a guest thread did not unwind after exit_group")? {
                Event::Request(_) | Event::Link(_) => {}
                Event::Ended(tid, result) => self.thread_ended(tid, result)?,
            }
        }
        Ok(())
    }
}

/// What `error` says about the thread that it stopped: the failure, and the
/// `WasmIndirectCallTrap` or 0.
fn failure_of(error: &anyhow::Error) -> (HostProcessFailure, u32) {
    use HostProcessFailure::*;
    let cause = match error.downcast_ref::<Trap>() {
        Some(
            Trap::StackOverflow | Trap::MemoryOutOfBounds | Trap::HeapMisaligned | Trap::TableOutOfBounds,
        ) => MemoryFault,
        Some(Trap::IntegerOverflow | Trap::IntegerDivisionByZero | Trap::BadConversionToInteger) => {
            ArithmeticTrap
        }
        Some(Trap::BadSignature) => {
            return (IllegalInstruction, WasmIndirectCallTrap::SignatureMismatch as u32);
        }
        Some(Trap::IndirectCallToNull) => {
            return (IllegalInstruction, WasmIndirectCallTrap::NullOrSignatureMismatch as u32);
        }
        Some(Trap::UnreachableCodeReached) => IllegalInstruction,
        _ => WorkerLost,
    };
    (cause, 0)
}

pub fn call<P: WasmParams, R: WasmResults>(
    store: &mut Store<KernelHost>, kernel: &Instance, name: &str, arguments: P,
) -> Result<R> {
    let export = kernel.get_typed_func::<P, R>(&mut *store, name)?;
    Ok(export.call(store, arguments)?)
}

/// Compile a module that the kernel carries. Its exports `<name>_ptr` and
/// `<name>_len` say where it is.
fn carried_module(
    store: &mut Store<KernelHost>, kernel: &Instance, memory: &SharedMemory, engine: &Engine, name: &str,
) -> Result<Module> {
    let at: u32 = call(store, kernel, &format!("{name}_ptr"), ())?;
    let length: u32 = call(store, kernel, &format!("{name}_len"), ())?;
    Ok(Module::new(engine, read(memory, at.into(), length as usize)?)?)
}

/// Tell the kernel all that this host knows of the computer, before the first
/// program.
fn start(
    store: &mut Store<KernelHost>, kernel: &Instance, memory: &SharedMemory, scratch: u32,
    kernel_file: &[u8], image_length: u64, startup: &Startup,
) -> Result<()> {
    let mut fields = [0; wire::FIELDS];
    // A display that nothing draws, so the kernel itself keeps its time.
    fields[wire::FLAGS] = wire::DISPLAY;
    let most = memory.ty().maximum().context("the kernel's memory has no maximum")?;
    fields[wire::KERNEL_PAGES] = most.min(wire::MAX_KERNEL_PAGES);
    // This host has no speaker, so the kernel plays the sound to nowhere.
    fields[wire::SOUND] = pcm::PCM_TRANSPORT_SILENT.into();
    if let Some(contract) = wasm_artifact::read_custom_section(kernel_file, wasm_artifact::ABI_CONTRACT_SECTION) {
        ensure!(contract.len() == 32, "the kernel's ABI contract is malformed");
        fields[wire::FLAGS] |= wire::HAS_CONTRACT;
        for (field, bytes) in fields[wire::PROGRAM_CONTRACT..].iter_mut().zip(contract.chunks_exact(8)) {
            *field = u64::from_le_bytes(bytes.try_into().unwrap());
        }
    }
    if startup.saved.is_some() {
        fields[wire::FLAGS] |= wire::SAVED_COMPUTER;
    }
    fields[wire::IMAGE_LENGTH] = image_length;
    if let Some(digest) = startup.image_sha256 {
        fields[wire::FLAGS] |= wire::HAS_IMAGE_DIGEST;
        for (field, words) in fields[wire::IMAGE_DIGEST..].iter_mut().zip(digest.chunks_exact(2)) {
            *field = u64::from(words[1]) << 32 | u64::from(words[0]);
        }
    }
    let record: Vec<u8> = fields.iter().flat_map(|field: &u64| field.to_le_bytes()).collect();
    write(memory, scratch.into(), &record)?;
    let place = (record.len() as u32, scratch, MIN_CHANNEL_SIZE as u32);
    let started: i32 = call(store, kernel, "kernel_start", place)?;
    if started == 0 {
        return Ok(());
    }
    if started == 1 {
        return disk::finish(store, kernel, scratch).context("the computer does not start");
    }
    let length = u32_at(&read(memory, scratch.into(), 4)?, 0);
    let reason = read(memory, u64::from(scratch) + 4, length as usize)?;
    anyhow::bail!("the computer does not start: {}", String::from_utf8_lossy(&reason))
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
