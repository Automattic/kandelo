//! Host adapter ABI metadata.
//!
//! These tables describe how the JavaScript host adapter copies pointer
//! arguments between process memory and the kernel scratch channel before
//! calling `kernel_handle_channel`. The host still owns the memory copies and
//! platform scheduling; Rust owns the ABI-sensitive syscall argument shapes.

use core::mem::{offset_of, size_of};

use crate::abi::extended_syscalls as extra_syscalls;
use crate::process_layout;
use crate::{
    kernel_scratch_wire, platform_limits, Syscall, WasmEpollEvent, WasmTimespec,
    SCHED_AFFINITY_MASK_SIZE, WASM_RUSAGE_WIRE_SIZE,
};

/// Already-raw caller addresses carried unchanged through host staging for
/// readiness calls whose copyout runs in the kernel, including after a park.
/// These are kernel-host staging rules. The guest still writes the same
/// six words to the same channel, and its ABI digest stays fixed.
pub const DIRECT_READINESS_ADDRESS_SLOTS: &[(u32, &[u8])] = &[
    (extra_syscalls::SYS_EPOLL_PWAIT, &[1, 4]),
    (extra_syscalls::SYS_EPOLL_WAIT, &[1]),
];

/// Direction of a marshalled pointer argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallArgDirection {
    In,
    Out,
    InOut,
}

/// How the host computes the byte length for a pointer argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallArgSize {
    /// A nul-terminated string in process memory with an explicit complete
    /// scan/copy ceiling, including the NUL.
    CString { max_bytes: u32, too_long_errno: u32 },
    /// Byte length comes from another syscall argument.
    Arg {
        arg_index: u8,
        multiplier: u32,
        add: u32,
    },
    /// Byte length is read as a little-endian `u32` through another pointer
    /// argument, e.g. `socklen_t *`.
    Deref { arg_index: u8 },
    /// Fixed byte length.
    Fixed { size: u32 },
    /// Fixed native structure size selected from the calling process's data
    /// model.
    ///
    /// The kernel reads that data model from the calling process's registered
    /// pointer width, which is recorded once at process creation, inherited
    /// across `fork`, and replaced when a new image commits. It is not carried
    /// per call: one kernel Wasm instance serves wasm32 and wasm64 processes
    /// at once, but the width is a property of an address space, not of a
    /// syscall.
    ProcessLayout { wasm32_size: u32, wasm64_size: u32 },
    /// The kernel dereferences this pointer itself, through the cross-memory
    /// primitives `HostIO::proc_read_bytes` / `HostIO::proc_write_bytes`.
    ///
    /// The host copies nothing. It passes the caller's raw guest address
    /// through unchanged — which requires the slot to be declared
    /// `channel_scalar::ChannelScalarKind::ProcessAddress` so its full
    /// physical bits survive. The layout the kernel is about to parse is
    /// caller-native rather than kernel-native, so, as with
    /// [`Self::ProcessLayout`], the kernel selects it from the calling
    /// process's registered pointer width.
    ///
    /// WHY THIS FORM EXISTS. The four size rules above all answer "how many
    /// bytes" from static metadata plus one other argument. Some POSIX
    /// arguments cannot be answered that way at all: `msgctl`'s buffer is an
    /// input for `IPC_SET` and an output for `IPC_STAT`; `semctl`'s fourth
    /// argument is a scalar for `SETVAL` and a `u16` array whose length is a
    /// property of the semaphore set for `GETALL`/`SETALL`; a `struct msghdr`
    /// holds three further guest pointers whose sizes it carries in its own
    /// fields. Before this form the host answered those questions in
    /// TypeScript, which put caller-native structure layout knowledge in a
    /// second language, beside — and free to drift from — the Rust types that
    /// define it.
    ///
    /// The direction is retained as documentation of which way bytes flow;
    /// the host enforces nothing from it. Null-pointer handling belongs to
    /// the kernel too, because the correct errno is per-syscall and, for the
    /// IPC control calls, per-command.
    KernelDereferenced,
}

/// An exceptional source for the number of output bytes copied back to the
/// caller.
///
/// Most `Out` arguments either publish their declared fixed capacity, the
/// syscall return value for `Arg`-sized byte buffers, or a dereferenced length.
/// Protocols whose return value has a different unit must declare the actual
/// byte count explicitly rather than relying on the host's default convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallArgCopyOutLength {
    /// Read a little-endian `u32` field from another staged argument.
    U32Field { arg_index: u8, offset: u32 },
    /// Bound a successful syscall return value, then multiply it by a fixed
    /// byte width.
    ///
    /// This covers results such as `getgroups`, whose return value counts
    /// native entries instead of bytes.
    ReturnValue {
        multiplier: u32,
        max_value: u32,
    },
}

/// One pointer argument descriptor for host-side marshalling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyscallArgDesc {
    pub arg_index: u8,
    pub direction: SyscallArgDirection,
    pub size: SyscallArgSize,
    /// Whether a null pointer is a valid request to omit this argument.
    ///
    /// Exactly one of `nullable` and `required` must be true. A zero-length
    /// [`SyscallArgSize::Arg`] still lends no caller bytes and is canonicalized
    /// to an empty kernel-owned region regardless of its raw pointer bits.
    pub nullable: bool,
    /// Whether a positive-sized pointer must be non-null.
    pub required: bool,
    /// Overrides the ordinary copy-back length convention when the syscall
    /// return value is not a byte count.
    pub copy_out_length: Option<SyscallArgCopyOutLength>,
}

impl SyscallArgDesc {
    const fn with_copy_out_u32_field(mut self, arg_index: u8, offset: u32) -> Self {
        self.copy_out_length = Some(SyscallArgCopyOutLength::U32Field {
            arg_index,
            offset,
        });
        self
    }

    const fn with_copy_out_return_value(mut self, multiplier: u32, max_value: u32) -> Self {
        self.copy_out_length = Some(SyscallArgCopyOutLength::ReturnValue {
            multiplier,
            max_value,
        });
        self
    }
}

/// All pointer argument descriptors for one syscall number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyscallArgDescriptor {
    pub syscall_number: u32,
    pub args: &'static [SyscallArgDesc],
}

macro_rules! cstring {
    () => {
        SyscallArgSize::CString {
            max_bytes: platform_limits::PATH_MAX_BYTES as u32,
            too_long_errno: crate::Errno::ENAMETOOLONG as u32,
        }
    };
    ($max_bytes:expr) => {
        SyscallArgSize::CString {
            max_bytes: $max_bytes as u32,
            too_long_errno: crate::Errno::ENAMETOOLONG as u32,
        }
    };
    ($max_bytes:expr, $errno:ident) => {
        SyscallArgSize::CString {
            max_bytes: $max_bytes as u32,
            too_long_errno: crate::Errno::$errno as u32,
        }
    };
}

macro_rules! arg {
    ($arg_index:expr) => {
        SyscallArgSize::Arg {
            arg_index: $arg_index,
            multiplier: 1,
            add: 0,
        }
    };
    ($arg_index:expr, mul $multiplier:expr) => {
        SyscallArgSize::Arg {
            arg_index: $arg_index,
            multiplier: $multiplier,
            add: 0,
        }
    };
    ($arg_index:expr, add $add:expr) => {
        SyscallArgSize::Arg {
            arg_index: $arg_index,
            multiplier: 1,
            add: $add,
        }
    };
}

macro_rules! deref {
    ($arg_index:expr) => {
        SyscallArgSize::Deref {
            arg_index: $arg_index,
        }
    };
}

macro_rules! fixed {
    ($size:expr) => {
        SyscallArgSize::Fixed { size: $size }
    };
}

macro_rules! kernel_dereferenced {
    () => {
        SyscallArgSize::KernelDereferenced
    };
}

macro_rules! process_layout {
    ($wasm32_size:expr, $wasm64_size:expr) => {
        SyscallArgSize::ProcessLayout {
            wasm32_size: $wasm32_size,
            wasm64_size: $wasm64_size,
        }
    };
}

macro_rules! desc {
    ($arg_index:expr, $direction:ident, $size:expr, nullable) => {
        SyscallArgDesc {
            arg_index: $arg_index,
            direction: SyscallArgDirection::$direction,
            size: $size,
            nullable: true,
            required: false,
            copy_out_length: None,
        }
    };
    ($arg_index:expr, $direction:ident, $size:expr, required) => {
        SyscallArgDesc {
            arg_index: $arg_index,
            direction: SyscallArgDirection::$direction,
            size: $size,
            nullable: false,
            required: true,
            copy_out_length: None,
        }
    };
}

macro_rules! entry {
    ($syscall_number:expr, [ $($desc:expr),* $(,)? ]) => {
        SyscallArgDescriptor {
            syscall_number: $syscall_number,
            args: &[$($desc),*],
        }
    };
}

/// Pointer argument descriptors for kernel requests that serve a program
/// extension (`crate::extension_requests`). They stage exactly like
/// [`SYSCALL_ARG_DESCRIPTORS`], but they are a kernel-host contract rather
/// than base program surface. The import either issues or negotiates them.
pub const EXTENSION_REQUEST_DESCRIPTORS: &[SyscallArgDescriptor] = &[
    entry!(
        // klogctl(action, buf, len). The size and clear actions take no buffer
        // at all, so the pointer is nullable; the kernel decides from the
        // action whether a buffer is needed, permitted, or neither. The return
        // value is a byte count for the read actions but a ring-size count for
        // the size actions, which write nothing, so the copy-back bound is the
        // ring size. The kernel refuses a non-empty buffer for the actions
        // that produce no bytes, so a claimed transfer never exceeds the
        // staged capacity.
        crate::extension_requests::KLOG_V1,
        [desc!(1, Out, arg!(2), nullable)
            .with_copy_out_return_value(
                1,
                crate::extension_requests::KMSG_CAPACITY_BYTES as u32,
            )]
    ),
    entry!(
        crate::extension_requests::PSYNC_V1,
        [
            desc!(1, In, kernel_dereferenced!(), nullable),
            desc!(4, In, kernel_dereferenced!(), nullable),
        ]
    ),
    // The fault address is diagnostic data, never a pointer to dereference.
    entry!(crate::extension_requests::STACK_FAULT_V1, []),
    entry!(
        // kgpu.v2 op argument: one InOut struct whose length is the import's
        // `size`. The process worker's import answers -22 before issuing the
        // request unless `size` is the op's struct size
        // (`kgpu::op_arg_size_v2`, Ruling R11), which bounds what it stages;
        // the kernel handler re-checks. A request issued on a channel
        // directly is bounded by scratch capacity, like any other
        // argument-sized buffer.
        crate::extension_requests::KGPU_V2,
        [desc!(0, InOut, arg!(1), required)]
    ),
    entry!(
        // Grouped side-module variant admission: (fd, the library's SHA-256
        // in, the admitted variant's SHA-256 out).
        crate::extension_requests::GROUPED_SIDE_MODULE_V1,
        [desc!(1, In, fixed!(32), required), desc!(2, Out, fixed!(32), required)]
    ),
    entry!(
        // memgroup.v1 op record: one InOut struct whose length is the
        // import's `size`. The process worker's import answers -22 before
        // issuing the request unless `size` is the op's record size
        // (`memgroup::op_arg_size`), which bounds what it stages; the kernel
        // handler re-checks.
        crate::extension_requests::MEMGROUP_V1,
        [desc!(0, InOut, arg!(1), required)]
    ),
];

/// These requests park explicitly in the kernel. Retry-shaped errors are
/// results to publish, including a failed try operation or timed signal poll.
pub const KERNEL_FINAL_RETRY_RESULTS: &[u32] = &[
    extra_syscalls::SYS_FUTEX,
    extra_syscalls::SYS_RT_SIGTIMEDWAIT,
    extra_syscalls::SYS_FLOCK,
    Syscall::Fcntl as u32,
    crate::extension_requests::PSYNC_V1,
];

/// The calls that `kernel_handle_guest_call` serves. A host hands it the six
/// argument words as the program wrote them, and copies nothing.
pub const GUEST_CALLS: &[u32] = &[
    Syscall::Read as u32,
    Syscall::Write as u32,
    Syscall::Pread as u32,
    Syscall::Pwrite as u32,
    Syscall::Readv as u32,
    Syscall::Writev as u32,
    extra_syscalls::SYS_PREADV,
    extra_syscalls::SYS_PWRITEV,
    extra_syscalls::SYS_PREADV2,
    extra_syscalls::SYS_PWRITEV2,
    Syscall::Send as u32,
    Syscall::Recv as u32,
    Syscall::Sendto as u32,
    Syscall::Recvfrom as u32,
    Syscall::Sendmsg as u32,
    Syscall::Recvmsg as u32,
    Syscall::Accept as u32,
    extra_syscalls::SYS_ACCEPT4,
    Syscall::Connect as u32,
    extra_syscalls::SYS_SENDFILE,
    extra_syscalls::SYS_COPY_FILE_RANGE,
    extra_syscalls::SYS_SPLICE,
    extra_syscalls::SYS_MQ_TIMEDSEND,
    extra_syscalls::SYS_MQ_TIMEDRECEIVE,
    extra_syscalls::SYS_MSGSND,
    extra_syscalls::SYS_MSGRCV,
    extra_syscalls::SYS_SEMOP,
    Syscall::Poll as u32,
    extra_syscalls::SYS_PPOLL,
    Syscall::Select as u32,
    extra_syscalls::SYS_PSELECT6,
    extra_syscalls::SYS_GETRANDOM,
];

/// The descriptor entry for a channel request: a base syscall first, then an
/// extension request. The two number spaces are disjoint (checked in tests).
pub fn request_arg_descriptor(number: u32) -> Option<&'static SyscallArgDescriptor> {
    SYSCALL_ARG_DESCRIPTORS
        .binary_search_by_key(&number, |entry| entry.syscall_number)
        .ok()
        .map(|index| &SYSCALL_ARG_DESCRIPTORS[index])
        .or_else(|| {
            EXTENSION_REQUEST_DESCRIPTORS
                .iter()
                .find(|entry| entry.syscall_number == number)
        })
}

const WASM_TIMESPEC_SIZE: u32 = size_of::<WasmTimespec>() as u32;

const RLIMIT_SIZE: u32 = 16;

/// Host-side syscall pointer argument descriptors.
///
/// The values are sorted by syscall number for deterministic codegen and
/// snapshot output.
pub const SYSCALL_ARG_DESCRIPTORS: &[SyscallArgDescriptor] = &[
    entry!(Syscall::Open as u32, [desc!(0, In, cstring!(), required)]),
    entry!(Syscall::Read as u32, [desc!(1, Out, arg!(2), required)]),
    entry!(Syscall::Write as u32, [desc!(1, In, arg!(2), required)]),
    entry!(
        Syscall::Fstat as u32,
        [desc!(1, Out, fixed!(process_layout::stat::SIZE), required)]
    ),
    entry!(Syscall::Pipe as u32, [desc!(0, Out, fixed!(8), required)]),
    entry!(
        Syscall::Stat as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, Out, fixed!(process_layout::stat::SIZE), required),
        ]
    ),
    entry!(
        Syscall::Lstat as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, Out, fixed!(process_layout::stat::SIZE), required),
        ]
    ),
    entry!(Syscall::Mkdir as u32, [desc!(0, In, cstring!(), required)]),
    entry!(Syscall::Rmdir as u32, [desc!(0, In, cstring!(), required)]),
    entry!(Syscall::Unlink as u32, [desc!(0, In, cstring!(), required)]),
    entry!(
        Syscall::Rename as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(), required),
        ]
    ),
    entry!(
        Syscall::Link as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(), required),
        ]
    ),
    entry!(
        Syscall::Symlink as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(), required),
        ]
    ),
    entry!(
        Syscall::Readlink as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, Out, arg!(2), required),
        ]
    ),
    entry!(Syscall::Chmod as u32, [desc!(0, In, cstring!(), required)]),
    entry!(Syscall::Chown as u32, [desc!(0, In, cstring!(), required)]),
    entry!(Syscall::Access as u32, [desc!(0, In, cstring!(), required)]),
    entry!(Syscall::Getcwd as u32, [desc!(0, Out, arg!(1), required)]),
    entry!(Syscall::Chdir as u32, [desc!(0, In, cstring!(), required)]),
    entry!(
        Syscall::Opendir as u32,
        [desc!(0, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Readdir as u32,
        [
            desc!(1, Out, fixed!(16), required),
            desc!(2, Out, arg!(3), required).with_copy_out_u32_field(
                1,
                offset_of!(crate::WasmDirent, d_namlen) as u32,
            ),
        ]
    ),
    entry!(
        Syscall::Sigaction as u32,
        [
            desc!(1, In, fixed!(16), nullable),
            desc!(2, Out, fixed!(16), nullable),
        ]
    ),
    entry!(
        Syscall::Sigprocmask as u32,
        [
            desc!(
                1,
                In,
                fixed!(kernel_scratch_wire::SIGNAL_MASK_BYTES),
                nullable
            ),
            desc!(
                2,
                Out,
                fixed!(kernel_scratch_wire::SIGNAL_MASK_BYTES),
                nullable
            ),
        ]
    ),
    entry!(
        Syscall::ClockGettime as u32,
        [desc!(1, Out, fixed!(WASM_TIMESPEC_SIZE), required)]
    ),
    entry!(
        Syscall::GetEnv as u32,
        [
            desc!(
                0,
                In,
                cstring!(platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES + 1, E2BIG),
                required
            ),
            desc!(1, Out, arg!(2), required),
        ]
    ),
    entry!(
        Syscall::SetEnv as u32,
        [
            desc!(
                0,
                In,
                cstring!(platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES + 1, E2BIG),
                required
            ),
            desc!(
                1,
                In,
                cstring!(platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES + 1, E2BIG),
                required
            ),
        ]
    ),
    entry!(
        Syscall::UnsetEnv as u32,
        [desc!(
            0,
            In,
            cstring!(platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES + 1, E2BIG),
            required
        )]
    ),
    entry!(Syscall::Bind as u32, [desc!(1, In, arg!(2), required)]),
    entry!(
        Syscall::Accept as u32,
        [
            // When the address is null, POSIX makes the length pointer
            // ignored. The host canonicalizes that absent pair to two nulls;
            // a non-null address still requires the length pointer because it
            // defines the staged output capacity.
            desc!(1, Out, deref!(2), nullable),
            desc!(2, InOut, fixed!(4), nullable),
        ]
    ),
    entry!(Syscall::Connect as u32, [desc!(1, In, arg!(2), required)]),
    entry!(Syscall::Send as u32, [desc!(1, In, arg!(2), required)]),
    entry!(Syscall::Recv as u32, [desc!(1, Out, arg!(2), required)]),
    entry!(
        Syscall::Getsockopt as u32,
        [
            desc!(3, Out, deref!(4), required),
            desc!(4, InOut, fixed!(4), required),
        ]
    ),
    entry!(
        Syscall::Setsockopt as u32,
        [desc!(3, In, arg!(4), required)]
    ),
    entry!(
        Syscall::Poll as u32,
        [desc!(0, InOut, arg!(1, mul 8), required)]
    ),
    entry!(
        Syscall::Socketpair as u32,
        [desc!(3, Out, fixed!(8), required)]
    ),
    entry!(
        Syscall::Sendto as u32,
        [
            desc!(1, In, arg!(2), required),
            desc!(4, In, arg!(5), required),
        ]
    ),
    entry!(
        Syscall::Recvfrom as u32,
        [
            desc!(1, Out, arg!(2), required),
            // As with accept(2), a null source-address pointer makes the
            // caller's length pointer ignored; a supplied address requires
            // its length.
            desc!(4, Out, deref!(5), nullable),
            desc!(5, InOut, fixed!(4), nullable),
        ]
    ),
    entry!(Syscall::Pread as u32, [desc!(1, Out, arg!(2), required)]),
    entry!(Syscall::Pwrite as u32, [desc!(1, In, arg!(2), required)]),
    entry!(Syscall::Openat as u32, [desc!(1, In, cstring!(), required)]),
    entry!(
        Syscall::Tcgetattr as u32,
        [desc!(
            1,
            Out,
            fixed!(crate::ioctl_contract::TERMIOS_SIZE),
            required
        )]
    ),
    entry!(
        Syscall::Tcsetattr as u32,
        [desc!(
            2,
            In,
            fixed!(crate::ioctl_contract::TERMIOS_SIZE),
            required
        )]
    ),
    entry!(
        Syscall::Uname as u32,
        [desc!(0, Out, fixed!(390), required)]
    ),
    entry!(Syscall::Pipe2 as u32, [desc!(0, Out, fixed!(8), required)]),
    // --- Scatter/gather I/O -------------------------------------------------
    //
    // `struct iovec` is caller-native and each entry holds a further guest
    // pointer whose length lives in the same entry, so no static size rule can
    // describe the argument. The kernel walks the table itself through the
    // cross-memory primitives, gathers or scatters in one operation to keep
    // PIPE_BUF and datagram boundaries intact, and bounds the transfer by
    // SSIZE_MAX rather than by any host staging capacity.
    entry!(
        Syscall::Writev as u32,
        [desc!(1, In, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        Syscall::Readv as u32,
        [desc!(1, Out, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        Syscall::Getrlimit as u32,
        [desc!(1, Out, fixed!(RLIMIT_SIZE), required)]
    ),
    entry!(
        Syscall::Setrlimit as u32,
        [desc!(1, In, fixed!(RLIMIT_SIZE), required)]
    ),
    entry!(
        Syscall::Truncate as u32,
        [desc!(0, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Fstatat as u32,
        [
            desc!(1, In, cstring!(), required),
            desc!(2, Out, fixed!(process_layout::stat::SIZE), required),
        ]
    ),
    entry!(
        Syscall::Unlinkat as u32,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Mkdirat as u32,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Renameat as u32,
        [
            desc!(1, In, cstring!(), required),
            desc!(3, In, cstring!(), required),
        ]
    ),
    entry!(
        Syscall::Faccessat as u32,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Fchmodat as u32,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Fchownat as u32,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        Syscall::Linkat as u32,
        [
            desc!(1, In, cstring!(), required),
            desc!(3, In, cstring!(), required),
        ]
    ),
    entry!(
        Syscall::Symlinkat as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(2, In, cstring!(), required),
        ]
    ),
    entry!(
        Syscall::Readlinkat as u32,
        [
            desc!(1, In, cstring!(), required),
            desc!(2, Out, arg!(3), required),
        ]
    ),
    entry!(
        Syscall::Getrusage as u32,
        [desc!(1, Out, fixed!(WASM_RUSAGE_WIRE_SIZE), required)]
    ),
    entry!(
        Syscall::Realpath as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, Out, arg!(2), required),
        ]
    ),
    entry!(
        Syscall::Sigsuspend as u32,
        [desc!(
            0,
            In,
            fixed!(kernel_scratch_wire::SIGNAL_MASK_BYTES),
            required
        )]
    ),
    entry!(
        Syscall::Pathconf as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(2, Out, fixed!(8), required),
        ]
    ),
    entry!(
        Syscall::Fpathconf as u32,
        [desc!(2, Out, fixed!(8), required)]
    ),
    entry!(
        Syscall::Getsockname as u32,
        [
            desc!(1, Out, deref!(2), required),
            desc!(2, InOut, fixed!(4), required),
        ]
    ),
    entry!(
        Syscall::Getpeername as u32,
        [
            desc!(1, Out, deref!(2), required),
            desc!(2, InOut, fixed!(4), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_LLSEEK,
        [desc!(3, Out, fixed!(8), required)]
    ),
    entry!(
        extra_syscalls::SYS_GETRANDOM,
        [desc!(0, Out, arg!(1), required)]
    ),
    entry!(
        Syscall::Getdents64 as u32,
        [desc!(1, Out, arg!(2), required)]
    ),
    entry!(
        Syscall::ClockGetres as u32,
        // POSIX and Linux permit querying clock validity without storing its
        // resolution.
        [desc!(1, Out, fixed!(WASM_TIMESPEC_SIZE), nullable)]
    ),
    entry!(
        Syscall::Utimensat as u32,
        [
            desc!(1, In, cstring!(), nullable),
            // A null times pointer requests setting both timestamps to now.
            desc!(2, In, fixed!(WASM_TIMESPEC_SIZE * 2), nullable),
        ]
    ),
    entry!(
        Syscall::Statfs as u32,
        [
            desc!(0, In, cstring!(), required),
            desc!(
                2,
                Out,
                process_layout!(
                    process_layout::statfs::WASM32_SIZE,
                    process_layout::statfs::WASM64_SIZE
                ),
                required
            ),
        ]
    ),
    entry!(
        Syscall::Fstatfs as u32,
        [desc!(
            2,
            Out,
            process_layout!(
                process_layout::statfs::WASM32_SIZE,
                process_layout::statfs::WASM64_SIZE
            ),
            required
        )]
    ),
    entry!(
        Syscall::Getresuid as u32,
        [
            // Linux writes each result with put_user; unlike getcpu(2), none
            // of these three destinations is optional.
            desc!(0, Out, fixed!(4), required),
            desc!(1, Out, fixed!(4), required),
            desc!(2, Out, fixed!(4), required),
        ]
    ),
    entry!(
        Syscall::Getresgid as u32,
        [
            desc!(0, Out, fixed!(4), required),
            desc!(1, Out, fixed!(4), required),
            desc!(2, Out, fixed!(4), required),
        ]
    ),
    entry!(
        Syscall::Getgroups as u32,
        [desc!(1, Out, arg!(0, mul 4), required)
            .with_copy_out_return_value(4, platform_limits::NGROUPS_MAX as u32)]
    ),
    entry!(
        Syscall::Setgroups as u32,
        [desc!(1, In, arg!(0, mul 4), required)]
    ),
    entry!(
        Syscall::Sendmsg as u32,
        // `struct msghdr` is caller-native and carries three further guest
        // pointers — `msg_name`, the `msg_iov` array, and `msg_control` —
        // each sized by one of its own fields. The kernel walks them through
        // the cross-memory primitives.
        [desc!(1, In, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        Syscall::Recvmsg as u32,
        // InOut: the kernel reads the caller's iovec capacities and control
        // buffer length, then writes the received bytes, the source address,
        // any ancillary data, `msg_namelen`, `msg_controllen` and `msg_flags`
        // back through the same header.
        [desc!(1, InOut, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        Syscall::Getaddrinfo as u32,
        [
            desc!(
                0,
                In,
                cstring!(platform_limits::HOST_NAME_MAX_BYTES),
                required
            ),
            // WHY: musl's lookup_name.c supplies exactly one four-byte IPv4
            // result. A larger copy-out contract overwrites caller-owned bytes
            // even though the kernel produces only this meaningful address.
            desc!(1, Out, fixed!(4), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_RT_SIGQUEUEINFO,
        [desc!(
            2,
            In,
            process_layout!(
                process_layout::rt_sigqueueinfo::WASM32_SIZE,
                process_layout::rt_sigqueueinfo::WASM64_SIZE
            ),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_RT_SIGPENDING,
        [desc!(
            0,
            Out,
            fixed!(kernel_scratch_wire::SIGNAL_MASK_BYTES),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_SIGALTSTACK,
        [
            desc!(
                0,
                In,
                process_layout!(
                    process_layout::sigaltstack::WASM32_SIZE,
                    process_layout::sigaltstack::WASM64_SIZE
                ),
                nullable
            ),
            desc!(
                1,
                Out,
                process_layout!(
                    process_layout::sigaltstack::WASM32_SIZE,
                    process_layout::sigaltstack::WASM64_SIZE
                ),
                nullable
            ),
        ]
    ),
    entry!(
        crate::abi::host_intercepted::SYS_EXECVE,
        [desc!(0, In, cstring!(), required)]
    ),
    entry!(
        extra_syscalls::SYS_GETITIMER,
        [desc!(
            1,
            Out,
            process_layout!(
                process_layout::itimerval::WASM32_SIZE,
                process_layout::itimerval::WASM64_SIZE
            ),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_SETITIMER,
        [
            desc!(
                1,
                In,
                process_layout!(
                    process_layout::itimerval::WASM32_SIZE,
                    process_layout::itimerval::WASM64_SIZE
                ),
                required
            ),
            desc!(
                2,
                Out,
                process_layout!(
                    process_layout::itimerval::WASM32_SIZE,
                    process_layout::itimerval::WASM64_SIZE
                ),
                nullable
            ),
        ]
    ),
    entry!(
        extra_syscalls::SYS_SCHED_GETPARAM,
        [desc!(
            1,
            Out,
            fixed!(process_layout::sched_param::SIZE),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_SCHED_SETPARAM,
        [desc!(
            1,
            In,
            fixed!(process_layout::sched_param::SIZE),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_SCHED_SETSCHEDULER,
        [desc!(
            2,
            In,
            fixed!(process_layout::sched_param::SIZE),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_SCHED_RR_GET_INTERVAL,
        [desc!(1, Out, fixed!(WASM_TIMESPEC_SIZE), required)]
    ),
    entry!(
        extra_syscalls::SYS_SCHED_GETAFFINITY,
        [desc!(2, Out, fixed!(SCHED_AFFINITY_MASK_SIZE), required)]
    ),
    entry!(
        // `EPOLL_CTL_DEL` ignores the event, and musl lets a caller pass null
        // for it, so the pointer is nullable rather than required. The kernel
        // (`sys_epoll_ctl`) reads `events`/`data` from the staged bytes.
        extra_syscalls::SYS_EPOLL_CTL,
        [desc!(3, In, fixed!(size_of::<WasmEpollEvent>() as u32), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_TIMERFD_SETTIME,
        [
            desc!(2, In, fixed!(32), required),
            desc!(3, Out, fixed!(32), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_TIMERFD_GETTIME,
        [desc!(1, Out, fixed!(32), required)]
    ),
    entry!(
        extra_syscalls::SYS_SIGNALFD4,
        [desc!(
            1,
            In,
            fixed!(kernel_scratch_wire::SIGNAL_MASK_BYTES),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_PRLIMIT64,
        [
            // prlimit64 is a query, a mutation, or both; each record is
            // independently optional.
            desc!(2, In, fixed!(16), nullable),
            desc!(3, Out, fixed!(16), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_PPOLL,
        [desc!(0, InOut, arg!(1, mul 8), required)]
    ),
    entry!(
        extra_syscalls::SYS_MEMFD_CREATE,
        [desc!(
            0,
            In,
            cstring!(platform_limits::MEMFD_NAME_MAX_BYTES, EINVAL),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_STATX,
        [
            desc!(1, In, cstring!(), required),
            desc!(4, Out, fixed!(256), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_SYSINFO,
        [desc!(
            0,
            Out,
            process_layout!(
                process_layout::sysinfo::WASM32_SIZE,
                process_layout::sysinfo::WASM64_SIZE
            ),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_MKNOD,
        [desc!(0, In, cstring!(), required)]
    ),
    entry!(
        extra_syscalls::SYS_MKNODAT,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        extra_syscalls::SYS_COPY_FILE_RANGE,
        [
            desc!(1, InOut, fixed!(8), nullable),
            desc!(3, InOut, fixed!(8), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_SPLICE,
        [
            desc!(1, InOut, fixed!(8), nullable),
            desc!(3, InOut, fixed!(8), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_SENDFILE,
        [desc!(2, InOut, fixed!(8), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_PREADV,
        [desc!(1, Out, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_PWRITEV,
        [desc!(1, In, kernel_dereferenced!(), nullable)]
    ),
    // preadv2/pwritev2 are Linux extensions, not POSIX interfaces. Their sixth
    // guest argument is `flags`, and it now arrives intact: the host used to
    // overwrite that slot with the caller's pointer width, which is registered
    // per process instead. The kernel implements RWF_NOWAIT and refuses every
    // other RWF_* bit with EOPNOTSUPP rather than ignoring it — see
    // `wasm_posix_shared::rwf_flags` and `docs/abi-versioning.md`.
    entry!(
        extra_syscalls::SYS_PREADV2,
        [desc!(1, Out, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_PWRITEV2,
        [desc!(1, In, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_LCHOWN,
        [desc!(0, In, cstring!(), required)]
    ),
    entry!(
        extra_syscalls::SYS_RENAMEAT2,
        [
            desc!(1, In, cstring!(), required),
            desc!(3, In, cstring!(), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_GETCPU,
        [
            desc!(0, Out, fixed!(4), nullable),
            desc!(1, Out, fixed!(4), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_TIMER_CREATE,
        [
            // A null sigevent requests the standard SIGALRM notification.
            desc!(
                1,
                In,
                process_layout!(
                    process_layout::sigevent::WASM32_SIZE,
                    process_layout::sigevent::WASM64_SIZE
                ),
                nullable
            ),
            desc!(2, Out, fixed!(4), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_TIMER_SETTIME,
        [
            desc!(2, In, fixed!(32), required),
            desc!(3, Out, fixed!(32), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_TIMER_GETTIME,
        [desc!(1, Out, fixed!(32), required)]
    ),
    entry!(
        extra_syscalls::SYS_MQ_OPEN,
        [
            desc!(0, In, cstring!(platform_limits::NAME_MAX_BYTES), required),
            desc!(
                3,
                In,
                process_layout!(
                    process_layout::mq_attr::WASM32_SIZE,
                    process_layout::mq_attr::WASM64_SIZE
                ),
                nullable
            ),
        ]
    ),
    entry!(
        extra_syscalls::SYS_MQ_UNLINK,
        [desc!(
            0,
            In,
            cstring!(platform_limits::NAME_MAX_BYTES),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_MQ_TIMEDSEND,
        [
            // `msg_len` is a byte count the queue may refuse: POSIX requires
            // EMSGSIZE when it exceeds this descriptor's `mq_msgsize`, and
            // only the kernel holds that attribute. Sizing a host staging
            // buffer from `msg_len` instead would let an oversized request
            // fail as ENOMEM — or, above the channel's data capacity, as
            // EINVAL — before the queue could report EMSGSIZE.
            desc!(1, In, kernel_dereferenced!(), nullable),
            // mq_send(3) reaches this syscall with a null timeout.
            desc!(4, In, fixed!(WASM_TIMESPEC_SIZE), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_MQ_TIMEDRECEIVE,
        [
            // `msg_len` is a capacity, and POSIX requires EMSGSIZE when it is
            // SMALLER than `mq_msgsize`. The complete result is bounded by
            // `mq_msgsize`, the kernel's own attribute, so the kernel is the
            // only party that can both check the capacity and size the
            // transfer.
            desc!(1, Out, kernel_dereferenced!(), nullable),
            desc!(3, Out, fixed!(4), nullable),
            // mq_receive(3) reaches this syscall with a null timeout.
            desc!(4, In, fixed!(WASM_TIMESPEC_SIZE), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_MQ_NOTIFY,
        [desc!(
            1,
            In,
            process_layout!(
                process_layout::sigevent::WASM32_SIZE,
                process_layout::sigevent::WASM64_SIZE
            ),
            nullable
        )]
    ),
    entry!(
        extra_syscalls::SYS_MQ_GETSETATTR,
        [
            desc!(
                1,
                In,
                process_layout!(
                    process_layout::mq_attr::WASM32_SIZE,
                    process_layout::mq_attr::WASM64_SIZE
                ),
                nullable
            ),
            desc!(
                2,
                Out,
                process_layout!(
                    process_layout::mq_attr::WASM32_SIZE,
                    process_layout::mq_attr::WASM64_SIZE
                ),
                nullable
            ),
        ]
    ),
    entry!(
        extra_syscalls::SYS_MSGRCV,
        // `struct msgbuf` opens with a native `long mtype` — four bytes on
        // wasm32, eight on wasm64 — followed by the message text. One kernel
        // instance serves both data models, so the prefix width is a property
        // of the caller, not of the kernel's own compilation target.
        [desc!(1, Out, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_MSGSND,
        [desc!(1, In, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_MSGCTL,
        // Direction and size both depend on `cmd`: IPC_SET reads a
        // caller-native `struct msqid_ds`, IPC_STAT writes one, and IPC_RMID
        // touches no caller memory at all.
        [desc!(2, InOut, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_SEMOP,
        [desc!(1, In, arg!(2, mul 6), required)]
    ),
    entry!(
        extra_syscalls::SYS_SEMCTL,
        // The fourth argument is a `union semun`: a scalar for SETVAL, a
        // `struct semid_ds *` for IPC_STAT/IPC_SET, and a `u16 *` array for
        // GETALL/SETALL whose length is `nsems` — a property of the semaphore
        // set, which only the kernel holds.
        [desc!(3, InOut, kernel_dereferenced!(), nullable)]
    ),
    entry!(
        extra_syscalls::SYS_SHMCTL,
        [desc!(2, InOut, kernel_dereferenced!(), nullable)]
    ),
    // Extended attributes. Names are bounded like Linux XATTR_NAME_MAX, with
    // ERANGE for an over-long name. Value and list buffers may be null when
    // their size is 0, which asks for the size alone.
    entry!(
        extra_syscalls::SYS_FGETXATTR,
        [
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
            desc!(2, Out, arg!(3), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_FLISTXATTR,
        [
            desc!(1, Out, arg!(2), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_FREMOVEXATTR,
        [
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_FSETXATTR,
        [
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
            desc!(2, In, arg!(3), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_GETXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
            desc!(2, Out, arg!(3), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_LISTXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, Out, arg!(2), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_LGETXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
            desc!(2, Out, arg!(3), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_LLISTXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, Out, arg!(2), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_LREMOVEXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_LSETXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
            desc!(2, In, arg!(3), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_REMOVEXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
        ]
    ),
    entry!(
        extra_syscalls::SYS_SETXATTR,
        [
            desc!(0, In, cstring!(), required),
            desc!(1, In, cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE), required),
            desc!(2, In, arg!(3), nullable),
        ]
    ),
    entry!(
        extra_syscalls::SYS_SIGNALFD,
        [desc!(
            1,
            In,
            fixed!(kernel_scratch_wire::SIGNAL_MASK_BYTES),
            required
        )]
    ),
    entry!(
        extra_syscalls::SYS_FACCESSAT2,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        extra_syscalls::SYS_FCHMODAT2,
        [desc!(1, In, cstring!(), required)]
    ),
    entry!(
        extra_syscalls::SYS_ACCEPT4,
        [
            desc!(1, Out, deref!(2), nullable),
            desc!(2, InOut, fixed!(4), nullable),
        ]
    ),
];

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;
    use crate::channel_scalar::{self, ChannelScalarKind};

    #[test]
    fn extension_requests_never_shadow_a_base_syscall() {
        // A request number that a base syscall also used would make the
        // extension reachable without its import, and the base syscall's
        // descriptor would silently govern the extension's buffer.
        for entry in EXTENSION_REQUEST_DESCRIPTORS {
            assert!(
                SYSCALL_ARG_DESCRIPTORS
                    .iter()
                    .all(|base| base.syscall_number != entry.syscall_number),
                "extension request {} reuses a base descriptor",
                entry.syscall_number,
            );
            assert!(
                crate::Syscall::from_u32(entry.syscall_number).is_none()
                    && crate::abi::extended_syscalls::SYSCALLS
                        .iter()
                        .all(|base| base.number != entry.syscall_number)
                    && entry.syscall_number != crate::abi::host_intercepted::SYS_SPAWN,
                "extension request {} reuses a base syscall number",
                entry.syscall_number,
            );
            assert_eq!(
                request_arg_descriptor(entry.syscall_number).map(|found| found.syscall_number),
                Some(entry.syscall_number),
            );
        }
    }

    #[test]
    fn syscall_arg_descriptors_are_sorted_and_unique() {
        let mut prev = None;
        for entry in SYSCALL_ARG_DESCRIPTORS {
            if let Some(prev) = prev {
                assert!(
                    prev < entry.syscall_number,
                    "descriptor table must be sorted and unique"
                );
            }
            prev = Some(entry.syscall_number);
        }
    }

    #[test]
    fn variable_extent_descriptors_have_an_explicit_scalar_domain() {
        for descriptor in SYSCALL_ARG_DESCRIPTORS {
            for pointer in descriptor.args {
                let SyscallArgSize::Arg { arg_index, .. } = pointer.size else {
                    continue;
                };
                let kind =
                    channel_scalar::argument_kind(descriptor.syscall_number, arg_index.into());
                assert!(
                    matches!(
                        kind,
                        ChannelScalarKind::ProcessSize | ChannelScalarKind::U32
                    ),
                    "syscall {} arg {} sizes pointer arg {} but has scalar domain {:?}",
                    descriptor.syscall_number,
                    arg_index,
                    pointer.arg_index,
                    kind,
                );
            }
        }

        for (syscall, index) in [
            (Syscall::Bind as u32, 2),
            (Syscall::Connect as u32, 2),
            (Syscall::Setsockopt as u32, 4),
            (Syscall::Sendto as u32, 5),
        ] {
            assert_eq!(
                channel_scalar::argument_kind(syscall, index),
                ChannelScalarKind::U32,
                "socklen_t extent must stay an unsigned 32-bit scalar"
            );
        }
    }

    #[test]
    fn cstring_bounds_include_the_terminator_without_lowering_content_limits() {
        let metadata_bound = (platform_limits::PROCESS_METADATA_ENTRY_MAX_BYTES + 1) as u32;
        for (syscall, argument_indexes) in [
            (Syscall::GetEnv as u32, &[0u8][..]),
            (Syscall::SetEnv as u32, &[0u8, 1][..]),
            (Syscall::UnsetEnv as u32, &[0u8][..]),
        ] {
            for argument_index in argument_indexes {
                let descriptor = find(syscall)
                    .args
                    .iter()
                    .find(|descriptor| descriptor.arg_index == *argument_index)
                    .expect("missing process-metadata string descriptor");
                assert_eq!(
                    descriptor.size,
                    cstring!(metadata_bound, E2BIG),
                    "metadata content cap excludes its required NUL"
                );
            }
        }

        for syscall in [extra_syscalls::SYS_MQ_OPEN, extra_syscalls::SYS_MQ_UNLINK] {
            assert_eq!(
                find(syscall).args[0].size,
                cstring!(platform_limits::NAME_MAX_BYTES),
                "NAME_MAX_BYTES already includes the terminating NUL"
            );
        }
        assert_eq!(
            find(Syscall::Open as u32).args[0].size,
            cstring!(),
            "PATH_MAX is the complete C-string buffer size"
        );
    }

    #[test]
    fn xattr_syscalls_marshal_paths_names_values_and_lists() {
        use extra_syscalls::*;
        let name = cstring!(platform_limits::XATTR_NAME_MAX_BYTES, ERANGE);
        for nr in [
            SYS_GETXATTR,
            SYS_LGETXATTR,
            SYS_SETXATTR,
            SYS_LSETXATTR,
            SYS_REMOVEXATTR,
            SYS_LREMOVEXATTR,
            SYS_LISTXATTR,
            SYS_LLISTXATTR,
        ] {
            let path = find(nr).args[0];
            assert_eq!((path.arg_index, path.size), (0, cstring!()), "path of {nr}");
            assert!(path.required);
        }
        for (nr, index) in [
            (SYS_GETXATTR, 1),
            (SYS_LGETXATTR, 1),
            (SYS_FGETXATTR, 1),
            (SYS_SETXATTR, 1),
            (SYS_LSETXATTR, 1),
            (SYS_FSETXATTR, 1),
            (SYS_REMOVEXATTR, 1),
            (SYS_LREMOVEXATTR, 1),
            (SYS_FREMOVEXATTR, 1),
        ] {
            let arg = find(nr)
                .args
                .iter()
                .find(|arg| arg.arg_index == index)
                .expect("xattr name descriptor");
            assert_eq!(arg.size, name, "name of {nr}");
            assert!(arg.required);
        }
        for (nr, direction) in [
            (SYS_GETXATTR, SyscallArgDirection::Out),
            (SYS_LGETXATTR, SyscallArgDirection::Out),
            (SYS_FGETXATTR, SyscallArgDirection::Out),
            (SYS_SETXATTR, SyscallArgDirection::In),
            (SYS_LSETXATTR, SyscallArgDirection::In),
            (SYS_FSETXATTR, SyscallArgDirection::In),
        ] {
            let value = find(nr)
                .args
                .iter()
                .find(|arg| arg.arg_index == 2)
                .expect("xattr value descriptor");
            assert_eq!((value.direction, value.size), (direction, arg!(3)), "value of {nr}");
            assert!(value.nullable);
        }
        for (nr, index) in [(SYS_LISTXATTR, 1), (SYS_LLISTXATTR, 1), (SYS_FLISTXATTR, 1)] {
            let list = find(nr)
                .args
                .iter()
                .find(|arg| arg.arg_index == index)
                .expect("xattr list descriptor");
            assert_eq!(
                (list.direction, list.size),
                (SyscallArgDirection::Out, arg!(index + 1)),
                "list of {nr}"
            );
            assert!(list.nullable);
        }
    }

    #[test]
    fn pointer_nullability_is_explicit_and_exhaustive() {
        let mut actual_nullable = Vec::new();
        for entry in SYSCALL_ARG_DESCRIPTORS {
            for arg in entry.args {
                assert_ne!(
                    arg.nullable, arg.required,
                    "syscall {} arg {} must be explicitly nullable or required",
                    entry.syscall_number, arg.arg_index
                );
                match arg.size {
                    SyscallArgSize::Arg { multiplier, .. } => assert_ne!(
                        multiplier, 0,
                        "syscall {} arg {} has a zero size multiplier",
                        entry.syscall_number, arg.arg_index
                    ),
                    SyscallArgSize::Fixed { size } => assert_ne!(
                        size, 0,
                        "syscall {} arg {} has an empty fixed record",
                        entry.syscall_number, arg.arg_index
                    ),
                    SyscallArgSize::ProcessLayout {
                        wasm32_size,
                        wasm64_size,
                    } => {
                        assert_ne!(
                            wasm32_size, 0,
                            "syscall {} arg {} has an empty wasm32 record",
                            entry.syscall_number, arg.arg_index
                        );
                        assert_ne!(
                            wasm64_size, 0,
                            "syscall {} arg {} has an empty wasm64 record",
                            entry.syscall_number, arg.arg_index
                        );
                    }
                    SyscallArgSize::CString { max_bytes, .. } => assert_ne!(
                        max_bytes, 0,
                        "syscall {} arg {} has an empty C-string bound",
                        entry.syscall_number, arg.arg_index
                    ),
                    SyscallArgSize::Deref { .. } => {}
                    // No host-computed extent to validate: the kernel derives
                    // the size, and the null case is its decision too.
                    SyscallArgSize::KernelDereferenced => assert!(
                        arg.nullable,
                        "syscall {} arg {} lets the kernel decide the null case, \
                         so the host must not enforce a non-null pointer",
                        entry.syscall_number, arg.arg_index
                    ),
                }
                if arg.nullable {
                    actual_nullable.push((entry.syscall_number, arg.arg_index));
                }
            }
        }

        let mut expected_nullable = std::vec![
            (Syscall::Sigaction as u32, 1),
            (Syscall::Sigaction as u32, 2),
            (Syscall::Sigprocmask as u32, 1),
            (Syscall::Sigprocmask as u32, 2),
            (Syscall::Accept as u32, 1),
            (Syscall::Accept as u32, 2),
            (Syscall::Recvfrom as u32, 4),
            (Syscall::Recvfrom as u32, 5),
            (Syscall::ClockGetres as u32, 1),
            (Syscall::Utimensat as u32, 1),
            (Syscall::Utimensat as u32, 2),
            (extra_syscalls::SYS_SIGALTSTACK, 0),
            (extra_syscalls::SYS_SIGALTSTACK, 1),
            (extra_syscalls::SYS_SETITIMER, 2),
            (extra_syscalls::SYS_TIMERFD_SETTIME, 3),
            (extra_syscalls::SYS_PRLIMIT64, 2),
            (extra_syscalls::SYS_PRLIMIT64, 3),
            (extra_syscalls::SYS_COPY_FILE_RANGE, 1),
            (extra_syscalls::SYS_COPY_FILE_RANGE, 3),
            (extra_syscalls::SYS_SPLICE, 1),
            (extra_syscalls::SYS_SPLICE, 3),
            (extra_syscalls::SYS_SENDFILE, 2),
            (extra_syscalls::SYS_GETCPU, 0),
            (extra_syscalls::SYS_GETCPU, 1),
            (extra_syscalls::SYS_TIMER_CREATE, 1),
            (extra_syscalls::SYS_TIMER_SETTIME, 3),
            (extra_syscalls::SYS_MQ_OPEN, 3),
            (extra_syscalls::SYS_MQ_TIMEDSEND, 4),
            (extra_syscalls::SYS_MQ_TIMEDRECEIVE, 3),
            (extra_syscalls::SYS_MQ_TIMEDRECEIVE, 4),
            (extra_syscalls::SYS_MQ_NOTIFY, 1),
            (extra_syscalls::SYS_MQ_GETSETATTR, 1),
            (extra_syscalls::SYS_MQ_GETSETATTR, 2),
            (extra_syscalls::SYS_ACCEPT4, 1),
            (extra_syscalls::SYS_ACCEPT4, 2),
            // EPOLL_CTL_DEL ignores the event argument entirely, and musl
            // passes the caller's pointer through unexamined, so a null there
            // is an ordinary request to omit it rather than a fault. ADD and
            // MOD do read it, and `kernel_epoll_ctl` returns EFAULT for a null
            // under those two operations -- the per-command null policy the
            // host must not decide.
            (extra_syscalls::SYS_EPOLL_CTL, 3),
            // Kernel-dereferenced arguments are nullable by construction: the
            // correct errno for a null pointer is per-syscall and, for the
            // IPC control calls, per-command, so the kernel decides it.
            (extra_syscalls::SYS_MQ_TIMEDSEND, 1),
            (extra_syscalls::SYS_MQ_TIMEDRECEIVE, 1),
            (extra_syscalls::SYS_MSGRCV, 1),
            (extra_syscalls::SYS_MSGSND, 1),
            (extra_syscalls::SYS_MSGCTL, 2),
            (extra_syscalls::SYS_SEMCTL, 3),
            (extra_syscalls::SYS_SHMCTL, 2),
            // An xattr value or list buffer is legally null with size 0.
            (extra_syscalls::SYS_FGETXATTR, 2),
            (extra_syscalls::SYS_FLISTXATTR, 1),
            (extra_syscalls::SYS_FSETXATTR, 2),
            (extra_syscalls::SYS_GETXATTR, 2),
            (extra_syscalls::SYS_LISTXATTR, 1),
            (extra_syscalls::SYS_LGETXATTR, 2),
            (extra_syscalls::SYS_LLISTXATTR, 1),
            (extra_syscalls::SYS_LSETXATTR, 2),
            (extra_syscalls::SYS_SETXATTR, 2),
            (Syscall::Sendmsg as u32, 1),
            (Syscall::Recvmsg as u32, 1),
            (Syscall::Writev as u32, 1),
            (Syscall::Readv as u32, 1),
            (extra_syscalls::SYS_PREADV, 1),
            (extra_syscalls::SYS_PWRITEV, 1),
            (extra_syscalls::SYS_PREADV2, 1),
            (extra_syscalls::SYS_PWRITEV2, 1),
        ];
        actual_nullable.sort_unstable();
        expected_nullable.sort_unstable();
        assert_eq!(
            actual_nullable, expected_nullable,
            "review syscall semantics before changing the explicit nullable set"
        );
    }

    #[test]
    fn option_sensitive_prctl_stays_out_of_generic_pointer_metadata() {
        assert!(
            maybe_find(extra_syscalls::SYS_PRCTL).is_none(),
            "PR_SET_NAME/PR_GET_NAME use a pointer in arg 1, but other prctl options use a scalar"
        );
    }

    #[test]
    fn high_risk_size_adjustments_are_metadata_owned() {
        let poll = find(Syscall::Poll as u32).args[0].size;
        assert_eq!(
            poll,
            SyscallArgSize::Arg {
                arg_index: 1,
                multiplier: 8,
                add: 0,
            }
        );

        // The native-long `struct msgbuf` prefix is caller-width, so no static
        // size rule describes it. It is the kernel that reads it, through the
        // cross-memory primitives, with the caller's width supplied in the
        // private sixth channel slot.
        for syscall in [extra_syscalls::SYS_MSGRCV, extra_syscalls::SYS_MSGSND] {
            let args = find(syscall).args;
            assert_eq!(args.len(), 1);
            assert_eq!(args[0].arg_index, 1);
            assert_eq!(args[0].size, SyscallArgSize::KernelDereferenced);
        }

        let lchown = find(extra_syscalls::SYS_LCHOWN).args[0];
        assert_eq!(lchown.arg_index, 0);
        assert_eq!(lchown.direction, SyscallArgDirection::In);
        assert_eq!(lchown.size, cstring!());
        assert!(!lchown.nullable);

        let utimensat_path = find(Syscall::Utimensat as u32).args[0];
        assert_eq!(utimensat_path.size, cstring!());
        assert!(utimensat_path.nullable);

        let pathconf = find(Syscall::Pathconf as u32).args;
        assert_eq!(pathconf[0].size, cstring!());
        assert!(!pathconf[0].nullable);
        assert_eq!(pathconf[1].arg_index, 2);
        assert_eq!(pathconf[1].direction, SyscallArgDirection::Out);
        assert_eq!(pathconf[1].size, SyscallArgSize::Fixed { size: 8 });
        assert!(pathconf[1].required);

        let fpathconf = find(Syscall::Fpathconf as u32).args[0];
        assert_eq!(fpathconf.arg_index, 2);
        assert_eq!(fpathconf.direction, SyscallArgDirection::Out);
        assert_eq!(fpathconf.size, SyscallArgSize::Fixed { size: 8 });
        assert!(fpathconf.required);

        let getrusage = find(Syscall::Getrusage as u32).args[0];
        assert_eq!(
            getrusage.size,
            SyscallArgSize::Fixed {
                size: WASM_RUSAGE_WIRE_SIZE,
            }
        );
        assert!(getrusage.required);

        let getaddrinfo = find(Syscall::Getaddrinfo as u32).args;
        assert_eq!(getaddrinfo[1].arg_index, 1);
        assert_eq!(getaddrinfo[1].direction, SyscallArgDirection::Out);
        assert_eq!(
            getaddrinfo[1].size,
            SyscallArgSize::Fixed { size: 4 },
            "musl gives SYS_getaddrinfo exactly one four-byte IPv4 result"
        );

        let sched_getaffinity = find(extra_syscalls::SYS_SCHED_GETAFFINITY).args[0];
        assert_eq!(sched_getaffinity.arg_index, 2);
        assert_eq!(sched_getaffinity.direction, SyscallArgDirection::Out);
        assert_eq!(
            sched_getaffinity.size,
            SyscallArgSize::Fixed {
                size: SCHED_AFFINITY_MASK_SIZE,
            }
        );
        assert!(sched_getaffinity.required);

        let timerfd_settime = find(extra_syscalls::SYS_TIMERFD_SETTIME).args;
        assert_eq!(timerfd_settime[0].arg_index, 2);
        assert_eq!(timerfd_settime[0].direction, SyscallArgDirection::In);
        assert_eq!(timerfd_settime[0].size, SyscallArgSize::Fixed { size: 32 });
        assert!(timerfd_settime[0].required);
        assert_eq!(timerfd_settime[1].arg_index, 3);
        assert_eq!(timerfd_settime[1].direction, SyscallArgDirection::Out);
        assert_eq!(timerfd_settime[1].size, SyscallArgSize::Fixed { size: 32 });
        assert!(timerfd_settime[1].nullable);

        let timerfd_gettime = find(extra_syscalls::SYS_TIMERFD_GETTIME).args[0];
        assert_eq!(timerfd_gettime.arg_index, 1);
        assert_eq!(timerfd_gettime.direction, SyscallArgDirection::Out);
        assert_eq!(timerfd_gettime.size, SyscallArgSize::Fixed { size: 32 });
        assert!(timerfd_gettime.required);

        for syscall in [extra_syscalls::SYS_SIGNALFD4, extra_syscalls::SYS_SIGNALFD] {
            let mask = find(syscall).args[0];
            assert_eq!(mask.arg_index, 1);
            assert_eq!(mask.direction, SyscallArgDirection::In);
            assert_eq!(mask.size, SyscallArgSize::Fixed { size: 8 });
            assert!(mask.required);
        }

        let memfd_name = find(extra_syscalls::SYS_MEMFD_CREATE).args[0];
        assert_eq!(memfd_name.arg_index, 0);
        assert_eq!(memfd_name.direction, SyscallArgDirection::In);
        assert_eq!(
            memfd_name.size,
            cstring!(platform_limits::MEMFD_NAME_MAX_BYTES, EINVAL),
        );
        assert!(memfd_name.required);

        for syscall in [
            extra_syscalls::SYS_COPY_FILE_RANGE,
            extra_syscalls::SYS_SPLICE,
        ] {
            let offsets = find(syscall).args;
            assert_eq!(offsets.len(), 2);
            for (offset, arg_index) in offsets.iter().zip([1, 3]) {
                assert_eq!(offset.arg_index, arg_index);
                assert_eq!(offset.direction, SyscallArgDirection::InOut);
                assert_eq!(offset.size, SyscallArgSize::Fixed { size: 8 });
                assert!(offset.nullable);
            }
        }

        let sendfile_offset = find(extra_syscalls::SYS_SENDFILE).args[0];
        assert_eq!(sendfile_offset.arg_index, 2);
        assert_eq!(sendfile_offset.direction, SyscallArgDirection::InOut);
        assert_eq!(sendfile_offset.size, SyscallArgSize::Fixed { size: 8 });
        assert!(sendfile_offset.nullable);

        let renameat2 = find(extra_syscalls::SYS_RENAMEAT2).args;
        assert_eq!(renameat2.len(), 2);
        for (path, arg_index) in renameat2.iter().zip([1, 3]) {
            assert_eq!(path.arg_index, arg_index);
            assert_eq!(path.direction, SyscallArgDirection::In);
            assert_eq!(path.size, cstring!());
            assert!(!path.nullable);
        }

        let getcpu = find(extra_syscalls::SYS_GETCPU).args;
        assert_eq!(getcpu.len(), 2);
        for (output, arg_index) in getcpu.iter().zip([0, 1]) {
            assert_eq!(output.arg_index, arg_index);
            assert_eq!(output.direction, SyscallArgDirection::Out);
            assert_eq!(output.size, SyscallArgSize::Fixed { size: 4 });
            assert!(output.nullable);
        }

        let setgroups = find(Syscall::Setgroups as u32).args[0];
        assert_eq!(setgroups.arg_index, 1);
        assert_eq!(setgroups.direction, SyscallArgDirection::In);
        assert_eq!(
            setgroups.size,
            SyscallArgSize::Arg {
                arg_index: 0,
                multiplier: 4,
                add: 0,
            }
        );
        assert!(setgroups.required);

        let getgroups = find(Syscall::Getgroups as u32).args[0];
        assert_eq!(getgroups.arg_index, 1);
        assert_eq!(getgroups.direction, SyscallArgDirection::Out);
        assert_eq!(
            getgroups.size,
            SyscallArgSize::Arg {
                arg_index: 0,
                multiplier: 4,
                add: 0,
            }
        );
        assert_eq!(
            getgroups.copy_out_length,
            Some(SyscallArgCopyOutLength::ReturnValue {
                multiplier: 4,
                max_value: platform_limits::NGROUPS_MAX as u32,
            }),
        );
        assert!(getgroups.required);

        let semop = find(extra_syscalls::SYS_SEMOP).args[0].size;
        assert_eq!(
            semop,
            SyscallArgSize::Arg {
                arg_index: 2,
                multiplier: 6,
                add: 0,
            }
        );
    }

    #[test]
    fn process_native_layouts_carry_both_widths() {
        fn assert_layout(
            syscall: u32,
            arg_index: u8,
            direction: SyscallArgDirection,
            wasm32_size: u32,
            wasm64_size: u32,
        ) {
            let arg = find(syscall)
                .args
                .iter()
                .find(|arg| arg.arg_index == arg_index)
                .expect("missing process-layout argument");
            assert_eq!(arg.direction, direction);
            assert_eq!(
                arg.size,
                SyscallArgSize::ProcessLayout {
                    wasm32_size,
                    wasm64_size,
                }
            );
        }

        assert_layout(
            Syscall::Statfs as u32,
            2,
            SyscallArgDirection::Out,
            process_layout::statfs::WASM32_SIZE,
            process_layout::statfs::WASM64_SIZE,
        );
        assert_layout(
            Syscall::Fstatfs as u32,
            2,
            SyscallArgDirection::Out,
            process_layout::statfs::WASM32_SIZE,
            process_layout::statfs::WASM64_SIZE,
        );
        for (arg_index, direction) in [(0, SyscallArgDirection::In), (1, SyscallArgDirection::Out)]
        {
            assert_layout(
                extra_syscalls::SYS_SIGALTSTACK,
                arg_index,
                direction,
                process_layout::sigaltstack::WASM32_SIZE,
                process_layout::sigaltstack::WASM64_SIZE,
            );
        }
        assert_layout(
            extra_syscalls::SYS_GETITIMER,
            1,
            SyscallArgDirection::Out,
            process_layout::itimerval::WASM32_SIZE,
            process_layout::itimerval::WASM64_SIZE,
        );
        for (arg_index, direction) in [(1, SyscallArgDirection::In), (2, SyscallArgDirection::Out)]
        {
            assert_layout(
                extra_syscalls::SYS_SETITIMER,
                arg_index,
                direction,
                process_layout::itimerval::WASM32_SIZE,
                process_layout::itimerval::WASM64_SIZE,
            );
        }
        for (syscall, arg_index) in [
            (Syscall::Statfs as u32, 2),
            (Syscall::Fstatfs as u32, 2),
            (extra_syscalls::SYS_GETITIMER, 1),
            (extra_syscalls::SYS_SETITIMER, 1),
        ] {
            assert!(
                find(syscall)
                    .args
                    .iter()
                    .find(|arg| arg.arg_index == arg_index)
                    .expect("missing required process-layout argument")
                    .required
            );
        }
        assert_layout(
            extra_syscalls::SYS_SYSINFO,
            0,
            SyscallArgDirection::Out,
            process_layout::sysinfo::WASM32_SIZE,
            process_layout::sysinfo::WASM64_SIZE,
        );
        assert_layout(
            extra_syscalls::SYS_MQ_OPEN,
            3,
            SyscallArgDirection::In,
            process_layout::mq_attr::WASM32_SIZE,
            process_layout::mq_attr::WASM64_SIZE,
        );
        assert_layout(
            extra_syscalls::SYS_TIMER_CREATE,
            1,
            SyscallArgDirection::In,
            process_layout::sigevent::WASM32_SIZE,
            process_layout::sigevent::WASM64_SIZE,
        );
        assert!(find(extra_syscalls::SYS_TIMER_CREATE).args[0].nullable);
        assert_layout(
            extra_syscalls::SYS_MQ_NOTIFY,
            1,
            SyscallArgDirection::In,
            process_layout::sigevent::WASM32_SIZE,
            process_layout::sigevent::WASM64_SIZE,
        );
        for (arg_index, direction) in [(1, SyscallArgDirection::In), (2, SyscallArgDirection::Out)]
        {
            assert_layout(
                extra_syscalls::SYS_MQ_GETSETATTR,
                arg_index,
                direction,
                process_layout::mq_attr::WASM32_SIZE,
                process_layout::mq_attr::WASM64_SIZE,
            );
        }
    }

    #[test]
    fn fixed_native_records_use_complete_required_buffers() {
        for (syscall, arg_index) in [
            (Syscall::Fstat as u32, 1),
            (Syscall::Stat as u32, 1),
            (Syscall::Lstat as u32, 1),
            (Syscall::Fstatat as u32, 2),
        ] {
            let stat = find(syscall)
                .args
                .iter()
                .find(|arg| arg.arg_index == arg_index)
                .expect("missing stat output");
            assert_eq!(stat.direction, SyscallArgDirection::Out);
            assert_eq!(
                stat.size,
                SyscallArgSize::Fixed {
                    size: process_layout::stat::SIZE,
                }
            );
            assert!(stat.required);
        }

        let queued = find(extra_syscalls::SYS_RT_SIGQUEUEINFO).args[0];
        assert_eq!(queued.arg_index, 2);
        assert_eq!(queued.direction, SyscallArgDirection::In);
        assert_eq!(
            queued.size,
            SyscallArgSize::ProcessLayout {
                wasm32_size: process_layout::rt_sigqueueinfo::WASM32_SIZE,
                wasm64_size: process_layout::rt_sigqueueinfo::WASM64_SIZE,
            }
        );
        assert!(queued.required);

        for (syscall, arg_index, direction) in [
            (
                extra_syscalls::SYS_SCHED_GETPARAM,
                1,
                SyscallArgDirection::Out,
            ),
            (
                extra_syscalls::SYS_SCHED_SETPARAM,
                1,
                SyscallArgDirection::In,
            ),
            (
                extra_syscalls::SYS_SCHED_SETSCHEDULER,
                2,
                SyscallArgDirection::In,
            ),
        ] {
            let param = find(syscall).args[0];
            assert_eq!(param.arg_index, arg_index);
            assert_eq!(param.direction, direction);
            assert_eq!(
                param.size,
                SyscallArgSize::Fixed {
                    size: process_layout::sched_param::SIZE,
                }
            );
            assert!(param.required);
        }
    }

    #[test]
    fn exceptional_copy_out_lengths_are_bounded_by_staged_records() {
        let readdir = find(Syscall::Readdir as u32);
        let name = readdir
            .args
            .iter()
            .find(|arg| arg.arg_index == 2)
            .expect("missing readdir name output");
        assert_eq!(
            name.copy_out_length,
            Some(SyscallArgCopyOutLength::U32Field {
                arg_index: 1,
                offset: offset_of!(crate::WasmDirent, d_namlen) as u32,
            })
        );

        for entry in SYSCALL_ARG_DESCRIPTORS {
            for desc in entry.args {
                let Some(copy_out_length) = desc.copy_out_length else {
                    continue;
                };
                assert_eq!(
                    desc.direction,
                    SyscallArgDirection::Out,
                    "syscall {} arg {} copy-out override must describe output",
                    entry.syscall_number,
                    desc.arg_index,
                );
                let (arg_index, offset) = match copy_out_length {
                    SyscallArgCopyOutLength::U32Field { arg_index, offset } => {
                        (arg_index, offset)
                    }
                    SyscallArgCopyOutLength::ReturnValue {
                        multiplier,
                        max_value,
                    } => {
                        assert_ne!(multiplier, 0);
                        assert_ne!(max_value, 0);
                        assert!(multiplier.checked_mul(max_value).is_some());
                        continue;
                    }
                };
                assert!(
                    matches!(desc.size, SyscallArgSize::Arg { .. }),
                    "syscall {} arg {} copy-out override needs an explicit caller capacity",
                    entry.syscall_number,
                    desc.arg_index,
                );
                let source = entry
                    .args
                    .iter()
                    .find(|candidate| candidate.arg_index == arg_index)
                    .expect("copy-out length source must be staged");
                let SyscallArgSize::Fixed { size } = source.size else {
                    panic!("copy-out u32 source must have a fixed staged size");
                };
                assert!(
                    offset.checked_add(size_of::<u32>() as u32).is_some_and(|end| end <= size),
                    "copy-out u32 field must fit its staged source",
                );
            }
        }
    }

    #[test]
    fn nested_pointer_syscalls_stay_out_of_simple_descriptors() {
        for syscall in [
            Syscall::Writev as u32,
            Syscall::Readv as u32,
            extra_syscalls::SYS_PREADV,
            extra_syscalls::SYS_PWRITEV,
            extra_syscalls::SYS_PREADV2,
            extra_syscalls::SYS_PWRITEV2,
            Syscall::Sendmsg as u32,
            Syscall::Recvmsg as u32,
            extra_syscalls::SYS_MSGRCV,
            extra_syscalls::SYS_MSGSND,
        ] {
            // An argument holding further guest pointers can never be
            // described by a static size rule. Every one of these is present
            // only as `KernelDereferenced`, which copies nothing and hands the
            // kernel the raw guest address. What must never appear is a
            // CString / Arg / Deref / Fixed / ProcessLayout rule, which would
            // stage the outer record and silently drop everything it points
            // at — nor may one drop out of the table, which would hand the
            // argument back to a host-side marshaller.
            let entry = find(syscall);
            for arg in entry.args {
                assert_eq!(
                    arg.size,
                    SyscallArgSize::KernelDereferenced,
                    "nested-pointer syscall {syscall} arg {} cannot use a static size rule",
                    arg.arg_index
                );
            }
        }
    }

    #[test]
    fn kernel_dereferenced_syscalls_stay_reviewed() {
        // A `KernelDereferenced` (or `ProcessLayout`) argument hands the kernel
        // a caller-native layout to parse, so the kernel must know the caller's
        // data model. It reads that from the process's registered pointer
        // width. No channel argument slot is spent on it, which is why
        // preadv2/pwritev2 below keep their own sixth argument, `flags`.
        //
        // Adding a syscall here means reviewing its argument meanings.
        let mut actual: Vec<u32> = SYSCALL_ARG_DESCRIPTORS
            .iter()
            .filter(|entry| {
                entry
                    .args
                    .iter()
                    .any(|arg| arg.size == SyscallArgSize::KernelDereferenced)
            })
            .map(|entry| entry.syscall_number)
            .collect();
        let mut expected = self::std::vec![
            Syscall::Writev as u32,
            Syscall::Readv as u32,
            Syscall::Sendmsg as u32,
            Syscall::Recvmsg as u32,
            extra_syscalls::SYS_PREADV,
            extra_syscalls::SYS_PWRITEV,
            // Sixth argument is the caller's own `flags`; see above.
            extra_syscalls::SYS_PREADV2,
            extra_syscalls::SYS_PWRITEV2,
            extra_syscalls::SYS_MQ_TIMEDSEND,
            extra_syscalls::SYS_MQ_TIMEDRECEIVE,
            extra_syscalls::SYS_MSGRCV,
            extra_syscalls::SYS_MSGSND,
            extra_syscalls::SYS_MSGCTL,
            extra_syscalls::SYS_SEMCTL,
            extra_syscalls::SYS_SHMCTL,
        ];
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            actual, expected,
            "review argument meanings before adding or removing a \
             kernel-dereferenced syscall"
        );
    }

    #[test]
    fn kernel_dereferenced_arguments_declare_a_process_address_slot() {
        // The host passes the raw guest address straight through, so the
        // channel scalar contract must preserve every physical bit. A slot
        // left at the default i32 kind would truncate a wasm64 address above
        // 4 GiB to its low word — silently, and only on wasm64.
        for entry in SYSCALL_ARG_DESCRIPTORS {
            for arg in entry.args {
                if arg.size != SyscallArgSize::KernelDereferenced {
                    continue;
                }
                assert_eq!(
                    crate::channel_scalar::argument_kind(
                        entry.syscall_number,
                        arg.arg_index as usize
                    ),
                    crate::channel_scalar::ChannelScalarKind::ProcessAddress,
                    "syscall {} arg {} is kernel-dereferenced but not declared a process address",
                    entry.syscall_number,
                    arg.arg_index
                );
            }
        }
    }

    fn find(syscall_number: u32) -> &'static SyscallArgDescriptor {
        maybe_find(syscall_number).expect("missing syscall arg descriptor")
    }

    fn maybe_find(syscall_number: u32) -> Option<&'static SyscallArgDescriptor> {
        SYSCALL_ARG_DESCRIPTORS
            .iter()
            .find(|entry| entry.syscall_number == syscall_number)
    }
}
