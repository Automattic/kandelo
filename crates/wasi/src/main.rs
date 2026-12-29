//! The functions of `wasi_snapshot_preview1`, as a Wasm module beside a WASI
//! program.
//!
//! The kernel's build compiles this for memory32 and embeds it. A host
//! instantiates it on the memory of each program that imports
//! `wasi_snapshot_preview1`, gives the program its exports, and calls
//! [`kandelo_wasi_start`] once before the program runs. Each function makes
//! ordinary system calls through the program's syscall channel and the submit
//! module (`crates/syscall-submit`), as libc does, so the kernel knows nothing
//! of WASI and a call runs in the in-thread kernel when it can.
//!
//! THE MODULE HAS NO MEMORY OF ITS OWN. The memory is the program's, so a
//! static or a stack frame here would sit on top of something of the
//! program's; the build refuses both (crates/kernel/build/program_module.rs).
//! Records for the kernel go to the channel's data area, which nothing else
//! uses during a call. The descriptor of `/` is a Wasm global.
//!
//! An address outside the program's memory traps, as it does in the program.
#![cfg_attr(target_arch = "wasm32", no_std)]
#![cfg_attr(target_arch = "wasm32", no_main)]
#![cfg_attr(target_arch = "wasm32", feature(asm_experimental_arch))]

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    panic!("the WASI module must be built for wasm32");
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use core::sync::atomic::{AtomicU32, Ordering};
    use kandelo_wasi::*;
    use wasm_posix_shared::abi::extended_syscalls::{
        SYS_ACCEPT4, SYS_EXIT_GROUP, SYS_FALLOCATE, SYS_GETRANDOM, SYS_PPOLL, SYS_PREADV,
        SYS_PWRITEV, SYS_SCHED_YIELD, SYS_STARTUP,
    };
    use wasm_posix_shared::fcntl_cmd::{F_GETFL, F_SETFL};
    use wasm_posix_shared::flags::{
        AT_FDCWD, AT_REMOVEDIR, AT_SYMLINK_NOFOLLOW, O_DIRECTORY, O_NONBLOCK, O_RDONLY,
    };
    use wasm_posix_shared::ioctl_contract::{FIONREAD, TIOCGWINSZ};
    use wasm_posix_shared::mmap::{MAP_ANONYMOUS, MAP_PRIVATE, PROT_READ, PROT_WRITE};
    use wasm_posix_shared::poll::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};
    use wasm_posix_shared::process_layout::{msghdr, stat};
    use wasm_posix_shared::seek::{SEEK_CUR, SEEK_SET};
    use wasm_posix_shared::socket::{
        MSG_NOSIGNAL, MSG_PEEK, MSG_TRUNC, SOCK_DGRAM, SOCK_NONBLOCK, SOL_SOCKET, SO_TYPE,
    };
    use wasm_posix_shared::{channel, signal::SIGKILL, ChannelStatus, Syscall};

    const AT_SYMLINK_FOLLOW: u32 = 0x400;
    const MSG_WAITALL: u32 = 0x100;
    const UTIME_NOW: i64 = 0x3fff_ffff;
    const UTIME_OMIT: i64 = 0x3fff_fffe;
    const NS: i64 = 1_000_000_000;

    // ── The program's channel ────────────────────────────────────────────────

    // Rust has no Wasm globals, so these are written in WebAssembly text.
    core::arch::global_asm!(
        ".globaltype kandelo_wasi_channel, i32, immutable",
        ".import_module kandelo_wasi_channel, kandelo_wasi_host",
        ".import_name kandelo_wasi_channel, channel",
        ".globaltype kandelo_wasi_root, i32",
        "kandelo_wasi_root:",
        ".globl wasi_channel",
        ".hidden wasi_channel",
        ".type wasi_channel,@function",
        "wasi_channel:",
        ".functype wasi_channel () -> (i32)",
        "global.get kandelo_wasi_channel",
        "end_function",
        ".globl wasi_root",
        ".hidden wasi_root",
        ".type wasi_root,@function",
        "wasi_root:",
        ".functype wasi_root () -> (i32)",
        "global.get kandelo_wasi_root",
        "end_function",
        ".globl wasi_set_root",
        ".hidden wasi_set_root",
        ".type wasi_set_root,@function",
        "wasi_set_root:",
        ".functype wasi_set_root (i32) -> ()",
        "local.get 0",
        "global.set kandelo_wasi_root",
        "end_function",
    );

    unsafe extern "C" {
        /// Where the program's syscall channel is.
        safe fn wasi_channel() -> u32;
        /// 1 more than the descriptor of `/`, or 0 if it is closed.
        safe fn wasi_root() -> u32;
        safe fn wasi_set_root(value: u32);
    }

    // The import names are `wasm_posix_shared::wasi`'s; attributes need
    // literals. A linker checks that they fit.
    #[link(wasm_import_module = "kandelo_wasi_host")]
    unsafe extern "C" {
        /// The export of the submit module that this program's Worker uses.
        safe fn submit(channel: u32, flags: i32, reserved: i32) -> i32;
    }

    // What every Kandelo program gets from its host.
    #[link(wasm_import_module = "kernel")]
    unsafe extern "C" {
        safe fn kernel_exit(status: i32) -> !;
    }

    /// Read a value of the program's. It checks nothing: 0 is an address like
    /// any other, and one outside the memory traps.
    fn load<T: Copy>(at: u32) -> T {
        // SAFETY: the program's one thread is in this call, and `T` is a number.
        unsafe { (at as *const T).read_unaligned() }
    }

    fn store<T: Copy>(at: u32, value: T) {
        // SAFETY: as in `load`.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    fn copy(from: u32, to: u32, length: u32) {
        // SAFETY: as in `load`.
        unsafe { core::ptr::copy(from as *const u8, to as *mut u8, length as usize) }
    }

    /// The data area, where a call keeps what the kernel reads and writes.
    fn data(offset: u32) -> u32 {
        wasi_channel() + channel::DATA_OFFSET as u32 + offset
    }

    /// The kernel uses the rest for signals.
    const DATA_BYTES: u32 = (channel::SIG_BASE - channel::DATA_OFFSET) as u32;

    // Where in the data area. No call needs more than two paths and a record.
    const PATH: u32 = 0;
    const PATH_BYTES: u32 = 4096;
    const SECOND_PATH: u32 = PATH + PATH_BYTES;
    const RECORD: u32 = SECOND_PATH + PATH_BYTES;

    /// Make a system call. A negative result is a negated errno.
    #[inline(never)]
    fn system_call(number: u32, a: i64, b: i64, c: i64, d: i64, e: i64) -> i64 {
        let at = wasi_channel();
        store(at + channel::SYSCALL_OFFSET as u32, number);
        store(at + channel::REQUEST_FLAGS_OFFSET as u32, 0u32);
        let argument = |index: usize| at + (channel::ARGS_OFFSET + index * channel::ARG_SIZE) as u32;
        store(argument(0), a);
        store(argument(1), b);
        store(argument(2), c);
        store(argument(3), d);
        store(argument(4), e);
        store(argument(5), 0i64);
        if submit(at, 0, 0) != 0 {
            core::arch::wasm32::unreachable()
        }
        // SAFETY: the status is an aligned word of the program's memory.
        let status = unsafe { &*((at + channel::STATUS_OFFSET as u32) as *const AtomicU32) };
        status.store(ChannelStatus::Idle as u32, Ordering::SeqCst);
        // The program handles no signals. The host asks a thread to leave
        // with this one (libc/glue/channel_syscall.c).
        if load::<u32>(at + channel::SIG_SIGNUM as u32) == SIGKILL {
            kernel_exit(128 + SIGKILL as i32);
        }
        match load::<u32>(at + channel::ERRNO_OFFSET as u32) {
            0 => load(at + channel::RETURN_OFFSET as u32),
            errno => -i64::from(errno),
        }
    }

    type Outcome<T = ()> = Result<T, u32>;

    /// Make a system call, and get WASI's errno if it fails.
    #[inline(always)]
    fn call(number: impl Into<Number>, arguments: [i64; 5]) -> Outcome<i64> {
        let [a, b, c, d, e] = arguments;
        let result = system_call(number.into().0, a, b, c, d, e);
        if result < 0 { Err(errno(-result as u32)) } else { Ok(result) }
    }

    struct Number(u32);
    impl From<Syscall> for Number {
        #[inline(always)]
        fn from(call: Syscall) -> Self {
            Self(call as u32)
        }
    }
    impl From<u32> for Number {
        #[inline(always)]
        fn from(number: u32) -> Self {
            Self(number)
        }
    }

    /// What a WASI function returns.
    #[inline(always)]
    fn answer(outcome: Outcome) -> u32 {
        match outcome {
            Ok(()) => SUCCESS,
            Err(errno) => errno,
        }
    }

    macro_rules! wasi {
        ($($(#[$note:meta])* fn $name:ident($($argument:ident: $type:ty),*) $body:block)*) => {$(
            $(#[$note])*
            #[unsafe(no_mangle)]
            pub extern "C" fn $name($($argument: $type),*) -> u32 {
                #[inline(always)]
                fn body($($argument: $type),*) -> Outcome $body
                answer(body($($argument),*))
            }
        )*};
    }

    // ── Paths ────────────────────────────────────────────────────────────────

    /// Copy a path to `to` in the data area, where it ends with a zero byte as
    /// the kernel wants it. The kernel resolves it from the descriptor that
    /// comes with it.
    #[inline(never)]
    fn put_path(to: u32, path: u32, length: u32) -> u32 {
        if length == 0 {
            return NOENT;
        }
        if length >= PATH_BYTES {
            return NAMETOOLONG;
        }
        for index in 0..length {
            let byte: u8 = load(path + index);
            if byte == 0 {
                return INVAL;
            }
            store(data(to) + index, byte);
        }
        store(data(to) + length, 0u8);
        SUCCESS
    }

    #[inline(always)]
    fn path(to: u32, path: u32, length: u32) -> Outcome<i64> {
        match put_path(to, path, length) {
            SUCCESS => Ok(data(to).into()),
            errno => Err(errno),
        }
    }

    /// For calls that follow a link unless they are told not to.
    fn no_follow(lookup: u32) -> i64 {
        if lookup & LOOKUP_SYMLINK_FOLLOW != 0 { 0 } else { AT_SYMLINK_NOFOLLOW.into() }
    }

    /// Before the program runs: open `/`, which it finds with
    /// `fd_prestat_get`. Every path of a WASI program starts at such a
    /// directory. It is the first free descriptor, 3 where the program was
    /// started with the three standard ones.
    #[unsafe(no_mangle)]
    pub extern "C" fn kandelo_wasi_start() {
        store(data(PATH), *b"/\0");
        let flags = i64::from(O_RDONLY | O_DIRECTORY);
        let arguments = [AT_FDCWD.into(), data(PATH).into(), flags, 0, 0];
        if let Ok(fd) = call(Syscall::Openat, arguments) {
            wasi_set_root(fd as u32 + 1);
        }
    }

    // ── Arguments and environment ────────────────────────────────────────────

    /// Look at the arguments that the program starts with, or at its variables:
    /// how many there are, where the pointers to them are, and how many bytes
    /// they take. They lie one behind the other (`runtime_core::startup`).
    #[inline(always)]
    fn with_strings(variables: bool, look: impl FnOnce(u32, u32, u32)) -> Outcome {
        let size = call(SYS_STARTUP, [0; 5])?;
        let (access, kind) = (PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
        let block = call(Syscall::Mmap, [0, size, access.into(), kind.into(), -1])?;
        let given = call(SYS_STARTUP, [block, size, 0, 0, 0]);
        if given.is_ok() {
            let block = block as u32;
            let arguments = block + 4;
            let argc = load::<u32>(block);
            let environment = arguments + 4 * (argc + 1);
            let mut envc = 0;
            while load::<u32>(environment + 4 * envc) != 0 {
                envc += 1;
            }
            let end = block + size as u32;
            let first_variable = if envc == 0 { end } else { load(environment) };
            if variables {
                look(envc, environment, end - first_variable);
            } else {
                look(argc, arguments, first_variable - load::<u32>(arguments));
            }
        }
        call(Syscall::Munmap, [block, size, 0, 0, 0])?;
        given.map(|_| ())
    }

    /// Write how many strings there are, and how many bytes they take.
    #[inline(always)]
    fn sizes(variables: bool, count_out: u32, bytes_out: u32) -> Outcome {
        with_strings(variables, |count, _, bytes| {
            store(count_out, count);
            store(bytes_out, bytes);
        })
    }

    /// Write the strings to `buffer`, and where each is to `pointers`.
    #[inline(always)]
    fn entries(variables: bool, pointers: u32, buffer: u32) -> Outcome {
        with_strings(variables, |count, strings, bytes| {
            if count == 0 {
                return;
            }
            let first = load::<u32>(strings);
            copy(first, buffer, bytes);
            for index in 0..count {
                store(pointers + index * 4, load::<u32>(strings + index * 4) - first + buffer);
            }
        })
    }

    wasi! {
        fn args_sizes_get(count_out: u32, bytes_out: u32) {
            sizes(false, count_out, bytes_out)
        }

        fn args_get(pointers: u32, buffer: u32) {
            entries(false, pointers, buffer)
        }

        fn environ_sizes_get(count_out: u32, bytes_out: u32) {
            sizes(true, count_out, bytes_out)
        }

        fn environ_get(pointers: u32, buffer: u32) {
            entries(true, pointers, buffer)
        }
    }

    // ── Descriptors ──────────────────────────────────────────────────────────

    fn is_root(fd: u32) -> bool {
        wasi_root() != 0 && wasi_root() - 1 == fd
    }

    /// Write a `filestat` from the kernel's `stat` in the data area.
    fn put_filestat(filetype: u32, out: u32) {
        let from = data(RECORD);
        let time = |seconds: u32, nanoseconds: u32| {
            load::<i64>(from + seconds) * NS + load::<i64>(from + nanoseconds)
        };
        store(out, load::<u64>(from + stat::DEV_OFFSET));
        store(out + 8, load::<u64>(from + stat::INO_OFFSET));
        store(out + 16, u64::from(filetype));
        store(out + 24, u64::from(load::<u32>(from + stat::NLINK_OFFSET)));
        store(out + 32, load::<u64>(from + stat::SIZE_OFFSET));
        store(out + 40, time(stat::ATIME_SEC_OFFSET, stat::ATIME_NSEC_OFFSET));
        store(out + 48, time(stat::MTIME_SEC_OFFSET, stat::MTIME_NSEC_OFFSET));
        store(out + 56, time(stat::CTIME_SEC_OFFSET, stat::CTIME_NSEC_OFFSET));
    }

    /// Get the `stat` of `fd`, and its type.
    #[inline(always)]
    fn stat_descriptor(fd: u32) -> Outcome<u32> {
        let record = data(RECORD);
        call(Syscall::Fstat, [fd.into(), record.into(), 0, 0, 0])?;
        let mut filetype = type_of_mode(load(record + stat::MODE_OFFSET));
        if filetype == filetype::SOCKET_STREAM {
            let (value, length) = (record + stat::SIZE, record + stat::SIZE + 4);
            store(length, 4u32);
            let option = [fd.into(), SOL_SOCKET.into(), SO_TYPE.into(), value.into(), length.into()];
            call(Syscall::Getsockopt, option)?;
            if load::<u32>(value) == SOCK_DGRAM {
                filetype = filetype::SOCKET_DGRAM;
            }
        }
        Ok(filetype)
    }

    /// Write two times for `utimensat` to the data area.
    #[inline(always)]
    fn put_times(accessed: u64, modified: u64, flags: u32) -> Outcome<i64> {
        const SET: u32 = 1;
        const NOW: u32 = 2;
        let record = data(RECORD);
        for (at, time, flags) in [(record, accessed, flags), (record + 16, modified, flags >> 2)] {
            let (seconds, nanoseconds) = match flags & (SET | NOW) {
                0 => (0, UTIME_OMIT),
                SET => ((time / NS as u64) as i64, (time % NS as u64) as i64),
                NOW => (0, UTIME_NOW),
                _ => return Err(INVAL),
            };
            store(at, seconds);
            store(at + 8, nanoseconds);
        }
        Ok(record.into())
    }

    wasi! {
        fn fd_prestat_get(fd: u32, out: u32) {
            if !is_root(fd) {
                return Err(BADF);
            }
            // A directory, whose name has one byte.
            store(out, 0u32);
            store(out + 4, 1u32);
            Ok(())
        }

        fn fd_prestat_dir_name(fd: u32, out: u32, room: u32) {
            if !is_root(fd) {
                return Err(BADF);
            }
            if room == 0 {
                return Err(NAMETOOLONG);
            }
            store(out, b'/');
            Ok(())
        }

        fn fd_close(fd: u32) {
            call(Syscall::Close, [fd.into(), 0, 0, 0, 0])?;
            if is_root(fd) {
                wasi_set_root(0);
            }
            Ok(())
        }

        fn fd_renumber(from: u32, to: u32) {
            call(Syscall::Dup2, [from.into(), to.into(), 0, 0, 0])?;
            if from == to {
                return Ok(());
            }
            let root = is_root(from);
            if root || is_root(to) {
                wasi_set_root(if root { to + 1 } else { 0 });
            }
            call(Syscall::Close, [from.into(), 0, 0, 0, 0])?;
            Ok(())
        }

        fn fd_read(fd: u32, vectors: u32, count: u32, read_out: u32) {
            let read = call(Syscall::Readv, [fd.into(), vectors.into(), count.into(), 0, 0])?;
            store(read_out, read as u32);
            Ok(())
        }

        fn fd_write(fd: u32, vectors: u32, count: u32, written_out: u32) {
            let written = call(Syscall::Writev, [fd.into(), vectors.into(), count.into(), 0, 0])?;
            store(written_out, written as u32);
            Ok(())
        }

        fn fd_pread(fd: u32, vectors: u32, count: u32, offset: u64, read_out: u32) {
            let (low, high) = halves(offset);
            let read = call(SYS_PREADV, [fd.into(), vectors.into(), count.into(), low, high])?;
            store(read_out, read as u32);
            Ok(())
        }

        fn fd_pwrite(fd: u32, vectors: u32, count: u32, offset: u64, written_out: u32) {
            let (low, high) = halves(offset);
            let written = call(SYS_PWRITEV, [fd.into(), vectors.into(), count.into(), low, high])?;
            store(written_out, written as u32);
            Ok(())
        }

        fn fd_seek(fd: u32, offset: i64, whence: u32, offset_out: u32) {
            // Set, current and end have the kernel's numbers.
            if whence > 2 {
                return Err(INVAL);
            }
            let (low, high) = halves(offset as u64);
            let position = call(Syscall::Seek, [fd.into(), low, high, whence.into(), 0])?;
            store(offset_out, position);
            Ok(())
        }

        fn fd_tell(fd: u32, offset_out: u32) {
            let position = call(Syscall::Seek, [fd.into(), 0, 0, SEEK_CUR.into(), 0])?;
            store(offset_out, position);
            Ok(())
        }

        fn fd_sync(fd: u32) {
            call(Syscall::Fsync, [fd.into(), 0, 0, 0, 0])?;
            Ok(())
        }

        fn fd_datasync(fd: u32) {
            call(Syscall::Fdatasync, [fd.into(), 0, 0, 0, 0])?;
            Ok(())
        }

        fn fd_advise(fd: u32, _offset: u64, _length: u64, advice: u32) {
            // Advice changes nothing here, but it must be about something.
            const LAST: u32 = 5;
            if advice > LAST {
                return Err(INVAL);
            }
            call(Syscall::Fcntl, [fd.into(), F_GETFL.into(), 0, 0, 0])?;
            Ok(())
        }

        fn fd_allocate(fd: u32, offset: u64, length: u64) {
            call(SYS_FALLOCATE, [fd.into(), 0, offset as i64, length as i64, 0])?;
            Ok(())
        }

        fn fd_fdstat_get(fd: u32, out: u32) {
            let filetype = stat_descriptor(fd)?;
            let flags = call(Syscall::Fcntl, [fd.into(), F_GETFL.into(), 0, 0, 0])? as u32;
            let window = [fd.into(), TIOCGWINSZ.into(), data(RECORD).into(), 0, 0];
            let terminal = filetype == filetype::CHARACTER_DEVICE && call(Syscall::Ioctl, window).is_ok();
            store(out, filetype | fdflags_of(flags) << 16);
            store(out + 4, 0u32);
            store(out + 8, rights(flags, terminal));
            store(out + 16, right::ALL);
            Ok(())
        }

        fn fd_fdstat_set_flags(fd: u32, fdflags: u32) {
            call(Syscall::Fcntl, [fd.into(), F_SETFL.into(), open_flags_of(fdflags).into(), 0, 0])?;
            Ok(())
        }

        /// The kernel has no such rights to give up.
        fn fd_fdstat_set_rights(fd: u32, _base: u64, _inheriting: u64) {
            call(Syscall::Fcntl, [fd.into(), F_GETFL.into(), 0, 0, 0])?;
            Ok(())
        }

        fn fd_filestat_get(fd: u32, out: u32) {
            put_filestat(stat_descriptor(fd)?, out);
            Ok(())
        }

        fn fd_filestat_set_size(fd: u32, size: u64) {
            call(Syscall::Ftruncate, [fd.into(), size as i64, 0, 0, 0])?;
            Ok(())
        }

        fn fd_filestat_set_times(fd: u32, accessed: u64, modified: u64, flags: u32) {
            let times = put_times(accessed, modified, flags)?;
            call(Syscall::Utimensat, [fd.into(), 0, times, 0, 0])?;
            Ok(())
        }

        fn fd_readdir(fd: u32, buffer: u32, length: u32, cookie: u64, used_out: u32) {
            // The kernel reads on from where the last call stopped, which is
            // after what the program had no room for.
            if call(Syscall::Seek, [fd.into(), 0, 0, SEEK_CUR.into(), 0])? as u64 != cookie {
                let (low, high) = halves(cookie);
                call(Syscall::Seek, [fd.into(), low, high, SEEK_SET.into(), 0])?;
            }
            let mut used = 0;
            // Fill the buffer: less than that means the directory's end.
            while used < length {
                let read = read_entries(fd, buffer + used, length - used)?;
                if read == 0 {
                    break;
                }
                used += read;
            }
            store(used_out, used);
            Ok(())
        }
    }

    /// The two words that the kernel takes an offset in.
    fn halves(offset: u64) -> (i64, i64) {
        ((offset as u32).into(), (offset as i64) >> 32)
    }

    /// Read some more entries of a directory, and write as much of them as
    /// there is room for. Returns how much that is, 0 at the directory's end.
    #[inline(always)]
    fn read_entries(fd: u32, buffer: u32, room: u32) -> Outcome<u32> {
        /// The parts of the kernel's entry before the name.
        const LENGTH: u32 = 16;
        const KIND: u32 = 18;
        const NAME: u32 = 19;
        /// The bytes of WASI's entry before the name.
        const HEADER: u32 = 24;
        /// Any entry fits.
        const LEAST: u32 = 512;
        const MOST: u32 = 32 * 1024;
        // An entry is hardly shorter for the program than here.
        let ask = room.clamp(LEAST, MOST);
        let read = call(Syscall::Getdents64, [fd.into(), data(RECORD).into(), ask.into(), 0, 0])? as u32;
        let (mut at, mut used) = (0, 0);
        while at < read && used < room {
            let entry = data(RECORD) + at;
            at += u32::from(load::<u16>(entry + LENGTH));
            let mut name = 0;
            while load::<u8>(entry + NAME + name) != 0 {
                name += 1;
            }
            // `d_type` is the type bits of a mode.
            let filetype = type_of_mode(u32::from(load::<u8>(entry + KIND)) << 12);
            // Written where nothing else is, for the program may have room
            // for a part of it only.
            let header = data(RECORD + MOST);
            store(header, load::<u64>(entry + 8));
            store(header + 8, load::<u64>(entry));
            store(header + 16, name);
            store(header + 20, filetype);
            for (from, length) in [(header, HEADER), (entry + NAME, name)] {
                let length = length.min(room - used);
                copy(from, buffer + used, length);
                used += length;
            }
        }
        Ok(used)
    }

    // ── Files by path ────────────────────────────────────────────────────────

    wasi! {
        fn path_open(
            directory: u32, lookup: u32, name: u32, length: u32, oflags: u32, rights: u64,
            _inheriting: u64, fdflags: u32, fd_out: u32
        ) {
            let name = path(PATH, name, length)?;
            let flags = open_flags(lookup, oflags, rights, fdflags);
            let fd = call(Syscall::Openat, [directory.into(), name, flags.into(), 0o666, 0])?;
            store(fd_out, fd as u32);
            Ok(())
        }

        fn path_create_directory(directory: u32, name: u32, length: u32) {
            let name = path(PATH, name, length)?;
            call(Syscall::Mkdirat, [directory.into(), name, 0o777, 0, 0])?;
            Ok(())
        }

        fn path_unlink_file(directory: u32, name: u32, length: u32) {
            let name = path(PATH, name, length)?;
            call(Syscall::Unlinkat, [directory.into(), name, 0, 0, 0])?;
            Ok(())
        }

        fn path_remove_directory(directory: u32, name: u32, length: u32) {
            let name = path(PATH, name, length)?;
            call(Syscall::Unlinkat, [directory.into(), name, AT_REMOVEDIR.into(), 0, 0])?;
            Ok(())
        }

        fn path_rename(
            directory: u32, name: u32, length: u32,
            new_directory: u32, new_name: u32, new_length: u32
        ) {
            let name = path(PATH, name, length)?;
            let new_name = path(SECOND_PATH, new_name, new_length)?;
            call(Syscall::Renameat, [directory.into(), name, new_directory.into(), new_name, 0])?;
            Ok(())
        }

        fn path_link(
            directory: u32, lookup: u32, name: u32, length: u32,
            new_directory: u32, new_name: u32, new_length: u32
        ) {
            let name = path(PATH, name, length)?;
            let new_name = path(SECOND_PATH, new_name, new_length)?;
            let flags = if lookup & LOOKUP_SYMLINK_FOLLOW != 0 { AT_SYMLINK_FOLLOW } else { 0 };
            call(Syscall::Linkat, [directory.into(), name, new_directory.into(), new_name, flags.into()])?;
            Ok(())
        }

        fn path_symlink(target: u32, target_length: u32, directory: u32, name: u32, length: u32) {
            let target = path(PATH, target, target_length)?;
            let name = path(SECOND_PATH, name, length)?;
            call(Syscall::Symlinkat, [target, directory.into(), name, 0, 0])?;
            Ok(())
        }

        fn path_readlink(
            directory: u32, name: u32, length: u32, buffer: u32, room: u32, used_out: u32
        ) {
            let name = path(PATH, name, length)?;
            let used = call(Syscall::Readlinkat, [directory.into(), name, buffer.into(), room.into(), 0])?;
            store(used_out, used as u32);
            Ok(())
        }

        fn path_filestat_get(directory: u32, lookup: u32, name: u32, length: u32, out: u32) {
            let name = path(PATH, name, length)?;
            let record = data(RECORD);
            call(Syscall::Fstatat, [directory.into(), name, record.into(), no_follow(lookup), 0])?;
            put_filestat(type_of_mode(load(record + stat::MODE_OFFSET)), out);
            Ok(())
        }

        fn path_filestat_set_times(
            directory: u32, lookup: u32, name: u32, length: u32,
            accessed: u64, modified: u64, flags: u32
        ) {
            let name = path(PATH, name, length)?;
            let times = put_times(accessed, modified, flags)?;
            call(Syscall::Utimensat, [directory.into(), name, times, no_follow(lookup), 0])?;
            Ok(())
        }
    }

    // ── Time ─────────────────────────────────────────────────────────────────

    /// Read a time of clock `clock` in nanoseconds. WASI's four clocks have
    /// the kernel's numbers.
    #[inline(always)]
    fn clock(number: Syscall, clock: u32) -> Outcome<u64> {
        if clock > 3 {
            return Err(INVAL);
        }
        let record = data(TIME);
        call(number, [clock.into(), record.into(), 0, 0, 0])?;
        let (seconds, nanoseconds) = (load::<i64>(record), load::<i64>(record + 8));
        // Not `checked_mul`, which needs a stack.
        if !(0..i64::MAX / NS).contains(&seconds) {
            return Err(OVERFLOW);
        }
        Ok((seconds * NS + nanoseconds) as u64)
    }

    // `poll_oneoff` uses the data area for a time and the list for `ppoll`.
    const TIME: u32 = 0;
    const POLL: u32 = 16;
    const POLL_BYTES: u32 = 8;

    /// A subscription is 48 bytes, an event 32.
    const SUBSCRIPTION: u32 = 48;
    const EVENT: u32 = 32;
    const CLOCK: u8 = 0;
    const FD_READ: u8 = 1;
    const FD_WRITE: u8 = 2;

    /// How long until the clock subscription at `at` is due.
    #[inline(always)]
    fn time_left(at: u32) -> Outcome<u64> {
        const ABSOLUTE: u16 = 1;
        let timeout = load::<u64>(at + 24);
        if load::<u16>(at + 40) & ABSOLUTE == 0 {
            return Ok(timeout);
        }
        Ok(timeout.saturating_sub(clock(Syscall::ClockGettime, load(at + 16))?))
    }

    fn put_event(at: u32, subscription: u32, errno: u32) {
        store(at, load::<u64>(subscription));
        store(at + 8, errno | u32::from(load::<u8>(subscription + 8)) << 16);
        store(at + 12, 0u32);
        store(at + 16, 0u64);
        store(at + 24, 0u64);
    }

    wasi! {
        fn clock_time_get(id: u32, _precision: u64, out: u32) {
            store(out, clock(Syscall::ClockGettime, id)?);
            Ok(())
        }

        fn clock_res_get(id: u32, out: u32) {
            store(out, clock(Syscall::ClockGetres, id)?);
            Ok(())
        }

        fn poll_oneoff(subscriptions: u32, events: u32, count: u32, events_out: u32) {
            if count == 0 {
                return Err(INVAL);
            }
            let (mut files, mut wait) = (0, u64::MAX);
            for index in 0..count {
                let subscription = subscriptions + index * SUBSCRIPTION;
                let events = match load::<u8>(subscription + 8) {
                    CLOCK => {
                        wait = wait.min(time_left(subscription)?);
                        continue;
                    }
                    FD_READ => POLLIN,
                    FD_WRITE => POLLOUT,
                    _ => return Err(INVAL),
                };
                if files == (DATA_BYTES - POLL) / POLL_BYTES {
                    return Err(INVAL);
                }
                let entry = data(POLL) + files * POLL_BYTES;
                store(entry, load::<u32>(subscription + 16));
                store(entry + 4, u32::from(events as u16));
                files += 1;
            }
            let mut time = 0;
            if wait != u64::MAX {
                time = data(TIME);
                store(time, wait / NS as u64);
                store(time + 8, wait % NS as u64);
            }
            let ready = call(SYS_PPOLL, [data(POLL).into(), files.into(), time.into(), 0, 0])?;

            let (mut file, mut used) = (0, 0);
            for index in 0..count {
                let subscription = subscriptions + index * SUBSCRIPTION;
                let event = events + used * EVENT;
                if load::<u8>(subscription + 8) == CLOCK {
                    if (ready == 0 || wait == 0) && time_left(subscription)? <= wait {
                        put_event(event, subscription, SUCCESS);
                        used += 1;
                    }
                    continue;
                }
                let entry = data(POLL) + file * POLL_BYTES;
                file += 1;
                let found = load::<i16>(entry + 6);
                if found == 0 {
                    continue;
                }
                put_event(event, subscription, match found {
                    _ if found & POLLNVAL != 0 => BADF,
                    _ if found & POLLERR != 0 => IO,
                    _ => SUCCESS,
                });
                // At least one byte, unless the kernel knows better.
                let mut bytes = 1;
                if load::<u8>(subscription + 8) == FD_READ {
                    let out = data(TIME);
                    if call(Syscall::Ioctl, [load::<i32>(entry).into(), FIONREAD.into(), out.into(), 0, 0]).is_ok() {
                        bytes = load::<u32>(out).into();
                    }
                }
                store::<u64>(event + 16, bytes);
                store(event + 24, u16::from(found & POLLHUP != 0));
                used += 1;
            }
            store(events_out, used);
            Ok(())
        }
    }

    // ── The process ──────────────────────────────────────────────────────────

    /// Ends the program, in the way of libc's `_Exit`.
    #[unsafe(no_mangle)]
    pub extern "C" fn proc_exit(status: u32) -> ! {
        let status = status as i32;
        let _ = call(SYS_EXIT_GROUP, [status.into(), 0, 0, 0, 0]);
        kernel_exit(status)
    }

    wasi! {
        fn proc_raise(number: u32) {
            let number = signal(number).ok_or(INVAL)?;
            let pid = call(Syscall::Getpid, [0; 5])?;
            call(Syscall::Kill, [pid, number.into(), 0, 0, 0])?;
            Ok(())
        }

        fn sched_yield() {
            call(SYS_SCHED_YIELD, [0; 5])?;
            Ok(())
        }

        fn random_get(buffer: u32, length: u32) {
            let mut done = 0;
            while done < length {
                let (at, left) = (buffer + done, length - done);
                done += call(SYS_GETRANDOM, [at.into(), left.into(), 0, 0, 0])? as u32;
            }
            Ok(())
        }
    }

    // ── Sockets ──────────────────────────────────────────────────────────────

    /// Write a message for the parts at `vectors` to the data area.
    fn put_message(vectors: u32, count: u32) -> u32 {
        let message = data(RECORD);
        for offset in (0..msghdr::WASM32_SIZE).step_by(4) {
            store(message + offset, 0u32);
        }
        store(message + msghdr::WASM32_IOV_OFFSET, vectors);
        store(message + msghdr::WASM32_IOVLEN_OFFSET, count);
        message
    }

    wasi! {
        fn sock_accept(fd: u32, fdflags: u32, fd_out: u32) {
            let flags = if open_flags_of(fdflags) & O_NONBLOCK != 0 { SOCK_NONBLOCK } else { 0 };
            let accepted = call(SYS_ACCEPT4, [fd.into(), 0, 0, flags.into(), 0])?;
            store(fd_out, accepted as u32);
            Ok(())
        }

        fn sock_recv(
            fd: u32, vectors: u32, count: u32, wanted: u32, read_out: u32, flags_out: u32
        ) {
            const PEEK: u32 = 1;
            const WAITALL: u32 = 2;
            const TRUNCATED: u16 = 1;
            let mut flags = 0;
            if wanted & PEEK != 0 {
                flags |= MSG_PEEK;
            }
            if wanted & WAITALL != 0 {
                flags |= MSG_WAITALL;
            }
            let message = put_message(vectors, count);
            let read = call(Syscall::Recvmsg, [fd.into(), message.into(), flags.into(), 0, 0])?;
            let found = load::<u32>(message + msghdr::WASM32_FLAGS_OFFSET);
            store(read_out, read as u32);
            store(flags_out, if found & MSG_TRUNC != 0 { TRUNCATED } else { 0 });
            Ok(())
        }

        /// WASI has no `SIGPIPE`: the program gets the error.
        fn sock_send(fd: u32, vectors: u32, count: u32, _flags: u32, written_out: u32) {
            let message = put_message(vectors, count);
            let written = call(Syscall::Sendmsg, [fd.into(), message.into(), MSG_NOSIGNAL.into(), 0, 0])?;
            store(written_out, written as u32);
            Ok(())
        }

        fn sock_shutdown(fd: u32, sides: u32) {
            // One bit for each side here, a number for the kernel.
            if sides == 0 || sides > 3 {
                return Err(INVAL);
            }
            call(Syscall::Shutdown, [fd.into(), (sides - 1).into(), 0, 0, 0])?;
            Ok(())
        }
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo) -> ! {
        core::arch::wasm32::unreachable()
    }
}
