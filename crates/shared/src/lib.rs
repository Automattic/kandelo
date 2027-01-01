#![no_std]

pub mod channel_record;
pub mod channel_scalar;
pub mod stat_cache_wire;
pub mod dri_sync;
pub mod dri_owned;
pub mod kgpu;
pub mod host_abi;
pub mod host_raw_syscalls;
pub mod ioctl_contract;
pub mod memory_group;
pub mod libraries;
pub mod memgroup;
pub mod group_storage;
pub mod group_completion;
pub mod group_place;
pub mod program_control;
pub mod group_access;
pub mod group_memory_change;
pub mod process_layout;

// The program ABI is owned separately so host-only edits do not rebuild
// fork-instrumented programs. Keep the Rust API stable for existing callers.
pub use wasm_posix_program_abi::ABI_VERSION;
pub use wasm_posix_program_abi::program_extensions;

/// Byte width of Kandelo's Linux-compatible kernel CPU-affinity mask.
///
/// The mask is one wasm32 kernel word, so it names at most 32 CPUs. Both
/// wasm32 and wasm64 guests receive the same four-byte raw mask; changing
/// this width is an ABI change.
pub const SCHED_AFFINITY_MASK_SIZE: u32 = 4;

/// Kandelo's reference instant, in whole seconds since the Unix epoch: the
/// one fixed time to use whenever a fixed time is needed.
///
/// It is the commit time of the first Kandelo commit,
/// `b44d42a0d7ff9527e660972f99c3e837b284da80`, 2026-03-07T23:38:11-05:00.
///
/// # Why a named instant rather than 0
///
/// Reproducible artifacts cannot carry the wall clock, so something has to
/// stand in for "now". Zero is the obvious stand-in and the wrong one: real
/// software reads a timestamp of 0 as "no timestamp". PHP's opcache is the
/// case that forced this: `opcache_compile_file` refuses to cache a file
/// whose mtime is 0, so every file an image builder staged at mtime 0 was
/// silently uncacheable, and the build-time opcache warm-up wrote nothing.
/// An instant from Kandelo's own history is plausible to every consumer,
/// is in the past for every consumer, and says where it came from.
///
/// Image builders stamp staged files with it unless the caller supplies a
/// time; images stay byte-deterministic because the value never moves. It
/// may later become the first instant of a release cycle, which is why it
/// is one constant with one name rather than a literal at each use.
///
/// This is a build/image convention, not part of the kernel<->process ABI:
/// changing it changes artifact bytes and cache keys, not compatibility.
pub const KANDELO_REFERENCE_EPOCH_SECONDS: u64 = 1_772_944_691;

/// [`KANDELO_REFERENCE_EPOCH_SECONDS`] in milliseconds, the unit the VFS
/// image writer stores.
pub const KANDELO_REFERENCE_EPOCH_MILLIS: u64 = KANDELO_REFERENCE_EPOCH_SECONDS * 1000;

/// Kandelo's advertised cross-layer POSIX limits.
///
/// Keep these outside any one syscall protocol: libc headers, Rust syscall
/// implementations, and TypeScript host validation all consume the generated
/// values. Parser-specific defensive limits belong with their parser instead.
/// Kernel requests that serve a program extension rather than a base syscall.
///
/// WHY a separate namespace: the base program surface (syscall numbers, their
/// argument descriptors and channel scalar contracts) is frozen at the
/// supported baseline digest, so a new interface cannot add a syscall to it.
/// A program instead declares the versioned Wasm import its extension names
/// (`kandelo.klog.v1`, see `program_abi::program_extensions`), admission
/// refuses it on a host without that import, and the process worker serves
/// the import by issuing one of these requests on the program's own channel.
/// The numbers and their descriptors are therefore a kernel-host contract,
/// versioned by `abi::HOST_ADAPTER_VERSION`, not part of the program digest.
pub mod extension_requests {
    /// `kandelo.klog.v1`: read or clear the kernel message ring, with
    /// `klogctl(action, buf, len)` arguments. Numbered clear of every Linux
    /// syscall number, of the kernel's dispatch table, and of the
    /// host-intercepted `SYS_SPAWN` (500).
    pub const KLOG_V1: u32 = 600;

    /// Grouped SDK private memory.grow; handled by the actual completion owner,
    /// never the base syscall dispatcher. One unsigned delta; no caller-selected
    /// image, root or physical frame. The Wasm result is old pages or -1.
    pub const MEMORY_GROUP_GROW_V1: u32 = 601;

    /// Ordinary channel request negotiated by kandelo.psync.v1.
    pub const PSYNC_V1: u32 = 602;

    /// Synchronous linear-memory stack fault from a stackless guest import.
    pub const STACK_FAULT_V1: u32 = 603;

    // 604 was `kandelo.kgpu.v1`, retired by the Rust GPU switch (host
    // adapter 50). It is never reused: a request 604 answers `ENOSYS`, like
    // any unassigned request.

    /// `kandelo.kgpu.v2`: GPU context create, destroy, submit, wait, status
    /// and fence export (Rust GPU slice 5, ruling G7). One InOut argument
    /// struct staged by the kernel; the op number is the request's second
    /// argument.
    pub const KGPU_V2: u32 = 605;

    /// Admit a grouped `dlopen`'s translated side-module variant
    /// (`runtime_core::side_module_variant`): `(fd, source_sha256[32],
    /// variant_sha256[32] out)`. The process worker issues it after reading
    /// the variant from `fd`; the kernel decides whether the file is the
    /// library's translation at its trusted content address and answers the
    /// digest of the bytes it admitted.
    pub const GROUPED_SIDE_MODULE_V1: u32 = 606;

    /// `kandelo.memgroup.v1`: create, open, select for exec, inspect and
    /// stop a kernel-owned memory group (`crate::memgroup`). One InOut
    /// record staged by the kernel; the op number is the request's third
    /// argument.
    pub const MEMGROUP_V1: u32 = 607;

    /// Read or change the list of the shared libraries that the process has
    /// loaded (`crate::libraries`). The process's Workers issue it for
    /// themselves; no program extension stands for it.
    pub const LIBRARIES: u32 = 608;

    /// Size of the kernel message ring, and so the largest count a klog
    /// request can return. The ring lives in `runtime_core::kmsg`; the bound is
    /// here because the host's copy-back check needs it: the size actions
    /// return a count rather than a transfer length.
    pub const KMSG_CAPACITY_BYTES: usize = 128 * 1024;
}

/// Process-shared pthread requests that ABI-56 programs issue.
///
/// WHY a separate record: the ABI-56 libc overlay
/// (`libc/musl-overlay/src/thread/wasm32posix/pthread_*.c`) issues these
/// numbers for `PTHREAD_PROCESS_SHARED` mutexes, condition variables and
/// barriers, so every ABI-56 program that uses one binds to them. They
/// predate the program digest's syscall table and are absent from it. Adding
/// them to the digested `syscalls` section would change the frozen ABI-56
/// digest and refuse every existing program, so `xtask dump-abi` records them
/// in the `program_legacy_requests` section, under the "frozen baseline
/// record" surface: checked, but outside the digest. Their numbers and
/// argument meanings must not change while ABI-56 programs are supported.
/// See docs/abi-versioning.md, "Frozen baseline records", and
/// docs/plans/2026-11-15-process-shared-synchronization-design.md.
pub mod legacy_pshared {
    pub const MUTEX_INIT: u32 = 400;
    pub const MUTEX_LOCK: u32 = 401;
    pub const MUTEX_TRYLOCK: u32 = 402;
    pub const MUTEX_UNLOCK: u32 = 403;
    pub const MUTEX_DESTROY: u32 = 404;
    pub const COND_INIT: u32 = 405;
    pub const COND_WAIT_BEGIN: u32 = 406;
    pub const COND_WAIT_CHECK: u32 = 407;
    pub const COND_SIGNAL: u32 = 408;
    pub const COND_BROADCAST: u32 = 409;
    pub const COND_DESTROY: u32 = 410;
    pub const BARRIER_INIT: u32 = 411;
    pub const BARRIER_WAIT: u32 = 412;
    pub const BARRIER_DESTROY: u32 = 413;
    pub const COND_WAIT_ABORT: u32 = 414;

    /// One recorded request: number, the overlay's `SYS_PSHARED_*` name, its
    /// arguments in channel order, and its result convention.
    pub struct Request {
        pub number: u32,
        pub name: &'static str,
        pub args: &'static [&'static str],
        pub result: &'static str,
    }

    const ID_OR_ERRNO: &str = "new nonzero object id, or -errno";
    const ZERO_OR_ERRNO: &str = "0, or -errno";

    /// Every request, in number order.
    pub const REQUESTS: &[Request] = &[
        Request { number: MUTEX_INIT, name: "SYS_PSHARED_MUTEX_INIT", args: &["mutex_type"], result: ID_OR_ERRNO },
        Request { number: MUTEX_LOCK, name: "SYS_PSHARED_MUTEX_LOCK", args: &["mutex_id"], result: ZERO_OR_ERRNO },
        Request { number: MUTEX_TRYLOCK, name: "SYS_PSHARED_MUTEX_TRYLOCK", args: &["mutex_id"], result: ZERO_OR_ERRNO },
        Request { number: MUTEX_UNLOCK, name: "SYS_PSHARED_MUTEX_UNLOCK", args: &["mutex_id"], result: ZERO_OR_ERRNO },
        Request { number: MUTEX_DESTROY, name: "SYS_PSHARED_MUTEX_DESTROY", args: &["mutex_id"], result: ZERO_OR_ERRNO },
        Request { number: COND_INIT, name: "SYS_PSHARED_COND_INIT", args: &[], result: ID_OR_ERRNO },
        Request { number: COND_WAIT_BEGIN, name: "SYS_PSHARED_COND_WAIT_BEGIN", args: &["cond_id", "mutex_id"], result: ZERO_OR_ERRNO },
        Request { number: COND_WAIT_CHECK, name: "SYS_PSHARED_COND_WAIT_CHECK", args: &["cond_id", "mutex_id"], result: ZERO_OR_ERRNO },
        Request { number: COND_SIGNAL, name: "SYS_PSHARED_COND_SIGNAL", args: &["cond_id"], result: ZERO_OR_ERRNO },
        Request { number: COND_BROADCAST, name: "SYS_PSHARED_COND_BROADCAST", args: &["cond_id"], result: ZERO_OR_ERRNO },
        Request { number: COND_DESTROY, name: "SYS_PSHARED_COND_DESTROY", args: &["cond_id"], result: ZERO_OR_ERRNO },
        Request { number: BARRIER_INIT, name: "SYS_PSHARED_BARRIER_INIT", args: &["count"], result: ID_OR_ERRNO },
        Request { number: BARRIER_WAIT, name: "SYS_PSHARED_BARRIER_WAIT", args: &["barrier_id"], result: "PTHREAD_BARRIER_SERIAL_THREAD (-1) for one waiter per round, 0 for the others, or -errno" },
        Request { number: BARRIER_DESTROY, name: "SYS_PSHARED_BARRIER_DESTROY", args: &["barrier_id"], result: ZERO_OR_ERRNO },
        Request { number: COND_WAIT_ABORT, name: "SYS_PSHARED_COND_WAIT_ABORT", args: &["cond_id"], result: "0" },
    ];
}

/// Kernel-host byte-range access, from the guest's perspective. The import
/// accepts exactly one direction, never an unchecked mask or bounds-only mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ProcessMemoryAccess { Read = 1, Write = 2 }


pub mod platform_limits {
    pub const ARG_MAX_BYTES: usize = 4 * 1024 * 1024;
    pub const PATH_MAX_BYTES: usize = 4096;
    /// Maximum component plus its terminating NUL in a caller C string.
    pub const NAME_MAX_BYTES: usize = 256;
    /// Maximum hostname plus its terminating NUL in a caller C string.
    pub const HOST_NAME_MAX_BYTES: usize = 256;
    /// Linux memfd name content is limited to 249 bytes, plus its NUL.
    pub const MEMFD_NAME_MAX_BYTES: usize = 250;
    /// Linux XATTR_NAME_MAX (255 bytes of name) plus its terminating NUL.
    pub const XATTR_NAME_MAX_BYTES: usize = 256;
    /// Linux XATTR_SIZE_MAX: the largest value one xattr call accepts.
    pub const XATTR_SIZE_MAX_BYTES: usize = 65_536;
    /// Largest one-entry argv/environment transport admitted by the host.
    ///
    /// This is not POSIX ARG_MAX; complete argv+env representation remains
    /// governed independently by ARG_MAX_BYTES.
    pub const PROCESS_METADATA_ENTRY_MAX_BYTES: usize = 65_536;
    /// Maximum argv entries admitted through process creation and reconstructed
    /// by the guest startup code.
    ///
    /// This is a defensive representation bound, not an additional POSIX
    /// `ARG_MAX` promise. The complete pointer-plus-string representation must
    /// still fit `ARG_MAX_BYTES`.
    pub const PROCESS_STARTUP_MAX_ARGV_COUNT: usize = 4096;
    /// Maximum environment entries admitted through process creation and
    /// reconstructed by the guest startup code.
    pub const PROCESS_STARTUP_MAX_ENVP_COUNT: usize = 4096;
    pub const NGROUPS_MAX: usize = 32;
    pub const SYSV_MSG_MAX_BYTES: usize = 8192;
    /// Largest successful byte count representable by the signed-i32 channel
    /// result without becoming indistinguishable from an errno return.
    pub const MAX_REPORTABLE_TRANSFER_BYTES: usize = i32::MAX as usize;
    /// Largest private host/kernel transfer allocation representable by the
    /// u32 byte-length wire used by tokenized scratch reservations.
    pub const MAX_TRANSFER_ALLOCATION_BYTES: usize = u32::MAX as usize;
    /// Machine-wide admission budget for retained kernel I/O allocations.
    pub const LIVE_IO_BUDGET_BYTES: usize = 30 * 1024 * 1024;
    /// Highest combined I/O budget selected by the supported host profiles.
    pub const MAX_KERNEL_IO_BUDGET_BYTES: usize = 128 * 1024 * 1024;
    pub const IOV_MAX: usize = 1024;
    /// Largest `msg_controllen` a caller may present to `sendmsg`/`recvmsg`.
    ///
    /// Ancillary data is kernel-allocated on the caller's word, so it needs a
    /// ceiling that is a property of the operation rather than of whatever
    /// allocation happens to fail first. Linux bounds the same buffer with
    /// `net.core.optmem_max`, whose default is on this order; the value is
    /// generous next to the only ancillary payload Kandelo carries — one
    /// `SCM_RIGHTS` array, which `IOV_MAX`-scale descriptor counts do not
    /// approach — and a request above it is EINVAL rather than an allocation
    /// that might or might not succeed depending on unrelated memory
    /// pressure.
    pub const SOCKET_CONTROL_MAX_BYTES: usize = 64 * 1024;
}

/// What a host needs to make a process's memory
/// (`runtime_core::process_layout`): four little-endian u64 values, which are
/// the program's pointer width in bytes, the memory's size at the start and
/// its limit, both in pages, and the address of the main thread's channel.
pub mod process_layout_contract {
    pub const RECORD_BYTES: u32 = 32;
}

/// How the kernel describes a thread's slot (`runtime_core::thread_slots`):
/// five little-endian u64 values, id, address, length, TLS address and TLS
/// length. A `clone` adds seven that say how the thread starts:
/// its id, the start routine and its argument, the stack, the thread pointer,
/// the word cleared at its end and the caller's word that has its id.
pub mod thread_slot_contract {
    pub const RECORD_BYTES: u32 = 40;
    pub const LAUNCH_RECORD_BYTES: u32 = 96;

    /// What a `clone` leaves for a program in a memory group: the
    /// launch record, and what the thread's Worker needs to find its memory
    /// (`group_storage`).
    pub const GROUP_LAUNCH_BYTES: u32 = LAUNCH_RECORD_BYTES + super::group_storage::REPLY_BYTES as u32;
}

/// What a host needs to start a `fork` child (`runtime_core::fork_start`):
/// eight little-endian u64 values. They are the address of the stack its
/// parent saved; 1 if that stack begins at a thread's start routine, then the
/// routine and its argument; for `vfork` the address and length of the slot
/// that the child works in, and what its parent asked it to keep free there:
/// the bytes of the frame prefixes and of the scratch space.
pub mod fork_launch_contract {
    pub const RECORD_BYTES: u32 = 64;
}

/// What `kernel_program_take_memory` says about the program of a process
/// (`runtime_core::program_start`).
pub mod program_start_contract {
    pub const RECORD_BYTES: u32 = 16;
    pub const RECORD_FIELDS: &[(&str, usize)] = &[
        // u64: exec gives a process another one with every program.
        ("generation", 0),
        // u32: 1 if the program runs with more rights than its caller has.
        ("secure", 8),
        // i32: how the process ended, if the answer is `ENDED`.
        ("status", 12),
    ];
    /// The process has the memory, and its program may run.
    pub const RUNS: i32 = 0;
    /// The process ended first. It lived at `START`, but threads of other
    /// programs enter the kernel between that and this call.
    pub const ENDED: i32 = 1;
    /// It ended first, and was reaped: nobody knows its status here any more.
    pub const REAPED: i32 = 2;
}

/// What the kernel and its host say about a saved computer
/// (`runtime_core::saved_computer`).
pub mod disk_contract {
    /// How an operation ended, for `host_disk_done`.
    pub const DONE_MOUNTED: u32 = 0;
    /// The computer is from before KIFS v3, and nothing of it was changed.
    pub const DONE_OLDER_FORMAT: u32 = 1;
    pub const DONE_NO_GENERATION: u32 = 2;
    pub const DONE_UNFINISHED: u32 = 3;
    pub const DONE_UNCONFIRMED: u32 = 4;
    pub const DONE_MOUNT_FAILED: u32 = 5;
    pub const DONE_INSTALL_FAILED: u32 = 6;
    pub const DONE_FAILED: u32 = 7;
    pub const DONE_STOPPED: u32 = 8;
    pub const DONE_IMAGE_REFUSED: u32 = 9;

    /// What is left of the room for disks, for `host_disk_storage`.
    pub const STORAGE_ENOUGH: u32 = 0;
    pub const STORAGE_LOW: u32 = 1;
    pub const STORAGE_FULL: u32 = 2;

    pub const NAMES: &[(&str, u32)] = &[
        ("DONE_MOUNTED", DONE_MOUNTED),
        ("DONE_OLDER_FORMAT", DONE_OLDER_FORMAT),
        ("DONE_NO_GENERATION", DONE_NO_GENERATION),
        ("DONE_UNFINISHED", DONE_UNFINISHED),
        ("DONE_UNCONFIRMED", DONE_UNCONFIRMED),
        ("DONE_MOUNT_FAILED", DONE_MOUNT_FAILED),
        ("DONE_INSTALL_FAILED", DONE_INSTALL_FAILED),
        ("DONE_FAILED", DONE_FAILED),
        ("DONE_STOPPED", DONE_STOPPED),
        ("DONE_IMAGE_REFUSED", DONE_IMAGE_REFUSED),
        ("STORAGE_ENOUGH", STORAGE_ENOUGH),
        ("STORAGE_LOW", STORAGE_LOW),
        ("STORAGE_FULL", STORAGE_FULL),
    ];
}

/// Host/kernel selectors for one atomic argv/environment replacement.
///
/// These values cross the Wasm export boundary. Keep TypeScript consumers on
/// the generated constants rather than repeating kind literals in the host.
pub mod process_metadata_contract {
    pub const KIND_ARGV: u32 = 0;
    pub const KIND_ENVIRONMENT: u32 = 1;
    /// The name of the program an exec request asks for, in pieces.
    pub const KIND_EXEC_NAME: u32 = 2;
    /// Why an exec request's program cannot run, in pieces; empty when the
    /// errno says it all.
    pub const KIND_EXEC_REFUSAL: u32 = 3;
}

/// Cross-layer selectors for the process-creation import that begins fork
/// continuation capture.
///
/// The value is carried by the guest `kernel.kernel_fork` import, translated
/// to the corresponding host-intercepted syscall, and passed to the Rust
/// process-table export. Keeping it in shared ABI metadata prevents libc,
/// fork instrumentation, and the Node/browser hosts from assigning different
/// meanings to the same i32.
pub mod fork_contract {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u32)]
    pub enum Mode {
        Fork = 0,
        Vfork = 1,
    }

    impl Mode {
        pub const fn from_u32(value: u32) -> Option<Self> {
            match value {
                value if value == Self::Fork as u32 => Some(Self::Fork),
                value if value == Self::Vfork as u32 => Some(Self::Vfork),
                _ => None,
            }
        }
    }

    pub const MODE_FORK: u32 = Mode::Fork as u32;
    pub const MODE_VFORK: u32 = Mode::Vfork as u32;
}

/// What the kernel's `kernel_fork_core_*` exports and their caller, a
/// JavaScript host's Worker, say to each other: the steps of a fork that only
/// the engine can do (`crates/process-runtime`). The numbers are projected into
/// the host's generated ABI module.
pub mod fork_core {
    /// A call's answer when the program cannot go on.
    pub const FAULT: i64 = i64::MIN;

    // Operations.
    pub const CANCEL: u32 = 0;
    pub const SAVE_TABLES: u32 = 1;
    pub const RESTORE_TABLES: u32 = 2;
    pub const SAVE: u32 = 3;
    pub const SEAL: u32 = 4;
    /// With 1 if the fork failed.
    pub const RESUME: u32 = 5;
    pub const RESUME_EXHAUSTED: u32 = 6;
    /// With the address of the saved stack and, for a `vfork` child, the
    /// address and size of its own memory.
    pub const RESUME_CHILD: u32 = 7;
    pub const FINISH: u32 = 8;

    /// Frames that one call reads.
    pub const FRAMES: usize = 64;
    /// `next_frame` after the last one.
    pub const NO_FRAME: i64 = -4096;

    // Steps.
    pub const STEP_DONE: u32 = 0;
    pub const STEP_CALL: u32 = 1;
    pub const STEP_WRITE_IDENTITY: u32 = 2;
    pub const STEP_CHECK_IDENTITY: u32 = 3;
    pub const STEP_REFERENCES: u32 = 4;
    pub const STEP_ADD_RECORDS: u32 = 5;

    // Steps to make a saved reference.
    pub const MAKE_PUBLISH: u32 = 1;
    pub const MAKE_ALLOCATE: u32 = 2;
    pub const MAKE_FILL: u32 = 3;
    pub const MAKE_EXCEPTION: u32 = 4;
}

/// The in-thread kernel's entry, `kernel_direct_syscall`: which syscalls the
/// syscall submit module (`crates/syscall-submit`) offers it and what it
/// answers. The kernel decides each call's eligibility; the submit module
/// skips the entry for any syscall not listed here, since the kernel would
/// refuse it. The results are projected into the host's generated ABI module.
pub mod direct_entry {
    use super::Syscall;

    /// The result is in the caller's channel.
    pub const DONE: i32 = 0;
    /// Not run, with no side effect: the request goes on the channel.
    /// Distinct from every negated errno.
    pub const FALLBACK: i32 = 1;
    /// The call ended the process (a default signal action). The kernel
    /// Worker completes termination; the submit module parks the thread
    /// until its Worker is retired.
    pub const EXITED: i32 = 2;

    /// Host file handles from here up to [`HOST_FILES_OF_WORKER`] name files a
    /// program's own thread opened, and any thread may close them.
    pub const HOST_FILES_OF_PROGRAMS: i64 = 1 << 41;
    /// Host file handles from here up to [`HOST_FILES_END`] name files the
    /// kernel Worker opened. Any thread may read and write them, but only the
    /// kernel Worker closes them.
    pub const HOST_FILES_OF_WORKER: i64 = 1 << 42;
    pub const HOST_FILES_END: i64 = 1 << 43;

    /// The syscall numbers the direct entry may run, before any per-call
    /// check.
    pub const SYSCALLS: [u32; 103] = [
        crate::abi::extended_syscalls::SYS_COPY_FILE_RANGE,
        Syscall::Getpid as u32,
        Syscall::Getppid as u32,
        // Returns at once on either path; see docs/in-thread-kernel.md.
        crate::abi::extended_syscalls::SYS_SCHED_YIELD,
        Syscall::ClockGettime as u32,
        Syscall::Fstat as u32,
        Syscall::Stat as u32,
        Syscall::Lstat as u32,
        Syscall::Fstatat as u32,
        Syscall::Access as u32,
        Syscall::Faccessat as u32,
        crate::abi::extended_syscalls::SYS_FACCESSAT2,
        Syscall::Open as u32,
        Syscall::Openat as u32,
        Syscall::Close as u32,
        Syscall::Read as u32,
        Syscall::Write as u32,
        Syscall::Pread as u32,
        Syscall::Pwrite as u32,
        Syscall::Seek as u32,
        // musl's lseek uses _llseek wherever the arch defines it, as both
        // Kandelo arches do.
        crate::abi::extended_syscalls::SYS_LLSEEK,
        // Waits, wakes and requeues; the kernel checks the command.
        crate::abi::extended_syscalls::SYS_FUTEX,
        // Record and OFD lock commands, and flock(2), on files, directories
        // and memfds, and the descriptor and status flag commands; other
        // fcntl commands take the channel.
        Syscall::Fcntl as u32,
        crate::abi::extended_syscalls::SYS_FLOCK,
        // Only while no signal is pending, so a mask change makes nothing
        // deliverable.
        Syscall::Sigprocmask as u32,
        Syscall::Nanosleep as u32,
        Syscall::ClockNanosleep as u32,
        // Transfers on kernel pipes, tmpfs files, and stream sockets
        // connected within the machine; every other socket takes the channel.
        Syscall::Readv as u32,
        Syscall::Writev as u32,
        Syscall::Send as u32,
        Syscall::Recv as u32,
        Syscall::Sendto as u32,
        Syscall::Recvfrom as u32,
        Syscall::Sendmsg as u32,
        Syscall::Recvmsg as u32,
        // Waits with no signal mask on descriptors whose readiness is all
        // kernel state. musl's epoll_wait is epoll_pwait.
        Syscall::Poll as u32,
        crate::abi::extended_syscalls::SYS_PPOLL,
        crate::abi::extended_syscalls::SYS_EPOLL_PWAIT,
        // musl's select is pselect6.
        Syscall::Select as u32,
        crate::abi::extended_syscalls::SYS_PSELECT6,
        // Setting up connections and epoll sets.
        Syscall::Accept as u32,
        crate::abi::extended_syscalls::SYS_ACCEPT4,
        crate::abi::extended_syscalls::SYS_EPOLL_CREATE,
        crate::abi::extended_syscalls::SYS_EPOLL_CREATE1,
        crate::abi::extended_syscalls::SYS_EPOLL_CTL,
        Syscall::Setsockopt as u32,
        Syscall::Getsockopt as u32,
        Syscall::Getsockname as u32,
        Syscall::Getpeername as u32,
        Syscall::Shutdown as u32,
        // Of tmpfs and rootfs directories.
        Syscall::Getdents64 as u32,
        // What a program does as it starts, and a shell before each command.
        Syscall::Dup as u32,
        Syscall::Dup2 as u32,
        Syscall::Dup3 as u32,
        Syscall::Pipe as u32,
        Syscall::Pipe2 as u32,
        Syscall::Sigaction as u32,
        crate::abi::extended_syscalls::SYS_STATX,
        crate::abi::extended_syscalls::SYS_SET_TID_ADDRESS,
        crate::abi::extended_syscalls::SYS_PRCTL,
        // What a terminal is, as `isatty` asks of any descriptor, and a
        // descriptor's flags; other requests take the channel.
        Syscall::Ioctl as u32,
        crate::abi::extended_syscalls::SYS_GETTID,
        crate::abi::extended_syscalls::SYS_GETPGID,
        Syscall::Getpgrp as u32,
        Syscall::Getsid as u32,
        Syscall::Getuid as u32,
        Syscall::Geteuid as u32,
        Syscall::Getgid as u32,
        Syscall::Getegid as u32,
        Syscall::Umask as u32,
        Syscall::Uname as u32,
        Syscall::Getcwd as u32,
        Syscall::Chdir as u32,
        Syscall::Fchdir as u32,
        Syscall::Readlink as u32,
        Syscall::Readlinkat as u32,
        // The C library's `realpath` is one call.
        Syscall::Realpath as u32,
        // Names and attributes of entries of host directories, and of files
        // open there.
        Syscall::Mkdir as u32,
        Syscall::Mkdirat as u32,
        Syscall::Rmdir as u32,
        Syscall::Unlink as u32,
        Syscall::Unlinkat as u32,
        Syscall::Rename as u32,
        Syscall::Renameat as u32,
        crate::abi::extended_syscalls::SYS_RENAMEAT2,
        Syscall::Link as u32,
        Syscall::Linkat as u32,
        Syscall::Symlink as u32,
        Syscall::Symlinkat as u32,
        Syscall::Chmod as u32,
        Syscall::Fchmod as u32,
        Syscall::Fchmodat as u32,
        crate::abi::extended_syscalls::SYS_FCHMODAT2,
        Syscall::Chown as u32,
        Syscall::Fchown as u32,
        crate::abi::extended_syscalls::SYS_LCHOWN,
        Syscall::Fchownat as u32,
        Syscall::Utimensat as u32,
        Syscall::Ftruncate as u32,
        // Within the memory the process already has.
        Syscall::Mmap as u32,
        Syscall::Munmap as u32,
        Syscall::Mprotect as u32,
        Syscall::Brk as u32,
    ];

    /// Whether `nr` is one of [`SYSCALLS`].
    ///
    /// WHY: the submit module may have no data segment, so this must compile
    /// to arithmetic on constants. A search of the list becomes a table in
    /// memory once the list is too long to unroll, as does indexing by `nr`.
    pub const fn offered(nr: u32) -> bool {
        let mut word = 0;
        let mut i = 0;
        while i < BITS.len() {
            word |= BITS[i] * (nr / 64 == i as u32) as u64;
            i += 1;
        }
        word >> (nr % 64) & 1 != 0
    }

    /// [`SYSCALLS`] as a bit set, up to its highest number.
    const BITS: [u64; WORDS] = {
        let mut bits = [0; WORDS];
        let mut i = 0;
        while i < SYSCALLS.len() {
            bits[SYSCALLS[i] as usize / 64] |= 1 << (SYSCALLS[i] % 64);
            i += 1;
        }
        bits
    };

    const WORDS: usize = {
        let (mut highest, mut i) = (0, 0);
        while i < SYSCALLS.len() {
            if SYSCALLS[i] > highest {
                highest = SYSCALLS[i];
            }
            i += 1;
        }
        highest as usize / 64 + 1
    };

    #[test]
    fn offered_is_the_list() {
        for nr in 0..2048 {
            assert_eq!(offered(nr), SYSCALLS.contains(&nr), "{nr}");
        }
        assert!(!offered(u32::MAX));
    }
}

/// The syscall submit module (`crates/syscall-submit`): how a host
/// instantiates it and which export it hands a program as the
/// `kandelo.syscall-submit.v1` or `.v2` import. The program-visible side of
/// the interface is `kandelo_program_abi::program_extensions::syscall_submit_v1`
/// and `syscall_submit_v2`.
pub mod syscall_submit {
    /// The module the submit module imports its host functions from.
    pub const HOST_MODULE: &str = "kandelo_syscall_submit_host";
    /// `() -> i64`: the Worker's heap safepoint; returns the next wait bound
    /// in nanoseconds, or a value <= 0 for an unbounded wait.
    pub const HOST_HEAP_SAFEPOINT: &str = "heap_safepoint";
    /// `(channel: i64) -> i32`: the Worker's in-thread kernel entry; returns a
    /// [`super::direct_entry`] result.
    pub const HOST_DIRECT: &str = "direct";
    /// The submit module imports the program's memory as `env.memory`.
    pub const MEMORY_MODULE: &str = "env";
    pub const MEMORY_NAME: &str = "memory";

    /// Channel only; waits without a bound.
    pub const EXPORT_CHANNEL_UNBOUNDED: &str = "submit_channel_unbounded";
    /// Channel only; bounded waits that call the heap safepoint.
    pub const EXPORT_CHANNEL_BOUNDED: &str = "submit_channel_bounded";
    /// In-thread kernel first; waits without a bound.
    pub const EXPORT_DIRECT_UNBOUNDED: &str = "submit_direct_unbounded";
    /// In-thread kernel first; bounded waits that call the heap safepoint.
    pub const EXPORT_DIRECT_BOUNDED: &str = "submit_direct_bounded";
    /// Every export, each `(channel: i32, flags: i32, reserved: i32) -> i32`.
    pub const EXPORTS: [&str; 4] = [
        EXPORT_CHANNEL_UNBOUNDED,
        EXPORT_CHANNEL_BOUNDED,
        EXPORT_DIRECT_UNBOUNDED,
        EXPORT_DIRECT_BOUNDED,
    ];

    /// The export a Worker uses, from the two facts fixed for its life.
    pub const fn export(direct_kernel: bool, heap_safepoints: bool) -> &'static str {
        match (direct_kernel, heap_safepoints) {
            (false, false) => EXPORT_CHANNEL_UNBOUNDED,
            (false, true) => EXPORT_CHANNEL_BOUNDED,
            (true, false) => EXPORT_DIRECT_UNBOUNDED,
            (true, true) => EXPORT_DIRECT_BOUNDED,
        }
    }

    /// The first wait bound when the engine needs heap safepoints.
    pub const FIRST_BOUND_NS: i64 = 100_000_000;
}

/// The WASI module (`crates/wasi`), which the kernel carries for hosts. A host
/// instantiates it on the memory of a program that imports [`wasi::PROGRAM_MODULE`],
/// calls [`wasi::EXPORT_START`], and gives the program its other exports.
///
/// Besides the names below and the program's memory it imports what every
/// program gets: `kernel_exit`, `kernel_get_argc`, `kernel_argv_read`,
/// `kernel_environ_count` and `kernel_environ_get` from `kernel`.
pub mod wasi {
    /// What a WASI program imports its functions from.
    pub const PROGRAM_MODULE: &str = "wasi_snapshot_preview1";
    pub const HOST_MODULE: &str = "kandelo_wasi_host";
    /// An immutable `i32` global: where the program's syscall channel is.
    pub const HOST_CHANNEL: &str = "channel";
    /// The submit module's export for the program ([`syscall_submit::EXPORTS`]).
    ///
    /// [`syscall_submit::EXPORTS`]: super::syscall_submit::EXPORTS
    pub const HOST_SUBMIT: &str = "submit";
    /// `()`: opens the directory that the program's paths start at.
    pub const EXPORT_START: &str = "kandelo_wasi_start";
}

/// What `kernel_settle` leaves for the host.
pub mod settled {
    /// Collect wait completions (`kernel_drain_wait_completions`), and arm the
    /// kernel's timer anew (`kernel_wait_next_timeout_ns`).
    pub const COMPLETIONS: u32 = 1;
    /// Take device notices (`kernel_take_device_notices`).
    pub const NOTICES: u32 = 2;
    /// The process that a call was answered for could not exchange what it
    /// shares with others, so the call failed.
    pub const NOT_SHARED: u32 = 4;
    pub const FIELDS: &[(&str, u32)] = &[("completions", COMPLETIONS), ("notices", NOTICES), ("not_shared", NOT_SHARED)];
}

/// What the kernel tells the host about a device, one packed little-endian
/// record each, taken with `kernel_take_device_notices` when `kernel_settle`
/// says so ([`settled::NOTICES`]).
pub mod device_notice_wire {
    pub const KIND_OFFSET: usize = 0;
    /// The number the kernel gave the host when it asked for something.
    pub const ID_OFFSET: usize = 4;
    /// `i32`: 0, or a negative errno.
    pub const STATUS_OFFSET: usize = 8;
    pub const RECORD_BYTES: usize = 12;

    /// The sound device's state changed to `status` (`pcm::PCM_STATE_*`). It
    /// leaves `PCM_STATE_CLOSED` when a program opens it. `id` is 0.
    pub const KIND_AUDIO_STATE: u32 = 3;
    /// The host starts or stops the GPU worker of generation `id`
    /// (`GPU_WORKER_START`, `GPU_WORKER_STOP`), and answers with
    /// `kernel_kgpu_worker_event`.
    pub const KIND_GPU_WORKER: u32 = 4;
    pub const GPU_WORKER_STOP: i32 = 0;
    pub const GPU_WORKER_START: i32 = 1;
    /// The GPU device's state changed to `status` (`GpuState`). `id` is how
    /// many faults have reset it.
    pub const KIND_GPU_STATE: u32 = 5;
    /// The server that request `id` (`kernel_host_request_start`) goes to has
    /// taken or sent something. The host goes on writing and reading.
    pub const KIND_HOST_REQUEST: u32 = 6;
    /// The session began or ended, or this machine got its address in it.
    pub const KIND_SESSION: u32 = 7;
    /// Request `id` (`kernel_machine_request`) can go on. The host asks for its
    /// answer again.
    pub const KIND_MACHINE_REQUEST: u32 = 8;
    /// The host draws the display of CRTC `id` at another size now: `status` is
    /// its width in the upper and its height in the lower 16 bits.
    pub const KIND_DISPLAY_SIZE: u32 = 9;
    /// There is output of the terminal that process `id` was started with, or
    /// there will be none any more. The host reads (`kernel_pty_master_read`) until
    /// nothing is left, and hears of what comes next.
    pub const KIND_TERMINAL: u32 = 10;
    /// What an embedder shows of the display of CRTC `id` changed. The host
    /// reads it again (`kernel_kms_commit_count`, `kernel_kms_last_frame_us`,
    /// `kernel_kms_owner_pid` and `kernel_kms_crtc_scanning`).
    pub const KIND_DISPLAY_STATUS: u32 = 11;

    /// What an embedder shows of the GPU device.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(i32)]
    pub enum GpuState {
        /// A restarted worker serves, or nothing needs a restart any more.
        Up = 0,
        /// A fault reset the device, and a new worker starts.
        Restarting = 1,
        /// Too many faults. The device stays down until the embedder restarts it.
        DownAtLimit = 2,
        /// The restarted worker did not serve in time. As `DownAtLimit`.
        DownTimedOut = 3,
    }
}

/// All that a host tells the kernel before the first program, in one record
/// (`kernel_start`): so many little-endian `u64`, each at its place. A field that
/// the host knows nothing of is 0.
pub mod computer_start_wire {
    pub const FLAGS: usize = 0;
    /// How many processors programs can run on.
    pub const PROCESSORS: usize = 1;
    /// How many pages of 64 KiB the kernel's own memory can have.
    pub const KERNEL_PAGES: usize = 2;
    /// More are of no use: it is what every host can give.
    pub const MAX_KERNEL_PAGES: u64 = 16384;
    /// The most bytes for what the kernel keeps of files' names and
    /// attributes. 0 leaves it to the kernel.
    pub const METADATA_BYTES: usize = 3;
    /// The image with the computer's files, which the kernel reads with
    /// `host_image_read`. 0 if there is none.
    pub const IMAGE_LENGTH: usize = 4;
    /// With [`HAS_IMAGE_DIGEST`]: its SHA-256, in four fields. The kernel checks
    /// it, except with [`NEW_DISK`].
    pub const IMAGE_DIGEST: usize = 5;
    /// With [`IMAGE_BUILD`]: where random bytes come from, and the second at
    /// which the clock begins.
    pub const BUILD_SEED: usize = 9;
    pub const BUILD_EPOCH: usize = 10;
    /// A number that no earlier computer had.
    pub const EXCHANGE_NONCE: usize = 11;
    /// The memory for all memory groups, and how many there can be. 0 if there
    /// are none.
    pub const GROUP_BYTES: usize = 12;
    pub const GROUPS: usize = 13;
    /// `PCM_TRANSPORT_*` of [`crate::pcm`]: who plays the sound.
    pub const SOUND: usize = 14;
    /// With [`HAS_CONTRACT`]: the ABI contract that this kernel was built with,
    /// 32 bytes. A program built with another one is refused. The host tells it
    /// because it is stamped on the finished kernel file, so no code in it can
    /// know its own.
    pub const PROGRAM_CONTRACT: usize = 15;
    /// How many processes and threads may live at once. Each needs a thread of
    /// the host, and an engine can have a limit that it does not tell. 0 if the
    /// host knows of none.
    pub const MOST_TASKS: usize = 19;
    pub const FIELDS: usize = 20;
    pub const RECORD_BYTES: usize = 8 * FIELDS;

    pub const HAS_IMAGE_DIGEST: u64 = 1 << 0;
    /// The computer's files ignore set-user-ID and set-group-ID bits.
    pub const NOSUID: u64 = 1 << 1;
    /// The computer's files are on its disk, which `host_disk_*` gives. An image
    /// is what a new disk is made of.
    pub const SAVED_COMPUTER: u64 = 1 << 2;
    pub const IMAGE_BUILD: u64 = 1 << 3;
    /// The agent of the exchange may start when it is needed.
    pub const EXCHANGE_ON_DEMAND: u64 = 1 << 4;
    /// The memory of a group has its full size from the start.
    pub const PROVISION_AT_CONSTRUCTION: u64 = 1 << 5;
    /// There is a display. Without [`GPU_RUNS`] the kernel only keeps its time.
    pub const DISPLAY: u64 = 1 << 6;
    pub const GPU_RUNS: u64 = 1 << 7;
    pub const GPU_RENDERS: u64 = 1 << 8;
    pub const HAS_CONTRACT: u64 = 1 << 9;
    /// Print every call of 32-bit programs, and of 64-bit ones, with its answer
    /// (`host_debug_log`).
    pub const LOG_CALLS_32: u64 = 1 << 10;
    pub const LOG_CALLS_64: u64 = 1 << 11;
    /// Make the disk. Its first volume file already holds the image with
    /// [`IMAGE_DIGEST`].
    pub const NEW_DISK: u64 = 1 << 12;
    /// The disk is there, and no image is.
    pub const DISK_ONLY: u64 = 1 << 13;
    /// Refuse to make a new disk.
    pub const DISK_MUST_EXIST: u64 = 1 << 14;
    /// The host reaches the internet for the computer's programs: it makes TCP
    /// connections and looks up names.
    pub const WAY_OUT: u64 = 1 << 15;
    /// It takes datagrams for the internet, too.
    pub const WAY_OUT_TAKES_UDP: u64 = 1 << 16;
    pub const ALL_FLAGS: u64 = (1 << 17) - 1;
}

/// A request of whoever owns the machine: a page, or the program that embeds it
/// (`kernel_machine_request`, `kernel_machine_answer`).
///
/// Every kind has the same little-endian header, and the name follows it; it is
/// empty if a kind says nothing of one. What the values mean, and what the
/// answer is, says each kind. An answer's
/// descriptions of files are `WasmStat` records.
pub mod machine_request_wire {
    pub const KIND_OFFSET: usize = 0;
    /// `u32`: how many bytes the name has.
    pub const NAME_LENGTH_OFFSET: usize = 4;
    /// Four `u64`. Those that a kind does not use are 0.
    pub const VALUES_OFFSET: usize = 8;
    pub const VALUE_COUNT: usize = 4;
    pub const HEADER_BYTES: usize = 40;

    /// What the kernel returns has this bit if the answer ends with these
    /// bytes. The rest is how many they are.
    pub const LAST: i32 = 1 << 30;

    /// The host that runs the kernel gives its own requests numbers from here
    /// on, and passes on those of a page under lower ones.
    pub const FIRST_HOST_REQUEST: u32 = 1 << 31;

    /// The file that the path `name` leads to. The answer describes it.
    pub const KIND_DESCRIBE_FILE: u32 = 1;
    /// The answer has, for each name in the directory `name`, a `u32` length
    /// and the name, its description, and a `u32` length and the target if it
    /// is a symbolic link. A last `u32` is 0 if the entry is as the computer's
    /// image had it, and 1 if the computer made or changed it since. A
    /// directory also changes when something is made in it or removed from it.
    ///
    /// The disk says what the image had. An old one may not, and a computer that
    /// was made of an image that a person has needs help then: values 0 and 1
    /// are the seconds and nanoseconds since 1970 when it was made. They are 0
    /// for any other computer.
    pub const KIND_LIST_DIRECTORY: u32 = 2;
    /// Read the regular file `name`: from the offset in value 0, up to as many
    /// bytes as value 1 says. The answer describes the file, and its bytes
    /// follow. If value 2 is 1, a file that has more bytes than that is EFBIG.
    /// ENODATA means that the file's bytes are not in the image, but had to be
    /// fetched, and did not come. It is still as the image had it. The kernel
    /// asks again for what did not come before, unless value 3 is 1.
    pub const KIND_READ_FILE: u32 = 3;
    /// Everything that could not be fetched may be asked for again. It has no
    /// name, and its answer is empty. Whoever reads many files begins with this
    /// and reads with value 3, so that a package that is gone costs one wait
    /// and not one for each of its files.
    pub const KIND_RETRY_DOWNLOADS: u32 = 4;
    /// Create or replace the regular file `name`, with value 0 as its mode.
    /// Its bytes follow the name, and value 1 says how many they are. If
    /// value 3 is 1, the answer comes after a saved computer has the change on
    /// its disk.
    pub const KIND_WRITE_FILE: u32 = 5;
    /// Make the directory `name` and those above it, unless they are there,
    /// and give it a mode, a user and a group (values 0 to 2). Value 3 is as
    /// above.
    pub const KIND_PREPARE_DIRECTORY: u32 = 6;
    /// Remove the file `name`, which is not a directory.
    pub const KIND_REMOVE_FILE: u32 = 7;
    /// Tell of changes of `name` and what is under it. The answer has, for
    /// each path, a byte ([`CHANGED`] or [`REMOVED`]), a `u32` length and the
    /// path. It goes on until the host ends it. If there were too many changes
    /// to keep, `name` itself has changed.
    pub const KIND_WATCH: u32 = 8;

    /// The processes that have not ended. The answer has for each, one after
    /// the other: its number, its parent's, its effective user and group, and
    /// `R` for one that runs or `T` for one that is stopped (`u32`); how many
    /// bytes it has mapped, and how many its WebAssembly memory has, or 0 if
    /// the kernel cannot say (`u64`); and a `u32` length and the bytes of its
    /// name and of its arguments, which end with a zero byte each.
    pub const KIND_LIST_PROCESSES: u32 = 9;
    /// `/proc/PID/maps` of the process in value 0.
    pub const KIND_PROCESS_MAPS: u32 = 10;
    /// How often the process in value 0 forked, a `u64`.
    pub const KIND_FORK_COUNT: u32 = 11;
    /// Send the process in value 0 the signal in value 1, or only check that
    /// it is there if that is 0.
    pub const KIND_SIGNAL: u32 = 12;
    /// How many bytes the kernel's own memory has, a `u64`.
    pub const KIND_KERNEL_MEMORY: u32 = 13;
    /// Three `u32` for each system call that programs made in their own
    /// threads: its number, how many were served there, and how many the kernel
    /// Worker had to serve.
    pub const KIND_SYSCALL_COUNTS: u32 = 14;
    /// Record the system calls of all programs from now on if value 0 is 1, and
    /// no more if it is 0. The answer has those recorded since the last request
    /// of this kind: the time in nanoseconds (`u64`), the process and the
    /// call's number (`u32`), six arguments (`i64`), and a `u32` length and the
    /// call as text.
    pub const KIND_TRACE_SYSCALLS: u32 = 15;
    /// Give the process in value 0 more to read from its standard input, a pipe:
    /// value 1 says how many bytes follow, and the input ends with them if
    /// value 2 is 1. The answer comes when all of them are in the pipe, before
    /// that of any later request for it. A child that inherited the pipe can
    /// stand for its parent. EPIPE if nobody can read them.
    pub const KIND_GIVE_INPUT: u32 = 16;
    /// Type on the terminal that the process in value 0 was started with, as
    /// many bytes as value 1 says.
    pub const KIND_TYPE: u32 = 17;
    /// Give that terminal the rows and columns in values 1 and 2.
    pub const KIND_RESIZE_TERMINAL: u32 = 18;
    /// Close that terminal, as a person closes its window: the leader of its
    /// session gets SIGHUP. It cannot be typed on, sized or read any more.
    pub const KIND_CLOSE_TERMINAL: u32 = 23;
    /// What happened at the owner's keyboard and pointer: records of
    /// [`crate::host_input_wire`], as many bytes as value 0 says, up to
    /// [`MAX_INPUT_REPORT`]. EINVAL from the first damaged one on.
    pub const KIND_REPORT_INPUT: u32 = 19;
    pub const MAX_INPUT_REPORT: u64 = 65536;
    /// The display that a CRTC (the lower half of value 0) is shown on. Each of
    /// the other values has a width in its lower half and a height in its upper
    /// half: the size in 1/256 pixel, where 0 x 0 changes nothing; the largest
    /// mode, or 0; and the size in millimetres, or 0. The size is in the
    /// display's own pixels, or that of a reference grid if the upper half of
    /// value 0 is 1. The answer has four `u32`: the width and height of the
    /// mode that the kernel prefers now, and of what the host draws, or 0
    /// before the first report. ENXIO if there is no such CRTC.
    pub const KIND_REPORT_DISPLAY: u32 = 20;
    /// Offer text for the guest's clipboard, as many bytes as value 0 says. The
    /// answer comes when the desktop's agent has taken it, or after as many
    /// milliseconds as value 1 says (0: [`crate::clipboard::DEFAULT_WAIT_MS`]):
    /// the offer's number (`u32`), and 0 or a negative errno (`i32`), the
    /// agent's own or one of [`crate::clipboard`]. ENXIO if there is no agent,
    /// EMSGSIZE for more than [`crate::clipboard::MAX_TEXT_BYTES`], EINVAL if
    /// it is not UTF-8.
    pub const KIND_OFFER_TEXT: u32 = 21;
    /// The next text that a guest's desktop has as its selection. ETIMEDOUT if
    /// none comes within as many milliseconds as value 0 says (0: as above),
    /// ENXIO if the agent went away with it.
    pub const KIND_NEXT_SELECTION: u32 = 22;

    /// Offer files to the machine's exchange, all or none of them. The name says
    /// where they come from (`drop`, `picker`, `paste`, `share` or `api`), and
    /// value 1 how many bytes follow: for each file a `u32` length and an entry
    /// (see [`exchange`]). The answer has a byte, 1 if programs see the batch
    /// already or 0 if it waits for one that takes it, and then the number of
    /// the batch and of each entry as text, each behind a `u32` length. ENXIO
    /// if nothing in the machine could ever take files.
    pub const KIND_OFFER_FILES: u32 = 24;
    /// Take back the batch `name`.
    pub const KIND_CANCEL_OFFER: u32 = 25;
    /// Whether somebody takes what programs publish (value 0 is 1) or not.
    pub const KIND_ACCEPT_OUTPUTS: u32 = 26;
    /// Read what a program published as `name`, from the offset in value 0, up
    /// to as many bytes as value 1 says. If it is a stream, the offset is 0 and
    /// the answer has what the program wrote since the last request. It comes
    /// when there is something, and is empty after the end.
    pub const KIND_READ_OUTPUT: u32 = 27;
    /// How the program ended the stream `name`, as text. ENODATA if it did not
    /// say.
    pub const KIND_OUTPUT_END: u32 = 28;
    /// Nobody needs the output `name` any more.
    pub const KIND_RELEASE_OUTPUT: u32 = 29;
    /// More bytes for the offered stream that has the number in value 0: value 1
    /// says how many follow. After them the stream goes on ([`exchange::GOES_ON`]),
    /// has ended or has failed (value 2). The answer comes when all of them are
    /// in its pipe. ENOENT when no program can read it any more.
    pub const KIND_FEED_STREAM: u32 = 30;
    /// Who takes the files that are offered: the answer is an
    /// [`exchange::EVENT_CONSUMER`] without its first byte.
    pub const KIND_CONSUMER: u32 = 31;
    /// Tell what happens to offers and outputs ([`exchange`]). The answer goes
    /// on until the host ends it. It begins with who takes files. There is one
    /// such request at a time (EBUSY).
    pub const KIND_WATCH_EXCHANGE: u32 = 32;
    /// Only for the host that runs the kernel ([`FIRST_HOST_REQUEST`]). Make a
    /// process and run a program in it: the file `name`, or bytes that
    /// the host has if there is no name. Value 0 is the host's handle of those
    /// bytes ([`run_program::FIRST_IMAGE_HANDLE`]), or 0. The kernel has the handle
    /// once it answered with the process's number; before that it is the
    /// host's. Value 1 says how many bytes follow ([`run_program`]).
    ///
    /// The first four bytes of the answer are the process's number (`u32`), and
    /// they come with the end of the request, before anything of the program
    /// runs. The answer ends when it does. If it cannot run, the reason follows
    /// the number as text, which can be empty, and then the errno; the process
    /// is gone. If the host ends the request before that, the process goes too.
    pub const KIND_RUN_PROGRAM: u32 = 33;

    /// How a program is to run. All numbers are little-endian, and a text has
    /// a `u32` length before it and no zero byte in it.
    pub mod run_program {
        /// Handles from here on are of program bytes, below it of anything else
        /// that the host has open.
        pub const FIRST_IMAGE_HANDLE: u64 = 1 << 48;

        /// `u32`: the user and the group.
        pub const USER_OFFSET: usize = 0;
        pub const GROUP_OFFSET: usize = 4;
        /// `u32`: the most pages of memory and the most threads, or 0 for what
        /// this machine gives a program that says nothing.
        pub const MAXIMUM_PAGES_OFFSET: usize = 8;
        pub const THREADS_OFFSET: usize = 12;
        /// `u32`: one of `STREAMS_*`.
        pub const STREAMS_OFFSET: usize = 16;
        /// `u16`: the terminal's rows and columns, or 0 for the usual ones.
        pub const ROWS_OFFSET: usize = 20;
        pub const COLUMNS_OFFSET: usize = 22;
        /// `u32`: one of `MEMORY_GROUP_*`.
        pub const MEMORY_GROUP_OFFSET: usize = 24;
        /// `u32`: how many arguments and how many variables there are.
        pub const ARGUMENTS_OFFSET: usize = 28;
        pub const VARIABLES_OFFSET: usize = 32;
        /// Then come the memory group's name or record, the supplementary groups
        /// (`u32` each, after the length of all of them), the working directory
        /// (empty for that of a new process), the arguments and the variables.
        pub const TEXTS_OFFSET: usize = 36;

        /// Descriptors 0 to 2 are pipes: the owner gives the input
        /// ([`super::KIND_GIVE_INPUT`]), and the host gets the output.
        pub const STREAMS_PIPES: u32 = 0;
        pub const STREAMS_TERMINAL: u32 = 1;

        pub const MEMORY_GROUP_NONE: u32 = 0;
        /// The group with that name.
        pub const MEMORY_GROUP_JOIN: u32 = 1;
        /// A new one, as the `crate::memgroup::MemgroupCreate` record says.
        pub const MEMORY_GROUP_CREATE: u32 = 2;
    }

    /// The addresses from which files of the image are fetched when a program
    /// first reads them: for each, once, a `u32` length and its bytes.
    pub const KIND_LIST_DOWNLOADS: u32 = 34;
    /// Wait until all sound that programs made has been played. ETIMEDOUT after
    /// value 0 milliseconds: a page's audio clock can stand still. The answer
    /// is empty.
    pub const KIND_SOUND_END: u32 = 35;

    /// Files into and out of a machine. All numbers are little-endian, and a
    /// text has a `u32` length before it.
    pub mod exchange {
        /// An entry of an offer: a byte ([`ENTRY_FILE`] or another), the number
        /// that the owner gave its source (`u64`), its size (`u64`, 0 unless it
        /// is a file), its time in milliseconds (`i64`), its place in the offer
        /// (`u32`), the count of its path's parts (`u32`) and each of them, and
        /// its type, its address and its original name, which are empty if there
        /// is none.
        pub const ENTRY_FILE: u8 = 1;
        pub const ENTRY_DIRECTORY: u8 = 2;
        pub const ENTRY_STREAM: u8 = 3;

        pub const GOES_ON: u64 = 0;
        pub const ENDS: u64 = 1;
        pub const FAILS: u64 = 2;

        /// Each event begins with its byte. Programs see the batch (text) now.
        pub const EVENT_COMMITTED: u8 = 1;
        /// The batch (text) is over: a byte that says why, and its last status.
        pub const EVENT_SETTLED: u8 = 2;
        pub const SETTLED_REMOVED: u8 = 1;
        pub const SETTLED_DISCARDED: u8 = 2;
        pub const SETTLED_CANCELLED: u8 = 3;
        /// The program that takes the batch (text) says how far it is (text).
        pub const EVENT_STATUS: u8 = 3;
        /// Nothing in the machine reads source `u64` any more.
        pub const EVENT_SOURCE_RELEASED: u8 = 4;
        /// A program published something: its number (text), a byte, 1 for a
        /// stream, its size (`u64`), its name, its type or an empty text, and
        /// the count (`u32`) and the numbers of what it was made from.
        pub const EVENT_OUTPUT_PUBLISHED: u8 = 5;
        /// A program took that output (text) back.
        pub const EVENT_OUTPUT_WITHDRAWN: u8 = 6;
        /// Who takes files: a `CONSUMER_*` byte, a byte that is 1 if the kernel
        /// starts the agent when it is needed, and why it could not the last
        /// time: a `FAILURE_*` byte and a number (`i32`).
        pub const EVENT_CONSUMER: u8 = 7;
        pub const CONSUMER_UNAVAILABLE: u8 = 1;
        pub const CONSUMER_IDLE: u8 = 2;
        pub const CONSUMER_STARTING: u8 = 3;
        pub const CONSUMER_READY: u8 = 4;
        pub const FAILURE_NONE: u8 = 0;
        pub const FAILURE_EXIT: u8 = 1;
        pub const FAILURE_SIGNAL: u8 = 2;
        pub const FAILURE_ERRNO: u8 = 3;
    }

    pub const CHANGED: u8 = 1;
    pub const REMOVED: u8 = 2;
}

/// HTTP requests from the host to a server in the machine
/// (`kernel_host_request_*`).
///
/// The host describes a request with its method, its target, and the name and
/// the value of each header, each of them followed by a zero byte. Its body
/// comes behind that. The answer is a status (`u32`), the length of the
/// fields (`u32`), the fields as in a request, and the body.
pub mod host_request_wire {
    pub const MAX_DESCRIPTION: usize = 1024 * 1024;
    pub const STATUS_OFFSET: usize = 0;
    pub const FIELDS_LENGTH_OFFSET: usize = 4;
    pub const FIELDS_OFFSET: usize = 8;
}

/// The host's side of the GPU device's worker (`kernel_kgpu_*`).
pub mod kgpu_host {

    /// `kernel_kgpu_worker_event`: the worker serves, or is proven gone.
    pub const WORKER_READY: u32 = 1;
    pub const WORKER_GONE: u32 = 2;

    /// `kernel_kgpu_state`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u32)]
    pub enum GpuWorkerState {
        /// No worker yet; the first record starts one.
        Idle = 0,
        Running = 1,
        /// The host is stopping the worker.
        Resetting = 2,
        /// No worker: one starts after the restart delay, or by
        /// `kernel_kgpu_restart`.
        Down = 3,
        /// No memory group has the GPU. The next one that does starts a worker.
        Parked = 4,
    }
}

/// What happened at the host's keyboard and pointer, in the order it happened.
///
/// Each record is a header of six little-endian words -- kind, flags and four
/// values -- then for a key its two UTF-8 texts, padded to a multiple of four
/// bytes. A host sends what its window system told it and leaves the meaning
/// to `runtime_core::input`.
pub mod host_input_wire {
    pub const HEADER_BYTES: usize = 24;
    /// Longer than any name of a key.
    pub const MAX_TEXT_BYTES: usize = 32;

    /// A key went down or up. The texts are the key's position and its value,
    /// `code` and `key` of the W3C's `KeyboardEvent`. The first two values are
    /// their lengths.
    pub const KIND_KEY: u32 = 1;
    /// The `KEY_*` modifier flags as another device's event carried them.
    pub const KIND_MODIFIERS: u32 = 2;
    /// The paste that a `KEY_PASTE_CHORD` announced is over.
    pub const KIND_PASTE_END: u32 = 3;
    /// The host's window lost the keyboard. No release will come for the keys
    /// that are down.
    pub const KIND_KEYBOARD_LOST: u32 = 4;
    /// The pointer moved, or its buttons changed. The values are `f32`: x and
    /// y, then the width and height of the screen in the same unit.
    pub const KIND_POINTER: u32 = 5;
    /// The host lost the pointer in the middle of a gesture. No release will
    /// come.
    pub const KIND_POINTER_LOST: u32 = 6;
    /// The wheel turned. The values are `f32`: across and down, in pixels.
    pub const KIND_WHEEL: u32 = 7;
    /// An evdev event as another machine's keyboard or pointer sent it. The
    /// values are `i32`: device (0 keyboard, 1 pointer), type, code, value.
    pub const KIND_EVDEV: u32 = 8;
    /// The range of the absolute axes that `KIND_EVDEV` positions use: `i32`
    /// width and height.
    pub const KIND_EVDEV_RANGE: u32 = 9;

    pub const KEY_DOWN: u32 = 1 << 0;
    pub const KEY_REPEAT: u32 = 1 << 1;
    pub const KEY_CTRL: u32 = 1 << 2;
    pub const KEY_SHIFT: u32 = 1 << 3;
    pub const KEY_ALT: u32 = 1 << 4;
    pub const KEY_META: u32 = 1 << 5;
    /// The four flags above say what is held. Without this they say nothing.
    pub const KEY_MODIFIERS_KNOWN: u32 = 1 << 6;
    /// Caps Lock is not on.
    pub const KEY_CAPS_LOCK_OFF: u32 = 1 << 7;
    /// The event happened outside the machine's screen.
    pub const KEY_OUTSIDE: u32 = 1 << 8;
    /// The host may paste because of this key: hold keys back until
    /// `KIND_PASTE_END`.
    pub const KEY_PASTE_CHORD: u32 = 1 << 9;

    /// `KIND_PASTE_END`: the guest has the text, or there was none.
    pub const PASTE_DONE: u32 = 1 << 0;

    /// `KIND_POINTER`: the buttons that are down now, as in a DOM event.
    pub const BUTTON_LEFT: u32 = 1 << 0;
    pub const BUTTON_RIGHT: u32 = 1 << 1;
    pub const BUTTON_MIDDLE: u32 = 1 << 2;
    /// Some button is down, perhaps one without a flag of its own.
    pub const POINTER_ANY_BUTTON: u32 = 1 << 3;
    /// This event is a press.
    pub const POINTER_DOWN: u32 = 1 << 4;
    /// x and y are how far the pointer moved, not where it is.
    pub const POINTER_RELATIVE: u32 = 1 << 5;
    /// The event happened outside the machine's screen.
    pub const POINTER_OUTSIDE: u32 = 1 << 6;

    /// `KIND_WHEEL`: the values are in lines, not pixels.
    pub const WHEEL_LINES: u32 = 1 << 0;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Record<'a> {
        pub kind: u32,
        pub flags: u32,
        pub values: [u32; 4],
        pub text: &'a str,
        pub more_text: &'a str,
    }

    impl<'a> Record<'a> {
        pub fn key(flags: u32, position: &'a str, value: &'a str) -> Self {
            let values = [position.len() as u32, value.len() as u32, 0, 0];
            Self { kind: KIND_KEY, flags, values, text: position, more_text: value }
        }

        pub fn of_values(kind: u32, flags: u32, values: [u32; 4]) -> Self {
            Self { kind, flags, values, text: "", more_text: "" }
        }

        pub fn of_numbers(kind: u32, flags: u32, numbers: [f32; 4]) -> Self {
            Self::of_values(kind, flags, numbers.map(f32::to_bits))
        }

        pub fn numbers(&self) -> [f32; 4] {
            self.values.map(f32::from_bits)
        }

        /// The first record of `bytes`, and what follows it.
        pub fn decode(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
            let (header, rest) = bytes.split_first_chunk::<HEADER_BYTES>()?;
            let word = |index: usize| {
                u32::from_le_bytes([0, 1, 2, 3].map(|byte| header[index * 4 + byte]))
            };
            let (kind, values) = (word(0), [word(2), word(3), word(4), word(5)]);
            let lengths = match kind {
                KIND_KEY => [values[0] as usize, values[1] as usize],
                _ => [0, 0],
            };
            if lengths.iter().any(|length| *length > MAX_TEXT_BYTES) {
                return None;
            }
            let size = (lengths[0] + lengths[1]).next_multiple_of(4);
            let (texts, rest) = rest.split_at_checked(size)?;
            let record = Self {
                kind,
                flags: word(1),
                values,
                text: core::str::from_utf8(&texts[..lengths[0]]).ok()?,
                more_text: core::str::from_utf8(&texts[lengths[0]..][..lengths[1]]).ok()?,
            };
            Some((record, rest))
        }

        /// Write the record to the start of `out` and return its size, or
        /// `None` if it does not fit.
        pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
            let (text, more) = (self.text.as_bytes(), self.more_text.as_bytes());
            if text.len().max(more.len()) > MAX_TEXT_BYTES {
                return None;
            }
            let size = HEADER_BYTES + (text.len() + more.len()).next_multiple_of(4);
            let out = out.get_mut(..size)?;
            out.fill(0);
            let words = [self.kind, self.flags].into_iter().chain(self.values);
            for (slot, word) in out.chunks_exact_mut(4).zip(words) {
                slot.copy_from_slice(&word.to_le_bytes());
            }
            out[HEADER_BYTES..][..text.len()].copy_from_slice(text);
            out[HEADER_BYTES + text.len()..][..more.len()].copy_from_slice(more);
            Some(size)
        }
    }

    #[cfg(test)]
    #[test]
    fn records_survive_the_wire() {
        let records = [
            Record::key(KEY_DOWN, "Digit7", "è"),
            Record::of_numbers(KIND_POINTER, BUTTON_LEFT, [1.5, -2.0, 640.0, 400.0]),
        ];
        let mut bytes = [0xff; 80];
        let first = records[0].encode(&mut bytes).unwrap();
        assert_eq!(first, HEADER_BYTES + 8);
        let second = records[1].encode(&mut bytes[first..]).unwrap();
        let (record, rest) = Record::decode(&bytes[..first + second]).unwrap();
        assert_eq!(record, records[0]);
        assert_eq!(Record::decode(rest), Some((records[1], &[][..])));
        // Cut short, too long, and not UTF-8.
        assert_eq!(Record::decode(&bytes[..first - 1]), None);
        assert_eq!(Record::decode(&bytes[..HEADER_BYTES - 1]), None);
        bytes[HEADER_BYTES] = 0xff;
        assert_eq!(Record::decode(&bytes), None);
        bytes[8] = MAX_TEXT_BYTES as u8 + 1;
        assert_eq!(Record::decode(&bytes), None);
    }
}

/// Kernel-owned parking: the host/kernel contract for a syscall whose result
/// the kernel withholds and later decides.
///
/// # Why this exists
///
/// A guest thread parks on its channel status word until the host publishes a
/// result, and it cannot tell who decided when to publish. Historically the
/// host decided: it held each blocked channel in a TypeScript container with
/// its own timer. When the kernel owns a wait instead, the host keeps only the
/// acts it cannot give away -- publishing bytes into the guest's memory and
/// re-entering the kernel at a deadline -- and every *decision* (compare the
/// futex word, which thread a signal interrupts, whether a deadline has
/// passed, what the result is) is made in the kernel, once, for every host.
///
/// # The protocol
///
/// 1. A syscall the kernel parks ends its kernel entry with
///    `errno = PARKED_ERRNO` and `ret = <park generation>`. The generation is a
///    never-reused identity for this one park. A host must not publish this
///    result; the guest stays parked.
/// 2. Later, inside any kernel entry, the kernel decides the result, queues
///    one completion record, and says so with [`crate::settled::COMPLETIONS`].
/// 3. The host drains the records with `kernel_drain_wait_completions` and
///    publishes each into the channel of `(pid, tid)` **only if** that channel
///    is still parked under the same generation. A record for a channel that
///    exec'd, exited or was completed otherwise is discarded. That check is
///    what keeps a stale decision from completing a later request that reuses
///    the same thread and mailbox.
/// 4. The host arms one timer for `kernel_wait_next_timeout_ns()` and drains
///    completions again when it fires. The drain performs deadline expiry.
pub mod wait_completion_wire {
    use core::mem::size_of;

    /// The `errno` of a parked result.
    ///
    /// Above Linux's `MAX_ERRNO` (4095), so it cannot collide with an errno a
    /// syscall really returns; every host intercepts it before publication, so
    /// a guest never observes it.
    pub const PARKED_ERRNO: u32 = 0x1_0000;

    /// The `errno` of an `EAGAIN` that is the caller's final answer, not a
    /// request for the host's blocking retry: a non-blocking call that
    /// would have parked (`kgpu::KGPU_SUBMIT_NONBLOCK`). The host publishes
    /// it as `EAGAIN` and does not re-execute the request, so the kernel,
    /// not the host, decides which `EAGAIN` ends a call. Above `MAX_ERRNO`,
    /// like `PARKED_ERRNO`; a guest never observes it.
    pub const FINAL_EAGAIN_ERRNO: u32 = 0x2_0000;

    pub const GENERATION_OFFSET: usize = 0;
    pub const PID_OFFSET: usize = GENERATION_OFFSET + size_of::<u64>();
    pub const TID_OFFSET: usize = PID_OFFSET + size_of::<u32>();
    /// The syscall result: `>= 0` on success, a negated errno on failure.
    pub const VALUE_OFFSET: usize = TID_OFFSET + size_of::<u32>();
    pub const FLAGS_OFFSET: usize = VALUE_OFFSET + size_of::<i32>();
    pub const RECORD_BYTES: usize = FLAGS_OFFSET + size_of::<u32>();

    /// A caught signal ended a *timed* wait. Linux answers such a wait with
    /// `EINTR` even when the handler has `SA_RESTART` (the timed forms return
    /// `-ERESTART_RESTARTBLOCK`, which a handler turns into `EINTR`), so the
    /// host clears `SA_RESTART` from this one delivery record.
    pub const FLAG_SUPPRESS_RESTART: u32 = 1;
    /// `pthread_cancel` ended the wait. The host's pre-enqueue cancellation
    /// marker for this channel is consumed.
    pub const FLAG_CANCELLED: u32 = 2;
    /// The kernel already published this result into the task's channel,
    /// through `host_publish_wait_completion`, inside the kernel entry that
    /// decided it. The host must not publish it again: it only retires its
    /// own bookkeeping for the request (and re-listens on the channel).
    pub const FLAG_PUBLISHED: u32 = 4;
    /// The process of the thread was stopped and goes on now, or the thread has
    /// its answer: the host looks at its channel again.
    pub const FLAG_CONTINUED: u32 = 8;
    /// No wait at all: process `pid` ended. `value` is its exit status, or
    /// 128 and the signal that ended it, and `tid` is the parent it had. The
    /// host ends what it runs for it. This record comes before anything that
    /// the end lets others do, and the process may be reaped already.
    pub const FLAG_ENDED: u32 = 16;
    /// The wait goes on: it is for a launch from now on. The host makes a
    /// program report, as after `kernel_launch_fork`.
    pub const FLAG_LAUNCH: u32 = 32;
}

/// Cross-layer layout values and defensive limits for the non-forking spawn
/// protocol.
///
/// The `POSIX_*` aliases deliberately refer to the advertised platform
/// limits. The count caps are defensive parser limits for this wire
/// representation, not additional POSIX limits on applications.
pub mod spawn_contract {
    use core::mem::size_of;

    use super::platform_limits;

    pub const POSIX_ARG_MAX_BYTES: usize = platform_limits::ARG_MAX_BYTES;
    pub const POSIX_PATH_MAX_BYTES: usize = platform_limits::PATH_MAX_BYTES;

    pub const WIRE_STRING_OFFSET_BYTES: usize = size_of::<u32>();

    pub const WIRE_HEADER_ARGC_OFFSET: usize = 0;
    pub const WIRE_HEADER_ENVC_OFFSET: usize = WIRE_HEADER_ARGC_OFFSET + size_of::<u32>();
    pub const WIRE_HEADER_ACTION_COUNT_OFFSET: usize = WIRE_HEADER_ENVC_OFFSET + size_of::<u32>();
    pub const WIRE_HEADER_ATTR_FLAGS_OFFSET: usize =
        WIRE_HEADER_ACTION_COUNT_OFFSET + size_of::<u32>();
    pub const WIRE_HEADER_PGRP_OFFSET: usize = WIRE_HEADER_ATTR_FLAGS_OFFSET + size_of::<u32>();
    pub const WIRE_HEADER_PAD_OFFSET: usize = WIRE_HEADER_PGRP_OFFSET + size_of::<i32>();
    pub const WIRE_HEADER_SIGDEF_OFFSET: usize = WIRE_HEADER_PAD_OFFSET + size_of::<u32>();
    pub const WIRE_HEADER_SIGMASK_OFFSET: usize = WIRE_HEADER_SIGDEF_OFFSET + size_of::<u64>();
    pub const WIRE_HEADER_BYTES: usize = WIRE_HEADER_SIGMASK_OFFSET + size_of::<u64>();

    pub const WIRE_ACTION_OP_OFFSET: usize = 0;
    pub const WIRE_ACTION_FD_OFFSET: usize = WIRE_ACTION_OP_OFFSET + size_of::<u32>();
    pub const WIRE_ACTION_NEWFD_OFFSET: usize = WIRE_ACTION_FD_OFFSET + size_of::<i32>();
    pub const WIRE_ACTION_PATH_OFF_OFFSET: usize = WIRE_ACTION_NEWFD_OFFSET + size_of::<i32>();
    pub const WIRE_ACTION_PATH_LEN_OFFSET: usize = WIRE_ACTION_PATH_OFF_OFFSET + size_of::<u32>();
    pub const WIRE_ACTION_OFLAG_OFFSET: usize = WIRE_ACTION_PATH_LEN_OFFSET + size_of::<u32>();
    pub const WIRE_ACTION_MODE_OFFSET: usize = WIRE_ACTION_OFLAG_OFFSET + size_of::<i32>();
    pub const WIRE_ACTION_RECORD_BYTES: usize = WIRE_ACTION_MODE_OFFSET + size_of::<u32>();

    pub const WIRE_OP_OPEN: u32 = 0;
    pub const WIRE_OP_CLOSE: u32 = 1;
    pub const WIRE_OP_DUP2: u32 = 2;
    pub const WIRE_OP_CHDIR: u32 = 3;
    pub const WIRE_OP_FCHDIR: u32 = 4;

    // These are every musl flag bit transported byte-for-byte in the blob.
    // Kernel support remains an explicit subset in `kernel::spawn::attr_flags`;
    // defining a transport value here does not claim the behavior exists.
    pub const ATTR_RESETIDS: u32 = 0x01;
    pub const ATTR_SETPGROUP: u32 = 0x02;
    pub const ATTR_SETSIGDEF: u32 = 0x04;
    pub const ATTR_SETSIGMASK: u32 = 0x08;
    pub const ATTR_SETSCHEDPARAM: u32 = 0x10;
    pub const ATTR_SETSCHEDULER: u32 = 0x20;
    pub const ATTR_USEVFORK: u32 = 0x40;
    pub const ATTR_SETSID: u32 = 0x80;
    pub const MAX_ARGV_COUNT: usize = platform_limits::PROCESS_STARTUP_MAX_ARGV_COUNT;
    pub const MAX_ENVP_COUNT: usize = platform_limits::PROCESS_STARTUP_MAX_ENVP_COUNT;
    pub const MAX_ACTION_COUNT: usize = 1024;

    /// Complete transport ceiling: POSIX argv/environment budget plus the
    /// defensive maximum number of PATH_MAX-sized file actions.
    pub const WIRE_MAX_BYTES: usize = POSIX_ARG_MAX_BYTES
        + WIRE_HEADER_BYTES
        + MAX_ACTION_COUNT * (WIRE_ACTION_RECORD_BYTES + POSIX_PATH_MAX_BYTES);

    // WHY: counts, string offsets, and action path lengths are serialized as
    // u32. Keep the complete representation within that address domain so a
    // future platform-limit change cannot make the C encoder truncate a
    // `size_t` cursor while Rust and TypeScript continue accepting the blob.
    const _: () = {
        assert!(MAX_ARGV_COUNT <= u32::MAX as usize);
        assert!(MAX_ENVP_COUNT <= u32::MAX as usize);
        assert!(MAX_ACTION_COUNT <= u32::MAX as usize);
        assert!(POSIX_PATH_MAX_BYTES <= u32::MAX as usize);
        assert!(WIRE_MAX_BYTES <= u32::MAX as usize);
    };

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn wire_layout_fields_are_contiguous_and_cover_the_records() {
            assert_eq!(WIRE_STRING_OFFSET_BYTES, size_of::<u32>());

            assert_eq!(WIRE_HEADER_ARGC_OFFSET, 0);
            assert_eq!(
                WIRE_HEADER_ENVC_OFFSET,
                WIRE_HEADER_ARGC_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_HEADER_ACTION_COUNT_OFFSET,
                WIRE_HEADER_ENVC_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_HEADER_ATTR_FLAGS_OFFSET,
                WIRE_HEADER_ACTION_COUNT_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_HEADER_PGRP_OFFSET,
                WIRE_HEADER_ATTR_FLAGS_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_HEADER_PAD_OFFSET,
                WIRE_HEADER_PGRP_OFFSET + size_of::<i32>()
            );
            assert_eq!(
                WIRE_HEADER_SIGDEF_OFFSET,
                WIRE_HEADER_PAD_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_HEADER_SIGMASK_OFFSET,
                WIRE_HEADER_SIGDEF_OFFSET + size_of::<u64>()
            );
            assert_eq!(
                WIRE_HEADER_BYTES,
                WIRE_HEADER_SIGMASK_OFFSET + size_of::<u64>()
            );
            assert_eq!(WIRE_HEADER_BYTES, 40);

            assert_eq!(WIRE_ACTION_OP_OFFSET, 0);
            assert_eq!(
                WIRE_ACTION_FD_OFFSET,
                WIRE_ACTION_OP_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_ACTION_NEWFD_OFFSET,
                WIRE_ACTION_FD_OFFSET + size_of::<i32>()
            );
            assert_eq!(
                WIRE_ACTION_PATH_OFF_OFFSET,
                WIRE_ACTION_NEWFD_OFFSET + size_of::<i32>()
            );
            assert_eq!(
                WIRE_ACTION_PATH_LEN_OFFSET,
                WIRE_ACTION_PATH_OFF_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_ACTION_OFLAG_OFFSET,
                WIRE_ACTION_PATH_LEN_OFFSET + size_of::<u32>()
            );
            assert_eq!(
                WIRE_ACTION_MODE_OFFSET,
                WIRE_ACTION_OFLAG_OFFSET + size_of::<i32>()
            );
            assert_eq!(
                WIRE_ACTION_RECORD_BYTES,
                WIRE_ACTION_MODE_OFFSET + size_of::<u32>()
            );
            assert_eq!(WIRE_ACTION_RECORD_BYTES, 28);
        }

        #[test]
        fn transported_attr_bits_cover_musls_complete_flag_byte() {
            assert_eq!(ATTR_RESETIDS, 0x01);
            assert_eq!(ATTR_SETPGROUP, 0x02);
            assert_eq!(ATTR_SETSIGDEF, 0x04);
            assert_eq!(ATTR_SETSIGMASK, 0x08);
            assert_eq!(ATTR_SETSCHEDPARAM, 0x10);
            assert_eq!(ATTR_SETSCHEDULER, 0x20);
            assert_eq!(ATTR_USEVFORK, 0x40);
            assert_eq!(ATTR_SETSID, 0x80);
            assert_eq!(
                ATTR_RESETIDS
                    | ATTR_SETPGROUP
                    | ATTR_SETSIGDEF
                    | ATTR_SETSIGMASK
                    | ATTR_SETSCHEDPARAM
                    | ATTR_SETSCHEDULER
                    | ATTR_USEVFORK
                    | ATTR_SETSID,
                0xff
            );
        }

        #[test]
        fn wire_counts_lengths_and_offsets_are_u32_representable() {
            assert!(MAX_ARGV_COUNT <= u32::MAX as usize);
            assert!(MAX_ENVP_COUNT <= u32::MAX as usize);
            assert!(MAX_ACTION_COUNT <= u32::MAX as usize);
            assert!(POSIX_PATH_MAX_BYTES <= u32::MAX as usize);
            assert!(WIRE_MAX_BYTES <= u32::MAX as usize);
        }
    }
}

/// Syscall numbers for the POSIX kernel interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Syscall {
    Open = 1,
    Close = 2,
    Read = 3,
    Write = 4,
    Seek = 5,
    Fstat = 6,
    Dup = 7,
    Dup2 = 8,
    Pipe = 9,
    Fcntl = 10,
    Stat = 11,
    Lstat = 12,
    Mkdir = 13,
    Rmdir = 14,
    Unlink = 15,
    Rename = 16,
    Link = 17,
    Symlink = 18,
    Readlink = 19,
    Chmod = 20,
    Chown = 21,
    Access = 22,
    Getcwd = 23,
    Chdir = 24,
    Opendir = 25,
    Readdir = 26,
    Closedir = 27,
    Getpid = 28,
    Getppid = 29,
    Getuid = 30,
    Geteuid = 31,
    Getgid = 32,
    Getegid = 33,
    Exit = 34,
    Kill = 35,
    Sigaction = 36,
    Sigprocmask = 37,
    Raise = 38,
    Alarm = 39,
    ClockGettime = 40,
    Nanosleep = 41,
    Isatty = 42,
    GetEnv = 43,
    SetEnv = 44,
    UnsetEnv = 45,
    Mmap = 46,
    Munmap = 47,
    Brk = 48,
    Mprotect = 49,
    Socket = 50,
    Bind = 51,
    Listen = 52,
    Accept = 53,
    Connect = 54,
    Send = 55,
    Recv = 56,
    Shutdown = 57,
    Getsockopt = 58,
    Setsockopt = 59,
    Poll = 60,
    Socketpair = 61,
    Sendto = 62,
    Recvfrom = 63,
    Pread = 64,
    Pwrite = 65,
    Time = 66,
    Gettimeofday = 67,
    Usleep = 68,
    Openat = 69,
    Tcgetattr = 70,
    Tcsetattr = 71,
    Ioctl = 72,
    Signal = 73,
    Umask = 74,
    Uname = 75,
    Sysconf = 76,
    Dup3 = 77,
    Pipe2 = 78,
    Ftruncate = 79,
    Fsync = 80,
    Writev = 81,
    Readv = 82,
    Getrlimit = 83,
    Setrlimit = 84,
    Truncate = 85,
    Fdatasync = 86,
    Fchmod = 87,
    Fchown = 88,
    Getpgrp = 89,
    Setpgid = 90,
    Getsid = 91,
    Setsid = 92,
    Fstatat = 93,
    Unlinkat = 94,
    Mkdirat = 95,
    Renameat = 96,
    Faccessat = 97,
    Fchmodat = 98,
    Fchownat = 99,
    Linkat = 100,
    Symlinkat = 101,
    Readlinkat = 102,
    Select = 103,
    Setuid = 104,
    Setgid = 105,
    Seteuid = 106,
    Setegid = 107,
    Getrusage = 108,
    Realpath = 109,
    Sigsuspend = 110,
    Pause = 111,
    Pathconf = 112,
    Fpathconf = 113,
    Getsockname = 114,
    Getpeername = 115,
    Rewinddir = 116,
    Telldir = 117,
    Seekdir = 118,
    Getdents64 = 122,
    ClockGetres = 123,
    ClockNanosleep = 124,
    Utimensat = 125,
    Mremap = 126,
    Fchdir = 127,
    Madvise = 128,
    Statfs = 129,
    Fstatfs = 130,
    Setresuid = 131,
    Getresuid = 132,
    Setresgid = 133,
    Getresgid = 134,
    Getgroups = 135,
    Setgroups = 136,
    Sendmsg = 137,
    Recvmsg = 138,
    Wait4 = 139,
    Getaddrinfo = 140,
}

impl Syscall {
    /// Convert a raw u32 value to a Syscall variant.
    pub fn from_u32(val: u32) -> Option<Syscall> {
        match val {
            1 => Some(Syscall::Open),
            2 => Some(Syscall::Close),
            3 => Some(Syscall::Read),
            4 => Some(Syscall::Write),
            5 => Some(Syscall::Seek),
            6 => Some(Syscall::Fstat),
            7 => Some(Syscall::Dup),
            8 => Some(Syscall::Dup2),
            9 => Some(Syscall::Pipe),
            10 => Some(Syscall::Fcntl),
            11 => Some(Syscall::Stat),
            12 => Some(Syscall::Lstat),
            13 => Some(Syscall::Mkdir),
            14 => Some(Syscall::Rmdir),
            15 => Some(Syscall::Unlink),
            16 => Some(Syscall::Rename),
            17 => Some(Syscall::Link),
            18 => Some(Syscall::Symlink),
            19 => Some(Syscall::Readlink),
            20 => Some(Syscall::Chmod),
            21 => Some(Syscall::Chown),
            22 => Some(Syscall::Access),
            23 => Some(Syscall::Getcwd),
            24 => Some(Syscall::Chdir),
            25 => Some(Syscall::Opendir),
            26 => Some(Syscall::Readdir),
            27 => Some(Syscall::Closedir),
            28 => Some(Syscall::Getpid),
            29 => Some(Syscall::Getppid),
            30 => Some(Syscall::Getuid),
            31 => Some(Syscall::Geteuid),
            32 => Some(Syscall::Getgid),
            33 => Some(Syscall::Getegid),
            34 => Some(Syscall::Exit),
            35 => Some(Syscall::Kill),
            36 => Some(Syscall::Sigaction),
            37 => Some(Syscall::Sigprocmask),
            38 => Some(Syscall::Raise),
            39 => Some(Syscall::Alarm),
            40 => Some(Syscall::ClockGettime),
            41 => Some(Syscall::Nanosleep),
            42 => Some(Syscall::Isatty),
            43 => Some(Syscall::GetEnv),
            44 => Some(Syscall::SetEnv),
            45 => Some(Syscall::UnsetEnv),
            46 => Some(Syscall::Mmap),
            47 => Some(Syscall::Munmap),
            48 => Some(Syscall::Brk),
            49 => Some(Syscall::Mprotect),
            50 => Some(Syscall::Socket),
            51 => Some(Syscall::Bind),
            52 => Some(Syscall::Listen),
            53 => Some(Syscall::Accept),
            54 => Some(Syscall::Connect),
            55 => Some(Syscall::Send),
            56 => Some(Syscall::Recv),
            57 => Some(Syscall::Shutdown),
            58 => Some(Syscall::Getsockopt),
            59 => Some(Syscall::Setsockopt),
            60 => Some(Syscall::Poll),
            61 => Some(Syscall::Socketpair),
            62 => Some(Syscall::Sendto),
            63 => Some(Syscall::Recvfrom),
            64 => Some(Syscall::Pread),
            65 => Some(Syscall::Pwrite),
            66 => Some(Syscall::Time),
            67 => Some(Syscall::Gettimeofday),
            68 => Some(Syscall::Usleep),
            69 => Some(Syscall::Openat),
            70 => Some(Syscall::Tcgetattr),
            71 => Some(Syscall::Tcsetattr),
            72 => Some(Syscall::Ioctl),
            73 => Some(Syscall::Signal),
            74 => Some(Syscall::Umask),
            75 => Some(Syscall::Uname),
            76 => Some(Syscall::Sysconf),
            77 => Some(Syscall::Dup3),
            78 => Some(Syscall::Pipe2),
            79 => Some(Syscall::Ftruncate),
            80 => Some(Syscall::Fsync),
            81 => Some(Syscall::Writev),
            82 => Some(Syscall::Readv),
            83 => Some(Syscall::Getrlimit),
            84 => Some(Syscall::Setrlimit),
            85 => Some(Syscall::Truncate),
            86 => Some(Syscall::Fdatasync),
            87 => Some(Syscall::Fchmod),
            88 => Some(Syscall::Fchown),
            89 => Some(Syscall::Getpgrp),
            90 => Some(Syscall::Setpgid),
            91 => Some(Syscall::Getsid),
            92 => Some(Syscall::Setsid),
            93 => Some(Syscall::Fstatat),
            94 => Some(Syscall::Unlinkat),
            95 => Some(Syscall::Mkdirat),
            96 => Some(Syscall::Renameat),
            97 => Some(Syscall::Faccessat),
            98 => Some(Syscall::Fchmodat),
            99 => Some(Syscall::Fchownat),
            100 => Some(Syscall::Linkat),
            101 => Some(Syscall::Symlinkat),
            102 => Some(Syscall::Readlinkat),
            103 => Some(Syscall::Select),
            104 => Some(Syscall::Setuid),
            105 => Some(Syscall::Setgid),
            106 => Some(Syscall::Seteuid),
            107 => Some(Syscall::Setegid),
            108 => Some(Syscall::Getrusage),
            109 => Some(Syscall::Realpath),
            110 => Some(Syscall::Sigsuspend),
            111 => Some(Syscall::Pause),
            112 => Some(Syscall::Pathconf),
            113 => Some(Syscall::Fpathconf),
            114 => Some(Syscall::Getsockname),
            115 => Some(Syscall::Getpeername),
            116 => Some(Syscall::Rewinddir),
            117 => Some(Syscall::Telldir),
            118 => Some(Syscall::Seekdir),
            122 => Some(Syscall::Getdents64),
            123 => Some(Syscall::ClockGetres),
            124 => Some(Syscall::ClockNanosleep),
            125 => Some(Syscall::Utimensat),
            126 => Some(Syscall::Mremap),
            127 => Some(Syscall::Fchdir),
            128 => Some(Syscall::Madvise),
            129 => Some(Syscall::Statfs),
            130 => Some(Syscall::Fstatfs),
            131 => Some(Syscall::Setresuid),
            132 => Some(Syscall::Getresuid),
            133 => Some(Syscall::Setresgid),
            134 => Some(Syscall::Getresgid),
            135 => Some(Syscall::Getgroups),
            136 => Some(Syscall::Setgroups),
            137 => Some(Syscall::Sendmsg),
            138 => Some(Syscall::Recvmsg),
            139 => Some(Syscall::Wait4),
            140 => Some(Syscall::Getaddrinfo),
            _ => None,
        }
    }
}

/// ABI-visible names accepted by `pathconf()` and `fpathconf()`.
///
/// These values are consumed by libc, the kernel, and the generated host
/// bindings. Keep the numeric contract centralized here rather than copying
/// the `_PC_*` numbering into each layer.
pub mod pathconf {
    pub const LINK_MAX: i32 = 0;
    pub const MAX_CANON: i32 = 1;
    pub const MAX_INPUT: i32 = 2;
    pub const NAME_MAX: i32 = 3;
    pub const PATH_MAX: i32 = 4;
    pub const PIPE_BUF: i32 = 5;
    pub const CHOWN_RESTRICTED: i32 = 6;
    pub const NO_TRUNC: i32 = 7;
    pub const VDISABLE: i32 = 8;
    pub const SYNC_IO: i32 = 9;
    pub const ASYNC_IO: i32 = 10;
    pub const PRIO_IO: i32 = 11;
    pub const SOCK_MAXBUF: i32 = 12;
    pub const FILESIZEBITS: i32 = 13;
    pub const REC_INCR_XFER_SIZE: i32 = 14;
    pub const REC_MAX_XFER_SIZE: i32 = 15;
    pub const REC_MIN_XFER_SIZE: i32 = 16;
    pub const REC_XFER_ALIGN: i32 = 17;
    pub const ALLOC_SIZE_MIN: i32 = 18;
    pub const SYMLINK_MAX: i32 = 19;
    pub const POSIX2_SYMLINKS: i32 = 20;
    pub const FALLOC: i32 = 21;
    pub const TEXTDOMAIN_MAX: i32 = 22;
    pub const TIMESTAMP_RESOLUTION: i32 = 23;

    pub const ABI_NAMES: &[(&str, i32)] = &[
        ("LINK_MAX", LINK_MAX),
        ("MAX_CANON", MAX_CANON),
        ("MAX_INPUT", MAX_INPUT),
        ("NAME_MAX", NAME_MAX),
        ("PATH_MAX", PATH_MAX),
        ("PIPE_BUF", PIPE_BUF),
        ("CHOWN_RESTRICTED", CHOWN_RESTRICTED),
        ("NO_TRUNC", NO_TRUNC),
        ("VDISABLE", VDISABLE),
        ("SYNC_IO", SYNC_IO),
        ("ASYNC_IO", ASYNC_IO),
        ("PRIO_IO", PRIO_IO),
        ("SOCK_MAXBUF", SOCK_MAXBUF),
        ("FILESIZEBITS", FILESIZEBITS),
        ("REC_INCR_XFER_SIZE", REC_INCR_XFER_SIZE),
        ("REC_MAX_XFER_SIZE", REC_MAX_XFER_SIZE),
        ("REC_MIN_XFER_SIZE", REC_MIN_XFER_SIZE),
        ("REC_XFER_ALIGN", REC_XFER_ALIGN),
        ("ALLOC_SIZE_MIN", ALLOC_SIZE_MIN),
        ("SYMLINK_MAX", SYMLINK_MAX),
        ("POSIX2_SYMLINKS", POSIX2_SYMLINKS),
        ("FALLOC", FALLOC),
        ("TEXTDOMAIN_MAX", TEXTDOMAIN_MAX),
        ("TIMESTAMP_RESOLUTION", TIMESTAMP_RESOLUTION),
    ];
}

/// Status of the shared-memory syscall channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ChannelStatus {
    Idle = 0,
    Pending = 1,
    Complete = 2,
    Error = 3,
    /// Host-driven thread reclamation sentinel (not a normal syscall
    /// outcome). The pump publishes this value plus an `atomic_notify` to
    /// unwind a guest thread parked in the channel wait
    /// (`memory.atomic.wait32`) without letting it resume the
    /// superseded/doomed image — execve-abandon, fork-replay teardown, and
    /// spawn `-ECHILD` rollback. The guest glue traps immediately on
    /// observing this status instead of reading CH_RETURN/CH_ERRNO. See
    /// `docs/plans/2026-09-05-native-thread-reclamation-spike.md`.
    Teardown = 4,
}

impl ChannelStatus {
    /// Convert a raw u32 value to a ChannelStatus variant.
    pub fn from_u32(val: u32) -> Option<ChannelStatus> {
        if val == Self::Idle as u32 {
            Some(Self::Idle)
        } else if val == Self::Pending as u32 {
            Some(Self::Pending)
        } else if val == Self::Complete as u32 {
            Some(Self::Complete)
        } else if val == Self::Error as u32 {
            Some(Self::Error)
        } else if val == Self::Teardown as u32 {
            Some(Self::Teardown)
        } else {
            None
        }
    }
}

/// Standard POSIX errno values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Errno {
    EPERM = 1,
    ENOENT = 2,
    ESRCH = 3,
    EINTR = 4,
    EIO = 5,
    ENXIO = 6,
    E2BIG = 7,
    ENOEXEC = 8,
    EBADF = 9,
    ECHILD = 10,
    EAGAIN = 11,
    ENOMEM = 12,
    EACCES = 13,
    EFAULT = 14,
    EBUSY = 16,
    EEXIST = 17,
    EXDEV = 18,
    ENODEV = 19,
    ENOTDIR = 20,
    EISDIR = 21,
    EINVAL = 22,
    ENFILE = 23,
    EMFILE = 24,
    ENOTTY = 25,
    ETXTBSY = 26,
    EFBIG = 27,
    ENOSPC = 28,
    ESPIPE = 29,
    EROFS = 30,
    EMLINK = 31,
    EPIPE = 32,
    EDOM = 33,
    ERANGE = 34,
    EDEADLK = 35,
    ENAMETOOLONG = 36,
    ENOLCK = 37,
    ENOSYS = 38,
    ENOTEMPTY = 39,
    ELOOP = 40,
    ENOMSG = 42,
    EIDRM = 43,
    ENODATA = 61,
    /// `ETIME`: a DRM sync-object wait reached its timeout.
    ETIME = 62,
    EPROTO = 71,
    EOVERFLOW = 75,
    EBADFD = 77,
    /// A name that the host's file system does not take, such as one on macOS
    /// that is not UTF-8.
    EILSEQ = 84,
    ENOTSOCK = 88,
    EDESTADDRREQ = 89,
    EMSGSIZE = 90,
    EPROTOTYPE = 91,
    ENOPROTOOPT = 92,
    EPROTONOSUPPORT = 93,
    ESOCKTNOSUPPORT = 94,
    EOPNOTSUPP = 95,
    EAFNOSUPPORT = 97,
    EADDRINUSE = 98,
    EADDRNOTAVAIL = 99,
    ENETDOWN = 100,
    ENETUNREACH = 101,
    ENETRESET = 102,
    ECONNABORTED = 103,
    ECONNRESET = 104,
    ENOBUFS = 105,
    ECONNREFUSED = 111,
    EISCONN = 106,
    ENOTCONN = 107,
    ESHUTDOWN = 108,
    ETIMEDOUT = 110,
    EHOSTDOWN = 112,
    EHOSTUNREACH = 113,
    EALREADY = 114,
    EINPROGRESS = 115,
    /// A file on a network file system of the host that is gone there.
    ESTALE = 116,
    EOWNERDEAD = program_extensions::psync_v1::ERRNO_EOWNERDEAD,
    ENOTRECOVERABLE = program_extensions::psync_v1::ERRNO_ENOTRECOVERABLE,
}

impl Errno {
    /// POSIX permits ENOTSUP and EOPNOTSUPP to share one numeric value.
    pub const ENOTSUP: Self = Self::EOPNOTSUPP;

    /// Convert a raw u32 value to an Errno variant.
    pub fn from_u32(val: u32) -> Option<Errno> {
        match val {
            1 => Some(Errno::EPERM),
            2 => Some(Errno::ENOENT),
            3 => Some(Errno::ESRCH),
            4 => Some(Errno::EINTR),
            5 => Some(Errno::EIO),
            6 => Some(Errno::ENXIO),
            7 => Some(Errno::E2BIG),
            8 => Some(Errno::ENOEXEC),
            9 => Some(Errno::EBADF),
            10 => Some(Errno::ECHILD),
            11 => Some(Errno::EAGAIN),
            12 => Some(Errno::ENOMEM),
            13 => Some(Errno::EACCES),
            14 => Some(Errno::EFAULT),
            16 => Some(Errno::EBUSY),
            17 => Some(Errno::EEXIST),
            18 => Some(Errno::EXDEV),
            19 => Some(Errno::ENODEV),
            20 => Some(Errno::ENOTDIR),
            21 => Some(Errno::EISDIR),
            22 => Some(Errno::EINVAL),
            23 => Some(Errno::ENFILE),
            24 => Some(Errno::EMFILE),
            25 => Some(Errno::ENOTTY),
            26 => Some(Errno::ETXTBSY),
            27 => Some(Errno::EFBIG),
            28 => Some(Errno::ENOSPC),
            29 => Some(Errno::ESPIPE),
            30 => Some(Errno::EROFS),
            31 => Some(Errno::EMLINK),
            32 => Some(Errno::EPIPE),
            33 => Some(Errno::EDOM),
            34 => Some(Errno::ERANGE),
            35 => Some(Errno::EDEADLK),
            36 => Some(Errno::ENAMETOOLONG),
            37 => Some(Errno::ENOLCK),
            38 => Some(Errno::ENOSYS),
            39 => Some(Errno::ENOTEMPTY),
            40 => Some(Errno::ELOOP),
            42 => Some(Errno::ENOMSG),
            43 => Some(Errno::EIDRM),
            61 => Some(Errno::ENODATA),
            62 => Some(Errno::ETIME),
            71 => Some(Errno::EPROTO),
            75 => Some(Errno::EOVERFLOW),
            77 => Some(Errno::EBADFD),
            84 => Some(Errno::EILSEQ),
            88 => Some(Errno::ENOTSOCK),
            89 => Some(Errno::EDESTADDRREQ),
            90 => Some(Errno::EMSGSIZE),
            91 => Some(Errno::EPROTOTYPE),
            92 => Some(Errno::ENOPROTOOPT),
            93 => Some(Errno::EPROTONOSUPPORT),
            94 => Some(Errno::ESOCKTNOSUPPORT),
            95 => Some(Errno::EOPNOTSUPP),
            97 => Some(Errno::EAFNOSUPPORT),
            98 => Some(Errno::EADDRINUSE),
            99 => Some(Errno::EADDRNOTAVAIL),
            100 => Some(Errno::ENETDOWN),
            101 => Some(Errno::ENETUNREACH),
            102 => Some(Errno::ENETRESET),
            103 => Some(Errno::ECONNABORTED),
            104 => Some(Errno::ECONNRESET),
            105 => Some(Errno::ENOBUFS),
            106 => Some(Errno::EISCONN),
            111 => Some(Errno::ECONNREFUSED),
            107 => Some(Errno::ENOTCONN),
            108 => Some(Errno::ESHUTDOWN),
            110 => Some(Errno::ETIMEDOUT),
            112 => Some(Errno::EHOSTDOWN),
            113 => Some(Errno::EHOSTUNREACH),
            114 => Some(Errno::EALREADY),
            115 => Some(Errno::EINPROGRESS),
            116 => Some(Errno::ESTALE),
            130 => Some(Errno::EOWNERDEAD),
            131 => Some(Errno::ENOTRECOVERABLE),
            _ => None,
        }
    }
}

/// File open flags (O_*).
pub mod flags {
    pub const O_RDONLY: u32 = 0;
    pub const O_WRONLY: u32 = 1;
    pub const O_RDWR: u32 = 2;
    pub const O_ACCMODE: u32 = 3;
    pub const O_CREAT: u32 = 0o100;
    pub const O_EXCL: u32 = 0o200;
    pub const O_NOCTTY: u32 = 0o400;
    pub const O_TRUNC: u32 = 0o1000;
    pub const O_APPEND: u32 = 0o2000;
    pub const O_NONBLOCK: u32 = 0o4000;
    /// musl's O_SYNC and O_RSYNC also include this data-sync bit.
    pub const O_DSYNC: u32 = 0o10000;
    pub const O_ASYNC: u32 = 0o20000;
    pub const O_DIRECTORY: u32 = 0o200000;
    pub const O_NOFOLLOW: u32 = 0o400000;
    pub const O_CLOEXEC: u32 = 0o2000000;
    pub const O_PATH: u32 = 0o10000000;
    pub const O_CLOFORK: u32 = 0o40000000;
    pub const AT_FDCWD: i32 = -100;
    pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
    pub const AT_REMOVEDIR: u32 = 0x200;
    pub const AT_EMPTY_PATH: u32 = 0x1000;
    /// renameat2: fail when the new name exists.
    pub const RENAME_NOREPLACE: u32 = 1;
}

/// Per-call read/write flags (`RWF_*`) carried by `preadv2`/`pwritev2`.
///
/// These are the sixth argument of both calls. That slot used to be
/// unavailable: the host overwrote it with the caller's pointer width, so no
/// `RWF_*` value ever reached the kernel. The width is now registered per
/// process, and the slot belongs to the caller again.
///
/// Only [`RWF_NOWAIT`] is implemented. Every other bit names behaviour this
/// kernel does not provide, and [`RWF_SUPPORTED`] is deliberately narrow so an
/// unimplemented flag is refused rather than silently ignored -- a caller that
/// asked for `RWF_DSYNC` and got an unsynced write was told a lie.
pub mod rwf_flags {
    /// High-priority request hint.
    pub const RWF_HIPRI: u32 = 0x0000_0001;
    /// Per-write data synchronization (`O_DSYNC` for this call only).
    pub const RWF_DSYNC: u32 = 0x0000_0002;
    /// Per-write file synchronization (`O_SYNC` for this call only).
    pub const RWF_SYNC: u32 = 0x0000_0004;
    /// Fail with `EAGAIN` rather than blocking.
    pub const RWF_NOWAIT: u32 = 0x0000_0008;
    /// Per-write append (`O_APPEND` for this call only).
    pub const RWF_APPEND: u32 = 0x0000_0010;
    /// Per-write suppression of an open file description's `O_APPEND`.
    pub const RWF_NOAPPEND: u32 = 0x0000_0020;
    /// Torn-write-prevention request.
    pub const RWF_ATOMIC: u32 = 0x0000_0040;
    /// Drop the page cache for the range after the transfer.
    pub const RWF_DONTCACHE: u32 = 0x0000_0080;

    /// The flags this kernel actually implements.
    ///
    /// `RWF_NOWAIT` is the one flag with behaviour behind it here: it
    /// suppresses the blocking retry a would-block transfer would otherwise
    /// park on, which is exactly what the flag promises.
    pub const RWF_SUPPORTED: u32 = RWF_NOWAIT;

    /// Accept a `preadv2`/`pwritev2` `flags` word, or refuse it.
    ///
    /// An unimplemented flag is an error, not a no-op. Every bit outside
    /// [`RWF_SUPPORTED`] names behaviour the caller asked for and would not
    /// get -- a write that was not synchronized for `RWF_DSYNC`, an offset
    /// that was not taken from the end of the file for `RWF_APPEND` -- and
    /// reporting success for it would be a lie the caller cannot detect.
    /// Linux answers the same way, with `EOPNOTSUPP`.
    pub fn check_rwf_flags(flags: u32) -> Result<u32, crate::Errno> {
        if flags & !RWF_SUPPORTED != 0 {
            return Err(crate::Errno::EOPNOTSUPP);
        }
        Ok(flags)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::Errno;

        #[test]
        fn no_flags_and_rwf_nowait_are_accepted() {
            assert_eq!(check_rwf_flags(0), Ok(0));
            assert_eq!(check_rwf_flags(RWF_NOWAIT), Ok(RWF_NOWAIT));
        }

        #[test]
        fn every_unimplemented_flag_is_refused_rather_than_ignored() {
            for flag in [
                RWF_HIPRI,
                RWF_DSYNC,
                RWF_SYNC,
                RWF_APPEND,
                RWF_NOAPPEND,
                RWF_ATOMIC,
                RWF_DONTCACHE,
            ] {
                assert_eq!(
                    check_rwf_flags(flag),
                    Err(Errno::EOPNOTSUPP),
                    "flag {flag:#x} must be refused, not silently dropped",
                );
                // Pairing an unimplemented flag with the implemented one does
                // not launder it.
                assert_eq!(
                    check_rwf_flags(flag | RWF_NOWAIT),
                    Err(Errno::EOPNOTSUPP),
                );
            }
        }

        #[test]
        fn undefined_high_bits_are_refused_too() {
            // A bit this kernel has never heard of is not a bit it implements.
            assert_eq!(check_rwf_flags(0x8000_0000), Err(Errno::EOPNOTSUPP));
            assert_eq!(check_rwf_flags(u32::MAX), Err(Errno::EOPNOTSUPP));
        }

        #[test]
        fn the_supported_set_stays_narrow() {
            // Widening this set is a claim that the kernel implements another
            // flag. It must be made deliberately, with the behaviour.
            assert_eq!(RWF_SUPPORTED, RWF_NOWAIT);
        }
    }
}

/// File descriptor flags (FD_*).
pub mod fd_flags {
    pub const FD_CLOEXEC: u32 = 1;
    pub const FD_CLOFORK: u32 = 2;
}

/// Filesystem mount flags reported through statfs(2).
pub mod statfs_flags {
    /// Mounted read-only.
    pub const ST_RDONLY: u32 = 0x1;
    /// Ignore set-user-ID and set-group-ID mode bits on execution.
    pub const ST_NOSUID: u32 = 0x2;
}

/// fcntl command constants (F_*).
pub mod fcntl_cmd {
    pub const F_DUPFD: u32 = 0;
    pub const F_GETFD: u32 = 1;
    pub const F_SETFD: u32 = 2;
    pub const F_GETFL: u32 = 3;
    pub const F_SETFL: u32 = 4;
    pub const F_GETLK: u32 = 12;
    pub const F_SETLK: u32 = 13;
    pub const F_SETLKW: u32 = 14;
    pub const F_SETOWN: u32 = 8;
    pub const F_GETOWN: u32 = 9;
    /// Test whether two descriptors refer to the same open file description.
    pub const F_DUPFD_QUERY: u32 = 1027;
    pub const F_DUPFD_CLOEXEC: u32 = 1030;
    pub const F_DUPFD_CLOFORK: u32 = 1028;
    /// Kandelo's: the kernel's name for the exact content of an open regular
    /// file, or 0 when it has none to give (see `sys_fcntl`).
    pub const F_KANDELO_FILE_VERSION: u32 = 0x4b01;
    pub const F_OFD_GETLK: u32 = 36;
    pub const F_OFD_SETLK: u32 = 37;
    pub const F_OFD_SETLKW: u32 = 38;
}

/// `prctl(2)` operation constants implemented by the kernel.
pub mod prctl {
    pub const PR_SET_NAME: u32 = 15;
    pub const PR_GET_NAME: u32 = 16;
}

/// Lock type constants for advisory record locking.
pub mod lock_type {
    pub const F_RDLCK: u32 = 0;
    pub const F_WRLCK: u32 = 1;
    pub const F_UNLCK: u32 = 2;
}

/// BSD flock() operation constants.
pub mod flock_op {
    pub const LOCK_SH: u32 = 1;
    pub const LOCK_EX: u32 = 2;
    pub const LOCK_UN: u32 = 8;
    pub const LOCK_NB: u32 = 4;
}

/// Memory mapping constants.
pub mod mmap {
    // Protection flags (largely ignored in Wasm, but tracked for compatibility)
    pub const PROT_NONE: u32 = 0;
    pub const PROT_READ: u32 = 1;
    pub const PROT_WRITE: u32 = 2;
    pub const PROT_EXEC: u32 = 4;

    // Map flags
    pub const MAP_SHARED: u32 = 0x01;
    pub const MAP_PRIVATE: u32 = 0x02;
    pub const MAP_FIXED: u32 = 0x10;
    pub const MAP_ANONYMOUS: u32 = 0x20;
    pub const MAP_ANON: u32 = MAP_ANONYMOUS;

    // Return value for failure (usize::MAX — works for both wasm32 and wasm64)
    pub const MAP_FAILED: usize = usize::MAX;
}

/// Socket constants.
pub mod socket {
    pub const AF_UNIX: u32 = 1;
    pub const AF_INET: u32 = 2;
    pub const AF_INET6: u32 = 10;
    pub const AF_NETLINK: u32 = 16;
    pub const SOCK_STREAM: u32 = 1;
    pub const SOCK_DGRAM: u32 = 2;
    pub const SOCK_RAW: u32 = 3;
    pub const SOCK_NONBLOCK: u32 = 0o4000;
    pub const SOCK_CLOEXEC: u32 = 0o2000000;
    pub const SOL_SOCKET: u32 = 1;
    pub const SCM_RIGHTS: u32 = 1;
    /// Serialized width of one file descriptor in SCM_RIGHTS payload data.
    pub const SCM_RIGHTS_FD_BYTES: usize = 4;
    pub const SCM_CREDENTIALS: u32 = 2;
    pub const SO_REUSEADDR: u32 = 2;
    pub const SO_ERROR: u32 = 4;
    pub const SO_KEEPALIVE: u32 = 9;
    pub const SO_RCVBUF: u32 = 8;
    pub const SO_SNDBUF: u32 = 7;
    pub const SO_TYPE: u32 = 3;
    pub const SO_PROTOCOL: u32 = 38;
    pub const SO_DOMAIN: u32 = 39;
    pub const SO_ACCEPTCONN: u32 = 30;
    pub const SO_REUSEPORT: u32 = 15;
    pub const SO_PASSCRED: u32 = 16;
    /// `SO_PEERCRED` (Linux value). Returns `struct ucred { pid, uid, gid }`
    /// for a connected AF_UNIX socket. libwayland's `wl_client_create` calls
    /// this on every accepted client and fails if it errors.
    pub const SO_PEERCRED: u32 = 17;
    pub const SHUT_RD: u32 = 0;
    pub const SHUT_WR: u32 = 1;
    pub const SHUT_RDWR: u32 = 2;
    pub const SO_BROADCAST: u32 = 6;
    pub const SO_LINGER: u32 = 13;
    pub const SO_BINDTODEVICE: u32 = 25;
    pub const SO_ATTACH_REUSEPORT_CBPF: u32 = 51;
    pub const SO_ZEROCOPY: u32 = 60;
    // Traditional Linux numbers used when `long` is 64 bits (including
    // wasm64). The time64 aliases below are used when `long` is 32 bits.
    pub const SO_RCVTIMEO_OLD: u32 = 20;
    pub const SO_SNDTIMEO_OLD: u32 = 21;
    // time64 values used by musl on wasm32 (where __LONG_MAX == 0x7fffffff)
    pub const SO_RCVTIMEO: u32 = 66;
    pub const SO_SNDTIMEO: u32 = 67;
    pub const IPPROTO_IP: u32 = 0;
    pub const IPPROTO_TCP: u32 = 6;
    pub const IPPROTO_UDP: u32 = 17;
    pub const IPPROTO_IPV6: u32 = 41;
    pub const IP_TOS: u32 = 1;
    pub const IP_TTL: u32 = 2;
    pub const IP_PKTINFO: u32 = 8;
    pub const IP_MTU_DISCOVER: u32 = 10;
    pub const IP_MTU: u32 = 14;
    pub const IP_MULTICAST_IF: u32 = 32;
    pub const IP_MULTICAST_TTL: u32 = 33;
    pub const IP_MULTICAST_LOOP: u32 = 34;
    pub const IP_ADD_MEMBERSHIP: u32 = 35;
    pub const IP_DROP_MEMBERSHIP: u32 = 36;
    pub const IP_UNBLOCK_SOURCE: u32 = 37;
    pub const IP_BLOCK_SOURCE: u32 = 38;
    pub const IP_ADD_SOURCE_MEMBERSHIP: u32 = 39;
    pub const IP_DROP_SOURCE_MEMBERSHIP: u32 = 40;
    pub const IP_MSFILTER: u32 = 41;
    pub const MCAST_JOIN_GROUP: u32 = 42;
    pub const MCAST_BLOCK_SOURCE: u32 = 43;
    pub const MCAST_UNBLOCK_SOURCE: u32 = 44;
    pub const MCAST_LEAVE_GROUP: u32 = 45;
    pub const MCAST_JOIN_SOURCE_GROUP: u32 = 46;
    pub const MCAST_LEAVE_SOURCE_GROUP: u32 = 47;
    pub const MCAST_MSFILTER: u32 = 48;
    pub const IP_MULTICAST_ALL: u32 = 49;
    pub const TCP_NODELAY: u32 = 1;
    pub const TCP_CORK: u32 = 3;
    pub const TCP_KEEPIDLE: u32 = 4;
    pub const TCP_KEEPINTVL: u32 = 5;
    pub const TCP_KEEPCNT: u32 = 6;
    pub const TCP_DEFER_ACCEPT: u32 = 9;
    pub const TCP_INFO: u32 = 11;
    pub const TCP_QUICKACK: u32 = 12;
    pub const TCP_CONGESTION: u32 = 13;
    pub const TCP_USER_TIMEOUT: u32 = 18;
    pub const IPV6_UNICAST_HOPS: u32 = 16;
    pub const IPV6_MULTICAST_IF: u32 = 17;
    pub const IPV6_MULTICAST_HOPS: u32 = 18;
    pub const IPV6_MULTICAST_LOOP: u32 = 19;
    pub const IPV6_V6ONLY: u32 = 26;
    pub const IPV6_RECVPKTINFO: u32 = 49;
    pub const IPV6_PKTINFO: u32 = 50;
    pub const IPV6_DONTFRAG: u32 = 62;
    pub const IPV6_RECVTCLASS: u32 = 66;
    pub const IPV6_TCLASS: u32 = 67;
    pub const MSG_OOB: u32 = 1;
    pub const MSG_PEEK: u32 = 2;
    pub const MSG_CTRUNC: u32 = 0x08;
    pub const MSG_TRUNC: u32 = 0x20;
    pub const MSG_DONTWAIT: u32 = 64;
    pub const MSG_NOSIGNAL: u32 = 0x4000;
    pub const MSG_CMSG_CLOEXEC: u32 = 0x4000_0000;
}

/// Poll constants.
pub mod poll {
    pub const POLLIN: i16 = 0x0001;
    pub const POLLPRI: i16 = 0x0002;
    pub const POLLOUT: i16 = 0x0004;
    pub const POLLERR: i16 = 0x0008;
    pub const POLLHUP: i16 = 0x0010;
    pub const POLLNVAL: i16 = 0x0020;
    pub const POLLRDNORM: i16 = 0x0040;
    pub const POLLRDBAND: i16 = 0x0080;
    pub const POLLWRNORM: i16 = 0x0100;
    pub const POLLWRBAND: i16 = 0x0200;
    pub const POLLRDHUP: i16 = 0x2000;
}

/// Epoll event constants.
pub mod epoll {
    pub const EPOLLPRI: u32 = 0x0002;
    pub const EPOLLRDNORM: u32 = 0x0040;
    pub const EPOLLRDBAND: u32 = 0x0080;
    pub const EPOLLWRNORM: u32 = 0x0100;
    pub const EPOLLWRBAND: u32 = 0x0200;
    pub const EPOLLRDHUP: u32 = 0x2000;
    pub const EPOLLEXCLUSIVE: u32 = 1 << 28;
    pub const EPOLLWAKEUP: u32 = 1 << 29;
    pub const EPOLLONESHOT: u32 = 1 << 30;
    pub const EPOLLET: u32 = 1 << 31;
    pub const MAX_EVENTS: i32 = i32::MAX / 16;
    pub const EPOLLIN: u32 = 0x0001;
    pub const EPOLLOUT: u32 = 0x0004;
    pub const EPOLLERR: u32 = 0x0008;
    pub const EPOLLHUP: u32 = 0x0010;
}

/// Seek whence constants.
pub mod seek {
    pub const SEEK_SET: u32 = 0;
    pub const SEEK_CUR: u32 = 1;
    pub const SEEK_END: u32 = 2;
}

/// Access mode constants for access()/faccessat().
pub mod access {
    pub const F_OK: u32 = 0;
    pub const R_OK: u32 = 4;
    pub const W_OK: u32 = 2;
    pub const X_OK: u32 = 1;
}

/// Directory entry type constants (DT_*).
pub mod dirent {
    pub const DT_UNKNOWN: u32 = 0;
    pub const DT_FIFO: u32 = 1;
    pub const DT_CHR: u32 = 2;
    pub const DT_DIR: u32 = 4;
    pub const DT_BLK: u32 = 6;
    pub const DT_REG: u32 = 8;
    pub const DT_LNK: u32 = 10;
    pub const DT_SOCK: u32 = 12;
}

/// File mode and type constants (S_*).
pub mod mode {
    // File type mask and values
    pub const S_IFMT: u32 = 0o170000;
    pub const S_IFSOCK: u32 = 0o140000;
    pub const S_IFLNK: u32 = 0o120000;
    pub const S_IFREG: u32 = 0o100000;
    pub const S_IFBLK: u32 = 0o060000;
    pub const S_IFDIR: u32 = 0o040000;
    pub const S_IFCHR: u32 = 0o020000;
    pub const S_IFIFO: u32 = 0o010000;

    // Special permission bits
    pub const S_ISUID: u32 = 0o4000;
    pub const S_ISGID: u32 = 0o2000;
    pub const S_ISVTX: u32 = 0o1000;

    // Owner permissions
    pub const S_IRWXU: u32 = 0o700;
    pub const S_IRUSR: u32 = 0o400;
    pub const S_IWUSR: u32 = 0o200;
    pub const S_IXUSR: u32 = 0o100;

    // Group permissions
    pub const S_IRWXG: u32 = 0o070;
    pub const S_IRGRP: u32 = 0o040;
    pub const S_IWGRP: u32 = 0o020;
    pub const S_IXGRP: u32 = 0o010;

    // Other permissions
    pub const S_IRWXO: u32 = 0o007;
    pub const S_IROTH: u32 = 0o004;
    pub const S_IWOTH: u32 = 0o002;
    pub const S_IXOTH: u32 = 0o001;

    pub const S_MODE_BITS: u32 =
        S_ISUID | S_ISGID | S_ISVTX | S_IRWXU | S_IRWXG | S_IRWXO;
}

/// Shared-memory channel layout offsets and sizes.
///
/// The retirement word: how the host tells a thread that runs guest code to
/// stop.
///
/// [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] Only the checks read it.
///
/// The word follows each thread's channel, in the part of the channel's last
/// page that the channel does not use. It holds the channel's own address,
/// which is stored when the channel is cleared for a new thread: by the
/// kernel with the slot of a thread (`runtime_core::thread_slots`), by the
/// host for a program's main thread. When
/// the host retires a thread that is not waiting for a system call, it
/// stores the reason after the word and then clears the word. Programs
/// neither read nor write either. On JavaScriptCore, where
/// `Worker.terminate()` does not stop a Wasm loop, the host adds checks of
/// the word to the programs it loads (`crates/retirement-checks`).
///
/// WHY an address: a check in a loop loads from the address the check before
/// it loaded, which keeps the engine from moving the load out of the loop
/// (`crates/retirement-checks/src/write.rs`, `write_loop_check`).
///
/// WHY not the channel's status: the program stores `Idle` there after every
/// call, so a retirement written there can be lost.
pub mod retirement {
    use super::channel::MIN_CHANNEL_SIZE;

    /// Offset of the word from the channel's start. It is a 64-bit integer;
    /// a memory32 program reads its low half.
    pub const WORD_OFFSET: usize = MIN_CHANNEL_SIZE;
    /// Bytes of a channel's region that are cleared before a thread uses it:
    /// the channel, this word, and the poll word after it, of a program that
    /// polls for signals (`crate::program_extensions::signal_poll_v1`).
    pub const CHANNEL_REGION_SIZE: usize = WORD_OFFSET + 16;
    /// How long a program's own `memory.atomic.wait` sleeps before it looks
    /// at the word again. It matches the bound on waits for system calls on
    /// JavaScriptCore, and only delays retirement, never decides it.
    pub const WAIT_SLICE_NS: i64 = 100_000_000;
    /// The module of the imports the rewriter adds.
    pub const IMPORT_MODULE: &str = "kandelo.retirement";
    /// The channel's address, an immutable global: for generated fork resume
    /// code, which imports no `env.__channel_base`.
    pub const IMPORT_CHANNEL: &str = "channel";
    /// The process memory: for a module that imports none.
    pub const IMPORT_MEMORY: &str = "memory";

    /// The rewriter as a Wasm module (`crates/retirement-checks`,
    /// `src/module_abi.rs`), which the kernel embeds and the JavaScript hosts
    /// instantiate on a private memory. All its functions take and return
    /// i32.
    pub mod module {
        pub const VERSION: u32 = 1;
        pub const IMPORT_MODULE: &str = "env";
        pub const IMPORT_MEMORY: &str = "memory";
        pub const IMPORT_READ: &str = "rc_read";
        pub const IMPORT_WRITE: &str = "rc_write";
        pub const INITIAL_PAGES: u64 = 32;
        /// The working memory grows with the program's functions, loops and
        /// calls, not its size.
        pub const MAX_PAGES: u64 = 1024;
        pub const EXPORT_VERSION: &str = "rc_version";
        pub const EXPORT_PLAN: &str = "rc_plan";
        pub const EXPORT_OUTPUT_LENGTH: &str = "rc_output_length";
        pub const EXPORT_SKIPPED: &str = "rc_skipped";
        pub const EXPORT_EMIT: &str = "rc_emit";
        pub const EXPORT_ERROR: &str = "rc_error";
        pub const EXPORT_ERROR_LENGTH: &str = "rc_error_length";
        /// Every export with its parameter and result counts.
        pub const EXPORTS: [(&str, usize, usize); 7] = [
            (EXPORT_VERSION, 0, 1),
            (EXPORT_PLAN, 4, 1),
            (EXPORT_OUTPUT_LENGTH, 0, 1),
            (EXPORT_SKIPPED, 0, 1),
            (EXPORT_EMIT, 0, 1),
            (EXPORT_ERROR, 0, 1),
            (EXPORT_ERROR_LENGTH, 0, 1),
        ];
        /// Read the channel's address from the program's
        /// `env.__channel_base`.
        pub const BASE_CHANNEL_GLOBAL: u32 = 0;
        /// Use the address given: the module is compiled for one thread.
        pub const BASE_ADDRESS: u32 = 1;
        /// Add an import for it ([`super::IMPORT_CHANNEL`]).
        pub const BASE_IMPORT: u32 = 2;
        /// Added to `BASE_ADDRESS` or `BASE_IMPORT` when the process memory
        /// is memory64.
        pub const BASE_MEMORY64: u32 = 0x100;
        /// The module gets checks.
        pub const PLAN_REWRITE: i32 = 0;
        /// Unchanged: it does not import its channel's address.
        pub const PLAN_NO_CHANNEL_BASE: i32 = 1;
        /// Unchanged: it runs in a memory group and has safe points already.
        pub const PLAN_GROUPED: i32 = 2;
        /// Unchanged: it has nothing to check.
        pub const PLAN_NOTHING: i32 = 3;
    }

    const PAGE: usize = 65536;
    // The channel's pages are its size rounded up; the word is in the last.
    const _: () = assert!(
        WORD_OFFSET % 8 == 0
            && crate::program_extensions::signal_poll_v1::WORD_OFFSET == WORD_OFFSET + 8
            && CHANNEL_REGION_SIZE.div_ceil(PAGE) == MIN_CHANNEL_SIZE.div_ceil(PAGE)
    );
}

/// The reader of Wasm files as a Wasm module (`crates/wasm-reader`,
/// `src/module_abi.rs`), which the kernel embeds and the JavaScript hosts
/// instantiate on a private memory. Its functions take and return i32.
pub mod wasm_reader {
    pub const VERSION: u32 = 6;
    pub const IMPORT_MODULE: &str = "env";
    pub const IMPORT_MEMORY: &str = "memory";
    pub const IMPORT_READ: &str = "wr_read";
    pub const INITIAL_PAGES: u64 = 32;
    /// It holds a file's names and types, but neither code nor data. Reading a
    /// library with 1 MB of names takes 10 MB; LLVM's has the most names.
    pub const MAX_PAGES: u64 = 4096;
    /// Every export with its parameter and result counts.
    pub const EXPORTS: [(&str, usize, usize); 10] = [
        ("wr_version", 0, 1),
        ("wr_contract", 0, 1),
        ("wr_program", 2, 1),
        ("wr_facts", 0, 1),
        ("wr_library", 2, 1),
        ("wr_record", 0, 1),
        ("wr_record_length", 0, 1),
        ("wr_debug", 1, 1),
        ("wr_text", 1, 1),
        ("wr_stack", 5, 1),
    ];
}

/// The network gateway as a Wasm module (`crates/kandelo-net`,
/// `src/module.rs`), which the kernel embeds and a browser machine's kernel
/// Worker instantiates on a private memory. Its functions take and return i32.
pub mod net_gateway {
    pub const IMPORT_MODULE: &str = "env";
    pub const IMPORT_MEMORY: &str = "memory";
    pub const INITIAL_PAGES: u64 = 32;
    /// Requests are held here whole; responses pass through.
    pub const MAX_PAGES: u64 = 16384;
    /// Every function import with its parameter count.
    pub const IMPORTS: [(&str, usize); 6] = [
        ("gn_fetch", 4),
        ("gn_read", 1),
        ("gn_cancel", 1),
        ("gn_changed", 1),
        ("gn_diagnostic", 2),
        ("gn_random", 2),
    ];
    /// Every export with its parameter and result counts.
    pub const EXPORTS: [(&str, usize, usize); 12] = [
        ("gn_input", 1, 1),
        ("gn_output", 0, 1),
        ("gn_configure", 1, 1),
        ("gn_certificate", 0, 1),
        ("gn_connect", 3, 1),
        ("gn_send", 2, 1),
        ("gn_receive", 2, 1),
        ("gn_close", 2, 1),
        ("gn_response", 4, 1),
        ("gn_body", 2, 1),
        ("gn_end", 1, 1),
        ("gn_failed", 2, 1),
    ];
    /// `gn_fetch`: send the request through the CORS proxy.
    pub const FETCH_PROXIED: u32 = 1;
    /// `gn_fetch`: keep it out of the HTTP cache.
    pub const FETCH_UNCACHED: u32 = 2;
    /// `gn_fetch`: it has a body.
    pub const FETCH_BODY: u32 = 4;
}

/// Channel layout (i64 args for wasm32/wasm64 dual ABI):
///   Offset  Size  Field
///   0       4B    status (i32 atomic — must stay i32 for Atomics.wait32)
///   4       4B    syscall number (i32)
///   8       48B   arguments (6 × i64)
///   56      8B    return value (i64)
///   64      4B    errno (i32)
///   68      4B    request flags (u32)
///   72      64KB  data transfer buffer
pub mod channel {
    use super::kernel_scratch_wire;
    use core::mem::size_of;

    /// Byte offset of the status field (i32, atomic).
    pub const STATUS_OFFSET: usize = 0;
    pub const STATUS_SIZE: usize = size_of::<u32>();
    /// Byte offset of the syscall number field (i32).
    pub const SYSCALL_OFFSET: usize = STATUS_OFFSET + STATUS_SIZE;
    pub const SYSCALL_SIZE: usize = size_of::<u32>();
    /// Byte offset of the first argument slot (i64 each, 8 bytes).
    pub const ARGS_OFFSET: usize = SYSCALL_OFFSET + SYSCALL_SIZE;
    /// Number of argument slots.
    pub const ARGS_COUNT: usize = 6;
    /// Size of each argument slot in bytes.
    pub const ARG_SIZE: usize = size_of::<i64>();
    /// Byte offset of the return value field (i64).
    pub const RETURN_OFFSET: usize = ARGS_OFFSET + ARGS_COUNT * ARG_SIZE;
    pub const RETURN_SIZE: usize = size_of::<i64>();
    /// Byte offset of the errno field (i32).
    pub const ERRNO_OFFSET: usize = RETURN_OFFSET + RETURN_SIZE;
    pub const ERRNO_SIZE: usize = size_of::<u32>();
    /// Byte offset of request flags written before the PENDING publication.
    pub const REQUEST_FLAGS_OFFSET: usize = ERRNO_OFFSET + ERRNO_SIZE;
    pub const REQUEST_FLAGS_SIZE: usize = size_of::<u32>();
    /// This request entered libc through `__syscall_cp`, not a plain
    /// `__syscallN` wrapper for the same syscall number.
    pub const REQUEST_FLAG_CANCELLATION_POINT: u32 = 1 << 0;
    /// The cancellation-point request may be interrupted for pthread_cancel.
    ///
    /// A target in PTHREAD_CANCEL_DISABLE still publishes cancellation-point
    /// identity, but omits this bit so the kernel records cancellation without
    /// disturbing the already-blocked operation or resetting its deadline.
    pub const REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED: u32 = 1 << 1;
    /// The request completion is consumed by process-worker JavaScript, not
    /// the libc channel trampoline. Caught signals must remain kernel-pending
    /// until an explicit guest checkpoint can invoke the handler after the
    /// owning host transition returns.
    pub const REQUEST_FLAG_DEFER_SIGNAL_DELIVERY: u32 = 1 << 2;
    /// The guest self-marshalled this request's pointer arguments into an opaque
    /// [`crate::channel_record`] record at [`DATA_OFFSET`] (Phase 2 transport).
    ///
    /// WHY a header flag, not a data-region magic: the record magic lives in the
    /// reusable/inheritable data buffer, so a fork child or a reused per-thread
    /// channel slot can carry a stale magic from a prior process into a RAW
    /// syscall. This flag is written fresh in the channel header on every
    /// request (beside the syscall number), exactly like
    /// [`REQUEST_FLAG_CANCELLATION_POINT`], so it can never be stale. The host
    /// keys the record vs raw transport decision on this bit and carries it to
    /// the kernel as an option (`abi::serve_call::RECORD`); the kernel never
    /// infers a record from the magic. The flag on a host-raw syscall, a missing or malformed record, or
    /// a record naming a different syscall than the header is `EINVAL` to that
    /// one request.
    pub const REQUEST_FLAG_OPAQUE_RECORD: u32 = 1 << 3;
    /// Every request flag understood by this ABI epoch.
    pub const REQUEST_FLAGS_KNOWN_MASK: u32 = REQUEST_FLAG_CANCELLATION_POINT
        | REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED
        | REQUEST_FLAG_DEFER_SIGNAL_DELIVERY
        | REQUEST_FLAG_OPAQUE_RECORD;
    /// Total header size before data buffer.
    pub const HEADER_SIZE: usize = REQUEST_FLAGS_OFFSET + REQUEST_FLAGS_SIZE;
    /// Byte offset of the data buffer region.
    pub const DATA_OFFSET: usize = HEADER_SIZE;
    /// Size of the data buffer.
    pub const DATA_SIZE: usize = 65536;
    /// Minimum total size of a channel in bytes (header + 64 KiB data buffer).
    pub const MIN_CHANNEL_SIZE: usize = HEADER_SIZE + DATA_SIZE;

    // Signal delivery area — reserved at the end of the data buffer.
    // After each syscall, if a signal with a Handler disposition is pending,
    // the kernel writes delivery info here so the glue code can invoke it.
    /// Bytes populated by the kernel signal-delivery wire.
    pub const SIG_DELIVERY_SIZE: usize = kernel_scratch_wire::SIGNAL_DELIVERY_BYTES as usize;
    /// Keep the reserved tail naturally aligned even though the wire is packed.
    pub const SIG_AREA_ALIGNMENT: usize = core::mem::align_of::<u64>();
    /// Complete reserved signal area, including any trailing alignment pad.
    pub const SIG_AREA_SIZE: usize =
        (SIG_DELIVERY_SIZE + SIG_AREA_ALIGNMENT - 1) / SIG_AREA_ALIGNMENT * SIG_AREA_ALIGNMENT;
    /// Base offset of signal delivery area.
    pub const SIG_BASE: usize = DATA_OFFSET + DATA_SIZE - SIG_AREA_SIZE;
    /// Signal number to deliver (u32). 0 = no signal.
    pub const SIG_SIGNUM: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_SIGNUM_OFFSET;
    /// Handler function table index (u32).
    pub const SIG_HANDLER: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_HANDLER_OFFSET;
    /// sa_flags from sigaction (u32).
    pub const SIG_FLAGS: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_FLAGS_OFFSET;
    /// Raw `union sigval` payload bits (u64).
    ///
    /// wasm32 callers use the low 32 bits. Keeping the channel field at the
    /// widest supported pointer width lets wasm64 `sival_ptr` values survive
    /// delivery without narrowing.
    pub const SIG_SI_VALUE: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_SI_VALUE_OFFSET;
    /// Saved blocked mask before handler (u64, little-endian).
    pub const SIG_OLD_MASK: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_OLD_MASK_OFFSET;
    /// siginfo si_code (i32).
    pub const SIG_SI_CODE: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_SI_CODE_OFFSET;
    /// First siginfo union word: pid for ordinary signals, timer ID for SI_TIMER.
    pub const SIGINFO_WORD_1: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_SIGINFO_WORD_1_OFFSET;
    /// Second siginfo union word: uid for ordinary signals, overrun for SI_TIMER.
    pub const SIGINFO_WORD_2: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_SIGINFO_WORD_2_OFFSET;
    /// Alternate signal-stack pointer, or zero when no switch is needed.
    pub const SIG_ALT_SP: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_ALT_SP_OFFSET;
    /// Alternate signal-stack size.
    pub const SIG_ALT_SIZE: usize = SIG_BASE + kernel_scratch_wire::SIGNAL_ALT_SIZE_OFFSET;
}

#[cfg(test)]
mod channel_abi_tests {
    use super::{channel, kernel_scratch_wire};

    #[test]
    fn signal_delivery_wire_fits_the_reserved_channel_tail() {
        assert_eq!(channel::SYSCALL_OFFSET, channel::STATUS_SIZE);
        assert_eq!(
            channel::ARGS_OFFSET,
            channel::SYSCALL_OFFSET + channel::SYSCALL_SIZE,
        );
        assert_eq!(
            channel::RETURN_OFFSET,
            channel::ARGS_OFFSET + channel::ARGS_COUNT * channel::ARG_SIZE,
        );
        assert_eq!(
            channel::ERRNO_OFFSET,
            channel::RETURN_OFFSET + channel::RETURN_SIZE,
        );
        assert_eq!(
            channel::REQUEST_FLAGS_OFFSET,
            channel::ERRNO_OFFSET + channel::ERRNO_SIZE,
        );
        assert_eq!(
            channel::DATA_OFFSET,
            channel::REQUEST_FLAGS_OFFSET + channel::REQUEST_FLAGS_SIZE,
        );
        assert_eq!(
            channel::REQUEST_FLAGS_KNOWN_MASK,
            channel::REQUEST_FLAG_CANCELLATION_POINT
                | channel::REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED
                | channel::REQUEST_FLAG_DEFER_SIGNAL_DELIVERY
                | channel::REQUEST_FLAG_OPAQUE_RECORD,
        );
        assert_eq!(
            channel::SIG_BASE + channel::SIG_AREA_SIZE,
            channel::DATA_OFFSET + channel::DATA_SIZE,
        );
        assert_eq!(
            channel::SIG_ALT_SIZE + kernel_scratch_wire::SIGNAL_ALT_SIZE_BYTES,
            channel::SIG_BASE + channel::SIG_DELIVERY_SIZE,
        );
        assert_eq!(
            channel::SIG_DELIVERY_SIZE,
            kernel_scratch_wire::SIGNAL_DELIVERY_BYTES as usize,
        );
        assert!(channel::SIG_DELIVERY_SIZE <= channel::SIG_AREA_SIZE);
        assert_eq!(channel::SIG_AREA_SIZE - channel::SIG_DELIVERY_SIZE, 0);
        assert_eq!(channel::SIG_BASE % channel::SIG_AREA_ALIGNMENT, 0);
    }

    #[test]
    fn teardown_status_is_distinct_from_every_other_channel_status() {
        use super::ChannelStatus;

        let all = [
            ChannelStatus::Idle,
            ChannelStatus::Pending,
            ChannelStatus::Complete,
            ChannelStatus::Error,
            ChannelStatus::Teardown,
        ];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                if i != j {
                    assert_ne!(*a as u32, *b as u32, "{a:?} collides with {b:?}");
                }
            }
        }
        assert_eq!(ChannelStatus::Teardown as u32, 4);
        assert_eq!(
            ChannelStatus::from_u32(ChannelStatus::Teardown as u32),
            Some(ChannelStatus::Teardown),
        );
    }
}

/// Canonical file metadata and the kernel-host stat record.
///
/// Timestamp seconds are signed Unix times, with a nonnegative nanosecond
/// fraction. Guest encoders write the fixed program ABI explicitly. The
/// layout through `st_rdev` anchors the stat prefix in the frozen ABI 56 digest.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct WasmStat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_mode: u32,
    pub st_nlink: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    pub st_size: u64,
    pub st_atime_sec: i64,
    pub st_atime_nsec: u32,
    pub st_mtime_sec: i64,
    pub st_mtime_nsec: u32,
    pub st_ctime_sec: i64,
    pub st_ctime_nsec: u32,
    pub _pad: u32,
    /// Linux-encoded device ID for a special file, or zero.
    pub st_rdev: u64,
    /// Preferred I/O transfer size, in bytes.
    pub st_blksize: u32,
    /// Filesystem allocation in 512-byte units, or `STAT_BLOCKS_UNKNOWN`.
    pub st_blocks: u64,
}

/// Sentinel used only in the kernel-host record. statx clears STATX_BLOCKS
/// for this value. Legacy stat records have no validity mask and carry zero.
pub const STAT_BLOCKS_UNKNOWN: u64 = u64::MAX;

/// Host wire sentinel requesting the kernel's virtual I/O preference.
pub const STAT_BLKSIZE_UNKNOWN: u32 = u32::MAX;

/// Directory entry structure for the Wasm POSIX interface.
///
/// Uses `repr(C)` for a stable, predictable memory layout that can be
/// shared across the Wasm shared-memory boundary.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct WasmDirent {
    pub d_ino: u64,
    pub d_type: u32,
    pub d_namlen: u32,
}

/// flock structure for advisory record locking.
///
/// Matches musl wasm32 layout: `short l_type, short l_whence` (with padding
/// to align off_t fields to 8 bytes), `off_t l_start`, `off_t l_len`,
/// `pid_t l_pid`, plus trailing padding for 8-byte struct alignment.
///
/// Verified offsets: l_type=0, l_whence=2, l_start=8, l_len=16, l_pid=24.
/// Total size: 32 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct WasmFlock {
    pub l_type: i16,   // F_RDLCK, F_WRLCK, F_UNLCK (short)
    pub l_whence: i16, // SEEK_SET, SEEK_CUR, SEEK_END (short)
    pub _pad1: u32,    // padding to align l_start to 8 bytes
    pub l_start: i64,  // offset (off_t = long long on wasm32)
    pub l_len: i64,    // length (0 = to end of file)
    pub l_pid: u32,    // process ID (pid_t = int)
    pub _pad2: u32,    // trailing padding for struct alignment
}

/// POSIX signal constants.
pub mod signal {
    // Standard POSIX signals
    pub const SIGHUP: u32 = 1;
    pub const SIGINT: u32 = 2;
    pub const SIGQUIT: u32 = 3;
    pub const SIGILL: u32 = 4;
    pub const SIGTRAP: u32 = 5;
    pub const SIGABRT: u32 = 6;
    pub const SIGBUS: u32 = 7;
    pub const SIGFPE: u32 = 8;
    pub const SIGKILL: u32 = 9;
    pub const SIGSEGV: u32 = 11;
    pub const SIGUSR1: u32 = 10;
    pub const SIGUSR2: u32 = 12;
    pub const SIGPIPE: u32 = 13;
    pub const SIGALRM: u32 = 14;
    pub const SIGTERM: u32 = 15;
    pub const SIGCHLD: u32 = 17;
    pub const SIGCONT: u32 = 18;
    pub const SIGSTOP: u32 = 19;
    pub const SIGTSTP: u32 = 20;
    pub const SIGTTIN: u32 = 21;
    pub const SIGTTOU: u32 = 22;
    pub const SIGXCPU: u32 = 24;
    pub const SIGXFSZ: u32 = 25;
    pub const SIGWINCH: u32 = 28;

    // One past the maximum signal number (matches musl _NSIG=65).
    // Valid signals are 1..NSIG-1 (i.e. 1..64 inclusive).
    pub const NSIG: u32 = 65;

    // Signal handler special values
    pub const SIG_DFL: u32 = 0;
    pub const SIG_IGN: u32 = 1;

    // sigprocmask how values
    pub const SIG_BLOCK: u32 = 0;
    pub const SIG_UNBLOCK: u32 = 1;
    pub const SIG_SETMASK: u32 = 2;

    // sigaction sa_flags
    pub const SA_RESTART: u32 = 0x10000000;
    pub const SA_NOCLDSTOP: u32 = 1;
    pub const SA_NOCLDWAIT: u32 = 2;
    pub const SA_SIGINFO: u32 = 4;
    pub const SA_RESTORER: u32 = 0x04000000;

    // Default actions
    pub const SA_DEFAULT_TERM: u32 = 0; // Terminate
    pub const SA_DEFAULT_IGN: u32 = 1; // Ignore
    pub const SA_DEFAULT_CORE: u32 = 2; // Core dump (treated as terminate in Wasm)
    pub const SA_DEFAULT_STOP: u32 = 3; // Stop until a continue transition
    pub const SA_DEFAULT_CONT: u32 = 4; // Continue a stopped process
}

/// Resource limit constants for getrlimit/setrlimit.
pub mod rlimit {
    pub const RLIMIT_CPU: u32 = 0;
    pub const RLIMIT_FSIZE: u32 = 1;
    pub const RLIMIT_DATA: u32 = 2;
    pub const RLIMIT_STACK: u32 = 3;
    pub const RLIMIT_CORE: u32 = 4;
    pub const RLIMIT_NOFILE: u32 = 7;
    pub const RLIMIT_AS: u32 = 9;
    pub const RLIMIT_NPROC: u32 = 6;
    pub const RLIM_NLIMITS: usize = 16;
    pub const RLIM_INFINITY: u64 = u64::MAX;
}

/// getrusage who constants.
pub mod rusage {
    pub const RUSAGE_SELF: i32 = 0;
    pub const RUSAGE_CHILDREN: i32 = -1;
    /// Linux's per-thread request (musl `<sys/resource.h>`).
    pub const RUSAGE_THREAD: i32 = 1;
}

/// Process-wait event, option, result, and host-wakeup constants.
pub mod wait {
    /// A child exit event is eligible for selection.
    pub const EVENT_EXITED: u32 = 1;
    /// A child stop event is eligible for selection.
    pub const EVENT_STOPPED: u32 = 2;
    /// A child continue event is eligible for selection.
    pub const EVENT_CONTINUED: u32 = 4;

    pub const WNOHANG: u32 = 1;
    pub const WUNTRACED: u32 = 2;
    pub const WSTOPPED: u32 = WUNTRACED;
    pub const WEXITED: u32 = 4;
    pub const WCONTINUED: u32 = 8;
    pub const WNOWAIT: u32 = 0x0100_0000;

    pub const CLD_EXITED: i32 = 1;
    pub const CLD_KILLED: i32 = 2;
    pub const CLD_STOPPED: i32 = 5;
    pub const CLD_CONTINUED: i32 = 6;

    pub const PROCESS_STATE_RUNNING: i32 = 0;
    pub const PROCESS_STATE_STOPPED: i32 = 1;
    pub const PROCESS_STATE_EXITED: i32 = 2;
}

/// Fixed-width kernel/musl resource-usage wire record.
///
/// This is not musl's public `struct rusage`, whose size depends on the
/// target's `long` width. Both wasm32 and wasm64 exchange the meaningful
/// prefix as eighteen little-endian 64-bit slots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub struct WasmRusageWire {
    pub ru_utime_sec: i64,
    pub ru_utime_usec: i64,
    pub ru_stime_sec: i64,
    pub ru_stime_usec: i64,
    pub ru_maxrss: i64,
    pub ru_ixrss: i64,
    pub ru_idrss: i64,
    pub ru_isrss: i64,
    pub ru_minflt: i64,
    pub ru_majflt: i64,
    pub ru_nswap: i64,
    pub ru_inblock: i64,
    pub ru_oublock: i64,
    pub ru_msgsnd: i64,
    pub ru_msgrcv: i64,
    pub ru_nsignals: i64,
    pub ru_nvcsw: i64,
    pub ru_nivcsw: i64,
}

/// Compatibility name used by kernel-side wait/resource-usage code.
pub type KernelRusage = WasmRusageWire;

pub const WASM_RUSAGE_WIRE_SIZE: u32 = core::mem::size_of::<WasmRusageWire>() as u32;


/// Fixed host/kernel records borrowed through kernel-owned scratch.
///
/// These are representation limits, not public POSIX limits. Keeping them in
/// the shared ABI source lets Rust validate every explicit export capacity and
/// lets generated host code size the matching opaque borrow without copying
/// protocol literals across languages.
pub mod kernel_scratch_wire {
    use super::WasmFlock;
    use core::mem::size_of;

    pub const SIGNAL_WORD_BYTES: usize = size_of::<u32>();
    pub const SIGNAL_SI_VALUE_BYTES: usize = size_of::<u64>();
    pub const SIGNAL_OLD_MASK_BYTES: usize = size_of::<u64>();
    pub const SIGNAL_ALT_SP_BYTES: usize = size_of::<u64>();
    pub const SIGNAL_ALT_SIZE_BYTES: usize = size_of::<u64>();
    pub const SIGNAL_SIGNUM_OFFSET: usize = 0;
    pub const SIGNAL_HANDLER_OFFSET: usize = SIGNAL_SIGNUM_OFFSET + SIGNAL_WORD_BYTES;
    pub const SIGNAL_FLAGS_OFFSET: usize = SIGNAL_HANDLER_OFFSET + SIGNAL_WORD_BYTES;
    pub const SIGNAL_SI_VALUE_OFFSET: usize = SIGNAL_FLAGS_OFFSET + SIGNAL_WORD_BYTES;
    pub const SIGNAL_OLD_MASK_OFFSET: usize = SIGNAL_SI_VALUE_OFFSET + SIGNAL_SI_VALUE_BYTES;
    pub const SIGNAL_SI_CODE_OFFSET: usize = SIGNAL_OLD_MASK_OFFSET + SIGNAL_OLD_MASK_BYTES;
    pub const SIGNAL_SIGINFO_WORD_1_OFFSET: usize = SIGNAL_SI_CODE_OFFSET + SIGNAL_WORD_BYTES;
    pub const SIGNAL_SIGINFO_WORD_2_OFFSET: usize =
        SIGNAL_SIGINFO_WORD_1_OFFSET + SIGNAL_WORD_BYTES;
    pub const SIGNAL_ALT_SP_OFFSET: usize = SIGNAL_SIGINFO_WORD_2_OFFSET + SIGNAL_WORD_BYTES;
    pub const SIGNAL_ALT_SIZE_OFFSET: usize = SIGNAL_ALT_SP_OFFSET + SIGNAL_ALT_SP_BYTES;
    pub const SIGNAL_DELIVERY_BYTES: u32 = (SIGNAL_ALT_SIZE_OFFSET + SIGNAL_ALT_SIZE_BYTES) as u32;
    pub const FD_PAIR_BYTES: u32 = 8;
    pub const SOCKLEN_BYTES: u32 = 4;
    /// Complete generic native socket-address container accepted or produced
    /// at the syscall boundary (`struct sockaddr_storage`).
    pub const SOCKADDR_STORAGE_BYTES: u32 = 128;
    /// Offset of `sockaddr_un.sun_path` after `sa_family_t`.
    pub const SOCKADDR_UNIX_PATH_OFFSET_BYTES: u32 = 2;
    /// Native `sockaddr_un.sun_path` field capacity.
    pub const SOCKADDR_UNIX_PATH_BYTES: u32 = 108;
    /// Native AF_UNIX structure capacity.
    ///
    /// WHY: generic staging must accept a full `sockaddr_storage`, while
    /// Rust's family parser must still reject AF_UNIX names that do not fit
    /// the concrete `sockaddr_un` structure.
    pub const SOCKADDR_UNIX_BYTES: u32 =
        SOCKADDR_UNIX_PATH_OFFSET_BYTES + SOCKADDR_UNIX_PATH_BYTES;
    /// Largest value currently produced by getsockopt (`struct tcp_info`).
    pub const SOCKET_OPTION_MAX_BYTES: u32 = 232;
    /// Largest currently accepted setsockopt record (`group_source_req` on
    /// wasm64). Individual option parsers still enforce their exact layouts.
    pub const SOCKET_OPTION_INPUT_MAX_BYTES: u32 = 264;
    pub const PRCTL_NAME_BYTES: u32 = 16;
    pub const FCNTL_FLOCK_BYTES: u32 = size_of::<WasmFlock>() as u32;
    pub const SIGNAL_MASK_BYTES: u32 = size_of::<u64>() as u32;
}

#[cfg(test)]
mod wait_abi_tests {
    use super::{WasmRusageWire, WASM_RUSAGE_WIRE_SIZE};
    use core::mem::{offset_of, size_of};

    #[test]
    fn rusage_wire_layout_is_eighteen_i64_slots() {
        assert_eq!(WASM_RUSAGE_WIRE_SIZE, 144);
        assert_eq!(size_of::<WasmRusageWire>(), 144);
        assert_eq!(offset_of!(WasmRusageWire, ru_utime_sec), 0);
        assert_eq!(offset_of!(WasmRusageWire, ru_stime_sec), 16);
        assert_eq!(offset_of!(WasmRusageWire, ru_maxrss), 32);
        assert_eq!(offset_of!(WasmRusageWire, ru_nivcsw), 136);
    }

}

/// select() constants.
pub mod select {
    use super::{Errno, platform_limits::MAX_KERNEL_IO_BUDGET_BYTES};

    pub const FD_SETSIZE: usize = 1024;
    /// Size of fd_set in bytes (FD_SETSIZE / 8).
    pub const FD_SET_BYTES: usize = FD_SETSIZE / 8;

    /// The descriptor table charges at least this many bytes per heap slot.
    pub const MIN_FD_SLOT_CHARGE: usize = 16;
    pub const INLINE_FD_SLOTS: usize = 3;
    /// A bitmap can address every descriptor physically representable by the
    /// shared I/O budget, even after a process lowers its open-file limit.
    pub const MAX_NFDS: usize =
        INLINE_FD_SLOTS + MAX_KERNEL_IO_BUDGET_BYTES / MIN_FD_SLOT_CHARGE;

    /// Kernel channel slots are eight-byte-aligned for either guest word size.
    /// Keep the original slot offsets for ordinary fd_set calls.
    pub fn slot_bytes(nfds: i64) -> Result<usize, Errno> {
        let nfds = usize::try_from(nfds).map_err(|_| Errno::EINVAL)?;
        if nfds > MAX_NFDS {
            return Err(Errno::EINVAL);
        }
        Ok(FD_SET_BYTES.max(nfds.div_ceil(64) * 8))
    }
}

/// Clock ID constants for clock_gettime/clock_settime.
pub mod clock {
    pub const CLOCK_REALTIME: u32 = 0;
    pub const CLOCK_MONOTONIC: u32 = 1;
    pub const CLOCK_PROCESS_CPUTIME_ID: u32 = 2;
    pub const CLOCK_THREAD_CPUTIME_ID: u32 = 3;
    pub const CLOCK_REALTIME_COARSE: u32 = 5;
    pub const CLOCK_MONOTONIC_COARSE: u32 = 6;
    pub const CLOCK_BOOTTIME: u32 = 7;
}

/// Timespec structure for the Wasm POSIX interface.
///
/// Uses `repr(C)` for a stable, predictable memory layout that can be
/// shared across the Wasm shared-memory boundary.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct WasmTimespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// Poll file descriptor structure for the Wasm POSIX interface.
///
/// Uses `repr(C)` for a stable, predictable memory layout that can be
/// shared across the Wasm shared-memory boundary.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct WasmPollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

/// Canonical `struct epoll_event` layout used by both Kandelo musl targets.
///
/// The C ABI aligns `epoll_data_t` to eight bytes on wasm32 and wasm64, so
/// bytes 4..8 are padding. Keep this explicit: treating the record as packed
/// changes both its stride and the location of `data`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WasmEpollEvent {
    pub events: u32,
    pub _pad: u32,
    pub data: u64,
}

/// Fixed kernel-scratch header for System V message payloads.
///
/// Guest `long` is four bytes on wasm32 and eight on wasm64. The host converts
/// either native prefix to this width-independent record before invoking Rust.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WasmSysvMessageHeader {
    pub mtype: i64,
}

/// Statfs structure for the Wasm POSIX interface.
///
/// Uses `repr(C)` for a stable, predictable memory layout matching
/// musl's struct statfs on 32-bit targets.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct WasmStatfs {
    pub f_type: u32,
    pub f_bsize: u32,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: u64,
    pub f_namelen: u32,
    pub f_frsize: u32,
    pub f_flags: u32,
    pub _pad: u32,
}

#[cfg(test)]
mod native_wire_layout_tests {
    use super::{
        kernel_scratch_wire, prctl, WasmEpollEvent, WasmFlock, WasmSysvMessageHeader,
    };
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn epoll_event_layout_matches_both_kandelo_musl_targets() {
        assert_eq!(size_of::<WasmEpollEvent>(), 16);
        assert_eq!(offset_of!(WasmEpollEvent, events), 0);
        assert_eq!(offset_of!(WasmEpollEvent, _pad), 4);
        assert_eq!(offset_of!(WasmEpollEvent, data), 8);
    }

    #[test]
    fn sysv_message_header_is_one_canonical_i64() {
        assert_eq!(size_of::<WasmSysvMessageHeader>(), 8);
        assert_eq!(offset_of!(WasmSysvMessageHeader, mtype), 0);
    }

    #[test]
    fn special_scratch_contracts_derive_record_sizes_once() {
        assert_eq!(prctl::PR_SET_NAME, 15);
        assert_eq!(prctl::PR_GET_NAME, 16);
        assert_eq!(kernel_scratch_wire::PRCTL_NAME_BYTES, 16);
        assert_eq!(
            kernel_scratch_wire::FCNTL_FLOCK_BYTES,
            size_of::<WasmFlock>() as u32,
        );
        assert_eq!(
            kernel_scratch_wire::SIGNAL_MASK_BYTES,
            size_of::<u64>() as u32,
        );
    }
}

/// Process memory layout ABI metadata.
///
/// Rust owns this declaration so the structural ABI snapshot, generated host
/// bindings, and JavaScript memory allocator all change together. Any value
/// change here changes the process/user-program ABI and requires bumping
/// [`ABI_VERSION`].
pub mod process_memory {
    /// WebAssembly linear memory page size in bytes.
    pub const WASM_PAGE_SIZE: u32 = 65_536;

    /// Host policy default for process maximum memory pages. This is not a
    /// user-program promise, but generated host bindings expose it next to the
    /// layout constants so host defaults are centralized.
    pub const DEFAULT_MAX_PAGES: u32 = 16_384;

    /// Minimum initial page count used when a binary does not import more.
    pub const DEFAULT_INITIAL_PAGES: u32 = 17;

    /// Host default concurrent pthread limit when a program declares
    /// [`THREAD_SLOTS_USE_HOST_DEFAULT`]. This is intentionally an arbitrary
    /// high default to avoid surprising pthread_create failures for most
    /// programs; hosts can tune it through the kernel worker options.
    pub const DEFAULT_THREAD_SLOTS: u32 = 1024;

    /// A process-wasm declaration value meaning "use the host default".
    pub const THREAD_SLOTS_USE_HOST_DEFAULT: i32 = -1;

    /// A process-wasm declaration value meaning "allow no pthreads".
    pub const THREAD_SLOTS_NONE: i32 = 0;

    /// Export name of the process-wasm constant-return function that declares
    /// the requested concurrent pthread limit.
    pub const THREAD_SLOT_DECL_EXPORT: &str = wasm_posix_program_abi::abi::THREAD_SLOT_DECL_EXPORT;

    /// Legacy kernel MemoryManager::MMAP_BASE. Compact hosts override this
    /// per process but still expose the legacy boundary for compatibility.
    pub const LEGACY_MMAP_BASE: u32 = 0x0400_0000;

    /// Fallback initial brk when a binary does not export `__heap_base`.
    pub const FALLBACK_BRK_BASE: u32 = 0x0100_0000;

    /// Bytes kept below each fork save buffer for host-owned control metadata.
    /// The current main-module dlopen slots use at most 40 bytes; one 4 KiB
    /// prefix gives that private layout room to grow without moving the buffer.
    pub const FORK_SAVE_CONTROL_PREFIX_SIZE: u32 = 4 * 1024;

    /// Size of one fork save buffer in bytes. The control prefix and buffer
    /// together occupy exactly one dedicated 64 KiB scratch page.
    pub const FORK_SAVE_BUFFER_SIZE: u32 = WASM_PAGE_SIZE - FORK_SAVE_CONTROL_PREFIX_SIZE;

    /// The host dynamic loader's control words in the control prefix of a
    /// process main channel's fork save page, each named by its distance in
    /// bytes below the save buffer (`channel - FORK_SAVE_BUFFER_SIZE`):
    /// the lock for the list of libraries, the staged load's owner (u32 each)
    /// and the generation of that list (u64, `crate::libraries`). Fork's copy
    /// carries them to the child. The host loader owns their meaning
    /// (host/src/program/main.ts).
    pub const DLOPEN_LOCK_OFFSET_WASM32: u32 = 20;
    pub const DLOPEN_LOCK_OFFSET_WASM64: u32 = 40;
    pub const DLOPEN_OWNER_OFFSET_WASM32: u32 = 24;
    pub const DLOPEN_OWNER_OFFSET_WASM64: u32 = 36;
    pub const DLOPEN_GENERATION_OFFSET_WASM32: u32 = 32;
    pub const DLOPEN_GENERATION_OFFSET_WASM64: u32 = 48;

    /// Main-thread fork-save/scratch page, relative to `controlBasePage`.
    pub const MAIN_FORK_SAVE_PAGE: u32 = 0;

    /// Main-thread syscall channel primary page, relative to
    /// `controlBasePage`.
    pub const MAIN_CHANNEL_PRIMARY_PAGE: u32 = 1;

    /// Main-thread syscall channel spill page, relative to `controlBasePage`.
    pub const MAIN_CHANNEL_SPILL_PAGE: u32 = 2;

    /// TLS/control page, relative to a pthread slot start page.
    pub const THREAD_SLOT_TLS_PAGE: u32 = 0;

    /// Fork-save/scratch page, relative to a pthread slot start page.
    pub const THREAD_SLOT_FORK_SAVE_PAGE: u32 = 1;

    /// Syscall channel primary page, relative to a pthread slot start page.
    pub const THREAD_SLOT_CHANNEL_PRIMARY_PAGE: u32 = 2;

    /// Syscall channel spill page, relative to a pthread slot start page.
    pub const THREAD_SLOT_CHANNEL_SPILL_PAGE: u32 = 3;

    /// Pages reserved for one pthread control slot.
    pub const PAGES_PER_THREAD_SLOT: u32 = 4;
}

/// ABI-surface constants captured by the structural ABI snapshot.
///
/// Any addition, removal, or value change in this module is, by definition,
/// an ABI change and requires bumping [`ABI_VERSION`].
pub mod abi {
    pub use wasm_posix_program_abi::abi::*;

    /// Engine observations with enough information to describe a failed indirect call.
    /// A zero trap on `kernel_mark_process_failed` carries only the cause.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    #[repr(u32)]
    pub enum WasmIndirectCallTrap {
        SignatureMismatch = 1,
        NullOrSignatureMismatch = 2,
    }

    /// What it means that a thread has left its program
    /// (`kernel_worker_left`, `runtime_core::worker_left`).
    pub mod worker_left {
        /// Nothing: the thread or its process had ended before.
        pub const EXPECTED: i32 = 0;
        /// The thread never ran. The `clone` that made it fails.
        pub const DID_NOT_START: i32 = 1;
        /// The program failed, and its process ends.
        pub const FAILED: i32 = 2;
    }

    /// What the host observed when a process ended without the kernel seeing
    /// it exit: its Worker could not start, its engine trapped, or the host
    /// itself had to end it. The host reports the observation to
    /// `kernel_mark_process_failed`; the kernel decides which signal the
    /// process dies of (`runtime_core::host_process_failure`).
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    #[repr(u32)]
    pub enum HostProcessFailure {
        /// The host could not construct or start the process's Worker: the
        /// constructor threw, or the engine refused to deliver its start
        /// message (for example Chromium's `DataCloneError` when it is out
        /// of memory). No guest instruction of the image ran.
        WorkerStartRefused = 1,
        /// The Worker started but its image failed before guest code could
        /// run, such as a fork child whose replay never became ready.
        WorkerStartupFailed = 2,
        /// The Worker ended, or reported an error, that the host cannot
        /// attribute to a classified engine trap.
        WorkerLost = 3,
        /// The engine reported an out-of-bounds memory or table access, or
        /// exhausted the call stack.
        MemoryFault = 4,
        /// The engine reported an integer division by zero or overflow.
        ArithmeticTrap = 5,
        /// The engine reported `unreachable` or a failed indirect call.
        IllegalInstruction = 6,
        /// The host contained an address space a vfork child and its
        /// parent shared after their teardown became ambiguous.
        AddressSpaceContained = 7,
        /// An exec failed after its commit point, so the old image is gone
        /// and the new one cannot run.
        ExecTransitionFailed = 8,
        /// A host/kernel protocol invariant failed for this process.
        ProtocolFailure = 9,
        /// The host ends the process because its machine is being torn down.
        HostTeardown = 10,
    }

    impl HostProcessFailure {
        /// Every cause, in wire order, for generated bindings and tests.
        pub const ALL: [HostProcessFailure; 10] = [
            HostProcessFailure::WorkerStartRefused,
            HostProcessFailure::WorkerStartupFailed,
            HostProcessFailure::WorkerLost,
            HostProcessFailure::MemoryFault,
            HostProcessFailure::ArithmeticTrap,
            HostProcessFailure::IllegalInstruction,
            HostProcessFailure::AddressSpaceContained,
            HostProcessFailure::ExecTransitionFailed,
            HostProcessFailure::ProtocolFailure,
            HostProcessFailure::HostTeardown,
        ];

        /// Decode a wire value; `None` for a value no cause has.
        pub const fn from_u32(value: u32) -> Option<Self> {
            if value == 0 || value as usize > Self::ALL.len() {
                return None;
            }
            Some(Self::ALL[value as usize - 1])
        }

        /// The camelCase name the generated TypeScript bindings use.
        pub const fn binding_name(self) -> &'static str {
            match self {
                Self::WorkerStartRefused => "workerStartRefused",
                Self::WorkerStartupFailed => "workerStartupFailed",
                Self::WorkerLost => "workerLost",
                Self::MemoryFault => "memoryFault",
                Self::ArithmeticTrap => "arithmeticTrap",
                Self::IllegalInstruction => "illegalInstruction",
                Self::AddressSpaceContained => "addressSpaceContained",
                Self::ExecTransitionFailed => "execTransitionFailed",
                Self::ProtocolFailure => "protocolFailure",
                Self::HostTeardown => "hostTeardown",
            }
        }
    }

    /// Patterns (applied as prefix match) for kernel-wasm exports that
    /// are implementation details of the toolchain, not part of the
    /// host/kernel ABI. The snapshot excludes any export whose name
    /// starts with one of these.
    ///
    /// Adding or removing a pattern is itself an ABI-relevant change —
    /// it affects what the snapshot tracks. The check will flag it.
    pub const EXPORT_DENY_PREFIXES: &[&str] = &[
        "__wasm_call_",
        "__wasm_init_",
        "__wasm_apply_",
        "__llvm_",
        // LLD/wasm-ld emits __tls_align / __tls_base / __tls_size as a
        // side-effect of TLS-aware codegen. Whether they appear depends
        // on the toolchain version (newer nightlies optimise them away
        // when no kernel-internal code references them externally), and
        // nothing in the host runtime reads them from the kernel module
        // (host/src/program/main.ts reads __tls_base only from user-program
        // instances). Filtering them keeps the snapshot stable across
        // toolchain churn.
        "__tls_",
    ];

    /// Exact-name variant of [`EXPORT_DENY_PREFIXES`] — exports we
    /// never track regardless of toolchain tweaks.
    pub const EXPORT_DENY_EXACT: &[&str] = &[
        "__dso_handle",
        "__data_end",
        "__heap_base",
        "__heap_end",
        "__memory_base",
        "__table_base",
        "__global_base",
    ];

    /// Prefix patterns for exports whose *value* is part of the ABI,
    /// not just their type. The snapshot captures the initial value of
    /// matching immutable globals.
    ///
    /// Today this is just `__abi_*`. The convention: anything that
    /// declares "this value is the contract" gets an `__abi_` prefix
    /// and is tracked for value-identity. Everything else is tracked
    /// for existence + type, because its value is linker- or
    /// runtime-determined and would churn without encoding real ABI
    /// changes.
    pub const ABI_VALUE_CAPTURE_PREFIXES: &[&str] = &["__abi_"];

    /// Binary manifest exported by the kernel so host adapters can validate the
    /// boot-time host/kernel contract from Rust-owned metadata.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct HostAdapterManifest {
        pub magic: u32,
        pub manifest_version: u16,
        pub manifest_size: u16,
        pub abi_version: u32,
        pub required_host_adapter_version: u32,
        pub required_worker_features: u32,
        pub optional_kernel_features: u32,
        pub channel_header_size: u32,
        pub channel_data_offset: u32,
        pub channel_data_size: u32,
        pub channel_min_size: u32,
    }

    pub const HOST_ADAPTER_MANIFEST_MAGIC: u32 = 0x4d4b_5057; // "WPKM", little-endian.
    pub const HOST_ADAPTER_MANIFEST_VERSION: u16 = 1;
    /// The kernel-host version: the compatibility epoch between the kernel Wasm
    /// and the host runtime, which are built from one tree and ship together.
    ///
    /// WHY separate from `ABI_VERSION`: programs carry `ABI_VERSION` and the
    /// program digest, so bumping it rebuilds every program. A change no
    /// program can observe -- a new or changed kernel export or kernel host
    /// import, a kernel-host wire format, host-adapter metadata -- bumps this
    /// instead when it is incompatible. The kernel records it in its manifest
    /// and the host refuses any other value, so a stale kernel/host pairing
    /// fails at boot rather than misbehaving.
    ///
    /// 1: the host accepted any kernel requiring at most its own version.
    /// 2: the check is exact, and this version (not `ABI_VERSION`) is the
    ///    epoch for kernel-host-only changes (ABI 55).
    /// 3: graphics sessions, thread-current ownership, acknowledged surfaces,
    ///    and exact DRM file/grant identities across kernel-host imports.
    /// 4: main's initial-process launch and persistent-storage interfaces,
    ///    combined with the unpublished graphics contracts above.
    /// 5: persistent-journal writers wait for compaction instead of failing
    ///    with ENOSPC at the journal tail bound.
    /// 6: the kernel message ring raised the kernel Wasm's own `env.memory`
    ///    minimum from 19 pages to 21, and the kernel serves the `kandelo.klog.v1`
    ///    program extension through `extension_requests::KLOG_V1` and its
    ///    descriptor in `host_abi::EXTENSION_REQUEST_DESCRIPTORS`.
    /// 7: bounded entropy continuations, process-range validation, and private
    ///    guest-address I/O transport.
    /// 8–37: opt-in memory-group ownership and execution (feature branch).
    /// 38: length-derived select bitmap slots above FD_SETSIZE.
    /// 39: direct shared-group page-table scanning.
    /// 40: integrate kernel-owned epoll waits with those group contracts.
    /// 41: carry the engine-observed indirect-call trap in a signal exit.
    /// 42: publish a kernel-owned transfer bound for the deferred byte import.
    /// 43: detach fragmented SysV attachments through the ordinary channel.
    /// 44: register and transport the negotiated process-shared POSIX requests.
    /// 45: publish the admitted executable's content identity.
    /// 46: resolve deferred asset URLs while writing a portable disk image.
    /// 47: carry guest peer credentials on external TCP connection requests.
    /// 48: transport the kandelo.stack-fault.v1 synchronous SIGSEGV request.
    /// 49: develop's 48 combined with the Rust GPU branch's kgpu contracts.
    ///    That branch numbered them 42 and 43 before merging develop's 42,
    ///    then 44 before merging develop's 43-47, then 48 before merging
    ///    develop's 48; none of those branch-only numbers was released, and
    ///    42-48 keep develop's meanings. Develop's `PSYNC_V1` kept request
    ///    602 and `STACK_FAULT_V1` request 603, so the branch's requests
    ///    moved above them (kgpu.v1 604, kgpu.v2 605, grouped side module
    ///    606). The contracts:
    ///    the kgpu.v1 extension request, plus the kgpu host adapter
    ///    boundary: the `host_kgpu_kick` import and the `kernel_kgpu_drain`,
    ///    `kernel_kgpu_complete`, `kernel_kgpu_set_renderer`,
    ///    `kernel_kgpu_reset` and `kernel_device_pinned_frames` exports;
    ///    kgpu kernel-executor protocol 2 (`kgpu::KGPU_PROTOCOL_VERSION`):
    ///    32-byte submission headers with an inline payload, 16-byte buffer
    ///    entries naming a BO, 32-byte completions with `aux` and `time_us`,
    ///    and the BO, display and vblank record kinds; submits retire on
    ///    GPU completion; the GPU worker never writes guest memory, and
    ///    each completion's `aux` counts the readbacks the kernel worker
    ///    writes first; the kgpu.v2 extension request (605) and its
    ///    descriptor; and `kernel_kgpu_reset` answers the restart delay in
    ///    ms, or -1 to stay down; the `kernel_kgpu_watchdog` export (the
    ///    GPU hang watchdog, ruling F17); the `kernel_kgpu_set_display` export
    ///    (kgpu display machines, kgpu BOs), and BO records whose payloads
    ///    are `kgpu::BoCreatePayload` and `kgpu::BoDestroyPayload`; display
    ///    records whose payloads are `kgpu::DisplayOp`, whose seqno is the
    ///    kernel's display sequence, and which `Vblank` completions (CRTC,
    ///    highest applied sequence, age in `time_us`) answer, on a display
    ///    machine instead of the `host_kms_*` presenter imports; and the
    ///    `kernel_kgpu_executor_ready` and `kernel_kms_crtc_scanning`
    ///    exports (Rust GPU slices 1-5); and, while a restart is
    ///    outstanding, `kernel_kgpu_watchdog` watches it, answering -2 once
    ///    it did not serve within the kernel's bound (slice 7 ruling T1);
    ///    and the connector's preferred mode is the kernel's: the host
    ///    reports its display through the `kernel_kms_report_display`
    ///    export, which replaces the `host_kms_mode_info` and
    ///    `host_kms_connector_mm` imports (slice 7 review I2); and
    ///    extension request 606 (`GROUPED_SIDE_MODULE_V1`) and its
    ///    descriptor, with which a grouped `dlopen` has the kernel admit a
    ///    side module's translated variant (slice 7 Task 9 review I1).
    /// 50: the Rust GPU switch. The kernel no longer imports the old GL
    ///    stack's host renderer: every `host_gl_*` import and
    ///    `host_gbm_gpu_bo_create` are gone, and the kernel answers the old
    ///    stack's requests with `ENODEV` itself (`dri::old_gl`). The old
    ///    presenter's `host_kms_addfb`, `host_kms_rmfb`, `host_kms_set_fb`
    ///    and `host_kms_set_gamma` imports, the ordinary-process
    ///    `host_gbm_bo_bind` import, and the `kernel_kms_cursor_*` and
    ///    `kernel_dri_fence_host_*` exports are gone: every machine is a
    ///    kgpu display machine. The `host_gbm_bo_create`,
    ///    `host_gbm_bo_destroy`, `host_gbm_bo_bind_group` and
    ///    `host_gbm_bo_unbind` imports are gone too: a dumb BO's storage
    ///    is its memory-group object, so the host keeps no BO record. Extension request 604 (`kandelo.kgpu.v1`)
    ///    and its descriptor are retired and the number is never reused;
    ///    `kandelo.kgpu.v2` (605) is the only GPU interface. A channel
    ///    result may carry `wait_completion_wire::FINAL_EAGAIN_ERRNO`, an
    ///    `EAGAIN` the host completes instead of retrying
    ///    (`KGPU_SUBMIT_NONBLOCK`).
    /// 51: the host resolves deferred resources into bytes; the kernel owns
    ///     their storage, checking and readiness (`host_resolve_resource`,
    ///     `kernel_resolve_*`, `host_kernel_wake`, `kernel_background_step`).
    /// 52: select dispatch while capturing a fresh grouped syscall request and return an executed scalar result.
    /// 53: the host reports each live task's estimated CPU time
    ///     (`host_task_cpu_time`).
    /// 54: host stat and inspection records carry preferred I/O size and allocated blocks.
    /// 55: Rust classifies ordinary fork launch failures reported by the host.
    /// 56: the host reports a transport-observed TCP reset
    ///     (`kernel_report_tcp_peer_reset`).
    /// 57: the kernel looks up a run of names on a host mount in one call
    ///     (`host_lstat_components`).
    /// 58: the kernel owns memory groups. Extension request 607
    ///     (`kandelo.memgroup.v1`) and its descriptor let a guest create,
    ///     open, select, inspect and stop a group. The host provisions one
    ///     machine budget in bytes with its platform facts
    ///     (`kernel_memory_group_configure_machine`) and no longer chooses a
    ///     launch's group: it asks `kernel_memory_group_launch_target` and
    ///     `kernel_exec_target_backend`, binds a grouped build with
    ///     `kernel_launch_exec_target_bind_image`, and has the kernel create
    ///     a backing with `kernel_memory_group_storage_ensure`
    ///     (`kernel_memory_group_storage_resource` names it). A root the
    ///     host launches gets its group through
    ///     `kernel_memory_group_launch_create` and
    ///     `kernel_memory_group_launch_join`, and `kernel_memory_group_next`
    ///     enumerates the ledger. The GPU device serves the one group
    ///     created with the GPU attribute: `kernel_memory_group_serves_gpu`
    ///     names it, and `kernel_kgpu_reset` answers -3 when no group has
    ///     the GPU, so the host runs no GPU worker until one does. The
    ///     host-selected `kernel_initial_group_exec_target_admit` and
    ///     `kernel_group_exec_target_bind_image` are gone, and so are the
    ///     exports with which a host made and ended a group itself:
    ///     `kernel_memory_group_configure`, `_create`, `_seal`, `_remove`,
    ///     `_storage_create`, `_storage_drop` and `_storage_sweep`.
    /// 59: the kernel decides what a request from an image exec replaced
    ///     means (`kernel_image_request`). The host delivers every request
    ///     it observes on such an image's channels, including ones
    ///     published after the commit, until that image's Workers stop.
    /// 60: the kernel records the syscall trace and each process's recent
    ///     syscalls (`kernel_trace_syscall`, `kernel_syscall_trace_set`,
    ///     `kernel_syscall_trace_drain`, `kernel_syscall_history`,
    ///     `kernel_syscall_history_forget`); the host no longer formats them.
    /// 61: the kernel carries the wasm32 syscall submit module
    ///     (`kernel_syscall_submit_module32_ptr` and `_len`), which the host
    ///     instantiates on each program's memory to supply its
    ///     `kandelo.syscall-submit.v1` import.
    /// 62: the host reports why a process ended without the kernel seeing
    ///     it exit (`kernel_mark_process_failed` with a
    ///     `HostProcessFailure` cause) and the kernel decides the signal;
    ///     `kernel_mark_process_signaled`, which took a host-chosen signal,
    ///     is gone.
    /// 63: a grouped capture command for a request that outlived its
    ///     image (its process ended and the image's storage stopped) is
    ///     acknowledged without a call, as TERMINAL already answered it,
    ///     instead of refused with ESRCH.
    /// 64: the host offers `kandelo.syscall-submit.v2`, whose programs end
    ///     a caught handler with a rt_sigreturn that restores the mask and
    ///     decides SA_RESTART in the kernel. The host reports restart
    ///     suppression for a delivered signal to the kernel
    ///     (`kernel_signal_suppress_restart`).
    /// 65: the in-thread kernel's lock waits are bounded and import the
    ///     host's heap safepoint (`host_heap_safepoint`), and the kernel
    ///     Worker takes the kernel lock blocking: `kernel_direct_bkl_try_enter`
    ///     is gone.
    /// 66: the kernel also carries the memory64 syscall submit module
    ///     (`kernel_syscall_submit_module64_ptr` and `_len`), which the host
    ///     instantiates on each wasm64 program's memory in place of its
    ///     JavaScript implementation.
    /// 67: the kernel carries the wasm32 fork resume generator
    ///     (`kernel_fork_resume_module32_ptr` and `_len`), which the host's
    ///     generator Worker instantiates to resume on-demand fork programs.
    /// 68: `kernel_rootfs_mkdir_parents` is removed; the browser writes its
    ///     TLS root only into an image's existing `/etc/ssl/certs`.
    /// 69: the kernel notifies the PCM transport's `state` word whenever it
    ///     changes it, and hosts wait on that word instead of polling the
    ///     transport while no audio plays.
    /// 70: the generator resumes guest-local continuations one function at a
    ///     time, and its code imports a tag for the host's own exceptions.
    /// 71: the kernel keeps anonymous `MAP_SHARED` regions coherent
    ///     (`kernel_shared_mapping_anonymous_track`); the host only registers
    ///     them and no longer holds their bytes.
    /// 72: the kernel carries the retirement checks rewriter
    ///     (`kernel_retirement_checks_module32_ptr` and `_len`), and the host
    ///     stores each channel's address in its retirement word
    ///     (`crate::retirement`), which the checks read, and clears it when
    ///     it retires the thread.
    /// 73: the generator reads the resume map flag that says a side module's
    ///     continuations can suspend in the main program's storage
    ///     (`WPK_FORK_RESUME_MAP_FLAG_LIBRARY_CONTINUATIONS`).
    /// 74: the host ends a thread's sleep in an in-thread call when it ends the
    ///     process (`kernel_direct_teardown_task`), in place of the unused
    ///     `kernel_direct_wake_process`.
    /// 75: `kernel_rootfs_export_image` writes the root filesystem as a KIFS
    ///     v3 volume and replaces the four exports that streamed or compacted
    ///     it; `kernel_rootfs_install_image` makes a disk of a KIFS v3 image.
    /// 76: `kernel_rootfs_install_image` also converts an older image and
    ///     accepts storage that already holds a KIFS v3 one;
    ///     `kernel_rootfs_prepare_directory` gives a directory an owner.
    /// 77: `kernel_rootfs_export_image` and `kernel_rootfs_install_image` no
    ///     longer read the contents of every file to check them.
    /// 78: `kernel_overlay_activation_codec` operation 32 says whether no
    ///     install of a saved computer's disk ever finished.
    /// 79: the kernel decides how a program ends: the host reports what it
    ///     saw and performs what `kernel_program_report` answers
    ///     (`crate::program_control`).
    /// 80: the kernel reads and checks what `execve` and `execveat` ask for
    ///     (`kernel_exec_request_begin`).
    /// 81: the kernel finds and reads the program an exec request asks for,
    ///     a script's interpreter included (`kernel_exec_request_resolve`).
    /// 82: `kernel_exec_request_resolve` also judges the fork-instrumentation
    ///     contract.
    /// 83: the kernel hands out the memory each thread gets
    ///     (`kernel_give_back_thread_slot`).
    /// 84: the kernel reads and checks what `clone` asks for, and undoes a
    ///     thread that could not be started (`kernel_thread_create`).
    /// 85: the kernel reads what a program needs of its process's memory and
    ///     lays it out (`kernel_exec_target_layout`).
    /// 86: the kernel decides when a program gets memory
    ///     (`crate::program_control`, `MEMORY_WANTED`).
    /// 87: the kernel grows, clears and moves within a process's memory before
    ///     it hands out addresses (`host_proc_grow_memory`).
    /// 88: the kernel fills private file mappings, attaches SysV segments and
    ///     makes thread slots ready itself.
    /// 89: the kernel runs `posix_spawn` (`kernel_launch_spawn`): it finds the
    ///     program, says what a host has to do, and answers the caller.
    /// 90: the kernel runs `execve`, `execveat` and the first program of a
    ///     process in the same way (`kernel_launch_exec`,
    ///     `kernel_launch_first`).
    /// 91: the kernel runs `fork` and `vfork` (`kernel_launch_fork`), and
    ///     decides when a `vfork` parent goes on.
    /// 92: the kernel holds the threads of a stopped process
    ///     (`kernel_hold_if_stopped`).
    /// 94: the generator reads version 7 of the resume map, which the host
    ///     admits through `program_extensions::resume_map_v1`.
    /// 95: a program that needs more memory than is free waits for the ones
    ///     that are ending; the host says when `RELEASE_MEMORY` was done
    ///     (`crate::program_control`, `MEMORY_RELEASED`).
    /// 96: the kernel built with Rust 1.102 imports a memory of 36 pages or
    ///     more, not 37.
    /// 103: the kernel owns the position of every host file; `host_append` is the
    ///     host's own append and reports only how much it wrote.
    /// 104: the kernel keeps the mode, owner and times guests give host files
    ///     (`kernel_set_mount_root_attributes`).
    /// 105: no host resolves a guest path; the kernel refuses `rename` and `link`
    ///     between mounts.
    /// 106: the kernel checks an image's digest and caches what it reads of the
    ///     image (`kernel_rootfs_check_image`).
    /// 107: the kernel owns the list of mounts
    ///     (`kernel_rootfs_set_foreign_mount_roots`).
    /// 108: the kernel decides how often to fetch a deferred file and how long to
    ///     wait (`host_kernel_alarm`).
    /// 109: the kernel decides which files are a saved computer's disk and in what
    ///     order they change (`disk_contract`).
    /// 110: the kernel handles the older journals of saved computers too; storage
    ///     slots are gone.
    /// 111: the image module checks saved computers itself;
    ///     `kernel_overlay_activation_codec` is gone.
    /// 112: the kernel no longer reads images and disks from before KIFS v3
    ///     (`DONE_OLDER_FORMAT`).
    /// 113: a host cannot mount a bare volume file any more.
    /// 114: `host_net_close` says whether to reset the connection, and
    ///     `kernel_tcp_connection_owner_reset` says it of an accepted one.
    /// 115: a program in a memory group starts and ends like any other; its
    ///     memory is a place in the group's (`kernel_group_place_reserve`,
    ///     `_open`, `_stop`, `_release`).
    /// 116: a child that a program in a memory group forks starts like any
    ///     other. The group operation only makes it and copies its pages.
    /// 117: a thread in a memory group starts and ends like any other; hosts
    ///     give every slot back and say how sure they are
    ///     (`kernel_give_back_thread_slot`).
    /// 118: a Worker makes sure that the engine's stack has room for the kernel
    ///     before it attaches (`kernel_direct_reserve_stack`).
    /// 125: the kernel keeps every shared mapping, those of files in host
    ///     directories included, inside the calls it already gets: it hears
    ///     which process a call was answered for
    ///     (`kernel_settle_wakeup_events`) and when a host lets go of one
    ///     (`kernel_process_detached`). Of the exports for shared mappings only
    ///     `kernel_shared_mapping_inherit` is left.
    /// 126: the kernel empties a full redo journal inside the write that needs
    ///     the room; `kernel_rootfs_take_compaction_request` is gone.
    /// 127: a program's Worker runs its side of fork in its own kernel instance
    ///     (`kernel_fork_core_*`, `host_proc_map`, `host_proc_unmap`): so far
    ///     the changed table pages and copying tables to other threads.
    /// 128: and the fork itself: its frames, their order, its records and steps.
    /// 129: a call that transfers data waits in the kernel, whatever it
    ///     transfers to and whichever thread makes it
    ///     (`kernel_handle_guest_call`).
    /// 130: connections, copies between descriptors, message queues and
    ///     semaphores wait in the kernel, too.
    /// 131: `poll` and `select` wait in the kernel, too, and the host keeps no
    ///     timeout (`kernel_wait_deadline_*` are gone).
    /// 132: the kernel keeps the timers of processes (`host_set_alarm` and
    ///     `host_set_posix_timer` are gone).
    /// 133: the kernel reads the arguments of every call from the program, and
    ///     a host makes no call again (`kernel_blocking_retry_*` and
    ///     `kernel_transfer_*` are gone).
    /// 134: a long read of random bytes goes on in the kernel by itself
    ///     (`kernel_entropy_read_*` are gone).
    /// 135: one entry serves a program's request (`kernel_serve_call`).
    /// 136: the kernel keeps the CPU time of threads (`host_task_cpu_time` is
    ///     gone) and reads its own clock without pointers (`host_monotonic_ns`).
    /// 137: the kernel carries the gateway that answers a browser machine's
    ///     internet connections (`kernel_net_gateway_module32_ptr` and `_len`).
    /// 138: that gateway speaks TLS too, and asks for random bytes.
    /// 139: the kernel carries the host's requests to a server in the machine
    ///     (`kernel_host_request_*`).
    /// 140: the kernel has the machine's network session (`kernel_session_*`,
    ///     `kernel_link_*`).
    /// 141: the kernel checks the image of a new saved computer without loading
    ///     it (`kernel_disk_check_image`).
    /// 142: the kernel asks whether a saved computer's disk has room to grow and
    ///     says when it gets short (`host_disk_room`, `host_disk_storage`).
    /// 143: the kernel moves the data of connections with the host itself
    ///     (`kernel_net_accept`, `kernel_net_changed`), and their pipes say
    ///     whether they are ready.
    /// 144: the listening sockets are the only record of the ports that are
    ///     open on the computer (`host_net_port`).
    /// 145: the embedder's connections to servers here are like all others.
    /// 150: requests to read files are records (`kernel_machine_request`).
    /// 155: the kernel carries the module that makes the calls of WASI programs
    ///     (`kernel_wasi_module32_ptr` and `_len`).
    /// 156: calls that change the memory of a group wait in the kernel
    ///     (`host_group_memory_wait`, `kernel_group_memory_woken`).
    /// 157: so do `fork` and `clone` there (`FLAG_LAUNCH`, `CREATE_WAITS`).
    ///     `kernel_group_operation` is gone.
    /// 158: the owner of a computer can have failed downloads tried again
    ///     (`KIND_RETRY_DOWNLOADS`), and can read without that.
    /// 159: requests to change files and to hear of changes are records too,
    ///     and the host can end a request (`kernel_machine_request_end`).
    /// 160: the kernel carries the reader of Wasm files (`crate::wasm_reader`,
    ///     `kernel_wasm_reader_module32_ptr` and `_len`), and compares a
    ///     program's ABI contract with its own (`kernel_set_program_contract`).
    /// 161: that reader answers about shared libraries, too (`wr_library`).
    /// 162: an in-thread kernel opens, reads, writes and closes files in host
    ///     directories through its own Worker's imports, by handles that every
    ///     Worker knows (`direct_entry::HOST_FILES_OF_PROGRAMS`).
    /// 163: and creates, truncates, renames, links and removes them, and
    ///     changes their attributes.
    /// 164: a port of the computer can be open to the computer itself only
    ///     (`host_net_port`).
    /// 165: the kernel alone checks addresses, lengths and scalar arguments.
    /// 166: requests to look at processes, to send one a signal, and for the
    ///     trace and the counts of system calls are records too.
    /// 167: so are standard input for a program, and what is typed on its
    ///     terminal. The kernel says when there is room for more.
    /// 168: the references of a fork are Rust too. The host adds, defines and
    ///     loads them (`kernel_fork_core_add_reference` and those after it) and
    ///     does the steps that make them again.
    /// 169: the reader of Wasm files also says which libraries a program may load.
    /// 170: so are events at the owner's keyboard and pointer, the size of the
    ///     display, and text for and from the clipboard.
    /// 171: the kernel finds the libraries that a program was linked against
    ///     (`kernel_exec_linked_libraries`), and the reader of Wasm files no
    ///     longer says which they are.
    /// 172: the kernel asks the host for the machine's memory and load
    ///     (`host_machine_usage`). `kernel_set_machine_usage` is gone.
    /// 173: the kernel writes `klogctl()`'s buffer itself.
    /// 174: the kernel serves `pthread_cancel` (`serve_call::CANCEL_WAKES`).
    ///     `kernel_direct_cancel_task` is gone.
    /// 175: the kernel says what the end of a thread's Worker means
    ///     (`kernel_worker_left`).
    /// 176: requests of the exchange are records too, and the kernel starts its
    ///     agent itself (`kernel_exchange_activate` and 15 others are gone).
    /// 177: the reader of Wasm files also names the frames of a captured stack
    ///     (`wr_stack`).
    /// 178: the host says all it knows before the first program in one record
    ///     (`computer_start_wire`, `kernel_start`), and 16 functions that did so
    ///     are gone. The kernel says in words why a computer does not start.
    /// 179: a process gets the memory of its next program with one call
    ///     (`kernel_program_take_memory`).
    /// 180: the kernel keeps the list of the libraries that a process has loaded
    ///     (`crate::libraries`, `extension_requests::LIBRARIES`).
    /// 181: the kernel takes a program's request from its channel and answers it
    ///     there (`kernel_channel_request`), and logs calls itself.
    /// 182: the kernel has no list of an image's files in memory
    ///     (`kernel_rootfs_export_tree` is gone).
    /// 183: the owner of the machine starts a program with one request
    ///     (`KIND_RUN_PROGRAM`), and nine functions that did so are gone.
    /// 184: `kernel_start` opens the disk of a saved computer, too. It returns 1
    ///     then, and `host_disk_done` says how that ended, in words.
    /// 185: a mount can be read-only.
    /// 186: the kernel decides when it writes a saved computer's disk
    ///     (`kernel_disk_maintain` is gone).
    /// 187: the addresses of files that are still to be fetched are the answer
    ///     to a request (`kernel_rootfs_lazy_resource_limits` is gone).
    /// 188: a program's arguments and environment come only with its launch;
    ///     `kernel_process_metadata_begin`, `_stage`, `_commit` and `_cancel` are
    ///     gone.
    /// 189: the kernel answers programs of memory groups in their channels, too.
    ///     `kernel_group_completion` and `kernel_image_request` are gone.
    /// 190: the listing of a directory says which entries the computer changed
    ///     (`KIND_LIST_DIRECTORY`).
    /// 191: `kernel_settle` says what is left for the host. The records about what
    ///     became ready are gone (`kernel_drain_wakeup_events`).
    /// 192: `kernel_channel_retire` looks itself at what a thread does, and has the
    ///     host close an idle channel (`host_close_channel`).
    /// 193: the host's own requests have numbers of their own
    ///     (`machine_request_wire::FIRST_HOST_REQUEST`).
    /// 194: a thread of a replaced program may ask once more after it was told to
    ///     leave (`channel_request::LISTEN`).
    /// 195: the kernel alone serves requests: `kernel_serve_call` and
    ///     `kernel_hold_if_stopped` are gone.
    /// 196: `clone` makes its thread by itself. The host starts it and says how that
    ///     went (`kernel_clone_done`).
    /// 197: the kernel knows by itself whether a thread's `clone` still waits
    ///     (`kernel_worker_left`), and reaps the programs of the machine's owner. It
    ///     reaps those of a job with one call (`kernel_reap_job`).
    /// 198: a notice says when a terminal has output (`KIND_TERMINAL`).
    /// 199: the kernel keeps the timer with which a program interrupts itself
    ///     (`kernel_set_interrupt_timer`).
    /// 200: one call stops all memory groups (`kernel_memory_groups_stop`). What
    ///     told their protocol and the resource of one's memory is gone.
    /// 201: the kernel knows how much the exchange may hold
    ///     (`computer_start_wire::EXCHANGE_BYTES` is gone).
    /// 202: the owner of a machine no longer says where a program's memory for
    ///     mappings ends (`run_program::MAPPINGS_END_OFFSET` is gone).
    /// 203: the kernel knows the machine's own link and which names can exist.
    ///     The host says at the start whether it leads out (`WAY_OUT`) and takes
    ///     datagrams (`WAY_OUT_TAKES_UDP`); `host_network_interface` and
    ///     `host_udp_source_address` are gone, and `host_udp_bind` takes no
    ///     address.
    /// 204: the lock word of the area in which a Worker attaches to the kernel
    ///     holds that Worker's owner id.
    /// 205: the kernel says who owns the display and when what a host shows of
    ///     it changed (`host_kms_set_master` and `host_kms_drop_master` are
    ///     gone).
    /// 206: a request waits for the end of all sound (`KIND_SOUND_END`).
    /// 207: `kernel_program_take_memory` tells a reaped process (`REAPED`) from
    ///     one that never was.
    /// 208: `run_program` names a program's supplementary groups.
    /// 209: exec starts the new program with `START` only when the old one is
    ///     gone. `REPLACE` comes first, and `STOPPED` is gone.
    /// 210: the owner can close a program's terminal (`KIND_CLOSE_TERMINAL`).
    /// 211: a port belongs to its socket. The host knows a datagram port by one
    ///     number for the machine, and `kernel_inject_datagram` has no process.
    /// 212: the kernel says of a program that had to be ended whether its
    ///     threads made no more calls (`program_control::outcome`).
    /// 213: a program can hand out its functions by index, and its resume map
    ///     then lists none (`program_extensions::fork_functions_v1`).
    /// 214: the start record says how many processes and threads may live at
    ///     once (`MOST_TASKS`).
    /// 215: a program can poll for signals while it computes
    ///     (`program_extensions::signal_poll_v1`). The kernel writes the poll
    ///     word after the retirement word, and the host clears both for a new
    ///     thread.
    pub const HOST_ADAPTER_VERSION: u32 = 215;
    pub const HOST_ADAPTER_MANIFEST_SIZE: u16 = core::mem::size_of::<HostAdapterManifest>() as u16;

    pub const HOST_FEATURE_SHARED_ARRAY_BUFFER: u32 = 1 << 0;
    pub const HOST_FEATURE_ATOMICS_WAIT: u32 = 1 << 1;
    pub const HOST_FEATURE_ATOMICS_WAIT_ASYNC: u32 = 1 << 2;

    pub const HOST_ADAPTER_REQUIRED_WORKER_FEATURES: u32 = HOST_FEATURE_SHARED_ARRAY_BUFFER
        | HOST_FEATURE_ATOMICS_WAIT
        | HOST_FEATURE_ATOMICS_WAIT_ASYNC;
    pub const HOST_ADAPTER_OPTIONAL_KERNEL_FEATURES: u32 = 0;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct HostAdapterFeature {
        pub name: &'static str,
        pub bit: u32,
    }

    pub const HOST_ADAPTER_WORKER_FEATURES: &[HostAdapterFeature] = &[
        HostAdapterFeature {
            name: "atomics_wait",
            bit: HOST_FEATURE_ATOMICS_WAIT,
        },
        HostAdapterFeature {
            name: "atomics_wait_async",
            bit: HOST_FEATURE_ATOMICS_WAIT_ASYNC,
        },
        HostAdapterFeature {
            name: "shared_array_buffer",
            bit: HOST_FEATURE_SHARED_ARRAY_BUFFER,
        },
    ];

    /// Lifecycle of a kernel export consumed by host adapters. An optional
    /// interface can carry an explicit promotion deadline for a later ABI.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HostAdapterExportPolicy {
        Required,
        Optional,
        OptionalUntil {
            optional_since_abi: u32,
            required_from_abi: u32,
        },
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct HostAdapterKernelExport {
        pub name: &'static str,
        pub policy: HostAdapterExportPolicy,
    }

    impl HostAdapterKernelExport {
        pub const fn required(name: &'static str) -> Self {
            Self {
                name,
                policy: HostAdapterExportPolicy::Required,
            }
        }

        pub const fn optional(name: &'static str) -> Self {
            Self {
                name,
                policy: HostAdapterExportPolicy::Optional,
            }
        }

        pub const fn optional_until(
            name: &'static str,
            optional_since_abi: u32,
            required_from_abi: u32,
        ) -> Self {
            assert!(optional_since_abi > 0);
            assert!(required_from_abi > optional_since_abi);
            Self {
                name,
                policy: HostAdapterExportPolicy::OptionalUntil {
                    optional_since_abi,
                    required_from_abi,
                },
            }
        }

        pub const fn required_at(self, abi: u32) -> bool {
            match self.policy {
                HostAdapterExportPolicy::Required => true,
                HostAdapterExportPolicy::Optional => false,
                HostAdapterExportPolicy::OptionalUntil {
                    required_from_abi, ..
                } => abi >= required_from_abi,
            }
        }

        pub const fn optional_at(self, abi: u32) -> bool {
            match self.policy {
                HostAdapterExportPolicy::Required => false,
                HostAdapterExportPolicy::Optional => true,
                HostAdapterExportPolicy::OptionalUntil {
                    optional_since_abi,
                    required_from_abi,
                } => abi >= optional_since_abi && abi < required_from_abi,
            }
        }
    }

    /// How the kernel serves one request of a program: the whole of what
    /// the kernel does for it, in one entry. It answers 0, the number of a
    /// caught signal whose delivery record it left at `channel::SIG_BASE`,
    /// `ENDED` plus the signal that ended the process, or a negative errno if
    /// there is no such task.
    pub mod serve_call {
        /// The request came as a record, at `channel::DATA_OFFSET`.
        pub const RECORD: u32 = 1;
        /// The program can act on a caught signal once it has the answer.
        pub const SIGNALS: u32 = 2;
        /// Go on to what the call changed for others, which the host does itself
        /// for a memory group. The status word then holds what
        /// `kernel_settle` answers for the program, plus
        /// `SETTLED`. A call after which the program cannot see what others
        /// share with it fails with `EIO`.
        pub const SETTLE: u32 = 4;
        /// `pthread_cancel` may end the wait of this call: the request had
        /// both `channel::REQUEST_FLAG_CANCELLATION_POINT` and
        /// `REQUEST_FLAG_CANCELLATION_WAKE_ALLOWED`.
        pub const CANCEL_WAKES: u32 = 8;
        pub const SETTLED: u32 = 1 << 31;
        pub const ENDED: i32 = 256;
        /// For a call that waits (`PARKED_ERRNO`), this argument word holds what
        /// `kernel_wait_next_timeout_ns` answers, or -2 if the wait is over.
        pub const NEXT_TIMEOUT_ARGUMENT: usize = 0;
    }

    /// What is left to do for the host after a request (`kernel_channel_request`)
    /// or an answer (`kernel_clone_done`).
    pub mod channel_request {
        /// The program has its answer, and the thread goes on.
        pub const ANSWERED: u32 = 1;
        /// The answer comes later, from the kernel, and a record of
        /// `kernel_drain_wait_completions` says so. Until then the channel's
        /// status stays `Pending`, and nobody needs to listen to it.
        pub const WAITS: u32 = 2;
        /// This `clone` made a thread. The host starts it with what the kernel
        /// wrote to the room of the request (`thread_slot_contract`), and says
        /// how that went (`kernel_clone_done`).
        pub const CLONE: u32 = 4;
        /// This was the thread's last request. Its channel is gone.
        pub const THREAD_ENDED: u32 = 8;
        /// A program is to be launched: ask what to do (`kernel_program_report`).
        pub const PROGRAMS: u32 = 16;
        /// Something happened to others: `kernel_settle`.
        pub const EVENTS: u32 = 32;
        /// A wait has a new deadline: `kernel_wait_next_timeout_ns`.
        pub const TIMER: u32 = 64;
        /// `stat` found a file. Ask for its certificate (`kernel_rootfs_stat_lease`).
        pub const STAT: u32 = 128;
        pub const FIELDS: &[(&str, u32)] = &[
            ("answered", ANSWERED), ("waits", WAITS), ("clone", CLONE), ("thread_ended", THREAD_ENDED),
            ("programs", PROGRAMS), ("events", EVENTS), ("timer", TIMER), ("stat", STAT),
        ];
        /// Why a thread is to leave its program (`kernel_channel_retire`).
        pub const PROCESS_ENDED: u32 = 0;
        pub const IMAGE_REPLACED: u32 = 1;
        /// The host stops the computer, or a program that hangs.
        pub const HOST_STOPS: u32 = 2;
        /// The thread has left, or never came. Nobody reads the channel.
        pub const CHANNEL_CLOSED: u32 = 3;
        /// What `kernel_channel_retire` returns. The thread waited, and goes on
        /// now, out of its program.
        pub const TOLD: u32 = 1;
        /// Look for one more request of it.
        pub const LISTEN: u32 = 2;
    }

    /// Sorted single source for generated host checks and artifact admission.
    /// Keep scheduled records after promotion so the reviewed deadline remains
    /// visible. Optional interfaces without a deadline never auto-promote.
    pub const HOST_ADAPTER_KERNEL_EXPORTS: &[HostAdapterKernelExport] = &[
        HostAdapterKernelExport::required("__abi_version"),
        HostAdapterKernelExport::required("kernel_alloc_scratch"),
        HostAdapterKernelExport::required("kernel_background_step"),
        HostAdapterKernelExport::required("kernel_channel_request"),
        HostAdapterKernelExport::required("kernel_channel_retire"),
        HostAdapterKernelExport::required("kernel_clone_done"),
        HostAdapterKernelExport::required("kernel_commit_process_exit"),
        HostAdapterKernelExport::required("kernel_create_process"),
        HostAdapterKernelExport::required("kernel_dequeue_signal"),
        HostAdapterKernelExport::required("kernel_device_pinned_frames"),
        HostAdapterKernelExport::required("kernel_disk_compact"),
        HostAdapterKernelExport::required("kernel_disk_name"),
        HostAdapterKernelExport::required("kernel_disk_reply"),
        HostAdapterKernelExport::required("kernel_disk_stop"),
        HostAdapterKernelExport::required("kernel_drain_wait_completions"),
        HostAdapterKernelExport::required("kernel_exchange_source_answered"),
        HostAdapterKernelExport::required("kernel_exec_linked_libraries"),
        HostAdapterKernelExport::required("kernel_exec_request_read"),
        HostAdapterKernelExport::required("kernel_exec_request_resolve_image"),
        HostAdapterKernelExport::required("kernel_exec_target_cancel"),
        HostAdapterKernelExport::optional("kernel_exec_target_content_identity"),
        HostAdapterKernelExport::required("kernel_exec_target_layout"),
        HostAdapterKernelExport::required("kernel_exec_target_read"),
        HostAdapterKernelExport::required("kernel_exec_target_size"),
        HostAdapterKernelExport::required("kernel_fork_launch"),
        HostAdapterKernelExport::required("kernel_fork_resume_module32_len"),
        HostAdapterKernelExport::required("kernel_fork_resume_module32_ptr"),
        HostAdapterKernelExport::required("kernel_get_process_exec_generation"),
        HostAdapterKernelExport::required("kernel_get_process_exit_status"),
        HostAdapterKernelExport::required("kernel_give_back_thread_slot"),
        HostAdapterKernelExport::optional("kernel_group_memory_woken"),
        HostAdapterKernelExport::optional("kernel_group_place_open"),
        HostAdapterKernelExport::optional("kernel_group_place_release"),
        HostAdapterKernelExport::optional("kernel_group_place_reserve"),
        HostAdapterKernelExport::optional("kernel_group_place_stop"),
        HostAdapterKernelExport::required("kernel_handle_channel"),
        HostAdapterKernelExport::required("kernel_host_adapter_manifest_len"),
        HostAdapterKernelExport::required("kernel_host_adapter_manifest_ptr"),
        HostAdapterKernelExport::required("kernel_host_program_layout"),
        HostAdapterKernelExport::required("kernel_host_request_close"),
        HostAdapterKernelExport::required("kernel_host_request_read"),
        HostAdapterKernelExport::required("kernel_host_request_start"),
        HostAdapterKernelExport::required("kernel_host_request_write"),
        HostAdapterKernelExport::required("kernel_inject_datagram"),
        HostAdapterKernelExport::required("kernel_install_host_stdin_pipe"),
        HostAdapterKernelExport::required("kernel_kgpu_backing"),
        HostAdapterKernelExport::required("kernel_kgpu_complete"),
        HostAdapterKernelExport::required("kernel_kgpu_drain"),
        HostAdapterKernelExport::required("kernel_kgpu_readback"),
        HostAdapterKernelExport::required("kernel_kgpu_restart"),
        HostAdapterKernelExport::required("kernel_kgpu_state"),
        HostAdapterKernelExport::required("kernel_kgpu_worker_event"),
        HostAdapterKernelExport::required("kernel_launch_exec"),
        HostAdapterKernelExport::required("kernel_launch_fork"),
        HostAdapterKernelExport::required("kernel_launch_spawn"),
        HostAdapterKernelExport::optional("kernel_library_variant_admit"),
        HostAdapterKernelExport::required("kernel_link_closed"),
        HostAdapterKernelExport::required("kernel_link_frame"),
        HostAdapterKernelExport::required("kernel_link_writable"),
        HostAdapterKernelExport::required("kernel_machine_answer"),
        HostAdapterKernelExport::required("kernel_machine_request"),
        HostAdapterKernelExport::required("kernel_mark_process_failed"),
        HostAdapterKernelExport::required("kernel_memory_group_next"),
        HostAdapterKernelExport::required("kernel_memory_group_snapshot"),
        HostAdapterKernelExport::optional("kernel_memory_group_storage_action"),
        HostAdapterKernelExport::optional("kernel_memory_group_storage_snapshot"),
        HostAdapterKernelExport::required("kernel_memory_groups_stop"),
        HostAdapterKernelExport::required("kernel_net_accept"),
        HostAdapterKernelExport::required("kernel_net_changed"),
        HostAdapterKernelExport::required("kernel_net_gateway_module32_len"),
        HostAdapterKernelExport::required("kernel_net_gateway_module32_ptr"),
        HostAdapterKernelExport::optional("kernel_owned_mapping_finish"),
        HostAdapterKernelExport::required("kernel_pcm_reconcile"),
        HostAdapterKernelExport::required("kernel_pcm_transport_len"),
        HostAdapterKernelExport::required("kernel_pcm_transport_ptr"),
        HostAdapterKernelExport::required("kernel_process_attach_exe_handle"),
        HostAdapterKernelExport::required("kernel_process_attach_exe_path"),
        HostAdapterKernelExport::required("kernel_process_detached"),
        HostAdapterKernelExport::required("kernel_program_report"),
        HostAdapterKernelExport::required("kernel_program_take_memory"),
        HostAdapterKernelExport::required("kernel_pty_master_read"),
        HostAdapterKernelExport::required("kernel_reap_job"),
        HostAdapterKernelExport::required("kernel_remove_process"),
        HostAdapterKernelExport::required("kernel_resolve_data"),
        HostAdapterKernelExport::required("kernel_resolve_end"),
        HostAdapterKernelExport::required("kernel_retirement_checks_module32_len"),
        HostAdapterKernelExport::required("kernel_retirement_checks_module32_ptr"),
        HostAdapterKernelExport::required("kernel_rootfs_export_image"),
        HostAdapterKernelExport::optional("kernel_rootfs_format_version"),
        HostAdapterKernelExport::optional("kernel_rootfs_inspect_file_version"),
        HostAdapterKernelExport::required("kernel_rootfs_set_foreign_mount_roots"),
        HostAdapterKernelExport::optional("kernel_rootfs_stat_lease"),
        HostAdapterKernelExport::required("kernel_rootfs_storage_digest"),
        HostAdapterKernelExport::optional("kernel_rootfs_supports_stat_lease"),
        HostAdapterKernelExport::required("kernel_session_attach"),
        HostAdapterKernelExport::required("kernel_session_host"),
        HostAdapterKernelExport::required("kernel_session_join"),
        HostAdapterKernelExport::required("kernel_session_leave"),
        HostAdapterKernelExport::required("kernel_session_publish_names"),
        HostAdapterKernelExport::required("kernel_session_snapshot"),
        HostAdapterKernelExport::required("kernel_set_current_tid"),
        HostAdapterKernelExport::required("kernel_set_interrupt_timer"),
        HostAdapterKernelExport::required("kernel_settle"),
        HostAdapterKernelExport::optional("kernel_signal_dequeue_has_work"),
        HostAdapterKernelExport::required("kernel_signal_suppress_restart"),
        HostAdapterKernelExport::required("kernel_start"),
        HostAdapterKernelExport::required("kernel_syscall_history"),
        HostAdapterKernelExport::required("kernel_syscall_submit_module32_len"),
        HostAdapterKernelExport::required("kernel_syscall_submit_module32_ptr"),
        HostAdapterKernelExport::required("kernel_syscall_submit_module64_len"),
        HostAdapterKernelExport::required("kernel_syscall_submit_module64_ptr"),
        HostAdapterKernelExport::required("kernel_take_device_notices"),
        HostAdapterKernelExport::required("kernel_trace_syscall"),
        HostAdapterKernelExport::required("kernel_wait_next_timeout_ns"),
        HostAdapterKernelExport::required("kernel_wasi_module32_len"),
        HostAdapterKernelExport::required("kernel_wasi_module32_ptr"),
        HostAdapterKernelExport::required("kernel_wasm_reader_module32_len"),
        HostAdapterKernelExport::required("kernel_wasm_reader_module32_ptr"),
        HostAdapterKernelExport::required("kernel_worker_left"),
    ];

    const fn host_adapter_export_count(
        exports: &[HostAdapterKernelExport],
        abi: u32,
        required: bool,
    ) -> usize {
        let mut count = 0;
        let mut i = 0;
        while i < exports.len() {
            if if required {
                exports[i].required_at(abi)
            } else {
                exports[i].optional_at(abi)
            } {
                count += 1;
            }
            i += 1;
        }
        count
    }

    const fn host_adapter_export_names<const N: usize>(
        exports: &[HostAdapterKernelExport],
        abi: u32,
        required: bool,
    ) -> [&'static str; N] {
        let mut names = [""; N];
        let mut count = 0;
        let mut i = 0;
        while i < exports.len() {
            if if required {
                exports[i].required_at(abi)
            } else {
                exports[i].optional_at(abi)
            } {
                names[count] = exports[i].name;
                count += 1;
            }
            i += 1;
        }
        assert!(count == N);
        names
    }

    // WHY: derive both lists at compile time from the ABI, so a scheduled
    // promotion cannot update host startup without also updating the package
    // validator (or vice versa). Existing consumers keep their slice contract.
    pub const HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS: &[&str] =
        &host_adapter_export_names::<
            { host_adapter_export_count(HOST_ADAPTER_KERNEL_EXPORTS, crate::ABI_VERSION, true) },
        >(HOST_ADAPTER_KERNEL_EXPORTS, crate::ABI_VERSION, true);

    pub const HOST_ADAPTER_OPTIONAL_KERNEL_EXPORTS: &[&str] =
        &host_adapter_export_names::<
            { host_adapter_export_count(HOST_ADAPTER_KERNEL_EXPORTS, crate::ABI_VERSION, false) },
        >(HOST_ADAPTER_KERNEL_EXPORTS, crate::ABI_VERSION, false);

    pub static HOST_ADAPTER_MANIFEST: HostAdapterManifest = HostAdapterManifest {
        magic: HOST_ADAPTER_MANIFEST_MAGIC,
        manifest_version: HOST_ADAPTER_MANIFEST_VERSION,
        manifest_size: HOST_ADAPTER_MANIFEST_SIZE,
        abi_version: crate::ABI_VERSION,
        required_host_adapter_version: HOST_ADAPTER_VERSION,
        required_worker_features: HOST_ADAPTER_REQUIRED_WORKER_FEATURES,
        optional_kernel_features: HOST_ADAPTER_OPTIONAL_KERNEL_FEATURES,
        channel_header_size: crate::channel::HEADER_SIZE as u32,
        channel_data_offset: crate::channel::DATA_OFFSET as u32,
        channel_data_size: crate::channel::DATA_SIZE as u32,
        channel_min_size: crate::channel::MIN_CHANNEL_SIZE as u32,
    };

    /// One named syscall number in the host/kernel ABI metadata.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AbiSyscallNumber {
        pub name: &'static str,
        pub number: u32,
    }

    /// ABI-visible syscall numbers that are not yet represented in
    /// [`crate::Syscall`].
    ///
    /// These include Linux-like extended calls handled by `wasm_api.rs`, plus
    /// host-adapter control calls that enter through the normal syscall
    /// channel. Fork/exec/spawn calls caught before normal dispatch stay in
    /// [`host_intercepted`] instead.
    pub mod extended_syscalls {
        use super::AbiSyscallNumber;

        pub const SYS_LLSEEK: u32 = 119;
        pub const SYS_GETRANDOM: u32 = 120;
        pub const SYS_FLOCK: u32 = 121;
        pub const SYS_FUTEX: u32 = 200;
        pub const SYS_CLONE: u32 = 201;
        pub const SYS_GETTID: u32 = 202;
        pub const SYS_SET_TID_ADDRESS: u32 = 203;
        pub const SYS_TKILL: u32 = 204;
        pub const SYS_RT_SIGQUEUEINFO: u32 = 205;
        pub const SYS_RT_SIGPENDING: u32 = 206;
        pub const SYS_RT_SIGTIMEDWAIT: u32 = 207;
        pub const SYS_RT_SIGRETURN: u32 = 208;
        pub const SYS_SIGALTSTACK: u32 = 209;
        pub const SYS_GETPGID: u32 = 214;
        pub const SYS_SETREUID: u32 = 215;
        pub const SYS_SETREGID: u32 = 216;
        pub const SYS_PRCTL: u32 = 223;
        pub const SYS_GETITIMER: u32 = 224;
        pub const SYS_SETITIMER: u32 = 225;
        pub const SYS_CLOCK_SETTIME: u32 = 226;
        pub const SYS_SCHED_YIELD: u32 = 229;
        pub const SYS_SCHED_GETPARAM: u32 = 230;
        pub const SYS_SCHED_SETPARAM: u32 = 231;
        pub const SYS_SCHED_SETSCHEDULER: u32 = 233;
        pub const SYS_SCHED_RR_GET_INTERVAL: u32 = 236;
        pub const SYS_SCHED_SETAFFINITY: u32 = 237;
        pub const SYS_SCHED_GETAFFINITY: u32 = 238;
        pub const SYS_EPOLL_CREATE1: u32 = 239;
        pub const SYS_EPOLL_CTL: u32 = 240;
        pub const SYS_EPOLL_PWAIT: u32 = 241;
        pub const SYS_TIMERFD_CREATE: u32 = 243;
        pub const SYS_TIMERFD_SETTIME: u32 = 244;
        pub const SYS_TIMERFD_GETTIME: u32 = 245;
        pub const SYS_SIGNALFD4: u32 = 246;
        pub const SYS_PRLIMIT64: u32 = 250;
        pub const SYS_PPOLL: u32 = 251;
        pub const SYS_PSELECT6: u32 = 252;
        pub const SYS_MEMFD_CREATE: u32 = 256;
        pub const SYS_STATX: u32 = 260;
        pub const SYS_SET_ROBUST_LIST: u32 = 261;
        pub const SYS_GET_ROBUST_LIST: u32 = 262;
        pub const SYS_SYSINFO: u32 = 269;
        pub const SYS_MKNOD: u32 = 271;
        pub const SYS_MKNODAT: u32 = 272;
        pub const SYS_MSYNC: u32 = 278;
        pub const SYS_MLOCK: u32 = 279;
        pub const SYS_MLOCK2: u32 = 280;
        pub const SYS_MUNLOCK: u32 = 281;
        pub const SYS_WAITID: u32 = 288;
        pub const SYS_COPY_FILE_RANGE: u32 = 290;
        pub const SYS_SPLICE: u32 = 291;
        pub const SYS_READAHEAD: u32 = 293;
        pub const SYS_SENDFILE: u32 = 294;
        pub const SYS_PREADV: u32 = 295;
        pub const SYS_PWRITEV: u32 = 296;
        pub const SYS_PREADV2: u32 = 297;
        pub const SYS_PWRITEV2: u32 = 298;
        pub const SYS_LCHOWN: u32 = 299;
        pub const SYS_RENAMEAT2: u32 = 306;
        pub const SYS_FALLOCATE: u32 = 308;
        pub const SYS_GETCPU: u32 = 325;
        pub const SYS_TIMER_CREATE: u32 = 326;
        pub const SYS_TIMER_SETTIME: u32 = 327;
        pub const SYS_TIMER_GETTIME: u32 = 328;
        pub const SYS_TIMER_GETOVERRUN: u32 = 329;
        pub const SYS_TIMER_DELETE: u32 = 330;
        pub const SYS_MQ_OPEN: u32 = 331;
        pub const SYS_MQ_UNLINK: u32 = 332;
        pub const SYS_MQ_TIMEDSEND: u32 = 333;
        pub const SYS_MQ_TIMEDRECEIVE: u32 = 334;
        pub const SYS_MQ_NOTIFY: u32 = 335;
        pub const SYS_MQ_GETSETATTR: u32 = 336;
        pub const SYS_MSGGET: u32 = 337;
        pub const SYS_MSGRCV: u32 = 338;
        pub const SYS_MSGSND: u32 = 339;
        pub const SYS_MSGCTL: u32 = 340;
        pub const SYS_SEMGET: u32 = 341;
        pub const SYS_SEMOP: u32 = 342;
        pub const SYS_SEMCTL: u32 = 343;
        pub const SYS_SHMGET: u32 = 344;
        pub const SYS_SHMAT: u32 = 345;
        pub const SYS_SHMDT: u32 = 346;
        pub const SYS_SHMCTL: u32 = 347;
        pub const SYS_FGETXATTR: u32 = 350;
        pub const SYS_FLISTXATTR: u32 = 351;
        pub const SYS_FREMOVEXATTR: u32 = 352;
        pub const SYS_FSETXATTR: u32 = 353;
        pub const SYS_GETXATTR: u32 = 354;
        pub const SYS_LISTXATTR: u32 = 355;
        pub const SYS_LGETXATTR: u32 = 356;
        pub const SYS_LLISTXATTR: u32 = 357;
        pub const SYS_LREMOVEXATTR: u32 = 358;
        pub const SYS_LSETXATTR: u32 = 359;
        pub const SYS_REMOVEXATTR: u32 = 360;
        pub const SYS_SETXATTR: u32 = 361;
        pub const SYS_SIGNALFD: u32 = 377;
        pub const SYS_EPOLL_CREATE: u32 = 378;
        pub const SYS_EPOLL_WAIT: u32 = 379;
        pub const SYS_FACCESSAT2: u32 = 382;
        pub const SYS_FCHMODAT2: u32 = 383;
        pub const SYS_ACCEPT4: u32 = 384;
        pub const SYS_EXIT_GROUP: u32 = 387;
        pub const SYS_THREAD_CANCEL: u32 = 415;

        pub const SYSCALLS: &[AbiSyscallNumber] = &[
            AbiSyscallNumber {
                name: "Llseek",
                number: SYS_LLSEEK,
            },
            AbiSyscallNumber {
                name: "Getrandom",
                number: SYS_GETRANDOM,
            },
            AbiSyscallNumber {
                name: "Flock",
                number: SYS_FLOCK,
            },
            AbiSyscallNumber {
                name: "Futex",
                number: SYS_FUTEX,
            },
            AbiSyscallNumber {
                name: "Clone",
                number: SYS_CLONE,
            },
            AbiSyscallNumber {
                name: "Gettid",
                number: SYS_GETTID,
            },
            AbiSyscallNumber {
                name: "SetTidAddress",
                number: SYS_SET_TID_ADDRESS,
            },
            AbiSyscallNumber {
                name: "Tkill",
                number: SYS_TKILL,
            },
            AbiSyscallNumber {
                name: "RtSigqueueinfo",
                number: SYS_RT_SIGQUEUEINFO,
            },
            AbiSyscallNumber {
                name: "RtSigpending",
                number: SYS_RT_SIGPENDING,
            },
            AbiSyscallNumber {
                name: "RtSigtimedwait",
                number: SYS_RT_SIGTIMEDWAIT,
            },
            AbiSyscallNumber {
                name: "RtSigreturn",
                number: SYS_RT_SIGRETURN,
            },
            AbiSyscallNumber {
                name: "Sigaltstack",
                number: SYS_SIGALTSTACK,
            },
            AbiSyscallNumber {
                name: "Getpgid",
                number: SYS_GETPGID,
            },
            AbiSyscallNumber {
                name: "Setreuid",
                number: SYS_SETREUID,
            },
            AbiSyscallNumber {
                name: "Setregid",
                number: SYS_SETREGID,
            },
            AbiSyscallNumber {
                name: "Prctl",
                number: SYS_PRCTL,
            },
            AbiSyscallNumber {
                name: "Getitimer",
                number: SYS_GETITIMER,
            },
            AbiSyscallNumber {
                name: "Setitimer",
                number: SYS_SETITIMER,
            },
            AbiSyscallNumber {
                name: "ClockSettime",
                number: SYS_CLOCK_SETTIME,
            },
            AbiSyscallNumber {
                name: "SchedYield",
                number: SYS_SCHED_YIELD,
            },
            AbiSyscallNumber {
                name: "SchedGetparam",
                number: SYS_SCHED_GETPARAM,
            },
            AbiSyscallNumber {
                name: "SchedSetparam",
                number: SYS_SCHED_SETPARAM,
            },
            AbiSyscallNumber {
                name: "SchedSetscheduler",
                number: SYS_SCHED_SETSCHEDULER,
            },
            AbiSyscallNumber {
                name: "SchedRrGetInterval",
                number: SYS_SCHED_RR_GET_INTERVAL,
            },
            AbiSyscallNumber {
                name: "SchedSetaffinity",
                number: SYS_SCHED_SETAFFINITY,
            },
            AbiSyscallNumber {
                name: "SchedGetaffinity",
                number: SYS_SCHED_GETAFFINITY,
            },
            AbiSyscallNumber {
                name: "EpollCreate1",
                number: SYS_EPOLL_CREATE1,
            },
            AbiSyscallNumber {
                name: "EpollCtl",
                number: SYS_EPOLL_CTL,
            },
            AbiSyscallNumber {
                name: "EpollPwait",
                number: SYS_EPOLL_PWAIT,
            },
            AbiSyscallNumber {
                name: "TimerfdCreate",
                number: SYS_TIMERFD_CREATE,
            },
            AbiSyscallNumber {
                name: "TimerfdSettime",
                number: SYS_TIMERFD_SETTIME,
            },
            AbiSyscallNumber {
                name: "TimerfdGettime",
                number: SYS_TIMERFD_GETTIME,
            },
            AbiSyscallNumber {
                name: "Signalfd4",
                number: SYS_SIGNALFD4,
            },
            AbiSyscallNumber {
                name: "Prlimit64",
                number: SYS_PRLIMIT64,
            },
            AbiSyscallNumber {
                name: "Ppoll",
                number: SYS_PPOLL,
            },
            AbiSyscallNumber {
                name: "Pselect6",
                number: SYS_PSELECT6,
            },
            AbiSyscallNumber {
                name: "MemfdCreate",
                number: SYS_MEMFD_CREATE,
            },
            AbiSyscallNumber {
                name: "Statx",
                number: SYS_STATX,
            },
            AbiSyscallNumber {
                name: "SetRobustList",
                number: SYS_SET_ROBUST_LIST,
            },
            AbiSyscallNumber {
                name: "GetRobustList",
                number: SYS_GET_ROBUST_LIST,
            },
            AbiSyscallNumber {
                name: "Sysinfo",
                number: SYS_SYSINFO,
            },
            AbiSyscallNumber {
                name: "Mknod",
                number: SYS_MKNOD,
            },
            AbiSyscallNumber {
                name: "Mknodat",
                number: SYS_MKNODAT,
            },
            AbiSyscallNumber {
                name: "Msync",
                number: SYS_MSYNC,
            },
            AbiSyscallNumber {
                name: "Mlock",
                number: SYS_MLOCK,
            },
            AbiSyscallNumber {
                name: "Mlock2",
                number: SYS_MLOCK2,
            },
            AbiSyscallNumber {
                name: "Munlock",
                number: SYS_MUNLOCK,
            },
            AbiSyscallNumber {
                name: "Waitid",
                number: SYS_WAITID,
            },
            AbiSyscallNumber {
                name: "CopyFileRange",
                number: SYS_COPY_FILE_RANGE,
            },
            AbiSyscallNumber {
                name: "Splice",
                number: SYS_SPLICE,
            },
            AbiSyscallNumber {
                name: "Readahead",
                number: SYS_READAHEAD,
            },
            AbiSyscallNumber {
                name: "Sendfile",
                number: SYS_SENDFILE,
            },
            AbiSyscallNumber {
                name: "Preadv",
                number: SYS_PREADV,
            },
            AbiSyscallNumber {
                name: "Pwritev",
                number: SYS_PWRITEV,
            },
            AbiSyscallNumber {
                name: "Preadv2",
                number: SYS_PREADV2,
            },
            AbiSyscallNumber {
                name: "Pwritev2",
                number: SYS_PWRITEV2,
            },
            AbiSyscallNumber {
                name: "Lchown",
                number: SYS_LCHOWN,
            },
            AbiSyscallNumber {
                name: "Renameat2",
                number: SYS_RENAMEAT2,
            },
            AbiSyscallNumber {
                name: "Fallocate",
                number: SYS_FALLOCATE,
            },
            AbiSyscallNumber {
                name: "Getcpu",
                number: SYS_GETCPU,
            },
            AbiSyscallNumber {
                name: "TimerCreate",
                number: SYS_TIMER_CREATE,
            },
            AbiSyscallNumber {
                name: "TimerSettime",
                number: SYS_TIMER_SETTIME,
            },
            AbiSyscallNumber {
                name: "TimerGettime",
                number: SYS_TIMER_GETTIME,
            },
            AbiSyscallNumber {
                name: "TimerGetoverrun",
                number: SYS_TIMER_GETOVERRUN,
            },
            AbiSyscallNumber {
                name: "TimerDelete",
                number: SYS_TIMER_DELETE,
            },
            AbiSyscallNumber {
                name: "MqOpen",
                number: SYS_MQ_OPEN,
            },
            AbiSyscallNumber {
                name: "MqUnlink",
                number: SYS_MQ_UNLINK,
            },
            AbiSyscallNumber {
                name: "MqTimedsend",
                number: SYS_MQ_TIMEDSEND,
            },
            AbiSyscallNumber {
                name: "MqTimedreceive",
                number: SYS_MQ_TIMEDRECEIVE,
            },
            AbiSyscallNumber {
                name: "MqNotify",
                number: SYS_MQ_NOTIFY,
            },
            AbiSyscallNumber {
                name: "MqGetsetattr",
                number: SYS_MQ_GETSETATTR,
            },
            AbiSyscallNumber {
                name: "Msgget",
                number: SYS_MSGGET,
            },
            AbiSyscallNumber {
                name: "Msgrcv",
                number: SYS_MSGRCV,
            },
            AbiSyscallNumber {
                name: "Msgsnd",
                number: SYS_MSGSND,
            },
            AbiSyscallNumber {
                name: "Msgctl",
                number: SYS_MSGCTL,
            },
            AbiSyscallNumber {
                name: "Semget",
                number: SYS_SEMGET,
            },
            AbiSyscallNumber {
                name: "Semop",
                number: SYS_SEMOP,
            },
            AbiSyscallNumber {
                name: "Semctl",
                number: SYS_SEMCTL,
            },
            AbiSyscallNumber {
                name: "Shmget",
                number: SYS_SHMGET,
            },
            AbiSyscallNumber {
                name: "Shmat",
                number: SYS_SHMAT,
            },
            AbiSyscallNumber {
                name: "Shmdt",
                number: SYS_SHMDT,
            },
            AbiSyscallNumber {
                name: "Shmctl",
                number: SYS_SHMCTL,
            },
            AbiSyscallNumber {
                name: "Fgetxattr",
                number: SYS_FGETXATTR,
            },
            AbiSyscallNumber {
                name: "Flistxattr",
                number: SYS_FLISTXATTR,
            },
            AbiSyscallNumber {
                name: "Fremovexattr",
                number: SYS_FREMOVEXATTR,
            },
            AbiSyscallNumber {
                name: "Fsetxattr",
                number: SYS_FSETXATTR,
            },
            AbiSyscallNumber {
                name: "Getxattr",
                number: SYS_GETXATTR,
            },
            AbiSyscallNumber {
                name: "Listxattr",
                number: SYS_LISTXATTR,
            },
            AbiSyscallNumber {
                name: "Lgetxattr",
                number: SYS_LGETXATTR,
            },
            AbiSyscallNumber {
                name: "Llistxattr",
                number: SYS_LLISTXATTR,
            },
            AbiSyscallNumber {
                name: "Lremovexattr",
                number: SYS_LREMOVEXATTR,
            },
            AbiSyscallNumber {
                name: "Lsetxattr",
                number: SYS_LSETXATTR,
            },
            AbiSyscallNumber {
                name: "Removexattr",
                number: SYS_REMOVEXATTR,
            },
            AbiSyscallNumber {
                name: "Setxattr",
                number: SYS_SETXATTR,
            },
            AbiSyscallNumber {
                name: "Signalfd",
                number: SYS_SIGNALFD,
            },
            AbiSyscallNumber {
                name: "EpollCreate",
                number: SYS_EPOLL_CREATE,
            },
            AbiSyscallNumber {
                name: "EpollWait",
                number: SYS_EPOLL_WAIT,
            },
            AbiSyscallNumber {
                name: "Faccessat2",
                number: SYS_FACCESSAT2,
            },
            AbiSyscallNumber {
                name: "Fchmodat2",
                number: SYS_FCHMODAT2,
            },
            AbiSyscallNumber {
                name: "Accept4",
                number: SYS_ACCEPT4,
            },
            AbiSyscallNumber {
                name: "ExitGroup",
                number: SYS_EXIT_GROUP,
            },
            AbiSyscallNumber {
                name: "ThreadCancel",
                number: SYS_THREAD_CANCEL,
            },
        ];
    }

    /// Host-intercepted syscall numbers (caught by `host/src/kernel/driver.ts`
    /// before reaching the kernel's syscall dispatcher). The kernel never sees
    /// these on the channel — the host calls the corresponding `kernel_*`
    /// export directly.
    ///
    /// These exist outside the [`crate::Syscall`] enum because that enum is for
    /// kernel-dispatched syscalls only. Adding/removing a value here is an ABI
    /// change and requires bumping [`crate::ABI_VERSION`].
    pub mod host_intercepted {
        /// Non-forking `posix_spawn` (this kernel's invention; no Linux
        /// equivalent). Host calls `kernel_launch_spawn`. See
        /// `docs/plans/2026-05-04-non-forking-posix-spawn-design.md`.
        ///
        /// Numbered 500 to sit clear of every Linux syscall numbering
        /// scheme and of our kernel-side dispatch table in `wasm_api.rs`
        /// (highest used: 415). The original plan picked 214 to neighbour
        /// SYS_FORK, but 214 collides with the kernel's existing
        /// SYS_GETPGID handler — host-interception alone wouldn't help
        /// because every legitimate getpgid call would also be caught.
        pub const SYS_SPAWN: u32 = 500;

        /// Documented for completeness — also defined in
        /// `libc/glue/channel_syscall.c` and `host/src/kernel/driver.ts`.
        pub const SYS_EXECVE: u32 = 211;
        pub const SYS_FORK: u32 = 212;
        pub const SYS_VFORK: u32 = 213;
        pub const SYS_EXECVEAT: u32 = 386;
    }

    /// Decide whether a kernel-wasm export name should appear in the
    /// snapshot. Implementation-detail symbols (per
    /// [`EXPORT_DENY_PREFIXES`] / [`EXPORT_DENY_EXACT`]) are filtered
    /// out; everything else is kept.
    pub fn export_is_tracked(name: &str) -> bool {
        if EXPORT_DENY_EXACT.iter().any(|&n| n == name) {
            return false;
        }
        if EXPORT_DENY_PREFIXES.iter().any(|&p| name.starts_with(p)) {
            return false;
        }
        true
    }

    /// Decide whether the initial value of a matching immutable global
    /// should be captured in the snapshot.
    pub fn export_value_is_tracked(name: &str) -> bool {
        ABI_VALUE_CAPTURE_PREFIXES
            .iter()
            .any(|&p| name.starts_with(p))
    }

    #[cfg(test)]
    mod tests {
        use super::{
            HOST_ADAPTER_MANIFEST, HOST_ADAPTER_MANIFEST_MAGIC, HOST_ADAPTER_MANIFEST_SIZE,
            HOST_ADAPTER_MANIFEST_VERSION, HOST_ADAPTER_OPTIONAL_KERNEL_EXPORTS,
            HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS, HOST_ADAPTER_REQUIRED_WORKER_FEATURES,
            HOST_ADAPTER_VERSION, HOST_ADAPTER_WORKER_FEATURES,
            WPK_FORK_ACTIVATION_CONTINUATION_ENTRY_SIZE,
            WPK_FORK_ACTIVATION_CONTINUATIONS_HEADER_SIZE, WPK_FORK_ACTIVATION_CONTINUATIONS_MAGIC,
            WPK_FORK_ACTIVATION_CONTINUATIONS_OWNER, WPK_FORK_EXCEPTION_CODEC_HEADER_SIZE,
            WPK_FORK_EXCEPTION_CODEC_SECTION, WPK_FORK_EXCEPTION_CODEC_TAG_RECORD_SIZE,
            WPK_FORK_EXCEPTION_CODEC_VERSION, WPK_FORK_EXCEPTION_IMPORT_ACTIVATION,
            WPK_FORK_GC_CODEC_FIELD_RECORD_SIZE, WPK_FORK_GC_CODEC_HEADER_SIZE,
            WPK_FORK_GC_CODEC_LAYOUT_RECORD_SIZE, WPK_FORK_GC_CODEC_MAGIC,
            WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE,
            WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE, WPK_FORK_IMPORTED_GLOBAL_BINDINGS_MAGIC,
            WPK_FORK_IMPORTED_GLOBAL_BINDINGS_OWNER, WPK_FORK_IMPORTED_GLOBAL_FLAG_MUTABLE,
            WPK_FORK_IMPORTED_GLOBAL_FLAG_SHARED, WPK_FORK_IMPORTED_GLOBAL_KNOWN_FLAGS,
            WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE, WPK_FORK_IMPORTED_GLOBALS_MAGIC,
            WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
            WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE,
            WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE, WPK_FORK_IMPORTED_TABLE_BINDINGS_MAGIC,
            WPK_FORK_IMPORTED_TABLE_BINDINGS_OWNER, WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
            WPK_FORK_IMPORTED_TABLES_MAGIC, WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
            WPK_FORK_LINKED_FRAME_DESCRIPTOR_SIZE, WPK_FORK_LINKED_FRAME_FORMAT_MAGIC,
            WPK_FORK_LINKED_FRAME_POINTER_WIDTHS, WPK_FORK_LINKED_FRAME_REQUIRED_FLAGS,
            WPK_FORK_MODULE_STATE_ARENA_VERSION, WPK_FORK_MODULE_STATE_CHUNK_KNOWN_FLAGS,
            WPK_FORK_MODULE_STATE_CHUNK_MAGIC, WPK_FORK_MODULE_STATE_DATA_SEGMENT_HEADER_SIZE,
            WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE,
            WPK_FORK_MODULE_STATE_ELEMENT_SEGMENT_HEADER_SIZE, WPK_FORK_MODULE_STATE_FORMAT_MAGIC,
            WPK_FORK_MODULE_STATE_KNOWN_FLAGS, WPK_FORK_MODULE_STATE_MAX_TABLE_PAGE_SHIFT,
            WPK_FORK_MODULE_STATE_MIN_TABLE_PAGE_SHIFT,
            WPK_FORK_MODULE_STATE_MODULE_RECORD_PAYLOAD_SIZE,
            WPK_FORK_MODULE_STATE_MODULE_TEMPLATE_ID_SIZE, WPK_FORK_MODULE_STATE_POINTER_WIDTHS,
            WPK_FORK_MODULE_STATE_RECORD_HEADER_SIZE, WPK_FORK_MODULE_STATE_RECORD_KINDS,
            WPK_FORK_MODULE_STATE_RECORD_MAGIC, WPK_FORK_MODULE_STATE_RECORD_VERSION,
            WPK_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_CAPACITY,
            WPK_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_HEADER_SIZE,
            WPK_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_VERSION,
            WPK_FORK_MODULE_STATE_REPLAY_EVENT_SIZE,
            WPK_FORK_MODULE_STATE_REPLAY_EVENTS_HEADER_SIZE,
            WPK_FORK_MODULE_STATE_REPLAY_EVENTS_MAGIC, WPK_FORK_MODULE_STATE_REPLAY_EVENTS_OWNER,
            WPK_FORK_MODULE_STATE_REPLAY_EVENTS_VERSION, WPK_FORK_MODULE_STATE_REQUIRED_FLAGS,
            WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET,
            WPK_FORK_MODULE_STATE_TABLE_BASELINE_FINGERPRINT_SIZE,
            WPK_FORK_MODULE_STATE_TABLE_DESCRIPTOR_PAYLOAD_SIZE,
            WPK_FORK_MODULE_STATE_TABLE_PAGE_SHIFT, WPK_FORK_REQUIRED_EXPORTS,
            WPK_FORK_PROCESS_IMPORT, WPK_FORK_REQUIRED_IMPORTS, WPK_FORK_REQUIRED_TABLE_IMPORTS,
            extended_syscalls::SYSCALLS, wpk_fork_linked_chunk_header_size,
            wpk_fork_linked_node_header_size, wpk_fork_module_state_chunk_header_size,
        };
        use crate::Syscall;

        #[test]
        fn extended_syscalls_are_sorted_unique_and_do_not_overlap_core_enum() {
            let mut prev = None;
            for syscall in SYSCALLS {
                if let Some(prev) = prev {
                    assert!(
                        prev < syscall.number,
                        "extended syscall metadata must be sorted and unique"
                    );
                }
                assert!(
                    Syscall::from_u32(syscall.number).is_none(),
                    "extended syscall {} overlaps core Syscall enum",
                    syscall.name
                );
                prev = Some(syscall.number);
            }
        }

        #[test]
        fn host_adapter_manifest_matches_channel_and_abi_metadata() {
            assert_eq!(HOST_ADAPTER_MANIFEST.magic, HOST_ADAPTER_MANIFEST_MAGIC);
            assert_eq!(
                HOST_ADAPTER_MANIFEST.manifest_version,
                HOST_ADAPTER_MANIFEST_VERSION
            );
            assert_eq!(
                HOST_ADAPTER_MANIFEST.manifest_size,
                HOST_ADAPTER_MANIFEST_SIZE
            );
            assert_eq!(HOST_ADAPTER_MANIFEST.abi_version, crate::ABI_VERSION);
            assert_eq!(
                HOST_ADAPTER_MANIFEST.required_host_adapter_version,
                HOST_ADAPTER_VERSION
            );
            assert_eq!(
                HOST_ADAPTER_MANIFEST.required_worker_features,
                HOST_ADAPTER_REQUIRED_WORKER_FEATURES
            );
            assert_eq!(
                HOST_ADAPTER_MANIFEST.channel_header_size,
                crate::channel::HEADER_SIZE as u32
            );
            assert_eq!(
                HOST_ADAPTER_MANIFEST.channel_data_offset,
                crate::channel::DATA_OFFSET as u32
            );
            assert_eq!(
                HOST_ADAPTER_MANIFEST.channel_data_size,
                crate::channel::DATA_SIZE as u32
            );
            assert_eq!(
                HOST_ADAPTER_MANIFEST.channel_min_size,
                crate::channel::MIN_CHANNEL_SIZE as u32
            );
        }

        #[test]
        fn host_adapter_export_and_feature_lists_are_sorted_unique() {
            assert_sorted_unique(HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS);
            assert_sorted_unique(HOST_ADAPTER_OPTIONAL_KERNEL_EXPORTS);
            let mut previous = "";
            for export in super::HOST_ADAPTER_KERNEL_EXPORTS {
                assert!(previous < export.name, "kernel export policies must be sorted and unique");
                assert!(!export.name.is_empty());
                previous = export.name;
            }

            let mut required_worker_features = 0;
            let mut previous_name = "";
            for feature in HOST_ADAPTER_WORKER_FEATURES {
                assert!(previous_name < feature.name, "features must be sorted");
                assert_ne!(feature.bit, 0, "feature bit must be non-zero");
                assert_eq!(
                    feature.bit.count_ones(),
                    1,
                    "feature bit must be a single bit"
                );
                assert_eq!(
                    required_worker_features & feature.bit,
                    0,
                    "feature bits must be unique"
                );
                required_worker_features |= feature.bit;
                previous_name = feature.name;
            }
            assert_eq!(
                required_worker_features,
                HOST_ADAPTER_REQUIRED_WORKER_FEATURES
            );
        }

        #[test]
        fn host_adapter_requires_the_signal_export() {
            for required in ["kernel_dequeue_signal"] {
                assert!(
                    HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS
                        .binary_search(&required)
                        .is_ok(),
                    "host-owned retry protocol silently treats {required} as optional"
                );
            }
        }

        #[test]
        fn scheduled_kernel_exports_promote_at_the_declared_abi() {
            use super::{HostAdapterKernelExport as Export, host_adapter_export_names};
            const EXPORTS: &[Export] = &[
                Export::required("kernel_baseline"),
                Export::optional("kernel_optional_forever"),
                Export::optional_until("kernel_scheduled", 50, 51),
            ];
            assert_eq!(
                host_adapter_export_names::<1>(EXPORTS, 49, true),
                ["kernel_baseline"]
            );
            assert_eq!(
                host_adapter_export_names::<1>(EXPORTS, 49, false),
                ["kernel_optional_forever"]
            );
            assert_eq!(
                host_adapter_export_names::<1>(EXPORTS, 50, true),
                ["kernel_baseline"]
            );
            assert_eq!(
                host_adapter_export_names::<2>(EXPORTS, 50, false),
                ["kernel_optional_forever", "kernel_scheduled"]
            );
            for abi in [51, 52, 100] {
                assert_eq!(
                    host_adapter_export_names::<2>(EXPORTS, abi, true),
                    ["kernel_baseline", "kernel_scheduled"]
                );
                assert_eq!(
                    host_adapter_export_names::<1>(EXPORTS, abi, false),
                    ["kernel_optional_forever"]
                );
            }
        }

        #[test]
        #[should_panic]
        fn scheduled_kernel_export_requires_an_optional_abi_before_promotion() {
            super::HostAdapterKernelExport::optional_until("kernel_invalid", 50, 50);
        }

        #[test]
        fn linked_fork_program_artifact_contract_is_complete_and_sorted() {
            assert_eq!(crate::fork_contract::MODE_FORK, 0);
            assert_eq!(crate::fork_contract::MODE_VFORK, 1);
            assert_eq!(
                crate::fork_contract::Mode::from_u32(crate::fork_contract::MODE_FORK),
                Some(crate::fork_contract::Mode::Fork),
            );
            assert_eq!(
                crate::fork_contract::Mode::from_u32(crate::fork_contract::MODE_VFORK),
                Some(crate::fork_contract::Mode::Vfork),
            );
            assert_eq!(crate::fork_contract::Mode::from_u32(2), None);
            assert_eq!(WPK_FORK_PROCESS_IMPORT.module, "kernel");
            assert_eq!(WPK_FORK_PROCESS_IMPORT.name, "kernel_fork");
            assert_eq!(WPK_FORK_PROCESS_IMPORT.params, &[super::ProgramArtifactValueType::I32]);
            assert_eq!(WPK_FORK_PROCESS_IMPORT.results, &[super::ProgramArtifactValueType::I32]);

            assert_eq!(WPK_FORK_LINKED_FRAME_FORMAT_MAGIC, *b"KLCF");
            assert_eq!(WPK_FORK_LINKED_FRAME_DESCRIPTOR_SIZE, 24);
            assert_eq!(WPK_FORK_LINKED_FRAME_REQUIRED_FLAGS, 0b11);
            assert_eq!(WPK_FORK_LINKED_FRAME_POINTER_WIDTHS, &[4, 8]);
            assert_eq!(wpk_fork_linked_chunk_header_size(4), Some(32));
            assert_eq!(wpk_fork_linked_node_header_size(4), Some(24));
            assert_eq!(wpk_fork_linked_chunk_header_size(8), Some(56));
            assert_eq!(wpk_fork_linked_node_header_size(8), Some(32));
            assert_eq!(wpk_fork_linked_chunk_header_size(16), None);
            assert_eq!(wpk_fork_linked_node_header_size(16), None);

            assert_eq!(WPK_FORK_REQUIRED_IMPORTS.len(), 45);
            let mut previous_import = ("", "");
            for requirement in WPK_FORK_REQUIRED_IMPORTS {
                let current = (requirement.module, requirement.name);
                assert!(
                    previous_import < current,
                    "fork imports must be sorted and unique: \
                     previous={previous_import:?}, current={current:?}"
                );
                previous_import = current;
            }

            assert_eq!(WPK_FORK_REQUIRED_TABLE_IMPORTS.len(), 2);
            let mut previous_table_import = ("", "");
            for requirement in WPK_FORK_REQUIRED_TABLE_IMPORTS {
                let current = (requirement.module, requirement.name);
                assert!(
                    previous_table_import < current,
                    "fork table imports must be sorted and unique"
                );
                previous_table_import = current;
            }
            assert_eq!(WPK_FORK_REQUIRED_EXPORTS.len(), 28);
            let mut previous_export = "";
            for requirement in WPK_FORK_REQUIRED_EXPORTS {
                assert!(
                    previous_export < requirement.name,
                    "fork exports must be sorted and unique: \
                     previous={previous_export:?}, current={:?}",
                    requirement.name,
                );
                previous_export = requirement.name;
            }
        }

        #[test]
        fn module_state_recipe_contract_is_complete_and_sorted() {
            assert_eq!(WPK_FORK_MODULE_STATE_FORMAT_MAGIC, *b"KFMD");
            assert_eq!(WPK_FORK_MODULE_STATE_DESCRIPTOR_SIZE, 24);
            assert_eq!(WPK_FORK_MODULE_STATE_REQUIRED_FLAGS, 0b111);
            assert_eq!(
                WPK_FORK_MODULE_STATE_KNOWN_FLAGS,
                WPK_FORK_MODULE_STATE_REQUIRED_FLAGS
            );
            assert_eq!(WPK_FORK_MODULE_STATE_ARENA_VERSION, 1);
            assert_eq!(WPK_FORK_MODULE_STATE_RECORD_VERSION, 1);
            assert_eq!(WPK_FORK_MODULE_STATE_ROOT_POINTER_WORD_OFFSET, 1);
            assert_eq!(WPK_FORK_MODULE_STATE_CHUNK_MAGIC, *b"KFMC");
            assert_eq!(WPK_FORK_MODULE_STATE_CHUNK_KNOWN_FLAGS, 0b11);
            assert_eq!(WPK_FORK_MODULE_STATE_RECORD_MAGIC, *b"KFMR");
            assert_eq!(WPK_FORK_MODULE_STATE_RECORD_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_MODULE_STATE_POINTER_WIDTHS, &[4, 8]);
            assert_eq!(wpk_fork_module_state_chunk_header_size(4), Some(40));
            assert_eq!(wpk_fork_module_state_chunk_header_size(8), Some(56));
            assert_eq!(wpk_fork_module_state_chunk_header_size(16), None);

            let mut previous_number = 0;
            for kind in WPK_FORK_MODULE_STATE_RECORD_KINDS {
                assert!(
                    previous_number < kind.number,
                    "module-state record kinds must be sorted and unique"
                );
                assert!(!kind.name.is_empty());
                previous_number = kind.number;
            }
            assert_eq!(WPK_FORK_MODULE_STATE_RECORD_KINDS.len(), 13);

            assert_eq!(WPK_FORK_MODULE_STATE_MODULE_TEMPLATE_ID_SIZE, 32);
            assert_eq!(WPK_FORK_MODULE_STATE_MODULE_RECORD_PAYLOAD_SIZE, 40);
            assert_eq!(WPK_FORK_MODULE_STATE_TABLE_BASELINE_FINGERPRINT_SIZE, 32);
            assert_eq!(WPK_FORK_MODULE_STATE_TABLE_DESCRIPTOR_PAYLOAD_SIZE, 56);
            assert_eq!(WPK_FORK_MODULE_STATE_ELEMENT_SEGMENT_HEADER_SIZE, 8);
            assert_eq!(WPK_FORK_MODULE_STATE_DATA_SEGMENT_HEADER_SIZE, 8);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENTS_OWNER, 1);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENTS_MAGIC, *b"KFRE");
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENTS_VERSION, 2);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENTS_HEADER_SIZE, 40);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENT_SIZE, 8);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_VERSION, 1);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_MODULE_STATE_REPLAY_EVENT_SEGMENT_CAPACITY, 4080);
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_BINDINGS_MAGIC, *b"KFBG");
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_BINDINGS_OWNER, 2);
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_BINDINGS_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_BINDINGS_ENTRY_SIZE, 40);
            assert_eq!(WPK_FORK_ACTIVATION_CONTINUATIONS_MAGIC, *b"KFAC");
            assert_eq!(WPK_FORK_ACTIVATION_CONTINUATIONS_OWNER, 3);
            assert_eq!(WPK_FORK_ACTIVATION_CONTINUATIONS_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_ACTIVATION_CONTINUATION_ENTRY_SIZE, 16);
            assert_eq!(WPK_FORK_IMPORTED_TABLE_BINDINGS_MAGIC, *b"KFBT");
            assert_eq!(WPK_FORK_IMPORTED_TABLE_BINDINGS_OWNER, 4);
            assert_eq!(WPK_FORK_IMPORTED_TABLE_BINDINGS_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_IMPORTED_TABLE_BINDINGS_ENTRY_SIZE, 24);
            assert_eq!(WPK_FORK_IMPORTED_GLOBALS_MAGIC, *b"KFIG");
            assert_eq!(WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE, 16);
            assert_eq!(WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_KNOWN_FLAGS, 0b11);
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_FLAG_MUTABLE, 0b01);
            assert_eq!(WPK_FORK_IMPORTED_GLOBAL_FLAG_SHARED, 0b10);
            assert_eq!(WPK_FORK_IMPORTED_TABLES_MAGIC, *b"KFIT");
            assert_eq!(WPK_FORK_IMPORTED_TABLES_HEADER_SIZE, 16);
            assert_eq!(WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE, 24);
            assert_eq!(WPK_FORK_GC_CODEC_MAGIC, *b"KFGC");
            assert_eq!(WPK_FORK_GC_CODEC_HEADER_SIZE, 16);
            assert_eq!(WPK_FORK_GC_CODEC_LAYOUT_RECORD_SIZE, 44);
            assert_eq!(WPK_FORK_GC_CODEC_FIELD_RECORD_SIZE, 12);
            assert_eq!(
                WPK_FORK_EXCEPTION_CODEC_SECTION,
                "kandelo.wpk_fork.exception_codec"
            );
            assert_eq!(WPK_FORK_EXCEPTION_CODEC_VERSION, 1);
            assert_eq!(WPK_FORK_EXCEPTION_CODEC_HEADER_SIZE, 8);
            assert_eq!(WPK_FORK_EXCEPTION_CODEC_TAG_RECORD_SIZE, 16);
            assert_eq!(
                WPK_FORK_EXCEPTION_IMPORT_ACTIVATION,
                "__wpk_fork_module_activation"
            );
            assert_eq!(WPK_FORK_MODULE_STATE_MIN_TABLE_PAGE_SHIFT, 4);
            assert_eq!(WPK_FORK_MODULE_STATE_MAX_TABLE_PAGE_SHIFT, 20);
            assert_eq!(WPK_FORK_MODULE_STATE_TABLE_PAGE_SHIFT, 10);
        }

        fn assert_sorted_unique(items: &[&str]) {
            let mut prev = None;
            for item in items {
                if let Some(prev) = prev {
                    assert!(prev < *item, "expected {prev:?} before {item:?} in the sorted, unique list");
                }
                prev = Some(*item);
            }
        }
    }
}

/// Linux fbdev ABI constants and marshalled structs.
///
/// These mirror what musl exposes via `<linux/fb.h>` to programs built with
/// `wasm32posix-cc`. Field order, sizes, and offsets must match the Linux
/// ABI exactly: any change here is a binary-level break and requires
/// bumping [`ABI_VERSION`] (see crate root) and updating
/// `abi/snapshot.json` in the same commit.
pub mod fbdev {
    /// `FBIOGET_VSCREENINFO` — read variable screen info.
    pub const FBIOGET_VSCREENINFO: u32 = 0x4600;
    /// `FBIOPUT_VSCREENINFO` — write variable screen info (mode set).
    pub const FBIOPUT_VSCREENINFO: u32 = 0x4601;
    /// `FBIOGET_FSCREENINFO` — read fixed screen info.
    pub const FBIOGET_FSCREENINFO: u32 = 0x4602;
    /// `FBIOPAN_DISPLAY` — pan / present.
    pub const FBIOPAN_DISPLAY: u32 = 0x4606;

    /// `FB_TYPE_PACKED_PIXELS`.
    pub const FB_TYPE_PACKED_PIXELS: u32 = 0;
    /// `FB_VISUAL_TRUECOLOR`.
    pub const FB_VISUAL_TRUECOLOR: u32 = 2;

    /// Linux `struct fb_bitfield` — one channel of pixel layout.
    /// Total: 12 bytes. No padding.
    #[derive(Debug, Clone, Copy, Default)]
    #[repr(C)]
    pub struct FbBitfield {
        pub offset: u32,
        pub length: u32,
        pub msb_right: u32,
    }

    /// Linux `struct fb_var_screeninfo` — variable screen info.
    ///
    /// Total: 160 bytes. Field offsets are part of the ABI.
    #[derive(Debug, Clone, Copy, Default)]
    #[repr(C)]
    pub struct FbVarScreenInfo {
        pub xres: u32,           // 0
        pub yres: u32,           // 4
        pub xres_virtual: u32,   // 8
        pub yres_virtual: u32,   // 12
        pub xoffset: u32,        // 16
        pub yoffset: u32,        // 20
        pub bits_per_pixel: u32, // 24
        pub grayscale: u32,      // 28
        pub red: FbBitfield,     // 32 (12)
        pub green: FbBitfield,   // 44 (12)
        pub blue: FbBitfield,    // 56 (12)
        pub transp: FbBitfield,  // 68 (12)
        pub nonstd: u32,         // 80
        pub activate: u32,       // 84
        pub height: u32,         // 88
        pub width: u32,          // 92
        pub accel_flags: u32,    // 96
        pub pixclock: u32,       // 100
        pub left_margin: u32,    // 104
        pub right_margin: u32,   // 108
        pub upper_margin: u32,   // 112
        pub lower_margin: u32,   // 116
        pub hsync_len: u32,      // 120
        pub vsync_len: u32,      // 124
        pub sync: u32,           // 128
        pub vmode: u32,          // 132
        pub rotate: u32,         // 136
        pub colorspace: u32,     // 140
        pub reserved: [u32; 4],  // 144 (16)
                                 // total: 160
    }

    /// Linux `struct fb_fix_screeninfo` — fixed screen info (32-bit user-space
    /// flavour, total 80 bytes).
    ///
    /// On native Linux this struct uses native pointer width for `smem_start`
    /// and `mmio_start`. fbDOOM only reads `id`, `smem_len`, `line_length`,
    /// `type`, and `visual` — we report 0 for the address-shaped fields,
    /// keeping the struct 32-bit-flavoured to match what musl's
    /// `<linux/fb.h>` exposes to user-space programs built with `wasm32posix-cc`.
    /// The trailing `_pad_to_80` aligns this to the 80-byte size that musl
    /// programs (and the kernel ABI snapshot) expect.
    #[derive(Debug, Clone, Copy, Default)]
    #[repr(C)]
    pub struct FbFixScreenInfo {
        pub id: [u8; 16],         // 0
        pub smem_start: u32,      // 16  (always 0 in our model)
        pub smem_len: u32,        // 20
        pub fb_type: u32,         // 24  (FB_TYPE_PACKED_PIXELS)
        pub type_aux: u32,        // 28
        pub visual: u32,          // 32  (FB_VISUAL_TRUECOLOR)
        pub xpanstep: u16,        // 36
        pub ypanstep: u16,        // 38
        pub ywrapstep: u16,       // 40
        pub _pad: u16,            // 42
        pub line_length: u32,     // 44
        pub mmio_start: u32,      // 48  (always 0)
        pub mmio_len: u32,        // 52
        pub accel: u32,           // 56
        pub capabilities: u16,    // 60
        pub reserved: [u16; 3],   // 62 (6)
        pub _pad_to_80: [u8; 12], // 68 (12) → 80
    }
}

#[cfg(test)]
mod fbdev_tests {
    use super::fbdev::*;
    use core::mem::size_of;

    #[test]
    fn struct_sizes_match_linux_abi() {
        assert_eq!(size_of::<FbBitfield>(), 12);
        assert_eq!(size_of::<FbVarScreenInfo>(), 160);
        assert_eq!(size_of::<FbFixScreenInfo>(), 80);
    }
}

/// OSS (Open Sound System) ABI constants.
///
/// This is Kandelo's owned wasm32 source ABI, informed by canonical OSS and
/// FreeBSD's PCM frontend. Every supported command has real state semantics;
/// unsupported capture, duplex, trigger, and mmap operations remain errors.
pub mod oss {
    // Pin canonical OSS ioctl encodings explicitly so the SDK header and Rust
    // frontend cannot inherit or drift with a host operating system's ABI.

    /// `SNDCTL_DSP_RESET` — flush + stop. No argument.
    pub const SNDCTL_DSP_RESET: u32 = 0x00005000;
    /// `SNDCTL_DSP_SYNC` — block until output drains. No argument.
    pub const SNDCTL_DSP_SYNC: u32 = 0x00005001;
    /// `SNDCTL_DSP_SPEED` — get/set sample rate. inout: i32 hz.
    pub const SNDCTL_DSP_SPEED: u32 = 0xc0045002;
    /// `SNDCTL_DSP_STEREO` — get/set channel count via boolean. inout: i32 (0=mono, 1=stereo).
    pub const SNDCTL_DSP_STEREO: u32 = 0xc0045003;
    /// `SNDCTL_DSP_GETBLKSIZE` — preferred fragment size. out: i32 bytes.
    pub const SNDCTL_DSP_GETBLKSIZE: u32 = 0xc0045004;
    /// FreeBSD's distinct block-size setter; pinned for source ABI but unsupported.
    pub const SNDCTL_DSP_SETBLKSIZE: u32 = 0x40045004;
    /// `SNDCTL_DSP_SETFMT` — get/set sample format. inout: i32 AFMT_*.
    pub const SNDCTL_DSP_SETFMT: u32 = 0xc0045005;
    /// `SNDCTL_DSP_CHANNELS` — get/set explicit channel count. inout: i32.
    pub const SNDCTL_DSP_CHANNELS: u32 = 0xc0045006;
    /// Legacy PCM filter control; pinned for source ABI but unsupported.
    pub const SOUND_PCM_WRITE_FILTER: u32 = 0xc0045007;
    /// `SNDCTL_DSP_POST` — start playback of queued output. No argument.
    pub const SNDCTL_DSP_POST: u32 = 0x00005008;
    /// Legacy fragment subdivision control; pinned for source ABI but unsupported.
    pub const SNDCTL_DSP_SUBDIVIDE: u32 = 0xc0045009;
    /// `SNDCTL_DSP_GETFMTS` — bitmask of supported formats. out: i32 AFMT_* mask.
    pub const SNDCTL_DSP_GETFMTS: u32 = 0x8004500b;
    /// `SNDCTL_DSP_SETFRAGMENT` — fragment-size hint. inout: i32.
    pub const SNDCTL_DSP_SETFRAGMENT: u32 = 0xc004500a;
    /// `SNDCTL_DSP_GETOSPACE` — immediately writable output geometry.
    pub const SNDCTL_DSP_GETOSPACE: u32 = 0x8010500c;
    /// Canonical capture query; pinned for source ABI but unsupported.
    pub const SNDCTL_DSP_GETISPACE: u32 = 0x8010500d;
    /// `SNDCTL_DSP_NONBLOCK` — enable non-blocking mode on this OFD.
    pub const SNDCTL_DSP_NONBLOCK: u32 = 0x0000500e;
    /// `SNDCTL_DSP_GETCAPS` — query truthful PCM capabilities.
    pub const SNDCTL_DSP_GETCAPS: u32 = 0x8004500f;
    /// Canonical trigger controls; pinned for source ABI but unsupported.
    pub const SNDCTL_DSP_SETTRIGGER: u32 = 0x40045010;
    pub const SNDCTL_DSP_GETTRIGGER: u32 = 0x80045010;
    /// Canonical capture position; pinned for source ABI but unsupported.
    pub const SNDCTL_DSP_GETIPTR: u32 = 0x800c5011;
    /// `SNDCTL_DSP_GETOPTR` — query monotonic output position.
    pub const SNDCTL_DSP_GETOPTR: u32 = 0x800c5012;
    /// Canonical mmap-buffer operations; pinned for source ABI but unsupported.
    pub const SNDCTL_DSP_MAPINBUF: u32 = 0x80085013;
    pub const SNDCTL_DSP_MAPOUTBUF: u32 = 0x80085014;
    /// Canonical synchronization/duplex controls; pinned but unsupported.
    pub const SNDCTL_DSP_SETSYNCRO: u32 = 0x00005015;
    pub const SNDCTL_DSP_SETDUPLEX: u32 = 0x00005016;
    /// `SNDCTL_DSP_GETODELAY` — queued, not-yet-played output bytes.
    pub const SNDCTL_DSP_GETODELAY: u32 = 0x80045017;
    /// Read-only aliases used by portable OSS clients.
    pub const SOUND_PCM_READ_RATE: u32 = 0x80045002;
    pub const SOUND_PCM_READ_BITS: u32 = 0x80045005;
    pub const SOUND_PCM_READ_CHANNELS: u32 = 0x80045006;
    pub const SOUND_PCM_READ_FILTER: u32 = 0x80045007;

    /// Values accepted by the canonical (currently unsupported) trigger ioctls.
    pub const PCM_ENABLE_INPUT: u32 = 0x0000_0001;
    pub const PCM_ENABLE_OUTPUT: u32 = 0x0000_0002;

    /// `AFMT_QUERY` — query the current format without changing it.
    pub const AFMT_QUERY: u32 = 0;
    // Keep the canonical OSS/FreeBSD format namespace available to source
    // consumers even when the initial playback core does not implement a
    // particular encoding.  `GETFMTS` advertises only `SUPPORTED_FORMATS`,
    // and `SETFMT` rejects every other value.
    pub const AFMT_MU_LAW: u32 = 0x0000_0001;
    pub const AFMT_A_LAW: u32 = 0x0000_0002;
    pub const AFMT_IMA_ADPCM: u32 = 0x0000_0004;
    /// `AFMT_U8` — unsigned 8-bit PCM.
    pub const AFMT_U8: u32 = 0x0000_0008;
    /// `AFMT_S16_LE` — signed 16-bit little-endian PCM.
    pub const AFMT_S16_LE: u32 = 0x0000_0010;
    /// `AFMT_S16_BE` — signed 16-bit big-endian PCM.
    pub const AFMT_S16_BE: u32 = 0x0000_0020;
    pub const AFMT_S8: u32 = 0x0000_0040;
    pub const AFMT_U16_LE: u32 = 0x0000_0080;
    pub const AFMT_U16_BE: u32 = 0x0000_0100;
    pub const AFMT_MPEG: u32 = 0x0000_0200;
    pub const AFMT_AC3: u32 = 0x0000_0400;
    pub const AFMT_S32_LE: u32 = 0x0000_1000;
    pub const AFMT_S32_BE: u32 = 0x0000_2000;
    pub const AFMT_U32_LE: u32 = 0x0000_4000;
    pub const AFMT_U32_BE: u32 = 0x0000_8000;
    pub const AFMT_S24_LE: u32 = 0x0001_0000;
    pub const AFMT_S24_BE: u32 = 0x0002_0000;
    pub const AFMT_U24_LE: u32 = 0x0004_0000;
    pub const AFMT_U24_BE: u32 = 0x0008_0000;
    pub const AFMT_F32_LE: u32 = 0x1000_0000;
    pub const AFMT_F32_BE: u32 = 0x2000_0000;

    pub const SUPPORTED_FORMATS: u32 = AFMT_U8 | AFMT_S16_LE | AFMT_S16_BE;

    // OSS4/FreeBSD core capability bits. The SDK exposes these names for
    // source compatibility; only output/default/virtual are advertised.
    pub const PCM_CAP_REVISION: u32 = 0x0000_00ff;
    pub const PCM_CAP_DUPLEX: u32 = 0x0000_0100;
    pub const PCM_CAP_REALTIME: u32 = 0x0000_0200;
    pub const PCM_CAP_BATCH: u32 = 0x0000_0400;
    pub const PCM_CAP_COPROC: u32 = 0x0000_0800;
    pub const PCM_CAP_TRIGGER: u32 = 0x0000_1000;
    pub const PCM_CAP_MMAP: u32 = 0x0000_2000;
    pub const PCM_CAP_MULTI: u32 = 0x0000_4000;
    pub const PCM_CAP_BIND: u32 = 0x0000_8000;
    pub const PCM_CAP_INPUT: u32 = 0x0001_0000;
    pub const PCM_CAP_OUTPUT: u32 = 0x0002_0000;
    pub const PCM_CAP_VIRTUAL: u32 = 0x0004_0000;
    pub const PCM_CAP_DEFAULT: u32 = 0x4000_0000;
    pub const SUPPORTED_CAPS: u32 = PCM_CAP_OUTPUT | PCM_CAP_VIRTUAL | PCM_CAP_DEFAULT;

    /// Wasm32-owned layout of OSS `audio_buf_info`.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct AudioBufInfo {
        pub fragments: i32,
        pub fragstotal: i32,
        pub fragsize: i32,
        pub bytes: i32,
    }

    /// Wasm32-owned layout of OSS `count_info`.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct CountInfo {
        pub bytes: i32,
        pub blocks: i32,
        pub ptr: i32,
    }

}

/// `/dev/kandelo/clipboard`: host clipboard text offered to a guest agent.
///
/// The owner of the computer offers UTF-8 text
/// ([`machine_request_wire::KIND_OFFER_TEXT`]). The single process that holds
/// the device open (the clipboard agent) reads each offer as one record — a
/// [`ClipboardRecordHeader`] followed by `len` payload bytes — and
/// acknowledges it by writing a [`ClipboardAck`]. In the other direction
/// the agent writes the desktop's selection as a `KIND_GUEST_TEXT` record,
/// which the owner asks for ([`machine_request_wire::KIND_NEXT_SELECTION`]).
/// The generated `<kandelo/clipboard.h>` mirrors these values for C agents.
pub mod clipboard {
    /// Device path; `open()` of it is how an agent claims the device.
    pub const DEVICE_PATH: &str = "/dev/kandelo/clipboard";
    /// `ClipboardRecordHeader::version` for the layout below.
    pub const RECORD_VERSION: u32 = 1;
    /// `ClipboardRecordHeader::kind`: the payload is UTF-8 text the host
    /// offers as the new clipboard contents.
    pub const KIND_OFFER_TEXT: u32 = 1;
    /// `ClipboardRecordHeader::kind` of a record the agent WRITES: the
    /// desktop's new selection, as UTF-8 text, for the host to copy out.
    /// `seq` is unused (0).
    pub const KIND_GUEST_TEXT: u32 = 2;
    /// Largest payload an offer may carry. The host refuses larger text
    /// before offering it and the kernel refuses it again with EMSGSIZE;
    /// clipboard text is never truncated.
    pub const MAX_TEXT_BYTES: u32 = 1024 * 1024;
    /// Unused since the kernel reports an offer's outcome itself. Part of the
    /// frozen program surface, as is [`ACK_UNKNOWN_SEQ`].
    pub const ACK_PENDING: i32 = 1;
    /// How long a host request waits for the agent when the host names no
    /// time of its own.
    pub const DEFAULT_WAIT_MS: u32 = 2_000;
    /// -ECANCELED (musl's 125): a newer offer replaced this one.
    pub const ACK_SUPERSEDED: i32 = -125;
    /// -ENXIO: the agent closed the device before answering.
    pub const ACK_NO_AGENT: i32 = -6;
    /// -ENOENT: no offer with this sequence number was ever made.
    pub const ACK_UNKNOWN_SEQ: i32 = -2;

    /// One record as read from the device, little-endian.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ClipboardRecordHeader {
        pub version: u32,
        pub kind: u32,
        /// Offer sequence number, never 0; echoed in the acknowledgement.
        pub seq: u32,
        /// Payload bytes that follow the header.
        pub len: u32,
    }

    /// What the agent writes back after handling an offer.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ClipboardAck {
        pub seq: u32,
        /// 0 once the selection is installed, else a negative errno.
        pub status: i32,
    }

    pub const RECORD_HEADER_SIZE: u32 = core::mem::size_of::<ClipboardRecordHeader>() as u32;
    pub const ACK_SIZE: u32 = core::mem::size_of::<ClipboardAck>() as u32;
    const _: () = assert!(RECORD_HEADER_SIZE == 16);
    const _: () = assert!(ACK_SIZE == 8);
}

/// Implementation-neutral PCM host transport contract.
pub mod pcm {
    pub const PCM_TRANSPORT_MAGIC: u32 = 0x314d_4350; // "PCM1" LE
    pub const PCM_TRANSPORT_VERSION: u32 = 1;
    pub const PCM_TRANSPORT_HEADER_BYTES: u32 = 128;
    pub const PCM_TRANSPORT_RING_BYTES: u32 = 64 * 1024;
    pub const PCM_TRANSPORT_BYTES: u32 = PCM_TRANSPORT_HEADER_BYTES + PCM_TRANSPORT_RING_BYTES;

    pub const PCM_STATE_CLOSED: u32 = 0;
    pub const PCM_STATE_STOPPED: u32 = 1;
    pub const PCM_STATE_RUNNING: u32 = 2;
    pub const PCM_STATE_DRAINING: u32 = 3;

    pub const PCM_FORMAT_UNKNOWN: u32 = 0;
    pub const PCM_FORMAT_U8: u32 = 1;
    pub const PCM_FORMAT_S16_LE: u32 = 2;
    pub const PCM_FORMAT_S16_BE: u32 = 3;

    pub const PCM_TRANSPORT_UNCLAIMED: u32 = 0;
    /// Nobody hears the device. The kernel plays it to nowhere, in real time.
    pub const PCM_TRANSPORT_SILENT: u32 = 1;
    /// The host plays the device and moves the consumer cursor.
    pub const PCM_TRANSPORT_SHARED_CLOCK: u32 = 2;

    /// Kernel is publishing a new multi-field stream configuration. Host
    /// clocks must render silence and avoid cursor publication until clear.
    pub const PCM_FLAG_CONFIGURING: u32 = 1 << 0;
    /// Playback is currently in an underrun episode. The first transition
    /// into an episode increments `PcmSharedControl::underruns`.
    pub const PCM_FLAG_UNDERRUN_ACTIVE: u32 = 1 << 1;
    /// The attached physical sink failed permanently. Suspension and browser
    /// user-activation waits are recoverable and must not set this bit.
    pub const PCM_FLAG_FATAL_ERROR: u32 = 1 << 2;

    /// Versioned PCM-only header shared with browser AudioWorklets and Node
    /// sinks. Every field is a 32-bit word so JS can use `Atomics` directly.
    /// The three u64 cursors use odd/even seqlocks around low/high words.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct PcmSharedControl {
        pub magic: u32,
        pub version: u32,
        pub header_bytes: u32,
        pub physical_capacity_bytes: u32,
        pub active_capacity_bytes: u32,
        pub format: u32,
        pub rate: u32,
        pub channels: u32,
        pub frame_bytes: u32,
        pub fragment_bytes: u32,
        pub fragment_count: u32,
        pub state: u32,
        pub generation: u32,
        pub flags: u32,
        pub transport_mode: u32,
        pub producer_seq: u32,
        pub producer_lo: u32,
        pub producer_hi: u32,
        pub consumer_seq: u32,
        pub consumer_lo: u32,
        pub consumer_hi: u32,
        pub discard_seq: u32,
        pub discard_lo: u32,
        pub discard_hi: u32,
        pub underruns: u32,
        pub wake_seq: u32,
        pub reserved: [u32; 6],
    }
}

#[cfg(test)]
mod oss_abi_tests {
    use super::oss::*;
    use super::pcm::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn ioctl_values_and_struct_layouts_are_pinned() {
        assert_eq!(SNDCTL_DSP_RESET, 0x0000_5000);
        assert_eq!(SNDCTL_DSP_SYNC, 0x0000_5001);
        assert_eq!(SNDCTL_DSP_SPEED, 0xc004_5002);
        assert_eq!(SNDCTL_DSP_STEREO, 0xc004_5003);
        assert_eq!(SNDCTL_DSP_GETBLKSIZE, 0xc004_5004);
        assert_eq!(SNDCTL_DSP_SETBLKSIZE, 0x4004_5004);
        assert_eq!(SNDCTL_DSP_SETFMT, 0xc004_5005);
        assert_eq!(SNDCTL_DSP_CHANNELS, 0xc004_5006);
        assert_eq!(SOUND_PCM_WRITE_FILTER, 0xc004_5007);
        assert_eq!(SNDCTL_DSP_POST, 0x0000_5008);
        assert_eq!(SNDCTL_DSP_SUBDIVIDE, 0xc004_5009);
        assert_eq!(SNDCTL_DSP_SETFRAGMENT, 0xc004_500a);
        assert_eq!(SNDCTL_DSP_GETFMTS, 0x8004_500b);
        assert_eq!(SNDCTL_DSP_GETOSPACE, 0x8010_500c);
        assert_eq!(SNDCTL_DSP_GETISPACE, 0x8010_500d);
        assert_eq!(SNDCTL_DSP_NONBLOCK, 0x0000_500e);
        assert_eq!(SNDCTL_DSP_GETCAPS, 0x8004_500f);
        assert_eq!(SNDCTL_DSP_SETTRIGGER, 0x4004_5010);
        assert_eq!(SNDCTL_DSP_GETTRIGGER, 0x8004_5010);
        assert_eq!(SNDCTL_DSP_GETIPTR, 0x800c_5011);
        assert_eq!(SNDCTL_DSP_GETOPTR, 0x800c_5012);
        assert_eq!(SNDCTL_DSP_MAPINBUF, 0x8008_5013);
        assert_eq!(SNDCTL_DSP_MAPOUTBUF, 0x8008_5014);
        assert_eq!(SNDCTL_DSP_SETSYNCRO, 0x0000_5015);
        assert_eq!(SNDCTL_DSP_SETDUPLEX, 0x0000_5016);
        assert_eq!(SNDCTL_DSP_GETODELAY, 0x8004_5017);
        assert_eq!(SOUND_PCM_READ_RATE, 0x8004_5002);
        assert_eq!(SOUND_PCM_READ_BITS, 0x8004_5005);
        assert_eq!(SOUND_PCM_READ_CHANNELS, 0x8004_5006);
        assert_eq!(SOUND_PCM_READ_FILTER, 0x8004_5007);
        assert_eq!(PCM_ENABLE_INPUT, 0x0000_0001);
        assert_eq!(PCM_ENABLE_OUTPUT, 0x0000_0002);
        assert_eq!(AFMT_QUERY, 0x0000_0000);
        assert_eq!(AFMT_MU_LAW, 0x0000_0001);
        assert_eq!(AFMT_A_LAW, 0x0000_0002);
        assert_eq!(AFMT_IMA_ADPCM, 0x0000_0004);
        assert_eq!(AFMT_U8, 0x0000_0008);
        assert_eq!(AFMT_S16_LE, 0x0000_0010);
        assert_eq!(AFMT_S16_BE, 0x0000_0020);
        assert_eq!(AFMT_S8, 0x0000_0040);
        assert_eq!(AFMT_U16_LE, 0x0000_0080);
        assert_eq!(AFMT_U16_BE, 0x0000_0100);
        assert_eq!(AFMT_MPEG, 0x0000_0200);
        assert_eq!(AFMT_AC3, 0x0000_0400);
        assert_eq!(AFMT_S32_LE, 0x0000_1000);
        assert_eq!(AFMT_S32_BE, 0x0000_2000);
        assert_eq!(AFMT_U32_LE, 0x0000_4000);
        assert_eq!(AFMT_U32_BE, 0x0000_8000);
        assert_eq!(AFMT_S24_LE, 0x0001_0000);
        assert_eq!(AFMT_S24_BE, 0x0002_0000);
        assert_eq!(AFMT_U24_LE, 0x0004_0000);
        assert_eq!(AFMT_U24_BE, 0x0008_0000);
        assert_eq!(AFMT_F32_LE, 0x1000_0000);
        assert_eq!(AFMT_F32_BE, 0x2000_0000);
        assert_eq!(SUPPORTED_FORMATS, 0x0000_0038);
        assert_eq!(PCM_CAP_REVISION, 0x0000_00ff);
        assert_eq!(PCM_CAP_DUPLEX, 0x0000_0100);
        assert_eq!(PCM_CAP_REALTIME, 0x0000_0200);
        assert_eq!(PCM_CAP_BATCH, 0x0000_0400);
        assert_eq!(PCM_CAP_COPROC, 0x0000_0800);
        assert_eq!(PCM_CAP_TRIGGER, 0x0000_1000);
        assert_eq!(PCM_CAP_MMAP, 0x0000_2000);
        assert_eq!(PCM_CAP_MULTI, 0x0000_4000);
        assert_eq!(PCM_CAP_BIND, 0x0000_8000);
        assert_eq!(PCM_CAP_INPUT, 0x0001_0000);
        assert_eq!(PCM_CAP_OUTPUT, 0x0002_0000);
        assert_eq!(PCM_CAP_VIRTUAL, 0x0004_0000);
        assert_eq!(PCM_CAP_DEFAULT, 0x4000_0000);
        assert_eq!(size_of::<AudioBufInfo>(), 16);
        assert_eq!(align_of::<AudioBufInfo>(), 4);
        assert_eq!(offset_of!(AudioBufInfo, fragments), 0);
        assert_eq!(offset_of!(AudioBufInfo, fragstotal), 4);
        assert_eq!(offset_of!(AudioBufInfo, fragsize), 8);
        assert_eq!(offset_of!(AudioBufInfo, bytes), 12);
        assert_eq!(size_of::<CountInfo>(), 12);
        assert_eq!(align_of::<CountInfo>(), 4);
        assert_eq!(offset_of!(CountInfo, bytes), 0);
        assert_eq!(offset_of!(CountInfo, blocks), 4);
        assert_eq!(offset_of!(CountInfo, ptr), 8);
    }

    #[test]
    fn pcm_transport_layout_is_fixed_for_js_atomics() {
        assert_eq!(size_of::<PcmSharedControl>(), 128);
        assert_eq!(align_of::<PcmSharedControl>(), 4);
        assert_eq!(offset_of!(PcmSharedControl, active_capacity_bytes), 16);
        assert_eq!(offset_of!(PcmSharedControl, state), 44);
        assert_eq!(offset_of!(PcmSharedControl, producer_seq), 60);
        assert_eq!(offset_of!(PcmSharedControl, consumer_seq), 72);
        assert_eq!(offset_of!(PcmSharedControl, discard_seq), 84);
        assert_eq!(offset_of!(PcmSharedControl, underruns), 96);
        assert_eq!(offset_of!(PcmSharedControl, wake_seq), 100);
        assert_eq!(PCM_FLAG_CONFIGURING, 1);
        assert_eq!(PCM_FLAG_UNDERRUN_ACTIVE, 2);
        assert_eq!(PCM_FLAG_FATAL_ERROR, 4);
        assert_eq!(PCM_TRANSPORT_BYTES, 65_664);
    }
}

/// The old GL stack's ABI: ioctl numbers, opcode tables, and marshalled
/// argument structs for `/dev/dri/renderD128`.
///
/// Frozen ABI-56 record; the kernel answers this request ENODEV since the
/// Rust GPU switch. Every `GLIO_*` request here is one of those requests.
/// Programs built against the C `libEGL`/`libGLESv2` the SDK shipped before
/// the switch carry these numbers, layouts and tables, and the program
/// digest covers them, so they stay byte-identical. No kernel or host code
/// decodes them any more (`dri::old_gl` in runtime-core); GL runs through
/// the kgpu driver, `kandelo-gl`. Never change or reuse an entry.
pub mod gl {
    /// Cmdbuf mmap length (1 MiB). Single fixed size in v1; see
    /// the design doc §3 "Cmdbuf overflow".
    pub const CMDBUF_LEN: usize = 1 << 20;

    /// Version of the GLES op-table. Bumped independently of `ABI_VERSION`
    /// when the cmdbuf opcode set changes; the libGLESv2 stub records this
    /// at compile time; GLIO_INIT accepts compatible versions 1..=OP_VERSION.
    pub const OP_VERSION: u32 = 18;
    /// Operation table bound into the supported ABI-56 program snapshot.
    /// This is the existing table those binaries requested, not the maximum
    /// additive table accepted by the current runtime. Keep its layouts and
    /// meanings unchanged as OP_VERSION advances through GLIO_INIT negotiation.
    pub const BASELINE_OP_VERSION: u32 = 17;
    /// One owned TLV replaces public-name staging for bounded client draws.
    /// Keep this record in the program digest even during the unpublished epoch.
    pub mod inline_client_draw {
        pub const HEADER_BYTES: u32 = 16;
        pub const ATTRIBUTE_BYTES: u32 = 20;
        pub const MAX_BYTES: u32 = 65535;
        pub const MAX_ATTRIBUTES: u32 = 16;
    }
    /// Private mode of the existing foreign-BO bind ioctl. Its result is a
    /// source token for QOP_IMAGE_TARGET, never a public GLES texture name.
    pub const IMAGE_SOURCE_TARGET: u32 = 0x5750_4b49;

    // --- ioctl request numbers (DRM 'D' magic, starting at 0x40) -----------

    // GLIO_INIT creates a display generation or joins a live display OFD.
    pub const GLIO_INIT: u32 = 0x40;
    pub const GLIO_TERMINATE: u32 = 0x41;
    pub const GLIO_CREATE_CONTEXT: u32 = 0x42;
    pub const GLIO_DESTROY_CONTEXT: u32 = 0x43;
    pub const GLIO_CREATE_SURFACE: u32 = 0x44;
    pub const GLIO_DESTROY_SURFACE: u32 = 0x45;
    pub const GLIO_MAKE_CURRENT: u32 = 0x46;
    pub const GLIO_SUBMIT: u32 = 0x47;
    pub const GLIO_PRESENT: u32 = 0x48;
    pub const GLIO_QUERY: u32 = 0x49;
    pub const GLIO_UPDATE_SURFACE: u32 = 0x4A;
    /// Ordered nonempty submit prefix followed by one checked query. Phase
    /// errors are returned in-band; ioctl success alone is not GL acceptance.
    pub const GLIO_SUBMIT_QUERY: u32 = 0x4B;
    pub const SUBMIT_QUERY_PHASE_SUBMIT: u32 = 1;
    pub const SUBMIT_QUERY_PHASE_QUERY: u32 = 2;
    pub const SUBMIT_QUERY_REPLY_MAGIC: u32 = 0x4753_5131;

    pub const SESSION_DISPLAY: u32 = 1;
    pub const SESSION_OBJECTS: u32 = 2;

    // --- surface kind tags -------------------------------------------------

    /// `kind` value for the bound canvas surface.
    pub const WPK_SURFACE_DEFAULT: u32 = 1;
    /// `kind` value for an off-screen pbuffer surface (Phase C).
    pub const WPK_SURFACE_PBUFFER: u32 = 2;

    // --- surface storage configs ------------------------------------------

    /// Low byte of `GlSurfaceAttrs.config_id`: RGBA8 color with
    /// DEPTH24_STENCIL8 ancillary storage, the only surface format.
    pub const WPK_SURFACE_CONFIG_RGBA8_D24S8: u32 = 1;
    /// Bits 8..16 of a creation `config_id`: color/depth/stencil sample
    /// count. Zero is single-sampled storage; a multisampled surface renders
    /// into renderbuffers of exactly this many samples and resolves them into
    /// its single-sampled storage. One sample is not a multisample buffer.
    pub const WPK_SURFACE_CONFIG_SAMPLES_SHIFT: u32 = 8;
    /// Largest sample count the creation word and capability mask can name.
    pub const WPK_SURFACE_CONFIG_MAX_SAMPLES: u32 = 31;
    /// Creation `config_id` for RGBA8/D24S8 storage with `samples` samples.
    pub const fn surface_config(samples: u32) -> u32 {
        WPK_SURFACE_CONFIG_RGBA8_D24S8 | (samples << WPK_SURFACE_CONFIG_SAMPLES_SHIFT)
    }
    /// The kernel validates the shape of the word; the host validates the
    /// sample count against its renderer's supported counts.
    pub const fn surface_config_valid(config_id: u32) -> bool {
        let samples = config_id >> WPK_SURFACE_CONFIG_SAMPLES_SHIFT;
        config_id & 0xff == WPK_SURFACE_CONFIG_RGBA8_D24S8
            && (samples == 0 || (samples >= 2 && samples <= WPK_SURFACE_CONFIG_MAX_SAMPLES))
    }
    /// `QOP_SURFACE_CAPABILITIES` reply lengths: [max width, max height,
    /// max pixels, QUERY_REPLY_MAGIC], or with the u32 supported sample-count
    /// mask (bit n = n samples) inserted before the magic.
    pub const SURFACE_CAPABILITIES_LEN: u32 = 16;
    pub const SURFACE_CAPABILITIES_SAMPLES_LEN: u32 = 20;

    /// Upper bound on `GlQueryInfo.in_buf_len` / `out_buf_len`. The
    /// kernel allocates scratch buffers of these sizes before forwarding
    /// the query to the host; capping prevents a malicious wasm process
    /// from passing `0xFFFFFFFE` and OOMing the kernel worker.
    ///
    /// 64 KiB comfortably fits every realistic sync-query output: shader
    /// info logs (typically ~1 KB), program info logs, `glGetString`
    /// results, framebuffer-completeness, and `glReadPixels` of a 64×64
    /// RGBA thumbnail (16 KB). Demos that need to read back a full
    /// framebuffer should do it in tiles.
    pub const MAX_QUERY_IN_LEN: u32 = 64 * 1024;
    pub const MAX_QUERY_OUT_LEN: u32 = 64 * 1024;

    // --- cmdbuf opcodes (mirrored in host/src/webgl/ops.ts) ----------------
    //
    // Layout: TLV `{u16 op, u16 payload_len, payload[payload_len]}` little-
    // endian. Payload formats are documented inline next to the libGLESv2
    // stub call sites in glue/libglesv2_stub.c (Phase C).

    pub const OP_CLEAR: u16 = 0x0001;
    pub const OP_CLEAR_COLOR: u16 = 0x0002;
    pub const OP_VIEWPORT: u16 = 0x0003;
    pub const OP_SCISSOR: u16 = 0x0004;
    pub const OP_ENABLE: u16 = 0x0005;
    pub const OP_DISABLE: u16 = 0x0006;
    pub const OP_BLEND_FUNC: u16 = 0x0007;
    pub const OP_DEPTH_FUNC: u16 = 0x0008;
    pub const OP_CULL_FACE: u16 = 0x0009;
    pub const OP_FRONT_FACE: u16 = 0x000A;
    pub const OP_LINE_WIDTH: u16 = 0x000B;
    pub const OP_PIXEL_STOREI: u16 = 0x000C;
    /// `glBlendFuncSeparate(srcRGB, dstRGB, srcAlpha, dstAlpha)`: four u32.
    pub const OP_BLEND_FUNC_SEPARATE: u16 = 0x000D;
    /// `glBlendEquationSeparate(modeRGB, modeAlpha)`: two u32. `glBlendEquation`
    /// encodes as this op with both modes equal.
    pub const OP_BLEND_EQUATION_SEPARATE: u16 = 0x000E;

    pub const OP_GEN_BUFFERS: u16 = 0x0100;
    pub const OP_DELETE_BUFFERS: u16 = 0x0101;
    pub const OP_BIND_BUFFER: u16 = 0x0102;
    pub const OP_BUFFER_DATA: u16 = 0x0103;
    pub const OP_BUFFER_SUB_DATA: u16 = 0x0104;
    /// Private client-array upload transaction: retain/restore actual ARRAY identity.
    /// Both records have an empty payload and are local to the context.
    pub const OP_BEGIN_CLIENT_ARRAY: u16 = 0x0105;
    pub const OP_END_CLIENT_ARRAY: u16 = 0x0106;
    /// Private retained buffer definition; legacy BufferData is unchanged.
    pub const OP_BUFFER_DATA_SNAPSHOT: u16 = 0x0107;

    pub const OP_GEN_TEXTURES: u16 = 0x0200;
    pub const OP_DELETE_TEXTURES: u16 = 0x0201;
    pub const OP_BIND_TEXTURE: u16 = 0x0202;
    pub const OP_TEX_IMAGE_2D: u16 = 0x0203;
    pub const OP_TEX_SUB_IMAGE_2D: u16 = 0x0204;
    /// Version 18: same 36-byte RGBA/UNSIGNED_BYTE header; BGRA8 source pixels.
    pub const OP_TEX_SUB_IMAGE_2D_BGRA8: u16 = 0x020D;
    pub const OP_TEX_PARAMETERI: u16 = 0x0205;
    pub const OP_ACTIVE_TEXTURE: u16 = 0x0206;
    pub const OP_GENERATE_MIPMAP: u16 = 0x0207;

    pub const OP_CREATE_SHADER: u16 = 0x0300;
    pub const OP_SHADER_SOURCE: u16 = 0x0301;
    pub const OP_COMPILE_SHADER: u16 = 0x0302;
    pub const OP_DELETE_SHADER: u16 = 0x0303;
    pub const OP_CREATE_PROGRAM: u16 = 0x0304;
    pub const OP_ATTACH_SHADER: u16 = 0x0305;
    pub const OP_LINK_PROGRAM: u16 = 0x0306;
    pub const OP_USE_PROGRAM: u16 = 0x0307;
    pub const OP_BIND_ATTRIB_LOCATION: u16 = 0x0308;
    pub const OP_DELETE_PROGRAM: u16 = 0x0309;
    pub const OP_DETACH_SHADER: u16 = 0x030A;
    pub const OP_VALIDATE_PROGRAM: u16 = 0x030B;
    pub const OP_USE_PROGRAM_JOURNAL: u16 = 0x030C;

    pub const OP_UNIFORM1I: u16 = 0x0400;
    pub const OP_UNIFORM1F: u16 = 0x0401;
    pub const OP_UNIFORM2F: u16 = 0x0402;
    pub const OP_UNIFORM3F: u16 = 0x0403;
    pub const OP_UNIFORM4F: u16 = 0x0404;
    pub const OP_UNIFORM_MATRIX4FV: u16 = 0x0405;
    /// `glUniform4fv(location, count, value)` — vector form. es2gears uses
    /// this for the directional light position. `OP_UNIFORM4F` (scalar) is a
    /// different signature; both are needed.
    pub const OP_UNIFORM4FV: u16 = 0x0406;

    pub const OP_ENABLE_VERTEX_ATTRIB_ARRAY: u16 = 0x0500;
    pub const OP_DISABLE_VERTEX_ATTRIB_ARRAY: u16 = 0x0501;
    pub const OP_VERTEX_ATTRIB_POINTER: u16 = 0x0502;
    pub const OP_DRAW_ARRAYS: u16 = 0x0503;
    /// Bounded, owned client-array bytes and one nonindexed draw. Never public buffer names.
    pub const OP_DRAW_CLIENT_ARRAYS: u16 = 0x0506;
    /// Own-context buffer generations; no guest address or public name.
    pub const OP_DRAW_BUFFER_SNAPSHOTS: u16 = 0x0507;
    pub const OP_DRAW_PREPARED_INLINE_COMPACT: u16 = 0x050c;
    pub const OP_DRAW_PREPARED_INLINE: u16 = 0x050b;
    pub const OP_DRAW_PREPARED_SNAPSHOTS: u16 = 0x050a;
    pub const OP_DRAW_FRAMEBUFFER_SNAPSHOTS: u16 = 0x0508;
    pub const OP_CLEAR_FRAMEBUFFER_SNAPSHOT: u16 = 0x0509;
    pub const OP_DRAW_ELEMENTS: u16 = 0x0504;
    /// `glVertexAttrib4fv(index, value)` — constant (non-array) vertex
    /// attribute. ScummVM's shader pipeline feeds the per-draw color
    /// through this when the attribute array is disabled.
    pub const OP_VERTEX_ATTRIB_4FV: u16 = 0x0505;

    pub const OP_GEN_VERTEX_ARRAYS: u16 = 0x0600;
    pub const OP_DELETE_VERTEX_ARRAYS: u16 = 0x0601;
    pub const OP_BIND_VERTEX_ARRAY: u16 = 0x0602;

    pub const OP_GEN_FRAMEBUFFERS: u16 = 0x0700;
    pub const OP_BIND_FRAMEBUFFER: u16 = 0x0701;
    pub const OP_FRAMEBUFFER_TEXTURE_2D: u16 = 0x0702;
    pub const OP_GEN_RENDERBUFFERS: u16 = 0x0703;
    pub const OP_BIND_RENDERBUFFER: u16 = 0x0704;
    pub const OP_RENDERBUFFER_STORAGE: u16 = 0x0705;
    pub const OP_FRAMEBUFFER_RENDERBUFFER: u16 = 0x0706;
    pub const OP_DELETE_FRAMEBUFFERS: u16 = 0x0707;

    // --- sync query op tags (used in GlQueryInfo.op) -----------------------

    /// Legacy input is empty or one ES2 client-flag mask (4 bytes); the
    /// reply pops one recorded flag (4 bytes). The 8-byte input form in
    /// [`error_drain`] transfers every recorded flag in one reply instead.
    pub const QOP_GET_ERROR: u32 = 0x01;
    /// Additive `QOP_GET_ERROR` form within operation table 17. Input:
    /// [ES2 client-flag mask, `REQUEST`]. Checked reply of `REPLY_BYTES`:
    /// [count, retained, errors[CAPACITY], QUERY_REPLY_MAGIC]. The renderer
    /// captures native flags, merges the mask, then moves up to `CAPACITY`
    /// recorded flags (oldest first, distinct, nonzero) into the reply and
    /// removes them from the context. `retained` is 1 when flags remain
    /// recorded, else 0. Unused error slots are zero. A guest that received
    /// `retained == 0` holds the whole error state of the context until its
    /// next request on the device, so it can answer later glGetError calls
    /// with no transport round trip (libc/glue/libglesv2_stub.c).
    pub mod error_drain {
        pub const REQUEST: u32 = 0x4744_524e;
        pub const REQUEST_BYTES: u32 = 8;
        pub const CAPACITY: u32 = 8;
        pub const REPLY_BYTES: u32 = (3 + CAPACITY) * 4;
    }
    /// Retained drain variant: request [client mask, REQUEST, transaction].
    /// Reply [status, transaction, count, retained, errors[8], magic]. Status0
    /// seals the transfer; status1 proves nonentry and status2 retains unknown
    /// custody. Only the next wrapping u32 identity may enter. One outstanding
    /// synchronous call per context makes wrap unambiguous. Existing forms
    /// retain their exact contracts.
    pub mod error_drain_receipt {
        pub const REQUEST: u32 = 0x4752_4350;
        pub const REQUEST_BYTES: u32 = 12;
        pub const REPLY_BYTES: u32 = 52;
    }
    /// Read-only [transaction] recovery of the latest error-drain receipt.
    /// No native replay, error capture/drain, upload interruption or BO sync.
    pub const QOP_ERROR_DRAIN_RECEIPT: u32 = 0x003D;
    pub const QOP_GET_STRING: u32 = 0x02;
    pub const QOP_GET_INTEGERV: u32 = 0x03;
    pub const QOP_GET_FLOATV: u32 = 0x04;
    pub const QOP_GET_UNIFORM_LOC: u32 = 0x05;
    pub const QOP_GET_ATTRIB_LOC: u32 = 0x06;
    pub const QOP_GET_SHADERIV: u32 = 0x07;
    pub const QOP_GET_SHADER_INFO_LOG: u32 = 0x08;
    pub const QOP_GET_PROGRAMIV: u32 = 0x09;
    pub const QOP_GET_PROGRAM_INFO_LOG: u32 = 0x0A;
    pub const QOP_READ_PIXELS: u32 = 0x0B;
    pub const QOP_CHECK_FB_STATUS: u32 = 0x0C;
    pub const QOP_GET_SHADER_PRECISION_FORMAT: u32 = 0x0D;
    /// `glFinish`: no input, no output. The reply is sent only after the host
    /// has executed every earlier command and `finish()`ed the context.
    pub const QOP_FINISH: u32 = 0x0E;

    pub const OP_BLEND_EQUATION: u16 = 0x000F;
    pub const OP_BLEND_COLOR: u16 = 0x0010;
    pub const OP_CLEAR_DEPTHF: u16 = 0x0011;
    pub const OP_CLEAR_STENCIL: u16 = 0x0012;
    pub const OP_COLOR_MASK: u16 = 0x0013;
    pub const OP_DEPTH_MASK: u16 = 0x0014;
    pub const OP_STENCIL_FUNC: u16 = 0x0015;
    pub const OP_STENCIL_FUNC_SEPARATE: u16 = 0x0016;
    pub const OP_STENCIL_MASK: u16 = 0x0017;
    pub const OP_STENCIL_MASK_SEPARATE: u16 = 0x0018;
    pub const OP_STENCIL_OP: u16 = 0x0019;
    pub const OP_STENCIL_OP_SEPARATE: u16 = 0x001A;
    pub const OP_POLYGON_OFFSET: u16 = 0x001B;
    pub const OP_DEPTH_RANGEF: u16 = 0x001C;
    pub const OP_SAMPLE_COVERAGE: u16 = 0x001D;
    /// Ordered transfer of the five ES2 client error flags (bits 0,1,2,5,6).
    pub const OP_CLIENT_ERRORS: u16 = 0x001E;
    /// B1 ordered local glGetError observation: pending mask, consumed bit.
    /// Both words use bits 0,1,2,5,6; consumed is zero or one pending bit.
    pub const OP_ERROR_OBSERVED: u16 = 0x001F;
    /// Ordered observation of transport INVALID_OPERATION, not an exact flag proof.
    pub const OP_TRANSPORT_ERROR_OBSERVED: u16 = 0x0020;
    pub const OP_TEX_PARAMETERF: u16 = 0x0208;
    pub const OP_COMPRESSED_TEX_IMAGE_2D: u16 = 0x0209;
    pub const OP_COMPRESSED_TEX_SUB_IMAGE_2D: u16 = 0x020A;
    pub const OP_COPY_TEX_IMAGE_2D: u16 = 0x020B;
    pub const OP_COPY_TEX_SUB_IMAGE_2D: u16 = 0x020C;
    pub const OP_UNIFORM1FV: u16 = 0x0407;
    pub const OP_UNIFORM2FV: u16 = 0x0408;
    pub const OP_UNIFORM3FV: u16 = 0x0409;
    pub const OP_UNIFORM1IV: u16 = 0x040A;
    pub const OP_UNIFORM2IV: u16 = 0x040B;
    pub const OP_UNIFORM3IV: u16 = 0x040C;
    pub const OP_UNIFORM4IV: u16 = 0x040D;
    pub const OP_UNIFORM_MATRIX2FV: u16 = 0x040E;
    pub const OP_UNIFORM_MATRIX3FV: u16 = 0x040F;
    pub const OP_UNIFORM_UPLOAD_BEGIN: u16 = 0x0410;
    pub const OP_UNIFORM_UPLOAD_CHUNK: u16 = 0x0411;
    pub const OP_UNIFORM_UPLOAD_COMMIT: u16 = 0x0412;
    pub const OP_UNIFORM_UPLOAD_CANCEL: u16 = 0x0413;
    pub const OP_DELETE_RENDERBUFFERS: u16 = 0x0708;
    pub const OP_DRAW_BUFFER: u16 = 0x0709;
    pub const OP_DRAW_BUFFERS: u16 = 0x070A;
    pub const OP_READ_BUFFER: u16 = 0x070B;
    pub const QOP_GET_ACTIVE_UNIFORM: u32 = 0x000F;
    pub const QOP_GET_UNIFORMFV: u32 = 0x0010;
    pub const QOP_GET_UNIFORMIV: u32 = 0x0011;

    // New v3 replies: u32 status (0 success, 1 recorded GL error), payload,
    // u32 completion magic 0x47514c33. Index usage payload is u32 maximum
    // index plus 8192 bytes of index-presence bits; total reply 8204 bytes.
    // Existing query tags/layouts remain unchanged.
    pub const QOP_GET_BUFFER_PARAMETER: u32 = 0x0012;
    pub const QOP_GET_VERTEX_ATTRIBIV: u32 = 0x0013;
    pub const QOP_GET_VERTEX_ATTRIBFV: u32 = 0x0014;
    pub const QOP_IS_OBJECT: u32 = 0x0015;
    pub const QOP_IS_ENABLED: u32 = 0x0016;
    pub const QOP_GET_INDEX_USAGE: u32 = 0x0017;

    // Op-table v4 uses the checked v3 envelope for core object queries.
    // ACTIVE_ATTRIB in: program,index,offset,capacity; payload: total bytes,
    // size,type,name[capacity]. ATTACHED_SHADERS / SHADER_SOURCE in:
    // object,offset,capacity; payload: total count,data[capacity]. Offsets
    // count names for attached shaders, bytes for strings. FB_ATTACHMENT
    // in: target,point; payload: kind,name,level,cube face. Other parameter
    // queries in: target,pname; payload: i32. Words are little-endian.
    pub const QOP_GET_ACTIVE_ATTRIB: u32 = 0x0018;
    pub const QOP_GET_ATTACHED_SHADERS: u32 = 0x0019;
    pub const QOP_GET_SHADER_SOURCE: u32 = 0x001A;
    pub const QOP_GET_FB_ATTACHMENT: u32 = 0x001B;
    pub const QOP_GET_RENDERBUFFER_PARAMETER: u32 = 0x001C;
    pub const QOP_GET_TEX_PARAMETER: u32 = 0x001D;

    // V5 acknowledged shader upload. In: action, shader, token, total/offset,
    // followed by bytes for CHUNK. BEGIN=1, CHUNK=2, COMMIT=3, ABORT=4.
    // Existing checked envelope contains an echoed token on success.
    pub const QOP_SHADER_SOURCE_UPLOAD: u32 = 0x001E;

    /// V7: in {u32 program, i32 location, u32 integer_result (0/1)}.
    /// Out: status, count, 16 value words (unused zero), completion magic.
    /// The checked 76-byte reply obtains width and values atomically.
    pub const QOP_GET_UNIFORM_VALUES: u32 = 0x001F;
    /// V8: checked active-uniform chunks, same layout as ACTIVE_ATTRIB.
    pub const QOP_GET_ACTIVE_UNIFORM_INFO: u32 = 0x0020;
    /// V8: context-local name lookup: action/program/token/length-or-offset,
    /// optional bytes; checked reply payload is echoed token and i32 location.
    pub const QOP_LOOKUP_UNIFORM: u32 = 0x0021;
    /// V9: acknowledged image-object binding. In: kind (texture=1/RBO=2),
    /// target, name. Out: checked status, accepted=1 on success, magic.
    /// Failure preserves native binding and publishes no new object name.
    pub const QOP_BIND_IMAGE_OBJECT: u32 = 0x0022;
    /// V10: logical image target: kind/name/private-source-token (12 bytes).
    /// Checked reply contains current source token (4-byte payload).
    pub const QOP_IMAGE_TARGET: u32 = 0x0023;
    /// V10: kind/name (8 bytes), checked current source token (0=orphaned).
    pub const QOP_IMAGE_SOURCE_STATE: u32 = 0x0024;
    /// V11: kind/target/source (12 bytes), operates on the implicit binding.
    /// Checked 16-byte reply: status, source, accepted storage revision, magic.
    pub const QOP_BOUND_IMAGE_TARGET: u32 = 0x0025;
    /// V11: kind/target (8 bytes), same 16-byte source/revision reply.
    pub const QOP_BOUND_IMAGE_STATE: u32 = 0x0026;
    /// V12: kind/name (8 bytes). Output size selects the legacy ACK or the
    /// opt-in deletion-container receipt declared below; input is unchanged.
    pub const QOP_IMAGE_OBJECT_DELETE: u32 = 0x0027;
    /// V12: kind/target/point/object-target/name/level (24 bytes). Output size
    /// selects the legacy ACK or opt-in attachment-container receipt below.
    pub const QOP_IMAGE_ATTACHMENT: u32 = 0x0028;

    /// Checked query footer. All receipt words are little-endian u32 values.
    pub const QUERY_REPLY_MAGIC: u32 = 0x4751_4c33;
    /// Unchanged Q39/Q40 ACK: [status, accepted, QUERY_REPLY_MAGIC]. Status0
    /// and accepted1 acknowledge GL acceptance; rejected status1 zeros payload.
    /// Neither old payload value is a framebuffer name.
    pub const IMAGE_MUTATION_LEGACY_REPLY_BYTES: u32 = 12;
    /// Opt-in Q40: [status, accepted, container_name, QUERY_REPLY_MAGIC].
    /// Capture the actual logical selected container after any queued prefix,
    /// before attachment effects. Successful name is nonzero; logical default
    /// storage cannot accept attachments. Failure zeros all payload words.
    /// C may publish ownership only after validating the complete success.
    pub const IMAGE_ATTACHMENT_CONTAINER_REPLY_BYTES: u32 = 16;
    /// Opt-in Q39: [status, accepted, draw_name, read_name, QUERY_REPLY_MAGIC].
    /// Names capture this context's selected containers after any queued prefix,
    /// before deletion effects. Zero explicitly means logical default storage,
    /// even when backed by a native FBO; equal draw/read names are permitted.
    /// Deletion detaches matching object references only in selected containers;
    /// unbound and peer containers retain their exact old object identity.
    /// Failure zeros payload. Unknown completion never authorizes replay or
    /// release of input ownership merely because a transport call returned.
    pub const IMAGE_DELETION_CONTAINERS_REPLY_BYTES: u32 = 20;
    /// V12: allocation opcode plus unchanged payload, checked 12-byte ACK.
    /// TEX_IMAGE_2D requires dataLen=0 (40 bytes); RBO storage is 20 bytes.
    pub const QOP_IMAGE_STORAGE: u32 = 0x0029;
    /// V13: target/name (8 bytes), checked accepted binding (12-byte reply).
    pub const QOP_BIND_FRAMEBUFFER: u32 = 0x002A;
    /// V14: target/name (8 bytes), checked accepted binding (12-byte reply).
    pub const QOP_BIND_BUFFER: u32 = 0x002B;
    /// V15: name (4 bytes), checked accepted deletion (12-byte reply).
    pub const QOP_DELETE_BUFFER: u32 = 0x002C;
    /// V16: read-only renderer limits before a context is current. No input;
    /// width/height/pixels and QUERY_REPLY_MAGIC in 16 output bytes, or a
    /// 20-byte reply that also carries the supported sample-count mask.
    pub const QOP_SURFACE_CAPABILITIES: u32 = 0x002D;
    /// Compatible GL17 reset-scope receipt, allowed after context loss. No
    /// input; 12-byte output [status=0, scope, QUERY_REPLY_MAGIC], scope:
    /// 0 healthy, 1 logical context reset, 2 physical renderer/share-group loss.
    /// No commands, muxer replay or native error drain may run for this query.
    pub const QOP_CONTEXT_RESET_SCOPE: u32 = 0x0037;
    /// Checked object creation: [kind=4 shader/5 program, shader_type_or_zero, name].
    /// The 12-byte reply is [status, accepted_name_or_zero, QUERY_REPLY_MAGIC].
    pub const QOP_CREATE_SHADER_PROGRAM: u32 = 0x0038;
    /// Checked shared program graph mutation: command opcode plus its unchanged
    /// name payload (8 bytes, or 12 for attach/detach). Reply: status, accepted
    /// boolean, QUERY_REPLY_MAGIC. Ordinary replay/dependencies/current authority.
    pub const QOP_PROGRAM_MUTATION: u32 = 0x0039;
    /// Context-owned executable captures. Acquire [1, name], select
    /// [2, name, handle], release [3, handle]. Checked 16-byte reply:
    /// status, linked_or_accepted, handle_or_zero, QUERY_REPLY_MAGIC.
    /// Ordinary current-thread query authority and replay/dependencies.
    pub const QOP_PROGRAM_CAPTURE: u32 = 0x003A;
    pub const QOP_PROGRAM_JOURNAL: u32 = 0x003B;
    /// Publish/recover already-reserved shared program metadata through a live
    /// owned public context, including EGL lifecycle calls with no GL binding.
    /// Only journal actions 3/6/7; never native selection or a submit prefix.
    pub const QOP_PROGRAM_JOURNAL_BARRIER: u32 = 0x003C;
    /// V17 retained fences. Input: one nonzero client token, allocated
    /// monotonically per object session before creation. Output: 16 bytes
    /// (status, echoed token, signaled bool, checked reply magic).
    pub const QOP_CREATE_FENCE: u32 = 0x002E;
    pub const QOP_FENCE_STATUS: u32 = 0x002F;
    pub const QOP_RELEASE_FENCE: u32 = 0x0030;
    /// V17 server flush acknowledgement: no input or output bytes.
    pub const QOP_FLUSH: u32 = 0x0031;
    /// Checked opaque compressed image upload. BEGIN=1/CHUNK=2/COMMIT=3/ABORT=4;
    /// checked 12-byte reply echoes the monotonic context-local token. BEGIN
    /// admits custody only; COMMIT performs the single original native call.
    pub const QOP_COMPRESSED_UPLOAD: u32 = 0x0032;
    pub mod compressed_upload {
        pub const MAX_BYTES: u32 = 16 * 1024 * 1024;
        pub const BEGIN_BYTES: u32 = 52;
        pub const HEADER_BYTES: u32 = 12;
    }
    /// Reserved ABI56: one native read followed by immutable copied-byte chunks.
    /// BEGIN(action1,token,total,x,y,w,h,format,type)=36 bytes;
    /// CHUNK(action2,token,offset,count)=16; RELEASE(action3,token)=8.
    /// Checked reply: status,token,count,chunk bytes,QUERY_REPLY_MAGIC.
    pub const QOP_SERVER_WAIT: u32 = 0x0035;
    /// Server-wait reply word 2: the destination may proceed at once (a
    /// native wait was enqueued on its context, or nothing is pending).
    pub const SERVER_WAIT_ORDERED: u32 = 0;
    /// Server-wait reply word 2: the caller must observe the signal before it
    /// issues later commands (no shared native command stream).
    pub const SERVER_WAIT_CLIENT_SIGNAL: u32 = 1;
    /// Publish one fence of this object session for a `sync_file`
    /// (`DRM_IOCTL_WPK_EXPORT_FENCE`). Kernel-issued only; the guest never
    /// sends it. in: [fence token, kernel export id] (8 bytes); out: the
    /// 16-byte fence reply `[status, token, disposition, magic]`, where
    /// disposition [`EXPORT_FENCE_ORDERED`] means the fence is on the shared
    /// native context (complete in submission order) and
    /// [`EXPORT_FENCE_RETAINED`] means the host retained it under the export
    /// id for polling, because it is on a separate native context.
    pub const QOP_EXPORT_FENCE: u32 = 0x0036;
    pub const EXPORT_FENCE_ORDERED: u32 = 0;
    pub const EXPORT_FENCE_RETAINED: u32 = 1;
    pub const QOP_OBJECT_CAPTURE: u32 = 0x0034;
    pub const QOP_READBACK_CAPTURE: u32 = 0x0033;

    // --- marshalled ioctl argument structs ---------------------------------

    /// ABI 56 initialization. A display uses fd=-1/id=0 and receives its
    /// generation. An object session names a live display fd/generation.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlInitInfo {
        pub op_version: u32,
        pub role: u32,
        /// DISPLAY: native DRM fd, or -1 for this render file's identity.
        /// OBJECTS: initialized display-root fd to join.
        pub display_fd: i32,
        pub display_id: u32,
    }

    /// Argument to `GLIO_SUBMIT`. Total: 8 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSubmitInfo {
        /// Byte offset within the cmdbuf at which to start decoding.
        pub offset: u32,
        /// Number of bytes to decode (must end on a TLV boundary).
        pub length: u32,
    }

    /// Argument to `GLIO_MAKE_CURRENT`. All zero releases the caller's
    /// current context. A nonzero context with zero surfaces is surfaceless.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlMakeCurrent {
        pub context_id: u32,
        pub draw_surface_id: u32,
        pub read_surface_id: u32,
    }

    /// `GlContextAttrs::flags`: an EGL robust buffer access context
    /// (EGL_CONTEXT_OPENGL_ROBUST_ACCESS). Every draw in it keeps its vertex
    /// fetches in range instead of failing (EXT_robustness section 2.8).
    pub const CONTEXT_FLAG_ROBUST_ACCESS: u32 = 1;

    /// Argument to `GLIO_CREATE_CONTEXT`. Total: 16 bytes.
    /// Sharing is resolved against live same-process, same-generation
    /// contexts before entering the renderer.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlContextAttrs {
        /// EGL client version (2 → GLES 2, 3 → GLES 3).
        pub client_version: u32,
        /// Source context identity, or zero for an independent object group.
        pub share_context_id: u32,
        /// `CONTEXT_FLAG_*` bits; any other bit is `EINVAL`.
        pub flags: u32,
        /// Kernel-issued context identity. Zero on input, nonzero on success.
        pub context_id: u32,
    }

    /// Surface attributes. Total: 32 bytes; also used by UPDATE_SURFACE.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSurfaceAttrs {
        /// Surface kind: default window or offscreen pbuffer.
        pub kind: u32,
        /// Requested width, replaced by accepted width on creation.
        pub width: u32,
        /// Requested height, replaced by accepted height on creation.
        pub height: u32,
        /// Surface storage config: `surface_config(samples)` on creation;
        /// updates name single-sampled RGBA8/D24S8 storage (1).
        pub config_id: u32,
        /// First word is the caller's target GEM handle; remaining words zero.
        pub reserved: [u32; 4],
    }

    /// ABI 57 surface creation. Dimensions are returned in attrs; the
    /// caller's target handle is preserved. Surface_id must be zero on input.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSurfaceCreateInfo {
        pub attrs: GlSurfaceAttrs,
        pub surface_id: u32,
    }

    /// Copy-only variant of GLIO_UPDATE_SURFACE. The old render target
    /// stays selected; an accepted reply publishes the destination front.
    /// target_reserved must be zero and copy_target_bo nonzero. GEM names
    /// are resolved on the calling surface session before host dispatch.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSurfaceFrontCopyInfo {
        pub kind: u32,
        pub width: u32,
        pub height: u32,
        pub config_id: u32,
        pub target_reserved: u32,
        pub copy_target_bo: u32,
        pub format: u32,
        pub pitch: u32,
    }

    /// wasm32 argument to `GLIO_QUERY`. Total: 24 bytes.
    /// Input/output pointers are process addresses copied through HostIO.
    /// The kernel validates nonempty ranges before renderer dispatch; zero
    /// lengths do not inspect their pointers. HostIO receives owned kernel
    /// buffers and must return a byte count within the output capacity.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlQueryInfo {
        /// Sync-query op tag. The host bridge owns the full table (QOP_*);
        /// the kernel forwards this value unchanged.
        pub op: u32,
        /// Process-relative pointer to the input bytes.
        pub in_buf_ptr: u32,
        /// Length of input in bytes.
        pub in_buf_len: u32,
        /// Process-relative pointer to the output buffer.
        pub out_buf_ptr: u32,
        /// Capacity of the output buffer in bytes. The kernel rejects
        /// values above `MAX_QUERY_OUT_LEN` to bound the scratch
        /// allocation. The full capacity is probed before dispatch.
        pub out_buf_len: u32,
        /// Must be zero; reserved for a future async-completion handle.
        pub reserved: u32,
    }
    /// Native wasm64 GL query: 40 bytes, with full-width process addresses.
    /// The caller's registered pointer width selects this layout. Padding
    /// carries no authority; reserved remains zero on both widths.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlQueryInfo64 {
        pub op: u32,
        pub padding0: u32,
        pub in_buf_ptr: u64,
        pub in_buf_len: u32,
        pub padding1: u32,
        pub out_buf_ptr: u64,
        pub out_buf_len: u32,
        pub reserved: u32,
    }

    /// Phase receipt for one synchronous invocation, not a retry token.
    /// Inputs are zero. Negative rc values are errno; unattempted query_rc is
    /// zero. Only the nested checked-query reply can accept a GL mutation.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSubmitQueryResult {
        pub completed_phase: u32,
        pub submit_rc: i32,
        pub query_rc: i32,
        pub result_magic: u32,
    }
    /// wasm32 ordered submit/query argument, 48 bytes, InOut.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSubmitQueryInfo {
        pub submit: GlSubmitInfo,
        pub query: GlQueryInfo,
        pub result: GlSubmitQueryResult,
    }
    /// wasm64 ordered submit/query argument, 64 bytes, InOut.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct GlSubmitQueryInfo64 {
        pub submit: GlSubmitInfo,
        pub query: GlQueryInfo64,
        pub result: GlSubmitQueryResult,
    }

}

/// Linux DRM `/dev/dri/*` ABI — ioctl numbers, fourcc constants, and
/// marshalled argument structs.
///
/// Numbers are encoded with `_IOWR('d', nr, struct)` where `'d' = 0x64`.
/// Struct field offsets must match the Linux ABI byte-for-byte; bumping
/// `ABI_VERSION` is not required for *adding* new structs (additive
/// compatibility, see `docs/abi-versioning.md`), but any change to an
/// existing struct's layout requires a snapshot regen and a version bump.
pub mod dri {
    // --- ioctl numbers -----------------------------------------------------
    // Derivation: dir=11 (READ|WRITE), size=struct sizeof, magic='d', nr=…
    // Encoded: (dir << 30) | (size << 16) | (magic << 8) | nr
    // The constants below are the byte-for-byte Linux values; the tests in
    // `dri_tests` re-derive them from `_IOWR!` to catch drift.

    /// `_IOWR('d', 0x00, drm_version)` — driver name / date / desc query.
    /// `struct drm_version` is 36 bytes on wasm32 (ilp32: 3 × `int` + 3 ×
    /// `__kernel_size_t` + 3 × `char *`, all 4-byte). Ioctl number encodes
    /// 36 → `0xc0246400`.
    pub const DRM_IOCTL_VERSION: u32 = 0xc024_6400;

    /// Native wasm64 `_IOWR('d', 0x00, drm_version)`.
    ///
    /// wasm64 follows the 64-bit Linux UAPI layout: three `int` fields,
    /// four bytes of alignment, then three `(size_t, pointer)` pairs.
    pub const DRM_IOCTL_VERSION_WASM64: u32 = 0xc040_6400;

    /// `_IOWR('d', 0x0c, drm_get_cap)` — feature capability query.
    pub const DRM_IOCTL_GET_CAP: u32 = 0xc010_640c;

    /// `_IOW('d', 0x09, drm_gem_close)` — drop a GEM handle.
    pub const DRM_IOCTL_GEM_CLOSE: u32 = 0x4008_6409;

    /// `_IOWR('d', 0x2d, drm_prime_handle)` — export bo as prime fd.
    pub const DRM_IOCTL_PRIME_HANDLE_TO_FD: u32 = 0xc00c_642d;

    /// `_IOWR('d', 0x2e, drm_prime_handle)` — import prime fd as bo handle.
    pub const DRM_IOCTL_PRIME_FD_TO_HANDLE: u32 = 0xc00c_642e;

    /// `_IOWR('d', 0xb2, drm_mode_create_dumb)` — allocate dumb buffer.
    pub const DRM_IOCTL_MODE_CREATE_DUMB: u32 = 0xc020_64b2;

    /// `_IOWR('d', 0xb3, drm_mode_map_dumb)` — fetch dumb-buffer mmap offset.
    pub const DRM_IOCTL_MODE_MAP_DUMB: u32 = 0xc010_64b3;

    /// `_IOWR('d', 0xb4, drm_mode_destroy_dumb)` — drop dumb buffer.
    pub const DRM_IOCTL_MODE_DESTROY_DUMB: u32 = 0xc004_64b4;

    // --- DRM_GET_CAP keys (clients call to probe features) ----------------

    pub const DRM_CAP_DUMB_BUFFER: u64 = 0x1;
    pub const DRM_CAP_VBLANK_HIGH_CRTC: u64 = 0x2;
    pub const DRM_CAP_DUMB_PREFERRED_DEPTH: u64 = 0x3;
    pub const DRM_CAP_DUMB_PREFER_SHADOW: u64 = 0x4;
    pub const DRM_CAP_PRIME: u64 = 0x5;
    pub const DRM_CAP_TIMESTAMP_MONOTONIC: u64 = 0x6;
    pub const DRM_CAP_ASYNC_PAGE_FLIP: u64 = 0x7;
    pub const DRM_CAP_CURSOR_WIDTH: u64 = 0x8;
    pub const DRM_CAP_CURSOR_HEIGHT: u64 = 0x9;
    pub const DRM_CAP_ADDFB2_MODIFIERS: u64 = 0x10;
    pub const DRM_CAP_PAGE_FLIP_TARGET: u64 = 0x11;
    pub const DRM_CAP_CRTC_IN_VBLANK_EVENT: u64 = 0x12;
    pub const DRM_CAP_SYNCOBJ: u64 = 0x13;
    pub const DRM_CAP_SYNCOBJ_TIMELINE: u64 = 0x14;
    pub const DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP: u64 = 0x15;
    pub const DRM_PRIME_CAP_IMPORT: u64 = 0x1;
    pub const DRM_PRIME_CAP_EXPORT: u64 = 0x2;

    // --- DRM_SET_CLIENT_CAP keys -------------------------------------------

    pub const DRM_CLIENT_CAP_STEREO_3D: u64 = 1;
    pub const DRM_CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
    pub const DRM_CLIENT_CAP_ATOMIC: u64 = 3;
    pub const DRM_CLIENT_CAP_ASPECT_RATIO: u64 = 4;
    pub const DRM_CLIENT_CAP_WRITEBACK_CONNECTORS: u64 = 5;
    pub const DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT: u64 = 6;

    // --- DRM fourcc pixel formats ----------------------------------------
    // Little-endian fourcc codes from `include/uapi/drm/drm_fourcc.h`.

    /// `fourcc('A','R','2','4')` — 8-8-8-8 alpha + RGB.
    pub const DRM_FORMAT_ARGB8888: u32 = 0x34325241;
    /// `fourcc('X','R','2','4')` — 8-8-8-8 padding + RGB.
    pub const DRM_FORMAT_XRGB8888: u32 = 0x34325258;
    /// `fourcc('A','B','2','4')` — RGBA bytes in little-endian memory.
    pub const DRM_FORMAT_ABGR8888: u32 = 0x34324241;
    /// `fourcc('X','B','2','4')` — RGBX bytes in little-endian memory.
    pub const DRM_FORMAT_XBGR8888: u32 = 0x34324258;
    /// `fourcc('R','G','1','6')` — 5-6-5 RGB.
    pub const DRM_FORMAT_RGB565: u32 = 0x36314752;
    /// `fourcc('R','8',' ',' ')` — one 8-bit red channel.
    pub const DRM_FORMAT_R8: u32 = 0x20203852;
    /// `fourcc('G','R','8','8')` — R then G bytes in little-endian memory.
    pub const DRM_FORMAT_GR88: u32 = 0x38385247;
    /// `fourcc('A','R','3','0')` — 2-10-10-10 alpha + RGB, blue in the low bits.
    pub const DRM_FORMAT_ARGB2101010: u32 = 0x30335241;
    /// `fourcc('X','R','3','0')` — 2-10-10-10 padding + RGB, blue in the low bits.
    pub const DRM_FORMAT_XRGB2101010: u32 = 0x30335258;
    /// `fourcc('A','B','3','0')` — 2-10-10-10 alpha + BGR, red in the low bits.
    pub const DRM_FORMAT_ABGR2101010: u32 = 0x30334241;
    /// `fourcc('X','B','3','0')` — 2-10-10-10 padding + BGR, red in the low bits.
    pub const DRM_FORMAT_XBGR2101010: u32 = 0x30334258;
    /// `fourcc('A','B','4','H')` — four little-endian IEEE half floats, R first.
    pub const DRM_FORMAT_ABGR16161616F: u32 = 0x48344241;
    /// `fourcc('X','B','4','H')` — RGB half floats then a padding half.
    pub const DRM_FORMAT_XBGR16161616F: u32 = 0x48344258;
    /// `fourcc('N','V','1','2')` — Y plane, then a 2x2-subsampled plane of
    /// Cb,Cr byte pairs.
    pub const DRM_FORMAT_NV12: u32 = 0x3231564e;
    /// `fourcc('N','V','2','1')` — NV12 with Cr,Cb byte pairs.
    pub const DRM_FORMAT_NV21: u32 = 0x3132564e;
    /// `fourcc('Y','U','1','2')` — Y, then 2x2-subsampled Cb and Cr planes.
    pub const DRM_FORMAT_YUV420: u32 = 0x32315559;
    /// `fourcc('Y','V','1','2')` — Y, then 2x2-subsampled Cr and Cb planes.
    pub const DRM_FORMAT_YVU420: u32 = 0x32315659;
    /// `fourcc('Y','U','Y','V')` — packed Y0,Cb,Y1,Cr bytes per pixel pair.
    pub const DRM_FORMAT_YUYV: u32 = 0x56595559;
    /// `fourcc('U','Y','V','Y')` — packed Cb,Y0,Cr,Y1 bytes per pixel pair.
    pub const DRM_FORMAT_UYVY: u32 = 0x59565955;
    /// `fourcc('P','0','1','0')` — NV12 layout with little-endian 16-bit
    /// samples holding 10 bits in their high bits.
    pub const DRM_FORMAT_P010: u32 = 0x30313050;

    /// The memory layout of a pixel format: `struct drm_format_info` from
    /// `drivers/gpu/drm/drm_fourcc.c`, for the formats a Kandelo buffer can
    /// describe. libgbm (`libc/glue/drm_format_info.h`) carries the same
    /// table, so both layers size and validate a plane identically.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct DrmFormatInfo {
        pub format: u32,
        pub num_planes: u32,
        /// Bytes per sample of each plane (`cpp`); unused planes are 0.
        pub cpp: [u32; 3],
        /// Horizontal and vertical chroma subsampling of planes 1 and 2.
        pub hsub: u32,
        pub vsub: u32,
        pub is_yuv: bool,
        /// The WebGL 2 sized internal format of a GPU-tier buffer of this
        /// format (0: none can hold it). A GPU buffer has no CPU bytes, so
        /// formats that differ only in channel order share storage.
        pub gpu_storage: u32,
        /// The format's alpha position is padding (X...): its storage keeps
        /// a stored alpha of 1.0 that rendering never writes.
        pub opaque: bool,
        /// The single-plane format each plane is read as (Mesa's per-plane
        /// DRI formats): NV12's luma is R8 and its chroma GR88, a planar
        /// YUV420 plane R8, P010's planes R16 and GR1616. A GPU-tier plane
        /// must be storage of that format. A single-plane format is itself.
        pub plane_formats: [u32; 3],
    }

    /// `fourcc('R','1','6',' ')` and `fourcc('G','R','3','2')`: P010's
    /// planes. No Kandelo buffer stores them on the GPU tier.
    pub const DRM_FORMAT_R16: u32 = 0x20363152;
    pub const DRM_FORMAT_GR1616: u32 = 0x32335247;

    const fn rgb(format: u32, cpp: u32, gpu_storage: u32, opaque: bool) -> DrmFormatInfo {
        DrmFormatInfo { format, num_planes: 1, cpp: [cpp, 0, 0], hsub: 1, vsub: 1, is_yuv: false, gpu_storage, opaque,
            plane_formats: [format, 0, 0] }
    }
    const fn yuv(format: u32, num_planes: u32, cpp: [u32; 3], hsub: u32, vsub: u32, plane_formats: [u32; 3]) -> DrmFormatInfo {
        DrmFormatInfo { format, num_planes, cpp, hsub, vsub, is_yuv: true, gpu_storage: 0, opaque: false, plane_formats }
    }
    const R8_STORAGE: u32 = 0x8229;
    const RG8_STORAGE: u32 = 0x822b;
    const RGB565_STORAGE: u32 = 0x8d62;
    const RGBA8_STORAGE: u32 = 0x8058;
    const RGB10_A2_STORAGE: u32 = 0x8059;
    const RGBA16F_STORAGE: u32 = 0x881a;

    /// Every format any Kandelo buffer, framebuffer or image can carry.
    pub const DRM_FORMATS: [DrmFormatInfo; 20] = [
        rgb(DRM_FORMAT_R8, 1, R8_STORAGE, false),
        rgb(DRM_FORMAT_GR88, 2, RG8_STORAGE, false),
        rgb(DRM_FORMAT_RGB565, 2, RGB565_STORAGE, false),
        rgb(DRM_FORMAT_XRGB8888, 4, RGBA8_STORAGE, true),
        rgb(DRM_FORMAT_ARGB8888, 4, RGBA8_STORAGE, false),
        rgb(DRM_FORMAT_XBGR8888, 4, RGBA8_STORAGE, true),
        rgb(DRM_FORMAT_ABGR8888, 4, RGBA8_STORAGE, false),
        rgb(DRM_FORMAT_XRGB2101010, 4, RGB10_A2_STORAGE, true),
        rgb(DRM_FORMAT_ARGB2101010, 4, RGB10_A2_STORAGE, false),
        rgb(DRM_FORMAT_XBGR2101010, 4, RGB10_A2_STORAGE, true),
        rgb(DRM_FORMAT_ABGR2101010, 4, RGB10_A2_STORAGE, false),
        rgb(DRM_FORMAT_XBGR16161616F, 8, RGBA16F_STORAGE, true),
        rgb(DRM_FORMAT_ABGR16161616F, 8, RGBA16F_STORAGE, false),
        yuv(DRM_FORMAT_NV12, 2, [1, 2, 0], 2, 2, [DRM_FORMAT_R8, DRM_FORMAT_GR88, 0]),
        yuv(DRM_FORMAT_NV21, 2, [1, 2, 0], 2, 2, [DRM_FORMAT_R8, DRM_FORMAT_GR88, 0]),
        yuv(DRM_FORMAT_YUV420, 3, [1, 1, 1], 2, 2, [DRM_FORMAT_R8, DRM_FORMAT_R8, DRM_FORMAT_R8]),
        yuv(DRM_FORMAT_YVU420, 3, [1, 1, 1], 2, 2, [DRM_FORMAT_R8, DRM_FORMAT_R8, DRM_FORMAT_R8]),
        yuv(DRM_FORMAT_YUYV, 1, [2, 0, 0], 2, 1, [DRM_FORMAT_YUYV, 0, 0]),
        yuv(DRM_FORMAT_UYVY, 1, [2, 0, 0], 2, 1, [DRM_FORMAT_UYVY, 0, 0]),
        yuv(DRM_FORMAT_P010, 2, [2, 4, 0], 2, 2, [DRM_FORMAT_R16, DRM_FORMAT_GR1616, 0]),
    ];

    pub const fn drm_format_info(format: u32) -> Option<DrmFormatInfo> {
        let mut i = 0;
        while i < DRM_FORMATS.len() {
            if DRM_FORMATS[i].format == format { return Some(DRM_FORMATS[i]); }
            i += 1;
        }
        None
    }

    impl DrmFormatInfo {
        /// `drm_format_info_plane_width`: planes after the first are
        /// subsampled, rounding up.
        pub const fn plane_width(&self, width: u32, plane: usize) -> u32 {
            if plane == 0 { width } else { width.div_ceil(self.hsub) }
        }
        /// `drm_format_info_plane_height`.
        pub const fn plane_height(&self, height: u32, plane: usize) -> u32 {
            if plane == 0 { height } else { height.div_ceil(self.vsub) }
        }
        /// `drm_format_info_min_pitch` for a framebuffer of `width` pixels.
        pub const fn min_pitch(&self, width: u32, plane: usize) -> u64 {
            self.plane_width(width, plane) as u64 * self.cpp[plane] as u64
        }
        /// Bytes a reader of one row of `plane` touches. A packed YUV pair
        /// (YUYV, UYVY) carries the chroma of both pixels, so a row of odd
        /// width still reads the whole last pair; otherwise `min_pitch`.
        pub const fn row_bytes(&self, width: u32, plane: usize) -> u64 {
            if self.is_yuv && self.num_planes == 1 {
                (width as u64).div_ceil(self.hsub as u64) * self.hsub as u64 * self.cpp[0] as u64
            } else {
                self.min_pitch(width, plane)
            }
        }
    }

    /// Bytes per pixel (`drm_format_info.cpp[0]`) of a format a GPU-tier
    /// buffer can hold: one whose single plane a WebGL 2 texture stores
    /// exactly and can render into (R8, RG8, RGB565, RGBA8, RGB10_A2,
    /// RGBA16F; `DrmFormatInfo::gpu_storage`). None for any other format.
    pub const fn gpu_storage_format_cpp(format: u32) -> Option<u32> {
        match drm_format_info(format) {
            Some(info) if info.gpu_storage != 0 => Some(info.cpp[0]),
            _ => None,
        }
    }

    /// The WebGL 2 sized internal format a GPU-tier buffer of `format` is
    /// stored in, and whether the format lacks alpha (its stored alpha is
    /// 1.0). A GPU buffer has no CPU bytes, so formats that differ only in
    /// channel order within a pixel (ARGB/ABGR) share storage.
    pub const fn gpu_storage_format(format: u32) -> Option<(u32, bool)> {
        match drm_format_info(format) {
            Some(info) if info.gpu_storage != 0 => Some((info.gpu_storage, info.opaque)),
            _ => None,
        }
    }

    /// Whether a GPU-tier buffer allocated (or exported) as `real` can be
    /// imported as `claimed`: the claimed format must name the same texture
    /// storage, and a claimed format without alpha needs storage whose
    /// alpha is the 1.0 that format reads (a view cannot hide stored alpha).
    /// `real` 0 is a GPU buffer no DRM format describes.
    pub const fn gpu_storage_import_compatible(real: u32, claimed: u32) -> bool {
        match (gpu_storage_format(real), gpu_storage_format(claimed)) {
            (Some((real_storage, real_opaque)), Some((claimed_storage, claimed_opaque))) =>
                real_storage == claimed_storage && (real_opaque || !claimed_opaque),
            _ => false,
        }
    }

    // --- marshalled structs ------------------------------------------------

    /// Linux `struct drm_mode_create_dumb` (32 bytes, identical layout on
    /// wasm32 and x86_64 — fixed-width fields only).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeCreateDumb {
        pub height: u32, // 0   in
        pub width: u32,  // 4   in
        pub bpp: u32,    // 8   in    bits-per-pixel (32 for ARGB8888)
        pub flags: u32,  // 12  in    must be 0
        pub handle: u32, // 16  out   process-local bo handle
        pub pitch: u32,  // 20  out   stride in bytes
        pub size: u64,   // 24  out   total bytes (pitch * height)
                         // total: 32
    }

    /// Linux `struct drm_mode_map_dumb` (16 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeMapDumb {
        pub handle: u32, // 0   in
        pub pad: u32,    // 4   reserved
        pub offset: u64, // 8   out   pass to mmap() as the file offset
                         // total: 16
    }

    /// Linux `struct drm_mode_destroy_dumb` (4 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeDestroyDumb {
        pub handle: u32, // 0
                         // total: 4
    }

    /// Linux `struct drm_gem_close` (8 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmGemClose {
        pub handle: u32, // 0
        pub pad: u32,    // 4
                         // total: 8
    }

    /// Linux `struct drm_prime_handle` (12 bytes). Reused both for
    /// HANDLE_TO_FD (handle → fd, flags=O_CLOEXEC|O_RDWR-ish) and
    /// FD_TO_HANDLE (fd → handle).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmPrimeHandle {
        pub handle: u32, // 0   in/out
        pub flags: u32,  // 4   in    O_CLOEXEC/O_RDWR; we accept any, store none
        pub fd: i32,     // 8   in/out   signed (-1 on error sentinel; -EBADF tests)
                         // total: 12
    }

    /// Linux `struct drm_get_cap` (16 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmGetCap {
        pub capability: u64, // 0  in   DRM_CAP_* constant
        pub value: u64,      // 8  out
                             // total: 16
    }

    /// Linux `struct drm_version` — used by `DRM_IOCTL_VERSION`. 36 bytes on
    /// wasm32 (ilp32: 3 × `int` + 3 × `__kernel_size_t` + 3 × `char *`, all
    /// 4-byte). Field order matches `include/uapi/drm/drm.h` — interleaved
    /// `(len, ptr)` triples (not "lens first, then ptrs"). The kernel reads
    /// `*_len` (caller-allocated capacity), writes strings via the three
    /// pointers, and updates `*_len` to bytes actually written. v1 writes
    /// zero-length strings (see Task A5); the field shape is fixed for the
    /// future string-write path.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmVersion {
        pub version_major: i32,      // 0
        pub version_minor: i32,      // 4
        pub version_patchlevel: i32, // 8
        pub name_len: u32,           // 12   in/out
        pub name_ptr: u32,           // 16   wasm32 user pointer
        pub date_len: u32,           // 20   in/out
        pub date_ptr: u32,           // 24   wasm32 user pointer
        pub desc_len: u32,           // 28   in/out
        pub desc_ptr: u32,           // 32   wasm32 user pointer
                                     // total: 36
    }

    // --- WPK extensions ('d' magic, nrs 0xE0+ — unused by Linux 6.x) ----

    /// `_IOWR('d', 0xE0, WpkDrmGpuBoCreate)` — allocate a GPU-tier bo.
    /// `MODE_CREATE_DUMB` covers CPU-shared bos (LINEAR, mmap'able). This
    /// ioctl covers the GPU tier: the bo's backing is a host `WebGLTexture`,
    /// not a SAB; the bo is unmappable on the CPU side and is intended for
    /// sampling / rendering via the multiplexer.
    pub const DRM_IOCTL_WPK_CREATE_GPU_BO: u32 = 0xc010_64e0;

    /// `_IOWR('d', 0xE1, WpkDrmBindForeignTexture)` — bind a foreign bo as
    /// a `WebGLTexture` in the caller's GL context. The caller must already
    /// hold a local bo handle (via PRIME_FD_TO_HANDLE). Used by the
    /// compositor to sample client bos and by `gbm_bo_import` callers that
    /// want texture-side access.
    ///
    /// Implemented for CPU-tier (dumb) bos: each successful call
    /// (re)uploads the bo's current pixels into the texture from host-side
    /// storage, so callers refresh a texture by re-issuing the ioctl after
    /// the producer commits new content. The returned `gl_texture_id` is
    /// stable across refreshes of a live name for the same bo. On a GPU-tier
    /// bo (`WPK_CREATE_GPU_BO`), the public name owns an independent logical
    /// view of private canonical GPU storage. Sampling synchronizes that
    /// view without a CPU upload. Deleting and reimporting creates a fresh
    /// name/object; peers can retain the deleted object until bo retirement.
    ///
    /// Frozen ABI-56 record; the kernel answers this request ENODEV since the Rust GPU switch (`dri::old_gl` in runtime-core).
    pub const DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE: u32 = 0xc010_64e1;

    /// Import a linear image view with explicit layout; source is a private
    /// token, separate from public texture names and local GEM handles.
    ///
    /// Frozen ABI-56 record; the kernel answers this request ENODEV since the Rust GPU switch (`dri::old_gl` in runtime-core).
    pub const DRM_IOCTL_WPK_IMPORT_IMAGE: u32 = 0xc020_64e2;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmImportImage {
        pub bo_handle: u32,
        pub ctx_id: u32,
        pub width: u32,
        pub height: u32,
        pub format: u32,
        pub pitch: u32,
        pub offset: u32,
        pub source: u32,
    }


    /// `_IOWR('d', 0xE4, WpkDrmCheckBoFormat)` — check that the bo named by
    /// `handle` can be imported as a dma-buf of fourcc `format`. A CPU-tier
    /// bo is bytes and holds any format (0); a GPU-tier bo is a texture of
    /// the format it was allocated or exported with, and an import claiming
    /// a format with other storage is `EINVAL` (`gpu_storage_import_compatible`).
    /// Unknown handle: `ENOENT`.
    pub const DRM_IOCTL_WPK_CHECK_BO_FORMAT: u32 = 0xc008_64e4;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmCheckBoFormat {
        pub handle: u32, // 0  in
        pub format: u32, // 4  in  the dma-buf's claimed DRM fourcc
    }

    /// `_IOWR('d', 0xE5, WpkDrmImportPlanarImage)` — import a YUV dma-buf
    /// image (NV12, NV21, YUV420, YVU420, YUYV, UYVY, P010) as an EGLImage
    /// source: one bo handle, pitch and offset per
    /// plane of the format (drm_format_info), and the color conversion
    /// EGL_EXT_image_dma_buf_import's hints select. The host converts the
    /// planes to an RGBA image whenever their bytes change; `source` is the
    /// private token of that image, as `IMPORT_IMAGE` returns.
    ///
    /// Frozen ABI-56 record; the kernel answers this request ENODEV since the Rust GPU switch (`dri::old_gl` in runtime-core).
    pub const DRM_IOCTL_WPK_IMPORT_PLANAR_IMAGE: u32 = 0xc048_64e5;

    /// YCbCr-to-RGB matrices of `WpkDrmImportPlanarImage::color_space`.
    pub const WPK_YUV_BT601: u32 = 0;
    pub const WPK_YUV_BT709: u32 = 1;
    pub const WPK_YUV_BT2020: u32 = 2;
    /// `WpkDrmImportPlanarImage::chroma_siting` bits: chroma samples sit
    /// halfway between luma samples (siting 0.5) rather than on the first.
    pub const WPK_CHROMA_SITING_H_HALF: u32 = 1;
    pub const WPK_CHROMA_SITING_V_HALF: u32 = 2;

    /// `IMPORT_PLANAR_IMAGE` argument, 72 bytes. Planes past the format's
    /// count, `source` and `reserved` are zero on input.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub struct WpkDrmImportPlanarImage {
        pub ctx_id: u32,
        pub width: u32,
        pub height: u32,
        pub format: u32,
        pub bo_handles: [u32; 3],
        pub pitches: [u32; 3],
        pub offsets: [u32; 3],
        /// `WPK_YUV_BT601`, `_BT709` or `_BT2020`.
        pub color_space: u32,
        /// 1: full-range samples; 0: narrow (16-235 for 8 bits).
        pub full_range: u32,
        /// `WPK_CHROMA_SITING_*` bits.
        pub chroma_siting: u32,
        pub source: u32,
        pub reserved: u32,
    }

    /// Publish one GLES object image as an EGLImage source (EGL 1.5 section
    /// 3.9, KHR_gl_texture_2D_image, KHR_gl_texture_cubemap_image and
    /// KHR_gl_renderbuffer_image). `target` is `GL_TEXTURE_2D`, a
    /// `GL_TEXTURE_CUBE_MAP_*` face or `GL_RENDERBUFFER`; `name` and `level`
    /// select the object in context `ctx_id` on this object session. The
    /// kernel returns a new GPU-tier bo handle whose storage is that object's
    /// own image: the object becomes an EGLImage sibling, and respecifying
    /// or deleting it orphans the image rather than changing it.
    ///
    /// Frozen ABI-56 record; the kernel answers this request ENODEV since the Rust GPU switch (`dri::old_gl` in runtime-core).
    pub const DRM_IOCTL_WPK_EXPORT_IMAGE: u32 = 0xc030_64e3;

    /// `EXPORT_IMAGE` argument. 48 bytes; every output and reserved word is
    /// zero on input. `source`/`revision` identify the object's sibling
    /// state in the exporting context's share group.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmExportImage {
        pub ctx_id: u32,          // 0   in
        pub target: u32,          // 4   in
        pub name: u32,            // 8   in
        pub level: u32,           // 12  in
        pub bo_handle: u32,       // 16  out
        pub width: u32,           // 20  out
        pub height: u32,          // 24  out
        pub internal_format: u32, // 28  out  sized GL internal format of the image
        pub source: u32,          // 32  out  share-group image source token
        pub revision: u32,        // 36  out  source object's sibling revision
        pub reserved: [u32; 2],   // 40  zero
    }


    /// GPU-bo allocator argument. 16 bytes on wasm32 (4 × u32). `format` and
    /// `usage` are passed through to libgbm's `gbm_bo_create(format, usage)`
    /// from the user side.
    ///
    /// The kernel writes back over the same buffer on return; layout:
    ///
    ///   0..4   width    (echoed back, unchanged)
    ///   4..8   height   (echoed back, unchanged)
    ///   8..12  handle   (out — process-local; was `format` on the way in)
    ///   12..16 stride   (out — bytes; was `usage` on the way in)
    ///
    /// The 16-byte size is preserved (ioctl encoding stays 0xc010_64e0).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmGpuBoCreate {
        pub width: u32,  // 0   in
        pub height: u32, // 4   in
        pub format: u32, // 8   in    DRM_FORMAT_* (ARGB8888 etc.)
        pub usage: u32,  // 12  in    GBM_BO_USE_* bitmask
                         // total: 16
    }

    /// `BIND_FOREIGN_TEXTURE` argument. 16 bytes on wasm32 (4 × u32). After
    /// the call, the caller's GL context has a `WebGLTexture` accessible by
    /// `gl_texture_id` until the bo's refcount drops to zero — the bo is
    /// the canonical owner; bo destruction (last `GEM_CLOSE` / OFD
    /// final-close) revokes every raw view generation and its bindings,
    /// including objects retained after name deletion. Native cleanup is
    /// retried after definite failure before dependent commands can proceed.
    /// There is no separate `UNBIND_FOREIGN_TEXTURE`
    /// ioctl: bind lifetime is tied to the bo lifetime, scoped by the bo
    /// refcount.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmBindForeignTexture {
        pub bo_handle: u32, // 0   in    caller's local GEM handle
        pub gl_target: u32, // 4   in    GL_TEXTURE_2D etc.
        pub ctx_id: u32,    // 8   in    caller's GL ctx_id
        pub gl_texture_id: u32, // 12  out   the WebGLTexture id assigned
                            //          (also writable as a sampler binding)
    }

    // --- KMS ioctls ('d' magic, Linux UAPI) -------------------------------

    /// `_IO('d', 0x1e)` — request DRM_MASTER.
    pub const DRM_IOCTL_SET_MASTER: u32 = 0x0000_641e;

    /// `_IO('d', 0x1f)` — release DRM_MASTER.
    pub const DRM_IOCTL_DROP_MASTER: u32 = 0x0000_641f;

    /// `_IOWR('d', 0x3a, drm_wait_vblank)` — block until next vblank.
    pub const DRM_IOCTL_WAIT_VBLANK: u32 = 0xc010_643a;

    /// `_IOWR('d', 0xa0, drm_mode_card_res)` — crtc/connector/encoder counts.
    pub const DRM_IOCTL_MODE_GETRESOURCES: u32 = 0xc040_64a0;

    /// `_IOWR('d', 0xa1, drm_mode_crtc)`.
    pub const DRM_IOCTL_MODE_GETCRTC: u32 = 0xc068_64a1;

    /// `_IOWR('d', 0xa2, drm_mode_crtc)`.
    pub const DRM_IOCTL_MODE_SETCRTC: u32 = 0xc068_64a2;

    /// `_IOWR('d', 0xa6, drm_mode_get_encoder)`.
    pub const DRM_IOCTL_MODE_GETENCODER: u32 = 0xc014_64a6;

    /// `_IOWR('d', 0xa7, drm_mode_get_connector)`.
    pub const DRM_IOCTL_MODE_GETCONNECTOR: u32 = 0xc050_64a7;
    /// `_IOWR('d', 0xad, drm_mode_fb_cmd)` — metadata and a fresh GEM handle.
    pub const DRM_IOCTL_MODE_GETFB: u32 = 0xc01c_64ad;

    /// `_IOWR('d', 0xaf, u32)` — drop fb id.
    pub const DRM_IOCTL_MODE_RMFB: u32 = 0xc004_64af;

    /// `_IOWR('d', 0xb0, drm_mode_crtc_page_flip)` — queue page-flip.
    pub const DRM_IOCTL_MODE_PAGE_FLIP: u32 = 0xc018_64b0;

    /// `_IOWR('d', 0xb8, drm_mode_fb_cmd2)`.
    pub const DRM_IOCTL_MODE_ADDFB2: u32 = 0xc068_64b8;

    /// `_IOW('d', 0x0d, drm_set_client_cap)`.
    pub const DRM_IOCTL_SET_CLIENT_CAP: u32 = 0x4010_640d;

    /// `_IOWR('d', 0xa3, drm_mode_cursor)` — legacy cursor set/move.
    pub const DRM_IOCTL_MODE_CURSOR: u32 = 0xc01c_64a3;

    /// `_IOWR('d', 0xaa, drm_mode_get_property)`.
    pub const DRM_IOCTL_MODE_GETPROPERTY: u32 = 0xc040_64aa;

    /// `_IOWR('d', 0xab, drm_mode_connector_set_property)`.
    pub const DRM_IOCTL_MODE_SETPROPERTY: u32 = 0xc010_64ab;

    /// `_IOWR('d', 0xac, drm_mode_get_blob)`.
    pub const DRM_IOCTL_MODE_GETPROPBLOB: u32 = 0xc010_64ac;

    /// `_IOWR('d', 0xb5, drm_mode_get_plane_res)`.
    pub const DRM_IOCTL_MODE_GETPLANERESOURCES: u32 = 0xc010_64b5;

    /// `_IOWR('d', 0xb6, drm_mode_get_plane)`.
    pub const DRM_IOCTL_MODE_GETPLANE: u32 = 0xc020_64b6;
    /// `_IOWR('d', 0xb7, drm_mode_set_plane)`.
    pub const DRM_IOCTL_MODE_SETPLANE: u32 = 0xc030_64b7;

    /// `_IOWR('d', 0xb9, drm_mode_obj_get_properties)`.
    pub const DRM_IOCTL_MODE_OBJ_GETPROPERTIES: u32 = 0xc020_64b9;

    /// `_IOWR('d', 0xba, drm_mode_obj_set_property)`.
    pub const DRM_IOCTL_MODE_OBJ_SETPROPERTY: u32 = 0xc018_64ba;

    /// `_IOWR('d', 0xbb, drm_mode_cursor2)` — legacy cursor with hotspot.
    pub const DRM_IOCTL_MODE_CURSOR2: u32 = 0xc024_64bb;

    /// `_IOR('d', 0x02, drm_auth)` — the open file's authentication token.
    pub const DRM_IOCTL_GET_MAGIC: u32 = 0x8004_6402;

    /// `_IOW('d', 0x11, drm_auth)` — the master authenticates a token.
    pub const DRM_IOCTL_AUTH_MAGIC: u32 = 0x4004_6411;

    /// `_IOWR('d', 0xc6, drm_mode_create_lease)`.
    pub const DRM_IOCTL_MODE_CREATE_LEASE: u32 = 0xc018_64c6;

    /// `_IOWR('d', 0xbc, drm_mode_atomic)` — atomic modeset/flip/test.
    pub const DRM_IOCTL_MODE_ATOMIC: u32 = 0xc038_64bc;

    /// `_IOWR('d', 0xd0, drm_mode_closefb)` — drop an fb id but keep it
    /// on the CRTC that scans it out.
    pub const DRM_IOCTL_MODE_CLOSEFB: u32 = 0xc008_64d0;

    /// Native wasm64 `_IOWR('d', 0x3a, drm_wait_vblank)`. The reply's
    /// `long tval_sec` / `long tval_usec` and the request's `unsigned long
    /// signal` are 8 bytes under LP64, so the union is 24 bytes.
    pub const DRM_IOCTL_WAIT_VBLANK_WASM64: u32 = 0xc018_643a;

    /// `_IOWR('d', 0xae, drm_mode_fb_cmd)` — legacy single-plane ADDFB.
    pub const DRM_IOCTL_MODE_ADDFB: u32 = 0xc01c_64ae;

    /// `_IOWR('d', 0xa4, drm_mode_crtc_lut)` / `0xa5` — legacy gamma LUT.
    pub const DRM_IOCTL_MODE_GETGAMMA: u32 = 0xc020_64a4;
    pub const DRM_IOCTL_MODE_SETGAMMA: u32 = 0xc020_64a5;

    /// `_IOWR('d', 0xb1, drm_mode_fb_dirty_cmd)`.
    pub const DRM_IOCTL_MODE_DIRTYFB: u32 = 0xc018_64b1;

    /// `_IOWR('d', 0xbd, drm_mode_create_blob)` / `0xbe` destroy.
    pub const DRM_IOCTL_MODE_CREATEPROPBLOB: u32 = 0xc010_64bd;
    pub const DRM_IOCTL_MODE_DESTROYPROPBLOB: u32 = 0xc004_64be;

    /// `_IOWR('d', 0xce, drm_mode_fb_cmd2)` — multi-plane GETFB.
    pub const DRM_IOCTL_MODE_GETFB2: u32 = 0xc068_64ce;

    /// `_IOWR('d', 0x01, drm_unique)`: `(size_t, char *)`, 8 bytes on
    /// wasm32 and 16 on wasm64.
    pub const DRM_IOCTL_GET_UNIQUE: u32 = 0xc008_6401;
    pub const DRM_IOCTL_GET_UNIQUE_WASM64: u32 = 0xc010_6401;

    // `enum drm_vblank_seq_type` (include/uapi/drm/drm.h).
    pub const DRM_VBLANK_ABSOLUTE: u32 = 0x0;
    pub const DRM_VBLANK_RELATIVE: u32 = 0x1;
    pub const DRM_VBLANK_HIGH_CRTC_MASK: u32 = 0x0000_003e;
    pub const DRM_VBLANK_HIGH_CRTC_SHIFT: u32 = 1;
    pub const DRM_VBLANK_EVENT: u32 = 0x0400_0000;
    pub const DRM_VBLANK_FLIP: u32 = 0x0800_0000;
    pub const DRM_VBLANK_NEXTONMISS: u32 = 0x1000_0000;
    pub const DRM_VBLANK_SECONDARY: u32 = 0x2000_0000;
    pub const DRM_VBLANK_SIGNAL: u32 = 0x4000_0000;
    pub const DRM_VBLANK_TYPES_MASK: u32 = DRM_VBLANK_ABSOLUTE | DRM_VBLANK_RELATIVE;
    pub const DRM_VBLANK_FLAGS_MASK: u32 =
        DRM_VBLANK_EVENT | DRM_VBLANK_SIGNAL | DRM_VBLANK_SECONDARY | DRM_VBLANK_NEXTONMISS;

    // `drm_mode_crtc_page_flip.flags` (include/uapi/drm/drm_mode.h).
    pub const DRM_MODE_PAGE_FLIP_EVENT: u32 = 0x01;
    pub const DRM_MODE_PAGE_FLIP_ASYNC: u32 = 0x02;
    pub const DRM_MODE_PAGE_FLIP_TARGET_ABSOLUTE: u32 = 0x4;
    pub const DRM_MODE_PAGE_FLIP_TARGET_RELATIVE: u32 = 0x8;
    pub const DRM_MODE_PAGE_FLIP_TARGET: u32 =
        DRM_MODE_PAGE_FLIP_TARGET_ABSOLUTE | DRM_MODE_PAGE_FLIP_TARGET_RELATIVE;
    pub const DRM_MODE_PAGE_FLIP_FLAGS: u32 =
        DRM_MODE_PAGE_FLIP_EVENT | DRM_MODE_PAGE_FLIP_ASYNC | DRM_MODE_PAGE_FLIP_TARGET;

    // `drm_mode_atomic.flags` (include/uapi/drm/drm_mode.h).
    pub const DRM_MODE_ATOMIC_TEST_ONLY: u32 = 0x0100;
    pub const DRM_MODE_ATOMIC_NONBLOCK: u32 = 0x0200;
    pub const DRM_MODE_ATOMIC_ALLOW_MODESET: u32 = 0x0400;
    pub const DRM_MODE_ATOMIC_FLAGS: u32 = DRM_MODE_PAGE_FLIP_EVENT | DRM_MODE_PAGE_FLIP_ASYNC
        | DRM_MODE_ATOMIC_TEST_ONLY | DRM_MODE_ATOMIC_NONBLOCK | DRM_MODE_ATOMIC_ALLOW_MODESET;

    // `drm_mode_fb_cmd2.flags` and format modifiers.
    pub const DRM_MODE_FB_INTERLACED: u32 = 1 << 0;
    pub const DRM_MODE_FB_MODIFIERS: u32 = 1 << 1;
    pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

    // `drm_mode_modeinfo` type/flag masks (drm_mode.h) used by
    // `drm_mode_validate_basic` and `drm_mode_convert_umode`.
    pub const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;
    pub const DRM_MODE_TYPE_USERDEF: u32 = 1 << 5;
    pub const DRM_MODE_TYPE_DRIVER: u32 = 1 << 6;
    pub const DRM_MODE_TYPE_ALL: u32 =
        DRM_MODE_TYPE_PREFERRED | DRM_MODE_TYPE_USERDEF | DRM_MODE_TYPE_DRIVER;
    /// PHSYNC..CLKDIV2 without the deprecated BCAST (bit 10) and PIXMUX
    /// (bit 11), plus the 3D mask.
    pub const DRM_MODE_FLAG_ALL: u32 = 0x3ff | (1 << 12) | (1 << 13) | DRM_MODE_FLAG_3D_MASK;
    pub const DRM_MODE_FLAG_3D_MASK: u32 = 0x1f << 14;
    pub const DRM_MODE_FLAG_3D_MAX: u32 = 8 << 14;
    pub const DRM_MODE_FLAG_PIC_AR_MASK: u32 = 0x0f << 19;
    /// Highest defined picture aspect ratio (`DRM_MODE_PICTURE_ASPECT_256_135`).
    pub const DRM_MODE_FLAG_PIC_AR_MAX: u32 = 4 << 19;

    /// Per-file event space Linux reserves for queued DRM events
    /// (`drm_file.event_space`).
    pub const DRM_EVENT_SPACE: usize = 4096;

    // --- KMS enums --------------------------------------------------------

    pub const DRM_MODE_CONNECTOR_VIRTUAL: u32 = 15;
    pub const DRM_MODE_CONNECTED: u32 = 1;
    pub const DRM_MODE_SUBPIXEL_UNKNOWN: u32 = 1;
    pub const DRM_MODE_ENCODER_VIRTUAL: u32 = 5;
    pub const DRM_EVENT_VBLANK: u32 = 1;
    pub const DRM_EVENT_FLIP_COMPLETE: u32 = 2;

    pub const DRM_MODE_OBJECT_ANY: u32 = 0;
    pub const DRM_MODE_OBJECT_CRTC: u32 = 0xcccc_cccc;
    pub const DRM_MODE_OBJECT_CONNECTOR: u32 = 0xc0c0_c0c0;
    pub const DRM_MODE_OBJECT_ENCODER: u32 = 0xe0e0_e0e0;
    pub const DRM_MODE_OBJECT_PROPERTY: u32 = 0xb0b0_b0b0;
    pub const DRM_MODE_OBJECT_PLANE: u32 = 0xeeee_eeee;
    pub const DRM_MODE_OBJECT_FB: u32 = 0xfbfb_fbfb;
    pub const DRM_MODE_OBJECT_BLOB: u32 = 0xbbbb_bbbb;

    pub const DRM_MODE_PROP_RANGE: u32 = 1 << 1;
    pub const DRM_MODE_PROP_IMMUTABLE: u32 = 1 << 2;
    pub const DRM_MODE_PROP_ENUM: u32 = 1 << 3;
    pub const DRM_MODE_PROP_BLOB: u32 = 1 << 4;
    /// Extended property types (`DRM_MODE_PROP_TYPE(n)`, `n << 6`).
    pub const DRM_MODE_PROP_OBJECT: u32 = 1 << 6;
    pub const DRM_MODE_PROP_SIGNED_RANGE: u32 = 2 << 6;
    /// Listed only to files that enabled `DRM_CLIENT_CAP_ATOMIC`.
    pub const DRM_MODE_PROP_ATOMIC: u32 = 0x8000_0000;
    pub const DRM_PROP_NAME_LEN: usize = 32;

    pub const DRM_PLANE_TYPE_OVERLAY: u64 = 0;
    pub const DRM_PLANE_TYPE_PRIMARY: u64 = 1;
    pub const DRM_PLANE_TYPE_CURSOR: u64 = 2;

    pub const DRM_MODE_DPMS_ON: u64 = 0;
    pub const DRM_MODE_DPMS_STANDBY: u64 = 1;
    pub const DRM_MODE_DPMS_SUSPEND: u64 = 2;
    pub const DRM_MODE_DPMS_OFF: u64 = 3;

    pub const DRM_MODE_LINK_STATUS_GOOD: u64 = 0;
    pub const DRM_MODE_LINK_STATUS_BAD: u64 = 1;

    pub const DRM_MODE_CURSOR_BO: u32 = 0x01;
    pub const DRM_MODE_CURSOR_MOVE: u32 = 0x02;

    // --- KMS marshalled structs -------------------------------------------

    /// `struct drm_mode_card_res`. 64 bytes. The four `*_ptr` fields are
    /// `__u64` upstream for x86_32/x86_64 portability; on wasm32 the user
    /// pointer occupies the low 32 bits, high 32 bits are zero.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeCardRes {
        pub fb_id_ptr: u64,        // 0   in
        pub crtc_id_ptr: u64,      // 8   in
        pub connector_id_ptr: u64, // 16  in
        pub encoder_id_ptr: u64,   // 24  in
        pub count_fbs: u32,        // 32  in/out
        pub count_crtcs: u32,      // 36  in/out
        pub count_connectors: u32, // 40  in/out
        pub count_encoders: u32,   // 44  in/out
        pub min_width: u32,        // 48  out
        pub max_width: u32,        // 52  out
        pub min_height: u32,       // 56  out
        pub max_height: u32,       // 60  out
                                   // total: 64
    }

    /// `struct drm_mode_modeinfo`. 68 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeModeinfo {
        pub clock: u32,       // 0
        pub hdisplay: u16,    // 4
        pub hsync_start: u16, // 6
        pub hsync_end: u16,   // 8
        pub htotal: u16,      // 10
        pub hskew: u16,       // 12
        pub vdisplay: u16,    // 14
        pub vsync_start: u16, // 16
        pub vsync_end: u16,   // 18
        pub vtotal: u16,      // 20
        pub vscan: u16,       // 22
        pub vrefresh: u32,    // 24
        pub flags: u32,       // 28
        pub mode_type: u32,   // 32
        pub name: [u8; 32],   // 36..68
                              // total: 68
    }

    /// `struct drm_mode_crtc`. 104 bytes (embedded modeinfo at offset 36).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetCrtc {
        pub set_connectors_ptr: u64, // 0    in   (SETCRTC only)
        pub count_connectors: u32,   // 8    in   (SETCRTC only)
        pub crtc_id: u32,            // 12   in/out
        pub fb_id: u32,              // 16   in/out
        pub x: u32,                  // 20   in/out
        pub y: u32,                  // 24   in/out
        pub gamma_size: u32,         // 28   out
        pub mode_valid: u32,         // 32   in/out
        pub mode: WpkDrmModeModeinfo, // 36..104
                                     // total: 104
    }

    /// `struct drm_mode_get_connector`. 80 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetConnector {
        pub encoders_ptr: u64,      // 0    in
        pub modes_ptr: u64,         // 8    in
        pub props_ptr: u64,         // 16   in
        pub prop_values_ptr: u64,   // 24   in
        pub count_modes: u32,       // 32   in/out
        pub count_props: u32,       // 36   in/out
        pub count_encoders: u32,    // 40   in/out
        pub encoder_id: u32,        // 44   out
        pub connector_id: u32,      // 48   in/out
        pub connector_type: u32,    // 52   out
        pub connector_type_id: u32, // 56   out
        pub connection: u32,        // 60   out
        pub mm_width: u32,          // 64   out
        pub mm_height: u32,         // 68   out
        pub subpixel: u32,          // 72   out
        pub pad: u32,               // 76
                                    // total: 80
    }

    /// `struct drm_mode_get_encoder`. 20 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetEncoder {
        pub encoder_id: u32,     // 0    in/out
        pub encoder_type: u32,   // 4    out
        pub crtc_id: u32,        // 8    out
        pub possible_crtcs: u32, // 12   out
        pub possible_clones: u32, // 16   out
                                 // total: 20
    }

    /// `struct drm_mode_fb_cmd2`. 104 bytes — `[u64; 4] modifier` aligns
    /// to offset 72, leaving 4 bytes of pad after `offsets`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeFbCmd2 {
        pub fb_id: u32,        // 0    out
        pub width: u32,        // 4    in
        pub height: u32,       // 8    in
        pub pixel_format: u32, // 12   in
        pub flags: u32,        // 16   in
        pub handles: [u32; 4], // 20   in
        pub pitches: [u32; 4], // 36   in
        pub offsets: [u32; 4], // 52   in
        pub modifier: [u64; 4], // 72..104   in
                               // total: 104
    }

    /// `struct drm_mode_crtc_page_flip`. 24 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeCrtcPageFlip {
        pub crtc_id: u32,  // 0    in
        pub fb_id: u32,    // 4    in
        pub flags: u32,    // 8    in
        pub reserved: u32, // 12
        pub user_data: u64, // 16   in
                           // total: 24
    }

    /// `struct drm_event_vblank`. 32 bytes — `drm_event` header (8) +
    /// body (24). Carries `sequence` + `crtc_id` at the tail so libdrm v3's
    /// `page_flip_handler2(fd, sequence, tv_sec, tv_usec, crtc_id,
    /// user_data)` reads correct bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmEventVblank {
        pub ev_type: u32,   // 0
        pub length: u32,    // 4
        pub user_data: u64, // 8
        pub tv_sec: u32,    // 16
        pub tv_usec: u32,   // 20
        pub sequence: u32,  // 24
        pub crtc_id: u32,   // 28
                            // total: 32
    }

    /// `struct drm_wait_vblank_request`. Union member (input). 16 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmWaitVblankRequest {
        pub req_type: u32, // 0
        pub sequence: u32, // 4
        pub signal: u64,   // 8
                           // total: 16
    }

    /// `struct drm_wait_vblank_reply`. Union member (output). 16 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmWaitVblankReply {
        pub rep_type: u32, // 0
        pub sequence: u32, // 4
        pub tv_sec: u32,   // 8
        pub tv_usec: u32,  // 12
                           // total: 16
    }

    /// `struct drm_set_client_cap`. 16 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmSetClientCap {
        pub capability: u64, // 0
        pub value: u64,      // 8
                             // total: 16
    }

    /// `struct drm_mode_get_plane_res`. 16 bytes (4 bytes of tail pad).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetPlaneRes {
        pub plane_id_ptr: u64, // 0   in
        pub count_planes: u32, // 8   in/out
        pub pad: u32,          // 12
                               // total: 16
    }

    /// `struct drm_mode_get_plane`. 32 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetPlane {
        pub plane_id: u32,           // 0   in
        pub crtc_id: u32,            // 4   out
        pub fb_id: u32,              // 8   out
        pub possible_crtcs: u32,     // 12  out
        pub gamma_size: u32,         // 16  out
        pub count_format_types: u32, // 20  in/out
        pub format_type_ptr: u64,    // 24  in
                                     // total: 32
    }

    /// Linux `struct drm_mode_set_plane`, including 16.16 source geometry.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeSetPlane {
        pub plane_id: u32,
        pub crtc_id: u32,
        pub fb_id: u32,
        pub flags: u32,
        pub crtc_x: i32,
        pub crtc_y: i32,
        pub crtc_w: u32,
        pub crtc_h: u32,
        pub src_x: u32,
        pub src_y: u32,
        pub src_h: u32,
        pub src_w: u32,
    }

    /// Linux legacy single-plane framebuffer metadata, 28 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeFbCmd {
        pub fb_id: u32,
        pub width: u32,
        pub height: u32,
        pub pitch: u32,
        pub bpp: u32,
        pub depth: u32,
        pub handle: u32,
    }

    /// `struct drm_mode_obj_get_properties`. 32 bytes (4 bytes of tail pad).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeObjGetProperties {
        pub props_ptr: u64,       // 0   in
        pub prop_values_ptr: u64, // 8   in
        pub count_props: u32,     // 16  in/out
        pub obj_id: u32,          // 20  in
        pub obj_type: u32,        // 24  in
        pub pad: u32,             // 28
                                  // total: 32
    }

    /// `struct drm_mode_obj_set_property`. 24 bytes (4 bytes of tail pad).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeObjSetProperty {
        pub value: u64,    // 0
        pub prop_id: u32,  // 8
        pub obj_id: u32,   // 12
        pub obj_type: u32, // 16
        pub pad: u32,      // 20
                           // total: 24
    }

    /// `struct drm_mode_connector_set_property`. 16 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeConnectorSetProperty {
        pub value: u64,        // 0
        pub prop_id: u32,      // 8
        pub connector_id: u32, // 12
                               // total: 16
    }

    /// `struct drm_mode_get_property`. 64 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetProperty {
        pub values_ptr: u64,       // 0   in
        pub enum_blob_ptr: u64,    // 8   in
        pub prop_id: u32,          // 16  in
        pub flags: u32,            // 20  out
        pub name: [u8; 32],        // 24  out
        pub count_values: u32,     // 56  in/out
        pub count_enum_blobs: u32, // 60  in/out
                                   // total: 64
    }

    /// `struct drm_mode_get_blob`. 16 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeGetBlob {
        pub blob_id: u32, // 0   in
        pub length: u32,  // 4   in/out
        pub data: u64,    // 8   in
                          // total: 16
    }

    /// `struct drm_mode_atomic`. 56 bytes; the four arrays are user
    /// pointers carried as `__u64` on every guest width.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeAtomic {
        pub flags: u32,           // 0
        pub count_objs: u32,      // 4
        pub objs_ptr: u64,        // 8   u32[count_objs]
        pub count_props_ptr: u64, // 16  u32[count_objs]
        pub props_ptr: u64,       // 24  u32[sum of count_props]
        pub prop_values_ptr: u64, // 32  u64[sum of count_props]
        pub reserved: u64,        // 40  must be zero
        pub user_data: u64,       // 48  echoed in DRM_EVENT_FLIP_COMPLETE
                                  // total: 56
    }

    /// `struct drm_mode_cursor`. 28 bytes. `struct drm_mode_cursor2`
    /// appends `hot_x` and `hot_y` (36 bytes); the leading fields match.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkDrmModeCursor {
        pub flags: u32,   // 0
        pub crtc_id: u32, // 4
        pub x: i32,       // 8
        pub y: i32,       // 12
        pub width: u32,   // 16
        pub height: u32,  // 20
        pub handle: u32,  // 24
                          // total: 28
    }
}

/// evdev — `/dev/input/event*` UAPI exposed to user programs.
///
/// Mirror image of [`dri`] above: the kernel synthesises records and
/// user programs drain them through `read()` / `poll()`. The struct
/// layouts, ioctl numbers, and code points here are Linux-verbatim so
/// libinput / SDL2 / X11 evdev paths can be ported without an
/// abstraction layer.
///
/// **Additive only.** Adding new `EV_*` / `KEY_*` / `EVIOC*` is
/// allowed without bumping [`ABI_VERSION`]; changing the layout of
/// [`input::WpkInputEvent`] or the value of any existing constant is
/// not.
pub mod input {
    // --- Event types (struct input_event.type) ---------------------------

    /// `EV_SYN` = 0. End-of-logical-event sentinel; readers use this
    /// to coalesce a (REL_X, REL_Y) pair into one cursor move.
    pub const EV_SYN: u16 = 0x00;
    /// `EV_KEY` = 1. Press / release / autorepeat. Value is
    /// 0 = release, 1 = press, 2 = repeat.
    pub const EV_KEY: u16 = 0x01;
    /// `EV_REL` = 2. Relative axis (pointer dx/dy/wheel).
    pub const EV_REL: u16 = 0x02;
    /// `EV_ABS` = 3. Absolute axis (pointer position when not locked,
    /// joystick, touch coords).
    pub const EV_ABS: u16 = 0x03;
    /// `EV_MSC` = 4. Misc events (scancode, timestamp). Not produced
    /// in v1.
    pub const EV_MSC: u16 = 0x04;

    // --- SYN codes (struct input_event.code when type == EV_SYN) ---------

    /// `SYN_REPORT` = 0. End-of-frame; readers should treat
    /// everything since the previous `SYN_REPORT` as atomic.
    pub const SYN_REPORT: u16 = 0x00;
    /// `SYN_DROPPED` = 3. Posted when the ring overflowed and the
    /// oldest record was dropped; userspace should resynchronise
    /// (re-query EVIOCG* state).
    pub const SYN_DROPPED: u16 = 0x03;

    // --- KEY_* codes (verbatim from linux/input-event-codes.h) -----------
    //
    // Range 0..248 covers every code Chrome / Firefox / WebKit emit
    // through `KeyboardEvent.code`; values >248 (KEY_BUTTONCONFIG, the
    // KEY_VENDOR range, etc.) are not browser-reachable.

    pub const KEY_RESERVED: u16 = 0;
    pub const KEY_ESC: u16 = 1;
    pub const KEY_1: u16 = 2;
    pub const KEY_2: u16 = 3;
    pub const KEY_3: u16 = 4;
    pub const KEY_4: u16 = 5;
    pub const KEY_5: u16 = 6;
    pub const KEY_6: u16 = 7;
    pub const KEY_7: u16 = 8;
    pub const KEY_8: u16 = 9;
    pub const KEY_9: u16 = 10;
    pub const KEY_0: u16 = 11;
    pub const KEY_MINUS: u16 = 12;
    pub const KEY_EQUAL: u16 = 13;
    pub const KEY_BACKSPACE: u16 = 14;
    pub const KEY_TAB: u16 = 15;
    pub const KEY_Q: u16 = 16;
    pub const KEY_W: u16 = 17;
    pub const KEY_E: u16 = 18;
    pub const KEY_R: u16 = 19;
    pub const KEY_T: u16 = 20;
    pub const KEY_Y: u16 = 21;
    pub const KEY_U: u16 = 22;
    pub const KEY_I: u16 = 23;
    pub const KEY_O: u16 = 24;
    pub const KEY_P: u16 = 25;
    pub const KEY_LEFTBRACE: u16 = 26;
    pub const KEY_RIGHTBRACE: u16 = 27;
    pub const KEY_ENTER: u16 = 28;
    pub const KEY_LEFTCTRL: u16 = 29;
    pub const KEY_A: u16 = 30;
    pub const KEY_S: u16 = 31;
    pub const KEY_D: u16 = 32;
    pub const KEY_F: u16 = 33;
    pub const KEY_G: u16 = 34;
    pub const KEY_H: u16 = 35;
    pub const KEY_J: u16 = 36;
    pub const KEY_K: u16 = 37;
    pub const KEY_L: u16 = 38;
    pub const KEY_SEMICOLON: u16 = 39;
    pub const KEY_APOSTROPHE: u16 = 40;
    pub const KEY_GRAVE: u16 = 41;
    pub const KEY_LEFTSHIFT: u16 = 42;
    pub const KEY_BACKSLASH: u16 = 43;
    pub const KEY_Z: u16 = 44;
    pub const KEY_X: u16 = 45;
    pub const KEY_C: u16 = 46;
    pub const KEY_V: u16 = 47;
    pub const KEY_B: u16 = 48;
    pub const KEY_N: u16 = 49;
    pub const KEY_M: u16 = 50;
    pub const KEY_COMMA: u16 = 51;
    pub const KEY_DOT: u16 = 52;
    pub const KEY_SLASH: u16 = 53;
    pub const KEY_RIGHTSHIFT: u16 = 54;
    pub const KEY_KPASTERISK: u16 = 55;
    pub const KEY_LEFTALT: u16 = 56;
    pub const KEY_SPACE: u16 = 57;
    pub const KEY_CAPSLOCK: u16 = 58;
    pub const KEY_F1: u16 = 59;
    pub const KEY_F2: u16 = 60;
    pub const KEY_F3: u16 = 61;
    pub const KEY_F4: u16 = 62;
    pub const KEY_F5: u16 = 63;
    pub const KEY_F6: u16 = 64;
    pub const KEY_F7: u16 = 65;
    pub const KEY_F8: u16 = 66;
    pub const KEY_F9: u16 = 67;
    pub const KEY_F10: u16 = 68;
    pub const KEY_NUMLOCK: u16 = 69;
    pub const KEY_SCROLLLOCK: u16 = 70;
    pub const KEY_KP7: u16 = 71;
    pub const KEY_KP8: u16 = 72;
    pub const KEY_KP9: u16 = 73;
    pub const KEY_KPMINUS: u16 = 74;
    pub const KEY_KP4: u16 = 75;
    pub const KEY_KP5: u16 = 76;
    pub const KEY_KP6: u16 = 77;
    pub const KEY_KPPLUS: u16 = 78;
    pub const KEY_KP1: u16 = 79;
    pub const KEY_KP2: u16 = 80;
    pub const KEY_KP3: u16 = 81;
    pub const KEY_KP0: u16 = 82;
    pub const KEY_KPDOT: u16 = 83;
    pub const KEY_ZENKAKUHANKAKU: u16 = 85;
    pub const KEY_102ND: u16 = 86;
    pub const KEY_F11: u16 = 87;
    pub const KEY_F12: u16 = 88;
    pub const KEY_RO: u16 = 89;
    pub const KEY_KATAKANA: u16 = 90;
    pub const KEY_HIRAGANA: u16 = 91;
    pub const KEY_HENKAN: u16 = 92;
    pub const KEY_KATAKANAHIRAGANA: u16 = 93;
    pub const KEY_MUHENKAN: u16 = 94;
    pub const KEY_KPJPCOMMA: u16 = 95;
    pub const KEY_KPENTER: u16 = 96;
    pub const KEY_RIGHTCTRL: u16 = 97;
    pub const KEY_KPSLASH: u16 = 98;
    pub const KEY_SYSRQ: u16 = 99;
    pub const KEY_RIGHTALT: u16 = 100;
    pub const KEY_LINEFEED: u16 = 101;
    pub const KEY_HOME: u16 = 102;
    pub const KEY_UP: u16 = 103;
    pub const KEY_PAGEUP: u16 = 104;
    pub const KEY_LEFT: u16 = 105;
    pub const KEY_RIGHT: u16 = 106;
    pub const KEY_END: u16 = 107;
    pub const KEY_DOWN: u16 = 108;
    pub const KEY_PAGEDOWN: u16 = 109;
    pub const KEY_INSERT: u16 = 110;
    pub const KEY_DELETE: u16 = 111;
    pub const KEY_MACRO: u16 = 112;
    pub const KEY_MUTE: u16 = 113;
    pub const KEY_VOLUMEDOWN: u16 = 114;
    pub const KEY_VOLUMEUP: u16 = 115;
    pub const KEY_POWER: u16 = 116;
    pub const KEY_KPEQUAL: u16 = 117;
    pub const KEY_KPPLUSMINUS: u16 = 118;
    pub const KEY_PAUSE: u16 = 119;
    pub const KEY_SCALE: u16 = 120;
    pub const KEY_KPCOMMA: u16 = 121;
    pub const KEY_HANGEUL: u16 = 122;
    pub const KEY_HANJA: u16 = 123;
    pub const KEY_YEN: u16 = 124;
    pub const KEY_LEFTMETA: u16 = 125;
    pub const KEY_RIGHTMETA: u16 = 126;
    pub const KEY_COMPOSE: u16 = 127;
    pub const KEY_STOP: u16 = 128;
    pub const KEY_AGAIN: u16 = 129;
    pub const KEY_PROPS: u16 = 130;
    pub const KEY_UNDO: u16 = 131;
    pub const KEY_FRONT: u16 = 132;
    pub const KEY_COPY: u16 = 133;
    pub const KEY_OPEN: u16 = 134;
    pub const KEY_PASTE: u16 = 135;
    pub const KEY_FIND: u16 = 136;
    pub const KEY_CUT: u16 = 137;
    pub const KEY_HELP: u16 = 138;
    pub const KEY_MENU: u16 = 139;
    pub const KEY_CALC: u16 = 140;
    pub const KEY_SLEEP: u16 = 142;
    pub const KEY_WAKEUP: u16 = 143;
    pub const KEY_PLAYPAUSE: u16 = 164;
    pub const KEY_PREVIOUSSONG: u16 = 165;
    pub const KEY_STOPCD: u16 = 166;
    pub const KEY_NEXTSONG: u16 = 163;
    pub const KEY_EJECTCD: u16 = 161;
    pub const KEY_REFRESH: u16 = 173;
    pub const KEY_F13: u16 = 183;
    pub const KEY_F14: u16 = 184;
    pub const KEY_F15: u16 = 185;
    pub const KEY_F16: u16 = 186;
    pub const KEY_F17: u16 = 187;
    pub const KEY_F18: u16 = 188;
    pub const KEY_F19: u16 = 189;
    pub const KEY_F20: u16 = 190;
    pub const KEY_F21: u16 = 191;
    pub const KEY_F22: u16 = 192;
    pub const KEY_F23: u16 = 193;
    pub const KEY_F24: u16 = 194;
    pub const KEY_PLAYCD: u16 = 200;
    pub const KEY_PAUSECD: u16 = 201;
    pub const KEY_BRIGHTNESSDOWN: u16 = 224;
    pub const KEY_BRIGHTNESSUP: u16 = 225;
    pub const KEY_MAIL: u16 = 155;
    pub const KEY_BOOKMARKS: u16 = 156;
    pub const KEY_COMPUTER: u16 = 157;
    pub const KEY_BACK: u16 = 158;
    pub const KEY_FORWARD: u16 = 159;
    pub const KEY_HOMEPAGE: u16 = 172;
    pub const KEY_SEARCH: u16 = 217;
    pub const KEY_MEDIA: u16 = 226;
    pub const KEY_MICMUTE: u16 = 248;

    // --- BTN_* codes (button class; reuse the EV_KEY event type) ---------

    pub const BTN_LEFT: u16 = 0x110;
    pub const BTN_RIGHT: u16 = 0x111;
    pub const BTN_MIDDLE: u16 = 0x112;
    pub const BTN_SIDE: u16 = 0x113;
    pub const BTN_EXTRA: u16 = 0x114;

    // --- REL_* codes (relative axes; EV_REL records carry these) ---------

    pub const REL_X: u16 = 0x00;
    pub const REL_Y: u16 = 0x01;
    pub const REL_HWHEEL: u16 = 0x06;
    pub const REL_WHEEL: u16 = 0x08;

    // --- ABS_* codes (absolute axes; EV_ABS records carry these) ---------

    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;

    /// Canonical `(name, value)` index of every evdev event-type / SYN /
    /// KEY / BTN / REL / ABS code above. The individual `pub const`s
    /// remain the sole source of truth for the values; this table only
    /// enumerates them so `cargo xtask dump-abi` can emit them into the
    /// generated ABI (`host/src/generated/abi.ts` `INPUT_CODES`). The
    /// browser input translator imports those codes instead of
    /// hand-redeclaring them, so a code renumber here cannot silently
    /// leave the host emitting a stale value. `code_table_matches_consts`
    /// gates name/value coverage.
    pub const CODE_TABLE: &[(&str, u16)] = &[
        ("EV_SYN", EV_SYN),
        ("EV_KEY", EV_KEY),
        ("EV_REL", EV_REL),
        ("EV_ABS", EV_ABS),
        ("EV_MSC", EV_MSC),
        ("SYN_REPORT", SYN_REPORT),
        ("SYN_DROPPED", SYN_DROPPED),
        ("KEY_RESERVED", KEY_RESERVED),
        ("KEY_ESC", KEY_ESC),
        ("KEY_1", KEY_1),
        ("KEY_2", KEY_2),
        ("KEY_3", KEY_3),
        ("KEY_4", KEY_4),
        ("KEY_5", KEY_5),
        ("KEY_6", KEY_6),
        ("KEY_7", KEY_7),
        ("KEY_8", KEY_8),
        ("KEY_9", KEY_9),
        ("KEY_0", KEY_0),
        ("KEY_MINUS", KEY_MINUS),
        ("KEY_EQUAL", KEY_EQUAL),
        ("KEY_BACKSPACE", KEY_BACKSPACE),
        ("KEY_TAB", KEY_TAB),
        ("KEY_Q", KEY_Q),
        ("KEY_W", KEY_W),
        ("KEY_E", KEY_E),
        ("KEY_R", KEY_R),
        ("KEY_T", KEY_T),
        ("KEY_Y", KEY_Y),
        ("KEY_U", KEY_U),
        ("KEY_I", KEY_I),
        ("KEY_O", KEY_O),
        ("KEY_P", KEY_P),
        ("KEY_LEFTBRACE", KEY_LEFTBRACE),
        ("KEY_RIGHTBRACE", KEY_RIGHTBRACE),
        ("KEY_ENTER", KEY_ENTER),
        ("KEY_LEFTCTRL", KEY_LEFTCTRL),
        ("KEY_A", KEY_A),
        ("KEY_S", KEY_S),
        ("KEY_D", KEY_D),
        ("KEY_F", KEY_F),
        ("KEY_G", KEY_G),
        ("KEY_H", KEY_H),
        ("KEY_J", KEY_J),
        ("KEY_K", KEY_K),
        ("KEY_L", KEY_L),
        ("KEY_SEMICOLON", KEY_SEMICOLON),
        ("KEY_APOSTROPHE", KEY_APOSTROPHE),
        ("KEY_GRAVE", KEY_GRAVE),
        ("KEY_LEFTSHIFT", KEY_LEFTSHIFT),
        ("KEY_BACKSLASH", KEY_BACKSLASH),
        ("KEY_Z", KEY_Z),
        ("KEY_X", KEY_X),
        ("KEY_C", KEY_C),
        ("KEY_V", KEY_V),
        ("KEY_B", KEY_B),
        ("KEY_N", KEY_N),
        ("KEY_M", KEY_M),
        ("KEY_COMMA", KEY_COMMA),
        ("KEY_DOT", KEY_DOT),
        ("KEY_SLASH", KEY_SLASH),
        ("KEY_RIGHTSHIFT", KEY_RIGHTSHIFT),
        ("KEY_KPASTERISK", KEY_KPASTERISK),
        ("KEY_LEFTALT", KEY_LEFTALT),
        ("KEY_SPACE", KEY_SPACE),
        ("KEY_CAPSLOCK", KEY_CAPSLOCK),
        ("KEY_F1", KEY_F1),
        ("KEY_F2", KEY_F2),
        ("KEY_F3", KEY_F3),
        ("KEY_F4", KEY_F4),
        ("KEY_F5", KEY_F5),
        ("KEY_F6", KEY_F6),
        ("KEY_F7", KEY_F7),
        ("KEY_F8", KEY_F8),
        ("KEY_F9", KEY_F9),
        ("KEY_F10", KEY_F10),
        ("KEY_NUMLOCK", KEY_NUMLOCK),
        ("KEY_SCROLLLOCK", KEY_SCROLLLOCK),
        ("KEY_KP7", KEY_KP7),
        ("KEY_KP8", KEY_KP8),
        ("KEY_KP9", KEY_KP9),
        ("KEY_KPMINUS", KEY_KPMINUS),
        ("KEY_KP4", KEY_KP4),
        ("KEY_KP5", KEY_KP5),
        ("KEY_KP6", KEY_KP6),
        ("KEY_KPPLUS", KEY_KPPLUS),
        ("KEY_KP1", KEY_KP1),
        ("KEY_KP2", KEY_KP2),
        ("KEY_KP3", KEY_KP3),
        ("KEY_KP0", KEY_KP0),
        ("KEY_KPDOT", KEY_KPDOT),
        ("KEY_ZENKAKUHANKAKU", KEY_ZENKAKUHANKAKU),
        ("KEY_102ND", KEY_102ND),
        ("KEY_F11", KEY_F11),
        ("KEY_F12", KEY_F12),
        ("KEY_RO", KEY_RO),
        ("KEY_KATAKANA", KEY_KATAKANA),
        ("KEY_HIRAGANA", KEY_HIRAGANA),
        ("KEY_HENKAN", KEY_HENKAN),
        ("KEY_KATAKANAHIRAGANA", KEY_KATAKANAHIRAGANA),
        ("KEY_MUHENKAN", KEY_MUHENKAN),
        ("KEY_KPJPCOMMA", KEY_KPJPCOMMA),
        ("KEY_KPENTER", KEY_KPENTER),
        ("KEY_RIGHTCTRL", KEY_RIGHTCTRL),
        ("KEY_KPSLASH", KEY_KPSLASH),
        ("KEY_SYSRQ", KEY_SYSRQ),
        ("KEY_RIGHTALT", KEY_RIGHTALT),
        ("KEY_LINEFEED", KEY_LINEFEED),
        ("KEY_HOME", KEY_HOME),
        ("KEY_UP", KEY_UP),
        ("KEY_PAGEUP", KEY_PAGEUP),
        ("KEY_LEFT", KEY_LEFT),
        ("KEY_RIGHT", KEY_RIGHT),
        ("KEY_END", KEY_END),
        ("KEY_DOWN", KEY_DOWN),
        ("KEY_PAGEDOWN", KEY_PAGEDOWN),
        ("KEY_INSERT", KEY_INSERT),
        ("KEY_DELETE", KEY_DELETE),
        ("KEY_MACRO", KEY_MACRO),
        ("KEY_MUTE", KEY_MUTE),
        ("KEY_VOLUMEDOWN", KEY_VOLUMEDOWN),
        ("KEY_VOLUMEUP", KEY_VOLUMEUP),
        ("KEY_POWER", KEY_POWER),
        ("KEY_KPEQUAL", KEY_KPEQUAL),
        ("KEY_KPPLUSMINUS", KEY_KPPLUSMINUS),
        ("KEY_PAUSE", KEY_PAUSE),
        ("KEY_SCALE", KEY_SCALE),
        ("KEY_KPCOMMA", KEY_KPCOMMA),
        ("KEY_HANGEUL", KEY_HANGEUL),
        ("KEY_HANJA", KEY_HANJA),
        ("KEY_YEN", KEY_YEN),
        ("KEY_LEFTMETA", KEY_LEFTMETA),
        ("KEY_RIGHTMETA", KEY_RIGHTMETA),
        ("KEY_COMPOSE", KEY_COMPOSE),
        ("KEY_STOP", KEY_STOP),
        ("KEY_AGAIN", KEY_AGAIN),
        ("KEY_PROPS", KEY_PROPS),
        ("KEY_UNDO", KEY_UNDO),
        ("KEY_FRONT", KEY_FRONT),
        ("KEY_COPY", KEY_COPY),
        ("KEY_OPEN", KEY_OPEN),
        ("KEY_PASTE", KEY_PASTE),
        ("KEY_FIND", KEY_FIND),
        ("KEY_CUT", KEY_CUT),
        ("KEY_HELP", KEY_HELP),
        ("KEY_MENU", KEY_MENU),
        ("KEY_CALC", KEY_CALC),
        ("KEY_SLEEP", KEY_SLEEP),
        ("KEY_WAKEUP", KEY_WAKEUP),
        ("KEY_PLAYPAUSE", KEY_PLAYPAUSE),
        ("KEY_PREVIOUSSONG", KEY_PREVIOUSSONG),
        ("KEY_STOPCD", KEY_STOPCD),
        ("KEY_NEXTSONG", KEY_NEXTSONG),
        ("KEY_EJECTCD", KEY_EJECTCD),
        ("KEY_REFRESH", KEY_REFRESH),
        ("KEY_F13", KEY_F13),
        ("KEY_F14", KEY_F14),
        ("KEY_F15", KEY_F15),
        ("KEY_F16", KEY_F16),
        ("KEY_F17", KEY_F17),
        ("KEY_F18", KEY_F18),
        ("KEY_F19", KEY_F19),
        ("KEY_F20", KEY_F20),
        ("KEY_F21", KEY_F21),
        ("KEY_F22", KEY_F22),
        ("KEY_F23", KEY_F23),
        ("KEY_F24", KEY_F24),
        ("KEY_PLAYCD", KEY_PLAYCD),
        ("KEY_PAUSECD", KEY_PAUSECD),
        ("KEY_BRIGHTNESSDOWN", KEY_BRIGHTNESSDOWN),
        ("KEY_BRIGHTNESSUP", KEY_BRIGHTNESSUP),
        ("KEY_MAIL", KEY_MAIL),
        ("KEY_BOOKMARKS", KEY_BOOKMARKS),
        ("KEY_COMPUTER", KEY_COMPUTER),
        ("KEY_BACK", KEY_BACK),
        ("KEY_FORWARD", KEY_FORWARD),
        ("KEY_HOMEPAGE", KEY_HOMEPAGE),
        ("KEY_SEARCH", KEY_SEARCH),
        ("KEY_MEDIA", KEY_MEDIA),
        ("KEY_MICMUTE", KEY_MICMUTE),
        ("BTN_LEFT", BTN_LEFT),
        ("BTN_RIGHT", BTN_RIGHT),
        ("BTN_MIDDLE", BTN_MIDDLE),
        ("BTN_SIDE", BTN_SIDE),
        ("BTN_EXTRA", BTN_EXTRA),
        ("REL_X", REL_X),
        ("REL_Y", REL_Y),
        ("REL_HWHEEL", REL_HWHEEL),
        ("REL_WHEEL", REL_WHEEL),
        ("ABS_X", ABS_X),
        ("ABS_Y", ABS_Y),
    ];

    // --- BUS_* constants (subset) ----------------------------------------

    /// `BUS_VIRTUAL` = 0x06 — closest match for a kernel-synthesised
    /// device (Linux uses this for `uinput`-backed devices).
    pub const BUS_VIRTUAL: u16 = 0x06;

    // --- ioctl numbers ('E' magic, Linux UAPI verbatim) ------------------
    //
    // Encoding: `(dir << 30) | (size << 16) | (magic << 8) | nr`.
    // `_IOR` = dir 2 (kernel writes back to userland buffer),
    // `_IOW` = dir 1 (kernel reads from userland buffer). The
    // `evioc_numbers_match_linux_uapi` test below re-derives each one
    // through `ioc(...)` so a copy-paste typo cannot survive.

    /// `_IOR('E', 0x01, int)` = `0x8004_4501`.
    pub const EVIOCGVERSION: u32 = 0x8004_4501;

    /// `_IOR('E', 0x02, WpkInputId)` = `0x8008_4502`.
    pub const EVIOCGID: u32 = 0x8008_4502;

    /// `_IOC(_IOC_READ, 'E', 0x06, len)` — `EVIOCGNAME(len)` in C.
    /// `len` is caller-supplied; A3 matches on `(dir, magic, nr)`
    /// and recomputes the buffer size from the encoded `size` field
    /// at dispatch time (1 ≤ size ≤ 256).
    pub const EVIOCGNAME_NR: u32 = 0x06;

    /// `EVIOCGBIT(ev_type, len)` — same variable-length shape as
    /// `EVIOCGNAME`. `nr = 0x20 + ev_type`.
    pub const EVIOCGBIT_NR_BASE: u32 = 0x20;

    /// `EVIOCGABS(axis)` — `_IOR('E', 0x40 + axis, WpkInputAbsinfo)`.
    /// `axis` is a small integer (`ABS_X = 0`, `ABS_Y = 1`, …).
    pub const EVIOCGABS_NR_BASE: u32 = 0x40;

    // Variable-length device-introspection reads (`_IOC(_IOC_READ, 'E',
    // nr, len)`), matched on `nr`. libevdev's `libevdev_set_fd` issues
    // every one of these during construction and treats most as fatal on
    // failure (see docs/plans/2026-07-08-dri-wayland-compositor-plan.md
    // §5 PR5). Our virtual devices have no phys/uniq node, no input
    // properties, and no keys/LEDs/switches currently latched, so the
    // kernel answers with the honest empty state.

    /// `EVIOCGPHYS(len)` — physical location string. Virtual devices have
    /// none; the kernel returns `ENOENT`, which libevdev treats as "unset".
    pub const EVIOCGPHYS_NR: u32 = 0x07;

    /// `EVIOCGUNIQ(len)` — unique identifier string. As with phys, unset →
    /// `ENOENT`.
    pub const EVIOCGUNIQ_NR: u32 = 0x08;

    /// `EVIOCGPROP(len)` — `INPUT_PROP_*` bitmap. No properties → zeroed.
    pub const EVIOCGPROP_NR: u32 = 0x09;

    /// `EVIOCGKEY(len)` — currently-pressed key/button state bitmap.
    pub const EVIOCGKEY_NR: u32 = 0x18;

    /// `EVIOCGLED(len)` — current LED state bitmap.
    pub const EVIOCGLED_NR: u32 = 0x19;

    /// `EVIOCGSW(len)` — current switch state bitmap.
    pub const EVIOCGSW_NR: u32 = 0x1b;

    /// `_IOW('E', 0x90, int)` = `0x4004_4590`.
    pub const EVIOCGRAB: u32 = 0x4004_4590;

    /// `KEY_MAX` / `KEY_CNT` — the largest `EV_KEY` code and the bit count
    /// of an `EVIOCGKEY` bitmap (`KEY_CNT / 8 = 96` bytes), matching Linux
    /// UAPI. The keystate bitmap is sized to `KEY_CNT` so it can hold every
    /// code Kandelo emits (keys `1..=KEY_MICMUTE` and `BTN_*` up to
    /// `BTN_EXTRA = 0x114`).
    pub const KEY_MAX: u16 = 0x2ff;
    pub const KEY_CNT: u16 = KEY_MAX + 1;

    // --- marshalled structs ----------------------------------------------

    /// `struct input_event` on wasm32-musl (`time_t = int64_t`,
    /// `suseconds_t = int32_t`, `__u16` + `__u16` + `__s32`).
    /// Total = 24 bytes.
    ///
    /// The explicit `_pad: i32` at byte 12 is **load-bearing**.
    /// `repr(C)` would otherwise place `ev_type` at offset 12 (no
    /// interior padding between the `i32 tv_usec` and the `u16
    /// ev_type`), but C's `struct timeval` substruct is itself 16
    /// bytes on wasm32-musl: the `int64_t tv_sec` forces 8-byte
    /// alignment of the substruct, and the trailing `int32_t
    /// tv_usec` is padded to 16 to satisfy that alignment. So the
    /// C reader expects `ev_type` at offset 16 while the
    /// pad-less Rust writer would put it at offset 12 — silent
    /// corruption on every record. The `input_event_field_offsets`
    /// test below gates the layout; if `ev_type` ever drifts back
    /// to offset 12, restore `_pad`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkInputEvent {
        pub tv_sec: i64,    // 0   CLOCK_MONOTONIC seconds since kernel boot
        pub tv_usec: i32,   // 8   microseconds; matches musl suseconds_t
        pub _pad: i32,      // 12  pad so the trailing union 8-aligns with C
        pub ev_type: u16,   // 16  EV_KEY / EV_REL / EV_ABS / EV_SYN / EV_MSC
        pub code: u16,      // 18  KEY_* / BTN_* / REL_* / ABS_* / SYN_*
        pub value: i32,     // 20  press/release/repeat; delta; absolute pos
                            // total: 24
    }

    /// `struct input_id` — 8 bytes (4 × u16). Returned by `EVIOCGID`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkInputId {
        pub bustype: u16,   // 0   BUS_VIRTUAL = 0x06
        pub vendor: u16,    // 2
        pub product: u16,   // 4   0x0001 = kbd, 0x0002 = ptr
        pub version: u16,   // 6
                            // total: 8
    }

    /// `struct input_absinfo` — 24 bytes (6 × i32). Returned by
    /// `EVIOCGABS(axis)`. Used for `ABS_X` / `ABS_Y` on the pointer
    /// device when pointer lock is not active.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct WpkInputAbsinfo {
        pub value: i32,     // 0   current value
        pub minimum: i32,   // 4
        pub maximum: i32,   // 8   canvas width-1 / height-1
        pub fuzz: i32,      // 12
        pub flat: i32,      // 16
        pub resolution: i32,// 20  1 unit per pixel
                            // total: 24
    }
}

#[cfg(test)]
mod dri_tests {
    use super::dri::*;
    use core::mem::size_of;

    /// `_IOWR(magic, nr, type)` packs (dir, size, magic, nr) into a u32.
    /// Mirrors include/uapi/asm-generic/ioctl.h.
    const fn ioc(dir: u32, magic: u32, nr: u32, size: u32) -> u32 {
        (dir << 30) | (size << 16) | (magic << 8) | nr
    }
    const IOC_READ: u32 = 2;
    const IOC_WRITE: u32 = 1;

    #[test]
    fn struct_sizes_match_linux_abi() {
        assert_eq!(size_of::<WpkDrmModeCreateDumb>(), 32);
        assert_eq!(size_of::<WpkDrmModeMapDumb>(), 16);
        assert_eq!(size_of::<WpkDrmModeDestroyDumb>(), 4);
        assert_eq!(size_of::<WpkDrmGemClose>(), 8);
        assert_eq!(size_of::<WpkDrmPrimeHandle>(), 12);
        assert_eq!(size_of::<WpkDrmGetCap>(), 16);
        assert_eq!(size_of::<WpkDrmVersion>(), 36);
    }

    #[test]
    fn ioctl_numbers_match_linux_uapi() {
        let iowr = IOC_READ | IOC_WRITE;
        assert_eq!(
            DRM_IOCTL_VERSION,
            ioc(iowr, 'd' as u32, 0x00, size_of::<WpkDrmVersion>() as u32)
        );
        assert_eq!(DRM_IOCTL_VERSION_WASM64, ioc(iowr, 'd' as u32, 0x00, 64));
        assert_eq!(
            DRM_IOCTL_GET_CAP,
            ioc(iowr, 'd' as u32, 0x0c, size_of::<WpkDrmGetCap>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_GEM_CLOSE,
            ioc(
                IOC_WRITE,
                'd' as u32,
                0x09,
                size_of::<WpkDrmGemClose>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_PRIME_HANDLE_TO_FD,
            ioc(
                iowr,
                'd' as u32,
                0x2d,
                size_of::<WpkDrmPrimeHandle>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_PRIME_FD_TO_HANDLE,
            ioc(
                iowr,
                'd' as u32,
                0x2e,
                size_of::<WpkDrmPrimeHandle>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_CREATE_DUMB,
            ioc(
                iowr,
                'd' as u32,
                0xb2,
                size_of::<WpkDrmModeCreateDumb>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_MAP_DUMB,
            ioc(
                iowr,
                'd' as u32,
                0xb3,
                size_of::<WpkDrmModeMapDumb>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_DESTROY_DUMB,
            ioc(
                iowr,
                'd' as u32,
                0xb4,
                size_of::<WpkDrmModeDestroyDumb>() as u32
            )
        );
    }

    #[test]
    fn wpk_extension_sizes_match_wasm32() {
        assert_eq!(size_of::<WpkDrmGpuBoCreate>(), 16);
        assert_eq!(size_of::<WpkDrmBindForeignTexture>(), 16);
        assert_eq!(size_of::<WpkDrmCheckBoFormat>(), 8);
        assert_eq!(DRM_IOCTL_WPK_CHECK_BO_FORMAT,
            ioc(IOC_READ | IOC_WRITE, 'd' as u32, 0xE4, size_of::<WpkDrmCheckBoFormat>() as u32));
    }

    #[test]
    fn gpu_storage_import_compatibility_follows_texture_storage() {
        // Same storage, either channel order.
        assert!(gpu_storage_import_compatible(DRM_FORMAT_ARGB8888, DRM_FORMAT_ABGR8888));
        assert!(gpu_storage_import_compatible(DRM_FORMAT_XRGB2101010, DRM_FORMAT_XBGR2101010));
        // Alpha storage read as a format with alpha; opaque storage either way.
        assert!(gpu_storage_import_compatible(DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888));
        assert!(!gpu_storage_import_compatible(DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888));
        // Same size, different storage.
        assert!(!gpu_storage_import_compatible(DRM_FORMAT_GR88, DRM_FORMAT_RGB565));
        assert!(!gpu_storage_import_compatible(DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010));
        assert!(!gpu_storage_import_compatible(DRM_FORMAT_R8, DRM_FORMAT_GR88));
        // A buffer no format describes, or an unknown claim.
        assert!(!gpu_storage_import_compatible(0, DRM_FORMAT_ABGR8888));
        assert!(!gpu_storage_import_compatible(DRM_FORMAT_ABGR8888, 0x3231564e));
        for format in [DRM_FORMAT_R8, DRM_FORMAT_GR88, DRM_FORMAT_RGB565, DRM_FORMAT_XRGB8888,
            DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_ABGR8888, DRM_FORMAT_XRGB2101010,
            DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR2101010, DRM_FORMAT_ABGR2101010,
            DRM_FORMAT_XBGR16161616F, DRM_FORMAT_ABGR16161616F] {
            assert!(gpu_storage_import_compatible(format, format));
            assert_eq!(gpu_storage_format(format).is_some(), gpu_storage_format_cpp(format).is_some());
        }
    }

    #[test]
    fn wpk_extension_ioctl_numbers() {
        let iowr = IOC_READ | IOC_WRITE;
        assert_eq!(
            DRM_IOCTL_WPK_CREATE_GPU_BO,
            ioc(
                iowr,
                'd' as u32,
                0xE0,
                size_of::<WpkDrmGpuBoCreate>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE,
            ioc(
                iowr,
                'd' as u32,
                0xE1,
                size_of::<WpkDrmBindForeignTexture>() as u32
            )
        );
    }

    #[test]
    fn drm_fourcc_constants_match_uapi() {
        const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
            (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
        }
        assert_eq!(DRM_FORMAT_ARGB8888, fourcc(b'A', b'R', b'2', b'4'));
        assert_eq!(DRM_FORMAT_XRGB8888, fourcc(b'X', b'R', b'2', b'4'));
        assert_eq!(DRM_FORMAT_RGB565, fourcc(b'R', b'G', b'1', b'6'));
        assert_eq!(DRM_FORMAT_ABGR8888, fourcc(b'A', b'B', b'2', b'4'));
        assert_eq!(DRM_FORMAT_XBGR8888, fourcc(b'X', b'B', b'2', b'4'));
        assert_eq!(DRM_FORMAT_R8, fourcc(b'R', b'8', b' ', b' '));
        assert_eq!(DRM_FORMAT_GR88, fourcc(b'G', b'R', b'8', b'8'));
        assert_eq!(DRM_FORMAT_ARGB2101010, fourcc(b'A', b'R', b'3', b'0'));
        assert_eq!(DRM_FORMAT_XRGB2101010, fourcc(b'X', b'R', b'3', b'0'));
        assert_eq!(DRM_FORMAT_ABGR2101010, fourcc(b'A', b'B', b'3', b'0'));
        assert_eq!(DRM_FORMAT_XBGR2101010, fourcc(b'X', b'B', b'3', b'0'));
        assert_eq!(DRM_FORMAT_ABGR16161616F, fourcc(b'A', b'B', b'4', b'H'));
        assert_eq!(DRM_FORMAT_XBGR16161616F, fourcc(b'X', b'B', b'4', b'H'));
    }

    #[test]
    fn gpu_storage_formats_have_their_drm_cpp() {
        for (format, cpp) in [(DRM_FORMAT_R8, 1), (DRM_FORMAT_GR88, 2), (DRM_FORMAT_RGB565, 2),
            (DRM_FORMAT_XRGB8888, 4), (DRM_FORMAT_ARGB8888, 4), (DRM_FORMAT_XBGR8888, 4),
            (DRM_FORMAT_ABGR8888, 4), (DRM_FORMAT_XRGB2101010, 4), (DRM_FORMAT_ARGB2101010, 4),
            (DRM_FORMAT_XBGR2101010, 4), (DRM_FORMAT_ABGR2101010, 4),
            (DRM_FORMAT_XBGR16161616F, 8), (DRM_FORMAT_ABGR16161616F, 8)] {
            assert_eq!(gpu_storage_format_cpp(format), Some(cpp), "{format:#x}");
        }
        // Multi-plane YUV and formats without exact WebGL 2 storage.
        for format in [0, 0x3231564e /* NV12 */, 0x34324752 /* RGB888 */] {
            assert_eq!(gpu_storage_format_cpp(format), None, "{format:#x}");
        }
    }

    #[test]
    fn planar_image_import_record_is_72_bytes() {
        assert_eq!(size_of::<WpkDrmImportPlanarImage>(), 72);
        assert_eq!(DRM_IOCTL_WPK_IMPORT_PLANAR_IMAGE, 0xc000_0000 | (72 << 16) | (0x64 << 8) | 0xe5);
    }

    #[test]
    fn yuv_formats_match_linux_drm_format_info() {
        const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
            (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
        }
        // drivers/gpu/drm/drm_fourcc.c: num_planes, cpp, hsub, vsub.
        for (format, code, planes, cpp, hsub, vsub) in [
            (DRM_FORMAT_NV12, fourcc(b'N', b'V', b'1', b'2'), 2, [1, 2, 0], 2, 2),
            (DRM_FORMAT_NV21, fourcc(b'N', b'V', b'2', b'1'), 2, [1, 2, 0], 2, 2),
            (DRM_FORMAT_YUV420, fourcc(b'Y', b'U', b'1', b'2'), 3, [1, 1, 1], 2, 2),
            (DRM_FORMAT_YVU420, fourcc(b'Y', b'V', b'1', b'2'), 3, [1, 1, 1], 2, 2),
            (DRM_FORMAT_YUYV, fourcc(b'Y', b'U', b'Y', b'V'), 1, [2, 0, 0], 2, 1),
            (DRM_FORMAT_UYVY, fourcc(b'U', b'Y', b'V', b'Y'), 1, [2, 0, 0], 2, 1),
            (DRM_FORMAT_P010, fourcc(b'P', b'0', b'1', b'0'), 2, [2, 4, 0], 2, 2),
        ] {
            assert_eq!(format, code);
            let info = drm_format_info(format).unwrap();
            assert_eq!((info.num_planes, info.cpp, info.hsub, info.vsub, info.is_yuv),
                (planes, cpp, hsub, vsub, true), "{format:#x}");
        }
        for format in [DRM_FORMAT_R8, DRM_FORMAT_XRGB8888, DRM_FORMAT_ABGR16161616F] {
            let info = drm_format_info(format).unwrap();
            assert_eq!((info.num_planes, info.cpp[0], info.is_yuv),
                (1, gpu_storage_format_cpp(format).unwrap(), false));
        }
        assert_eq!(drm_format_info(0x34324752 /* RGB888 */), None);
        // A 5x3 NV12 frame: 5x3 luma, 3x2 chroma pairs.
        let nv12 = drm_format_info(DRM_FORMAT_NV12).unwrap();
        assert_eq!((nv12.plane_width(5, 1), nv12.plane_height(3, 1)), (3, 2));
        assert_eq!((nv12.min_pitch(5, 0), nv12.min_pitch(5, 1)), (5, 6));
        // An odd-width YUYV row still ends with a whole Y0,Cb,Y1,Cr group.
        let yuyv = drm_format_info(DRM_FORMAT_YUYV).unwrap();
        assert_eq!((yuyv.min_pitch(5, 0), yuyv.row_bytes(5, 0)), (10, 12));
        // Every format is listed once.
        for (i, a) in DRM_FORMATS.iter().enumerate() {
            assert!(DRM_FORMATS[i + 1..].iter().all(|b| b.format != a.format));
        }
    }

    #[test]
    fn kms_struct_sizes_match_linux_abi() {
        assert_eq!(size_of::<WpkDrmModeCardRes>(), 64);
        assert_eq!(size_of::<WpkDrmModeModeinfo>(), 68);
        assert_eq!(size_of::<WpkDrmModeGetCrtc>(), 104);
        assert_eq!(size_of::<WpkDrmModeGetConnector>(), 80);
        assert_eq!(size_of::<WpkDrmModeGetEncoder>(), 20);
        assert_eq!(size_of::<WpkDrmModeFbCmd2>(), 104);
        assert_eq!(size_of::<WpkDrmModeCrtcPageFlip>(), 24);
        assert_eq!(size_of::<WpkDrmEventVblank>(), 32);
        assert_eq!(size_of::<WpkDrmWaitVblankRequest>(), 16);
        assert_eq!(size_of::<WpkDrmWaitVblankReply>(), 16);
    }

    #[test]
    fn kms_ioctl_numbers_match_linux_uapi() {
        let iowr = IOC_READ | IOC_WRITE;
        assert_eq!(DRM_IOCTL_SET_MASTER, ioc(0, 'd' as u32, 0x1e, 0));
        assert_eq!(DRM_IOCTL_DROP_MASTER, ioc(0, 'd' as u32, 0x1f, 0));
        assert_eq!(
            DRM_IOCTL_WAIT_VBLANK,
            ioc(
                iowr,
                'd' as u32,
                0x3a,
                size_of::<WpkDrmWaitVblankRequest>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETRESOURCES,
            ioc(
                iowr,
                'd' as u32,
                0xa0,
                size_of::<WpkDrmModeCardRes>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETCRTC,
            ioc(
                iowr,
                'd' as u32,
                0xa1,
                size_of::<WpkDrmModeGetCrtc>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_SETCRTC,
            ioc(
                iowr,
                'd' as u32,
                0xa2,
                size_of::<WpkDrmModeGetCrtc>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETENCODER,
            ioc(
                iowr,
                'd' as u32,
                0xa6,
                size_of::<WpkDrmModeGetEncoder>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETCONNECTOR,
            ioc(
                iowr,
                'd' as u32,
                0xa7,
                size_of::<WpkDrmModeGetConnector>() as u32
            )
        );
        assert_eq!(DRM_IOCTL_MODE_RMFB, ioc(iowr, 'd' as u32, 0xaf, 4));
        assert_eq!(
            DRM_IOCTL_MODE_PAGE_FLIP,
            ioc(
                iowr,
                'd' as u32,
                0xb0,
                size_of::<WpkDrmModeCrtcPageFlip>() as u32
            )
        );
        assert_eq!(
            DRM_IOCTL_MODE_ADDFB2,
            ioc(iowr, 'd' as u32, 0xb8, size_of::<WpkDrmModeFbCmd2>() as u32)
        );
        // LP64 drm_wait_vblank: 8-byte signal / tval_sec / tval_usec.
        assert_eq!(DRM_IOCTL_WAIT_VBLANK_WASM64, ioc(iowr, 'd' as u32, 0x3a, 24));
        assert_eq!(
            DRM_IOCTL_MODE_ADDFB,
            ioc(iowr, 'd' as u32, 0xae, size_of::<WpkDrmModeFbCmd>() as u32)
        );
        assert_eq!(DRM_IOCTL_MODE_GETGAMMA, ioc(iowr, 'd' as u32, 0xa4, 32));
        assert_eq!(DRM_IOCTL_MODE_SETGAMMA, ioc(iowr, 'd' as u32, 0xa5, 32));
        assert_eq!(DRM_IOCTL_MODE_DIRTYFB, ioc(iowr, 'd' as u32, 0xb1, 24));
        assert_eq!(DRM_IOCTL_MODE_CREATEPROPBLOB, ioc(iowr, 'd' as u32, 0xbd, 16));
        assert_eq!(DRM_IOCTL_MODE_DESTROYPROPBLOB, ioc(iowr, 'd' as u32, 0xbe, 4));
        assert_eq!(
            DRM_IOCTL_MODE_GETFB2,
            ioc(iowr, 'd' as u32, 0xce, size_of::<WpkDrmModeFbCmd2>() as u32)
        );
        assert_eq!(DRM_IOCTL_GET_UNIQUE, ioc(iowr, 'd' as u32, 0x01, 8));
        assert_eq!(DRM_IOCTL_GET_UNIQUE_WASM64, ioc(iowr, 'd' as u32, 0x01, 16));
    }

    #[test]
    fn kms_enum_constants_match_uapi() {
        assert_eq!(DRM_MODE_CONNECTOR_VIRTUAL, 15);
        assert_eq!(DRM_MODE_CONNECTED, 1);
        assert_eq!(DRM_EVENT_VBLANK, 1);
        assert_eq!(DRM_EVENT_FLIP_COMPLETE, 2);
        assert_eq!(DRM_MODE_OBJECT_FB, 0xfbfb_fbfb);
    }

    #[test]
    fn kms_object_and_property_struct_sizes_match_linux_abi() {
        assert_eq!(size_of::<WpkDrmSetClientCap>(), 16);
        assert_eq!(size_of::<WpkDrmModeGetPlaneRes>(), 16);
        assert_eq!(size_of::<WpkDrmModeGetPlane>(), 32);
        assert_eq!(size_of::<WpkDrmModeSetPlane>(), 48);
        assert_eq!(size_of::<WpkDrmModeFbCmd>(), 28);
        assert_eq!(core::mem::offset_of!(WpkDrmModeFbCmd, handle), 24);
        assert_eq!(core::mem::offset_of!(WpkDrmModeSetPlane, crtc_x), 16);
        assert_eq!(core::mem::offset_of!(WpkDrmModeSetPlane, src_h), 40);
        assert_eq!(core::mem::offset_of!(WpkDrmModeSetPlane, src_w), 44);
        assert_eq!(size_of::<WpkDrmModeObjGetProperties>(), 32);
        assert_eq!(size_of::<WpkDrmModeObjSetProperty>(), 24);
        assert_eq!(size_of::<WpkDrmModeConnectorSetProperty>(), 16);
        assert_eq!(size_of::<WpkDrmModeGetProperty>(), 64);
        assert_eq!(size_of::<WpkDrmModeGetBlob>(), 16);
        assert_eq!(size_of::<WpkDrmModeCursor>(), 28);
        assert_eq!(size_of::<WpkDrmModeAtomic>(), 56);
        assert_eq!(core::mem::offset_of!(WpkDrmModeAtomic, objs_ptr), 8);
        assert_eq!(core::mem::offset_of!(WpkDrmModeAtomic, reserved), 40);
        assert_eq!(core::mem::offset_of!(WpkDrmModeAtomic, user_data), 48);
    }

    #[test]
    fn kms_object_and_property_ioctl_numbers_match_linux_uapi() {
        let iowr = IOC_READ | IOC_WRITE;
        let d = 'd' as u32;
        assert_eq!(
            DRM_IOCTL_SET_CLIENT_CAP,
            ioc(IOC_WRITE, d, 0x0d, size_of::<WpkDrmSetClientCap>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_CURSOR,
            ioc(iowr, d, 0xa3, size_of::<WpkDrmModeCursor>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETPROPERTY,
            ioc(iowr, d, 0xaa, size_of::<WpkDrmModeGetProperty>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_SETPROPERTY,
            ioc(iowr, d, 0xab, size_of::<WpkDrmModeConnectorSetProperty>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETPROPBLOB,
            ioc(iowr, d, 0xac, size_of::<WpkDrmModeGetBlob>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETPLANERESOURCES,
            ioc(iowr, d, 0xb5, size_of::<WpkDrmModeGetPlaneRes>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_GETPLANE,
            ioc(iowr, d, 0xb6, size_of::<WpkDrmModeGetPlane>() as u32)
        );
        assert_eq!(DRM_IOCTL_MODE_SETPLANE,
            ioc(iowr, d, 0xb7, size_of::<WpkDrmModeSetPlane>() as u32));
        assert_eq!(DRM_IOCTL_MODE_GETFB,
            ioc(iowr, d, 0xad, size_of::<WpkDrmModeFbCmd>() as u32));
        assert_eq!(
            DRM_IOCTL_MODE_OBJ_GETPROPERTIES,
            ioc(iowr, d, 0xb9, size_of::<WpkDrmModeObjGetProperties>() as u32)
        );
        assert_eq!(
            DRM_IOCTL_MODE_OBJ_SETPROPERTY,
            ioc(iowr, d, 0xba, size_of::<WpkDrmModeObjSetProperty>() as u32)
        );
        assert_eq!(DRM_IOCTL_MODE_CURSOR2, ioc(iowr, d, 0xbb, 36));
        assert_eq!(DRM_IOCTL_GET_MAGIC, ioc(IOC_READ, d, 0x02, 4));
        assert_eq!(DRM_IOCTL_AUTH_MAGIC, ioc(IOC_WRITE, d, 0x11, 4));
        assert_eq!(DRM_IOCTL_MODE_CREATE_LEASE, ioc(iowr, d, 0xc6, 24));
        assert_eq!(DRM_IOCTL_MODE_CLOSEFB, ioc(iowr, d, 0xd0, 8));
        assert_eq!(DRM_IOCTL_MODE_ATOMIC,
            ioc(iowr, d, 0xbc, size_of::<WpkDrmModeAtomic>() as u32));
        assert_eq!(DRM_MODE_ATOMIC_FLAGS, 0x0703);
    }
}

#[cfg(test)]
mod gl_tests {
    use super::gl::*;
    use core::mem::size_of;

    #[test]
    fn struct_sizes_match_abi() {
        assert_eq!(size_of::<GlInitInfo>(), 16);
        assert_eq!(size_of::<GlSubmitInfo>(), 8);
        assert_eq!(size_of::<GlContextAttrs>(), 16);
        assert_eq!(core::mem::offset_of!(GlContextAttrs, share_context_id), 4);
        assert_eq!(core::mem::offset_of!(GlContextAttrs, flags), 8);
        assert_eq!(core::mem::offset_of!(GlContextAttrs, context_id), 12);
        assert_eq!(size_of::<GlSurfaceAttrs>(), 32);
        assert_eq!(size_of::<GlSurfaceCreateInfo>(), 36);
        assert_eq!(size_of::<GlSurfaceFrontCopyInfo>(), 32);
        assert_eq!(core::mem::offset_of!(GlSurfaceFrontCopyInfo, copy_target_bo),20);
        assert_eq!(size_of::<GlQueryInfo>(), 24);
        assert_eq!(size_of::<GlQueryInfo64>(), 40);
        assert_eq!(size_of::<GlSubmitQueryResult>(),16);
        assert_eq!(size_of::<GlSubmitQueryInfo>(),48);
        assert_eq!(size_of::<GlSubmitQueryInfo64>(),64);
        assert_eq!(core::mem::offset_of!(GlSubmitQueryInfo,query),8);
        assert_eq!(core::mem::offset_of!(GlSubmitQueryInfo,result),32);
        assert_eq!(core::mem::offset_of!(GlSubmitQueryInfo64,query),8);
        assert_eq!(core::mem::offset_of!(GlSubmitQueryInfo64,result),48);
        assert_eq!(core::mem::offset_of!(GlQueryInfo64, in_buf_ptr), 8);
        assert_eq!(core::mem::offset_of!(GlQueryInfo64, in_buf_len), 16);
        assert_eq!(core::mem::offset_of!(GlQueryInfo64, out_buf_ptr), 24);
        assert_eq!(core::mem::offset_of!(GlQueryInfo64, out_buf_len), 32);
        assert_eq!(core::mem::offset_of!(GlQueryInfo64, reserved), 36);
    }

    #[test]
    fn cmdbuf_len_is_one_mib() {
        assert_eq!(CMDBUF_LEN, 1024 * 1024);
    }

    #[test]
    fn image_container_receipt_sizes_preserve_legacy_and_opt_in_layouts() {
        assert_eq!(QUERY_REPLY_MAGIC, 0x4751_4c33);
        assert_eq!(IMAGE_MUTATION_LEGACY_REPLY_BYTES, 3 * 4);
        assert_eq!(IMAGE_ATTACHMENT_CONTAINER_REPLY_BYTES, 4 * 4);
        assert_eq!(IMAGE_DELETION_CONTAINERS_REPLY_BYTES, 5 * 4);
    }

    #[test]
    fn error_drain_layout_matches_c_and_typescript_mirrors() {
        // Mirrored by WPK_GL_ERROR_DRAIN_* (libc/glue/gl_abi.h) and
        // GL_ERROR_DRAIN_* (host/src/webgl/ops.ts).
        assert_eq!(error_drain::REQUEST, 0x4744_524e);
        assert_eq!(error_drain_receipt::REQUEST,0x4752_4350);
        assert_eq!(error_drain_receipt::REQUEST_BYTES,12);
        assert_eq!(error_drain_receipt::REPLY_BYTES,52);
        assert_eq!(error_drain::REQUEST_BYTES, 8);
        assert_eq!(error_drain::CAPACITY, 8);
        assert_eq!(error_drain::REPLY_BYTES, 44);
    }

    #[test]
    fn opcodes_are_unique() {
        let ops: &[u16] = &[
            OP_CLEAR,
            OP_CLEAR_COLOR,
            OP_VIEWPORT,
            OP_SCISSOR,
            OP_ENABLE,
            OP_DISABLE,
            OP_BLEND_FUNC,
            OP_DEPTH_FUNC,
            OP_CULL_FACE,
            OP_FRONT_FACE,
            OP_LINE_WIDTH,
            OP_PIXEL_STOREI,
            OP_BLEND_FUNC_SEPARATE,
            OP_BLEND_EQUATION_SEPARATE,
            OP_CLIENT_ERRORS,
            OP_ERROR_OBSERVED,
            OP_TRANSPORT_ERROR_OBSERVED,
            OP_GEN_BUFFERS,
            OP_DELETE_BUFFERS,
            OP_BIND_BUFFER,
            OP_BUFFER_DATA,
            OP_BUFFER_DATA_SNAPSHOT,
            OP_BUFFER_SUB_DATA,
            OP_GEN_TEXTURES,
            OP_DELETE_TEXTURES,
            OP_BIND_TEXTURE,
            OP_TEX_IMAGE_2D,
            OP_TEX_SUB_IMAGE_2D,
            OP_TEX_PARAMETERI,
            OP_ACTIVE_TEXTURE,
            OP_GENERATE_MIPMAP,
            OP_CREATE_SHADER,
            OP_SHADER_SOURCE,
            OP_COMPILE_SHADER,
            OP_DELETE_SHADER,
            OP_CREATE_PROGRAM,
            OP_ATTACH_SHADER,
            OP_LINK_PROGRAM,
            OP_USE_PROGRAM,
            OP_USE_PROGRAM_JOURNAL,
            OP_BIND_ATTRIB_LOCATION,
            OP_DELETE_PROGRAM,
            OP_DETACH_SHADER,
            OP_VALIDATE_PROGRAM,
            OP_UNIFORM1I,
            OP_UNIFORM1F,
            OP_UNIFORM2F,
            OP_UNIFORM3F,
            OP_UNIFORM4F,
            OP_UNIFORM_MATRIX4FV,
            OP_UNIFORM4FV,
            OP_UNIFORM_UPLOAD_BEGIN,
            OP_UNIFORM_UPLOAD_CHUNK,
            OP_UNIFORM_UPLOAD_COMMIT,
            OP_UNIFORM_UPLOAD_CANCEL,
            OP_ENABLE_VERTEX_ATTRIB_ARRAY,
            OP_DISABLE_VERTEX_ATTRIB_ARRAY,
            OP_VERTEX_ATTRIB_POINTER,
            OP_DRAW_ARRAYS,
            OP_DRAW_CLIENT_ARRAYS,
            OP_DRAW_BUFFER_SNAPSHOTS,
            OP_DRAW_FRAMEBUFFER_SNAPSHOTS,
            OP_DRAW_PREPARED_SNAPSHOTS,
            OP_DRAW_PREPARED_INLINE,
            OP_DRAW_PREPARED_INLINE_COMPACT,
            OP_CLEAR_FRAMEBUFFER_SNAPSHOT,
            OP_DRAW_ELEMENTS,
            OP_VERTEX_ATTRIB_4FV,
            OP_GEN_VERTEX_ARRAYS,
            OP_DELETE_VERTEX_ARRAYS,
            OP_BIND_VERTEX_ARRAY,
            OP_GEN_FRAMEBUFFERS,
            OP_BIND_FRAMEBUFFER,
            OP_FRAMEBUFFER_TEXTURE_2D,
            OP_GEN_RENDERBUFFERS,
            OP_BIND_RENDERBUFFER,
            OP_RENDERBUFFER_STORAGE,
            OP_FRAMEBUFFER_RENDERBUFFER,
            OP_DELETE_FRAMEBUFFERS,
        ];
        for (i, &a) in ops.iter().enumerate() {
            for &b in &ops[i + 1..] {
                assert_ne!(a, b, "duplicate opcode 0x{a:04x}");
            }
        }
    }

    #[test]
    fn query_opcodes_are_unique() {
        let qops: &[u32] = &[
            QOP_GET_ERROR,
            QOP_GET_STRING,
            QOP_GET_INTEGERV,
            QOP_GET_FLOATV,
            QOP_GET_UNIFORM_LOC,
            QOP_GET_ATTRIB_LOC,
            QOP_GET_SHADERIV,
            QOP_GET_SHADER_INFO_LOG,
            QOP_GET_PROGRAMIV,
            QOP_GET_PROGRAM_INFO_LOG,
            QOP_READ_PIXELS,
            QOP_CHECK_FB_STATUS,
            QOP_GET_SHADER_PRECISION_FORMAT,
            QOP_FINISH,
            QOP_GET_ACTIVE_UNIFORM,
            QOP_GET_UNIFORMFV,
            QOP_GET_UNIFORMIV,
            QOP_GET_BUFFER_PARAMETER,
            QOP_GET_VERTEX_ATTRIBIV,
            QOP_GET_VERTEX_ATTRIBFV,
            QOP_IS_OBJECT,
            QOP_IS_ENABLED,
            QOP_GET_INDEX_USAGE,
            QOP_GET_ACTIVE_ATTRIB,
            QOP_GET_ATTACHED_SHADERS,
            QOP_GET_SHADER_SOURCE,
            QOP_GET_FB_ATTACHMENT,
            QOP_GET_RENDERBUFFER_PARAMETER,
            QOP_GET_TEX_PARAMETER,
            QOP_SHADER_SOURCE_UPLOAD,
            QOP_GET_UNIFORM_VALUES,
            QOP_GET_ACTIVE_UNIFORM_INFO,
            QOP_LOOKUP_UNIFORM,
            QOP_BIND_IMAGE_OBJECT,
            QOP_IMAGE_TARGET,
            QOP_IMAGE_SOURCE_STATE,
            QOP_BOUND_IMAGE_TARGET,
            QOP_BOUND_IMAGE_STATE,
            QOP_IMAGE_OBJECT_DELETE,
            QOP_IMAGE_ATTACHMENT,
            QOP_IMAGE_STORAGE,
            QOP_BIND_FRAMEBUFFER,
            QOP_BIND_BUFFER,
            QOP_DELETE_BUFFER,
            QOP_SURFACE_CAPABILITIES,
            QOP_CONTEXT_RESET_SCOPE,
            QOP_CREATE_SHADER_PROGRAM,
            QOP_PROGRAM_MUTATION,
            QOP_PROGRAM_CAPTURE,
            QOP_PROGRAM_JOURNAL,
            QOP_PROGRAM_JOURNAL_BARRIER,
            QOP_ERROR_DRAIN_RECEIPT,
            QOP_CREATE_FENCE,
            QOP_FENCE_STATUS,
            QOP_RELEASE_FENCE,
            QOP_FLUSH,
            QOP_COMPRESSED_UPLOAD,
            QOP_SERVER_WAIT,
            QOP_EXPORT_FENCE,
            QOP_OBJECT_CAPTURE,
            QOP_READBACK_CAPTURE,
        ];
        for (i, &a) in qops.iter().enumerate() {
            for &b in &qops[i + 1..] {
                assert_ne!(a, b, "duplicate query opcode 0x{a:02x}");
            }
        }
    }
}

#[cfg(test)]
mod input_tests {
    use super::input::*;
    use core::mem::size_of;

    // Linux's `_IOC` packs (dir, size, magic, nr) into a u32.
    // Mirrors include/uapi/asm-generic/ioctl.h. `IOC_READ = 2`
    // (`_IOR`); `IOC_WRITE = 1` (`_IOW`).
    const fn ioc(dir: u32, magic: u32, nr: u32, size: u32) -> u32 {
        (dir << 30) | (size << 16) | (magic << 8) | nr
    }
    const IOC_READ: u32 = 2;
    const IOC_WRITE: u32 = 1;

    #[test]
    fn input_struct_sizes_match_wasm32_repr_c() {
        assert_eq!(size_of::<WpkInputEvent>(), 24);
        assert_eq!(size_of::<WpkInputId>(), 8);
        assert_eq!(size_of::<WpkInputAbsinfo>(), 24);
    }

    #[test]
    fn input_event_field_offsets() {
        // The 24-byte layout is load-bearing — every reader walks
        // the ring 24 bytes at a time. Lock the offsets explicitly.
        let e = WpkInputEvent::default();
        let base = (&e as *const _) as usize;
        assert_eq!((&e.tv_sec as *const _ as usize) - base, 0);
        assert_eq!((&e.tv_usec as *const _ as usize) - base, 8);
        assert_eq!((&e.ev_type as *const _ as usize) - base, 16);
        assert_eq!((&e.code as *const _ as usize) - base, 18);
        assert_eq!((&e.value as *const _ as usize) - base, 20);
    }

    #[test]
    fn code_table_matches_consts() {
        // Every entry's value is its named const (referencing the const
        // directly makes this trivially true, but it also proves the
        // table compiles against the live const set — a renamed const
        // breaks the build here, not silently in the browser).
        for (name, value) in CODE_TABLE {
            match *name {
                "EV_KEY" => assert_eq!(*value, EV_KEY),
                "KEY_A" => assert_eq!(*value, KEY_A),
                "BTN_LEFT" => assert_eq!(*value, BTN_LEFT),
                "REL_WHEEL" => assert_eq!(*value, REL_WHEEL),
                "SYN_REPORT" => assert_eq!(*value, SYN_REPORT),
                _ => {}
            }
        }
        // No duplicate names (nested scan; the table is small).
        for (i, (a, _)) in CODE_TABLE.iter().enumerate() {
            for (b, _) in &CODE_TABLE[i + 1..] {
                assert!(a != b, "duplicate CODE_TABLE entry: {a}");
            }
        }
        // Anchors the browser input translator and key-code table depend
        // on must all be present.
        for required in [
            "EV_SYN", "EV_KEY", "EV_REL", "EV_ABS", "SYN_REPORT", "REL_X", "REL_Y",
            "REL_WHEEL", "REL_HWHEEL", "ABS_X", "ABS_Y", "BTN_LEFT", "BTN_RIGHT",
            "BTN_MIDDLE", "KEY_A", "KEY_Z", "KEY_F1", "KEY_MICMUTE",
        ] {
            assert!(
                CODE_TABLE.iter().any(|(n, _)| *n == required),
                "CODE_TABLE missing {required}"
            );
        }
    }

    #[test]
    fn evioc_numbers_match_linux_uapi() {
        assert_eq!(
            EVIOCGVERSION,
            ioc(IOC_READ, 'E' as u32, 0x01, 4)
        );
        assert_eq!(
            EVIOCGID,
            ioc(IOC_READ, 'E' as u32, 0x02, size_of::<WpkInputId>() as u32)
        );
        assert_eq!(
            EVIOCGRAB,
            ioc(IOC_WRITE, 'E' as u32, 0x90, 4)
        );
        // EVIOCGABS(ABS_X) — exercises both the variable nr base
        // and the absinfo struct size.
        assert_eq!(
            ioc(
                IOC_READ,
                'E' as u32,
                EVIOCGABS_NR_BASE + ABS_X as u32,
                size_of::<WpkInputAbsinfo>() as u32
            ),
            0x8018_4540
        );
    }

    #[test]
    fn evioc_nr_bases_match_linux_uapi() {
        // Spot-check the variable-length / per-axis bases used by
        // A3's dispatch; the precise number is only known once the
        // size field is filled in at ioctl time.
        assert_eq!(EVIOCGNAME_NR, 0x06);
        assert_eq!(EVIOCGBIT_NR_BASE, 0x20);
        assert_eq!(EVIOCGABS_NR_BASE, 0x40);
        // State-query reads used for SYN_DROPPED resync.
        assert_eq!(EVIOCGKEY_NR, 0x18);
        assert_eq!(EVIOCGLED_NR, 0x19);
        assert_eq!(EVIOCGSW_NR, 0x1b);
        // KEY_CNT / 8 = 96-byte EVIOCGKEY bitmap, and every code Kandelo
        // emits fits (BTN_EXTRA = 0x114 < KEY_CNT).
        assert_eq!(KEY_CNT, 0x300);
        assert!(BTN_EXTRA < KEY_CNT);
    }
}
