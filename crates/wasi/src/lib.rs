//! The numbers of WASI Preview 1, and which of Kandelo's each stands for.
//!
//! The names are those of the interface's definition
//! (`wasi_snapshot_preview1.witx`). WASI has no memory64 programs.
#![no_std]

use wasm_posix_shared::flags::{
    O_APPEND, O_CREAT, O_DIRECTORY, O_DSYNC, O_EXCL, O_NOFOLLOW, O_NONBLOCK, O_RDONLY, O_RDWR,
    O_TRUNC, O_WRONLY,
};
use wasm_posix_shared::mode::{S_IFBLK, S_IFCHR, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK};
use wasm_posix_shared::Errno;

pub const SUCCESS: u32 = 0;
pub const BADF: u32 = 8;
pub const ILSEQ: u32 = 25;
pub const INVAL: u32 = 28;
pub const IO: u32 = 29;
pub const NAMETOOLONG: u32 = 37;
pub const NOENT: u32 = 44;
pub const NOTSUP: u32 = 58;
pub const OVERFLOW: u32 = 61;

/// WASI's errno for one of Kandelo's. One it has no name for is `EIO`.
pub fn errno(errno: u32) -> u32 {
    let Some(errno) = Errno::from_u32(errno) else { return IO };
    match errno {
        Errno::E2BIG => 1,
        Errno::EACCES => 2,
        Errno::EADDRINUSE => 3,
        Errno::EADDRNOTAVAIL => 4,
        Errno::EAFNOSUPPORT => 5,
        Errno::EAGAIN => 6,
        Errno::EALREADY => 7,
        Errno::EBADF => BADF,
        Errno::EBUSY => 10,
        Errno::ECHILD => 12,
        Errno::ECONNABORTED => 13,
        Errno::ECONNREFUSED => 14,
        Errno::ECONNRESET => 15,
        Errno::EDEADLK => 16,
        Errno::EDESTADDRREQ => 17,
        Errno::EDOM => 18,
        Errno::EEXIST => 20,
        Errno::EFAULT => 21,
        Errno::EFBIG => 22,
        Errno::EHOSTUNREACH => 23,
        Errno::EIDRM => 24,
        Errno::EINPROGRESS => 26,
        Errno::EINTR => 27,
        Errno::EINVAL => INVAL,
        Errno::EISCONN => 30,
        Errno::EISDIR => 31,
        Errno::ELOOP => 32,
        Errno::EMFILE => 33,
        Errno::EMLINK => 34,
        Errno::EMSGSIZE => 35,
        Errno::ENAMETOOLONG => NAMETOOLONG,
        Errno::ENETUNREACH => 40,
        Errno::ENFILE => 41,
        Errno::ENOBUFS => 42,
        Errno::ENODEV => 43,
        Errno::ENOENT => NOENT,
        Errno::ENOEXEC => 45,
        Errno::ENOLCK => 46,
        Errno::ENOMEM => 48,
        Errno::ENOMSG => 49,
        Errno::ENOPROTOOPT => 50,
        Errno::ENOSPC => 51,
        Errno::ENOSYS => 52,
        Errno::ENOTCONN => 53,
        Errno::ENOTDIR => 54,
        Errno::ENOTEMPTY => 55,
        Errno::ENOTRECOVERABLE => 56,
        Errno::ENOTSOCK => 57,
        Errno::EOPNOTSUPP | Errno::ENODATA => NOTSUP,
        Errno::ENOTTY => 59,
        Errno::ENXIO => 60,
        Errno::EOVERFLOW => OVERFLOW,
        Errno::EOWNERDEAD => 62,
        Errno::EPERM => 63,
        Errno::EPIPE => 64,
        Errno::EPROTO => 65,
        Errno::EPROTONOSUPPORT => 66,
        Errno::EPROTOTYPE => 67,
        Errno::ERANGE => 68,
        Errno::EROFS => 69,
        Errno::ESPIPE => 70,
        Errno::ESRCH => 71,
        Errno::ETIMEDOUT | Errno::ETIME => 73,
        Errno::ETXTBSY => 74,
        Errno::EXDEV => 75,
        _ => IO,
    }
}

pub mod filetype {
    /// Also a pipe, which WASI has no type for.
    pub const UNKNOWN: u32 = 0;
    pub const BLOCK_DEVICE: u32 = 1;
    pub const CHARACTER_DEVICE: u32 = 2;
    pub const DIRECTORY: u32 = 3;
    pub const REGULAR_FILE: u32 = 4;
    pub const SOCKET_DGRAM: u32 = 5;
    pub const SOCKET_STREAM: u32 = 6;
    pub const SYMBOLIC_LINK: u32 = 7;
}

/// The type of a file with `st_mode` `mode`.
pub fn type_of_mode(mode: u32) -> u32 {
    match mode & S_IFMT {
        S_IFBLK => filetype::BLOCK_DEVICE,
        S_IFCHR => filetype::CHARACTER_DEVICE,
        S_IFDIR => filetype::DIRECTORY,
        S_IFREG => filetype::REGULAR_FILE,
        S_IFSOCK => filetype::SOCKET_STREAM,
        S_IFLNK => filetype::SYMBOLIC_LINK,
        _ => filetype::UNKNOWN,
    }
}

pub mod right {
    pub const FD_DATASYNC: u64 = 1 << 0;
    pub const FD_READ: u64 = 1 << 1;
    pub const FD_SEEK: u64 = 1 << 2;
    pub const FD_TELL: u64 = 1 << 5;
    pub const FD_WRITE: u64 = 1 << 6;
    pub const FD_ALLOCATE: u64 = 1 << 8;
    pub const FD_READDIR: u64 = 1 << 14;
    pub const FD_FILESTAT_SET_SIZE: u64 = 1 << 22;
    pub const ALL: u64 = (1 << 30) - 1;

    pub const READS: u64 = FD_READ | FD_READDIR;
    pub const WRITES: u64 = FD_DATASYNC | FD_WRITE | FD_ALLOCATE | FD_FILESTAT_SET_SIZE;
}

/// What a descriptor with open flags `flags` may do. C libraries find in this
/// how a file was opened, and that a character device which cannot seek is a
/// terminal.
pub fn rights(flags: u32, terminal: bool) -> u64 {
    let mut rights = right::ALL;
    match flags & wasm_posix_shared::flags::O_ACCMODE {
        O_RDONLY => rights &= !right::WRITES,
        O_WRONLY => rights &= !right::READS,
        _ => {}
    }
    if terminal {
        rights &= !(right::FD_SEEK | right::FD_TELL);
    }
    rights
}

pub mod fdflag {
    pub const APPEND: u32 = 1;
    pub const DSYNC: u32 = 2;
    pub const NONBLOCK: u32 = 4;
    pub const RSYNC: u32 = 8;
    pub const SYNC: u32 = 16;
}

/// `O_SYNC` has the bit of `O_DSYNC` and one of its own.
const O_SYNC: u32 = 0o4000000 | O_DSYNC;

pub fn open_flags_of(fdflags: u32) -> u32 {
    let mut flags = 0;
    if fdflags & fdflag::APPEND != 0 {
        flags |= O_APPEND;
    }
    if fdflags & fdflag::DSYNC != 0 {
        flags |= O_DSYNC;
    }
    if fdflags & fdflag::NONBLOCK != 0 {
        flags |= O_NONBLOCK;
    }
    if fdflags & (fdflag::RSYNC | fdflag::SYNC) != 0 {
        flags |= O_SYNC;
    }
    flags
}

pub fn fdflags_of(flags: u32) -> u32 {
    let mut fdflags = 0;
    if flags & O_APPEND != 0 {
        fdflags |= fdflag::APPEND;
    }
    if flags & O_NONBLOCK != 0 {
        fdflags |= fdflag::NONBLOCK;
    }
    if flags & O_SYNC == O_SYNC {
        fdflags |= fdflag::SYNC;
    } else if flags & O_DSYNC != 0 {
        fdflags |= fdflag::DSYNC;
    }
    fdflags
}

/// Follow a symbolic link that a path ends in.
pub const LOOKUP_SYMLINK_FOLLOW: u32 = 1;

/// The flags of `open` for `path_open`. WASI has no access mode: the rights
/// that the program asks for say what it wants to do.
pub fn open_flags(lookup: u32, oflags: u32, rights: u64, fdflags: u32) -> u32 {
    const CREAT: u32 = 1;
    const DIRECTORY: u32 = 2;
    const EXCL: u32 = 4;
    const TRUNC: u32 = 8;
    let mut flags = open_flags_of(fdflags);
    let mut writes = rights & right::WRITES != 0;
    if oflags & CREAT != 0 {
        flags |= O_CREAT;
    }
    if oflags & EXCL != 0 {
        flags |= O_EXCL;
    }
    if oflags & TRUNC != 0 {
        flags |= O_TRUNC;
        writes = true;
    }
    if oflags & DIRECTORY != 0 {
        flags |= O_DIRECTORY;
        writes = false;
    }
    if lookup & LOOKUP_SYMLINK_FOLLOW == 0 {
        flags |= O_NOFOLLOW;
    }
    flags | match (rights & right::READS != 0, writes) {
        (_, false) => O_RDONLY,
        (false, true) => O_WRONLY,
        (true, true) => O_RDWR,
    }
}

/// Kandelo's number of WASI's signal `signal`. Both number the first 15
/// signals the same; WASI has no `SIGSTKFLT`.
pub fn signal(signal: u32) -> Option<u32> {
    match signal {
        0..=15 => Some(signal),
        16..=30 => Some(signal + 1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_posix_shared::signal::{SIGCHLD, SIGCONT, SIGTERM};

    #[test]
    fn errors_keep_their_names() {
        assert_eq!(errno(Errno::EPERM as u32), 63);
        assert_eq!(errno(Errno::ENOENT as u32), NOENT);
        assert_eq!(errno(Errno::EXDEV as u32), 75);
        assert_eq!(errno(Errno::ETIME as u32), errno(Errno::ETIMEDOUT as u32));
        // WASI has no name for them.
        assert_eq!(errno(Errno::ESHUTDOWN as u32), IO);
        assert_eq!(errno(4_000), IO);
    }

    #[test]
    fn rights_say_how_a_file_is_opened() {
        let open = |oflags, rights| open_flags(LOOKUP_SYMLINK_FOLLOW, oflags, rights, 0);
        assert_eq!(open(0, right::FD_READ), O_RDONLY);
        assert_eq!(open(0, right::FD_WRITE), O_WRONLY);
        assert_eq!(open(0, right::ALL), O_RDWR);
        assert_eq!(open(1 | 8, right::FD_READ), O_CREAT | O_TRUNC | O_RDWR);
        assert_eq!(open(2, right::ALL), O_DIRECTORY | O_RDONLY);
        assert_eq!(open_flags(0, 0, 0, fdflag::APPEND), O_NOFOLLOW | O_APPEND);
    }

    #[test]
    fn a_descriptor_has_the_rights_it_was_opened_with() {
        for flags in [O_RDONLY, O_WRONLY, O_RDWR] {
            let opened = open_flags(LOOKUP_SYMLINK_FOLLOW, 0, rights(flags, false), 0);
            assert_eq!(opened, flags);
        }
        assert_ne!(rights(O_RDWR, false) & right::FD_SEEK, 0);
        assert_eq!(rights(O_RDWR, true) & (right::FD_SEEK | right::FD_TELL), 0);
    }

    #[test]
    fn descriptor_flags_survive_both_ways() {
        for flags in [0, fdflag::APPEND, fdflag::DSYNC, fdflag::NONBLOCK, fdflag::SYNC, 1 | 4 | 16] {
            assert_eq!(fdflags_of(open_flags_of(flags)), flags);
        }
    }

    #[test]
    fn signals_after_the_fifteenth_differ() {
        assert_eq!(signal(15), Some(SIGTERM));
        assert_eq!(signal(16), Some(SIGCHLD));
        assert_eq!(signal(17), Some(SIGCONT));
        assert_eq!(signal(30), Some(31));
        assert_eq!(signal(31), None);
    }
}
