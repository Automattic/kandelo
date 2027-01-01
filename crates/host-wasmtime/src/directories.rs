//! Directories of the host system that the guest's kernel mounts.
//!
//! The kernel owns paths, mount routing, file positions and what guests set on
//! a file (`runtime_core::hostdir`). It asks for one entry of a directory it
//! holds a handle to, which is what `openat(2)` and its family do.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::mem::offset_of;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::Context;
use rustix::fs::{self as native, AtFlags, FileType, Mode, OFlags, Timespec, Timestamps};
use kandelo_shared::dirent::*;
use kandelo_shared::flags::*;
use kandelo_shared::mode::{S_IFDIR, S_IFLNK, S_IFMT};
use kandelo_shared::statfs_flags::ST_NOSUID;
use kandelo_shared::{Errno, WasmDirent, WasmStat, WasmStatfs, pathconf};
use wasmtime::{Caller, Linker};

use crate::{KernelHost, memory_range, read, write};

/// Above the handles of the standard streams.
const FIRST_HANDLE: i64 = 1000;
/// The native mode of a file the guest creates. The kernel keeps the guest's
/// own mode, and this program must be able to open the file again.
const NATIVE_FILE_MODE: u32 = 0o600;
const SET_ID_BITS: u32 = 0o6000;
const STAT_BYTES: usize = size_of::<WasmStat>();

type Answer<T> = Result<T, Errno>;

/// The bytes of a wire structure as the kernel reads them.
macro_rules! wire {
    ($record:expr, $type:ident { $($field:ident),* $(,)? }) => {{
        let mut bytes = [0u8; size_of::<$type>()];
        $(
            let value = $record.$field.to_le_bytes();
            bytes[offset_of!($type, $field)..][..value.len()].copy_from_slice(&value);
        )*
        bytes
    }};
}

fn stat_bytes(stat: &WasmStat) -> [u8; STAT_BYTES] {
    wire!(
        stat,
        WasmStat {
            st_dev,
            st_ino,
            st_mode,
            st_nlink,
            st_uid,
            st_gid,
            st_size,
            st_atime_sec,
            st_atime_nsec,
            st_mtime_sec,
            st_mtime_nsec,
            st_ctime_sec,
            st_ctime_nsec,
            st_rdev,
            st_blksize,
            st_blocks,
        }
    )
}

/// The host system numbers errors its own way.
fn errno(error: impl Into<std::io::Error>) -> Errno {
    let Some(error) = rustix::io::Errno::from_io_error(&error.into()) else {
        return Errno::EIO;
    };
    macro_rules! same_name {
        ($($guest:ident = $native:ident),* $(,)?) => {
            match error { $(rustix::io::Errno::$native => Errno::$guest,)* _ => Errno::EIO }
        };
    }
    same_name!(
        EPERM = PERM,
        ENOENT = NOENT,
        EINTR = INTR,
        EIO = IO,
        ENXIO = NXIO,
        EBADF = BADF,
        EAGAIN = AGAIN,
        ENOMEM = NOMEM,
        EACCES = ACCESS,
        EBUSY = BUSY,
        EEXIST = EXIST,
        EXDEV = XDEV,
        ENODEV = NODEV,
        ENOTDIR = NOTDIR,
        EISDIR = ISDIR,
        EINVAL = INVAL,
        ENFILE = NFILE,
        EMFILE = MFILE,
        ETXTBSY = TXTBSY,
        EFBIG = FBIG,
        ENOSPC = NOSPC,
        ESPIPE = SPIPE,
        EROFS = ROFS,
        EMLINK = MLINK,
        EPIPE = PIPE,
        ENAMETOOLONG = NAMETOOLONG,
        ENOSYS = NOSYS,
        ENOTEMPTY = NOTEMPTY,
        ELOOP = LOOP,
        EOVERFLOW = OVERFLOW,
        EOPNOTSUPP = OPNOTSUPP,
        EILSEQ = ILSEQ,
        ESTALE = STALE,
        ENOLCK = NOLCK,
        // Kandelo has no quotas of its own: none left is no space left.
        ENOSPC = DQUOT,
    )
}

fn native_flags(flags: u32) -> OFlags {
    let mut native = match flags & O_ACCMODE {
        O_WRONLY => OFlags::WRONLY,
        O_RDWR => OFlags::RDWR,
        _ => OFlags::RDONLY,
    } | OFlags::CLOEXEC
        | OFlags::NOFOLLOW;
    for (guest, flag) in [
        (O_CREAT, OFlags::CREATE),
        (O_EXCL, OFlags::EXCL),
        (O_NOCTTY, OFlags::NOCTTY),
        (O_NONBLOCK, OFlags::NONBLOCK),
        (O_DIRECTORY, OFlags::DIRECTORY),
    ] {
        if flags & guest != 0 {
            native |= flag;
        }
    }
    native
}

/// Guests see root as the owner of every file whose owner they did not set.
fn guest_stat(stat: &native::Stat) -> WasmStat {
    WasmStat {
        st_dev: stat.st_dev as u64,
        st_ino: stat.st_ino as u64,
        st_mode: stat.st_mode as u32,
        st_nlink: stat.st_nlink as u32,
        st_uid: 0,
        st_gid: 0,
        st_size: stat.st_size as u64,
        st_atime_sec: stat.st_atime as i64,
        st_atime_nsec: stat.st_atime_nsec as u32,
        st_mtime_sec: stat.st_mtime as i64,
        st_mtime_nsec: stat.st_mtime_nsec as u32,
        st_ctime_sec: stat.st_ctime as i64,
        st_ctime_nsec: stat.st_ctime_nsec as u32,
        _pad: 0,
        st_rdev: stat.st_rdev as u64,
        st_blksize: stat.st_blksize as u32,
        st_blocks: stat.st_blocks as u64,
    }
}

fn is(stat: &WasmStat, kind: u32) -> bool {
    stat.st_mode & S_IFMT == kind
}

fn lstat(directory: BorrowedFd<'_>, name: &[u8]) -> Answer<WasmStat> {
    let stat = native::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?;
    Ok(guest_stat(&stat))
}

/// Have the file system stamp the time of a status change the kernel keeps,
/// with a chmod to the mode the entry already has. Returns 1 when that could
/// change more than the time; then the kernel's own clock serves.
fn stamp(stat: &WasmStat, chmod: impl FnOnce(Mode) -> rustix::io::Result<()>) -> i32 {
    if is(stat, S_IFLNK) || stat.st_mode & SET_ID_BITS != 0 {
        return 1;
    }
    let same = Mode::from_raw_mode((stat.st_mode & 0o7777) as native::RawMode);
    i32::from(chmod(same).is_err())
}

/// An open file or directory.
struct Open {
    file: File,
    listing: Option<native::Dir>,
    /// An entry whose name the kernel had no room for.
    kept: Option<(WasmDirent, Vec<u8>)>,
}

/// What the kernel holds handles to.
#[derive(Default)]
pub struct Directories {
    open: BTreeMap<i64, Open>,
    issued: i64,
}

impl Directories {
    fn issue(&mut self, file: OwnedFd) -> i64 {
        self.issued += 1;
        let handle = FIRST_HANDLE + self.issued;
        let open = Open {
            file: File::from(file),
            listing: None,
            kept: None,
        };
        self.open.insert(handle, open);
        handle
    }

    /// Open `path` as the root of a mount.
    pub fn mount(&mut self, path: &Path) -> anyhow::Result<i64> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let root = native::open(path, flags, Mode::empty())
            .with_context(|| format!("open {}", path.display()))?;
        Ok(self.issue(root))
    }

    fn file(&self, handle: i64) -> Answer<&File> {
        Ok(&self.open.get(&handle).ok_or(Errno::EBADF)?.file)
    }

    fn fd(&self, handle: i64) -> Answer<BorrowedFd<'_>> {
        Ok(self.file(handle)?.as_fd())
    }

    fn openat(&mut self, directory: i64, name: &[u8], flags: u32) -> Answer<i64> {
        let parent = self.fd(directory)?;
        let mode = Mode::from_raw_mode(NATIVE_FILE_MODE as native::RawMode);
        let file = native::openat(parent, name, native_flags(flags), mode).map_err(|error| {
            // Linux calls a symbolic link no directory, macOS and the BSDs
            // report the link.
            if error == rustix::io::Errno::NOTDIR
                && lstat(parent, name).is_ok_and(|stat| is(&stat, S_IFLNK))
            {
                return Errno::ELOOP;
            }
            errno(error)
        })?;
        if flags & O_CREAT != 0 {
            // The umask may have taken the owner's own access away.
            native::fchmod(&file, mode).map_err(errno)?;
        }
        Ok(self.issue(file))
    }

    /// Append as programs outside Kandelo do.
    fn append(&self, handle: i64, bytes: &[u8]) -> Answer<usize> {
        let mut file = self.file(handle)?;
        // WHY only for this write: the kernel decides for each write whether
        // it appends, and Linux appends every positioned write to a file that
        // is open with O_APPEND. Nothing else uses this descriptor.
        let flags = native::fcntl_getfl(file).map_err(errno)?;
        native::fcntl_setfl(file, flags | OFlags::APPEND).map_err(errno)?;
        let written = file.write(bytes).map_err(errno);
        native::fcntl_setfl(file, flags).map_err(errno)?;
        written
    }

    /// Look names up one in the other, following no symbolic link. Returns
    /// what was found, the directory that holds the last of it unless that is
    /// `directory`, and what stopped the walk early.
    fn walk(
        &mut self,
        directory: i64,
        names: &[&[u8]],
    ) -> Answer<(Vec<WasmStat>, i64, Option<Errno>)> {
        let start = self.fd(directory)?;
        let mut stats = Vec::new();
        let mut holder: Option<OwnedFd> = None;
        let mut stopped = None;
        for name in names {
            let mut next = None;
            if let Some(last) = stats.last() {
                if !is(last, S_IFDIR) {
                    break;
                }
                let above = holder.as_ref().map_or(start, |fd| fd.as_fd());
                let flags = native_flags(O_DIRECTORY);
                match native::openat(above, names[stats.len() - 1], flags, Mode::empty()) {
                    Ok(opened) => next = Some(opened),
                    Err(error) => {
                        stopped = Some(errno(error));
                        break;
                    }
                }
            }
            match lstat(next.as_ref().map_or(start, |fd| fd.as_fd()), name) {
                Ok(stat) => stats.push(stat),
                Err(error) => {
                    stopped = Some(error);
                    break;
                }
            }
            holder = next;
        }
        let holder = holder.map_or(-1, |fd| self.issue(fd));
        Ok((stats, holder, stopped))
    }

    /// The next entry of a directory whose name fits in `capacity`.
    fn next_entry(
        &mut self,
        handle: i64,
        capacity: usize,
    ) -> Answer<Option<(WasmDirent, Vec<u8>)>> {
        let open = self.open.get_mut(&handle).ok_or(Errno::EBADF)?;
        if open.kept.is_none() {
            if open.listing.is_none() {
                open.listing = Some(native::Dir::read_from(&open.file).map_err(errno)?);
            }
            let Some(entry) = open.listing.as_mut().and_then(native::Dir::read) else {
                return Ok(None);
            };
            let entry = entry.map_err(errno)?;
            let name = entry.file_name().to_bytes().to_vec();
            let kind = match entry.file_type() {
                FileType::RegularFile => DT_REG,
                FileType::Directory => DT_DIR,
                FileType::Symlink => DT_LNK,
                FileType::Fifo => DT_FIFO,
                FileType::Socket => DT_SOCK,
                FileType::CharacterDevice => DT_CHR,
                FileType::BlockDevice => DT_BLK,
                FileType::Unknown => DT_UNKNOWN,
            };
            let entry = WasmDirent {
                d_ino: entry.ino() as u64,
                d_type: kind,
                d_namlen: name.len() as u32,
            };
            open.kept = Some((entry, name));
        }
        if open
            .kept
            .as_ref()
            .is_some_and(|(_, name)| name.len() > capacity)
        {
            return Err(Errno::ERANGE);
        }
        Ok(open.kept.take())
    }

    fn statfs(&self, handle: i64) -> Answer<WasmStatfs> {
        let stat = native::fstatvfs(self.fd(handle)?).map_err(errno)?;
        Ok(WasmStatfs {
            f_type: 0,
            f_bsize: stat.f_bsize as u32,
            f_blocks: stat.f_blocks,
            f_bfree: stat.f_bfree,
            f_bavail: stat.f_bavail,
            f_files: stat.f_files,
            f_ffree: stat.f_ffree,
            f_fsid: 0,
            f_namelen: stat.f_namemax as u32,
            f_frsize: stat.f_frsize as u32,
            // Nobody who made these files meant them to give a guest rights.
            f_flags: ST_NOSUID,
            _pad: 0,
        })
    }
}

fn plain(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b"..") && !name.contains(&b'/')
}

type Kernel<'a> = Caller<'a, KernelHost>;

fn bytes(kernel: &Kernel<'_>, at: u32, length: u32) -> Answer<Vec<u8>> {
    read(&kernel.data().memory, at.into(), length as usize).map_err(|_| Errno::EFAULT)
}

/// One entry's name, or `.` for the directory itself.
fn name(kernel: &Kernel<'_>, at: u32, length: u32) -> Answer<Vec<u8>> {
    let name = bytes(kernel, at, length)?;
    if name == b"." || plain(&name) {
        Ok(name)
    } else {
        Err(Errno::EINVAL)
    }
}

fn put(kernel: &Kernel<'_>, at: u32, bytes: &[u8]) -> Answer<()> {
    write(&kernel.data().memory, at.into(), bytes).map_err(|_| Errno::EFAULT)
}

fn done<T: Into<i64>>(answer: Answer<T>) -> i64 {
    answer.map_or_else(|error| -i64::from(error as u32), Into::into)
}

fn done32(answer: Answer<i32>) -> i32 {
    done(answer) as i32
}

fn position(lo: u32, hi: i32) -> Answer<u64> {
    u64::try_from(i64::from(hi) << 32 | i64::from(lo)).map_err(|_| Errno::EINVAL)
}

/// Serve every import that names a handle, apart from those of the program
/// this runner starts, which `main` answers itself.
pub fn link(linker: &mut Linker<KernelHost>) -> anyhow::Result<()> {
    linker.func_wrap(
        "env",
        "host_openat",
        |mut kernel: Kernel<'_>, dir: i64, at: u32, len: u32, flags: u32, _mode: u32| -> i64 {
            done(
                name(&kernel, at, len)
                    .and_then(|name| kernel.data_mut().directories.openat(dir, &name, flags)),
            )
        },
    )?;
    linker.func_wrap(
        "env",
        "host_lstat_components",
        |mut kernel: Kernel<'_>,
         dir: i64,
         at: u32,
         len: u32,
         stats_at: u32,
         stats_len: u32,
         outcome_at: u32|
         -> i32 {
            done32((|| {
                let names = bytes(&kernel, at, len)?;
                let names: Vec<_> = names
                    .split(|&byte| byte == b'/')
                    .take(stats_len as usize / STAT_BYTES)
                    .collect();
                if !names.iter().all(|name| plain(name)) {
                    return Err(Errno::EINVAL);
                }
                let memory = &kernel.data().memory;
                if memory_range(memory, stats_at.into(), names.len() * STAT_BYTES).is_none()
                    || memory_range(memory, outcome_at.into(), 16).is_none()
                {
                    return Err(Errno::EFAULT);
                }
                let (stats, holder, stopped) = kernel.data_mut().directories.walk(dir, &names)?;
                put(
                    &kernel,
                    stats_at,
                    &stats.iter().flat_map(stat_bytes).collect::<Vec<_>>(),
                )?;
                let mut outcome = holder.to_le_bytes().to_vec();
                outcome.extend(stopped.map_or(0, |error| error as u32).to_le_bytes());
                outcome.resize(16, 0);
                put(&kernel, outcome_at, &outcome)?;
                Ok(stats.len() as i32)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_fstatat",
        |kernel: Kernel<'_>, dir: i64, at: u32, len: u32, flags: u32, out: u32| -> i32 {
            done32((|| {
                let name = name(&kernel, at, len)?;
                let stat = lstat(kernel.data().directories.fd(dir)?, &name)?;
                // The kernel follows links itself. This one appeared later.
                if flags & AT_SYMLINK_NOFOLLOW == 0 && is(&stat, S_IFLNK) {
                    return Err(Errno::ELOOP);
                }
                put(&kernel, out, &stat_bytes(&stat)).map(|()| 0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_fstatfs",
        |kernel: Kernel<'_>, handle: i64, out: u32| -> i32 {
            done32((|| {
                if handle == crate::PROGRAM_HANDLE {
                    // It is in no file system. The kernel takes its usual one.
                    return Err(Errno::ENOSYS);
                }
                let statfs = kernel.data().directories.statfs(handle)?;
                let bytes = wire!(
                    statfs,
                    WasmStatfs {
                        f_type,
                        f_bsize,
                        f_blocks,
                        f_bfree,
                        f_bavail,
                        f_files,
                        f_ffree,
                        f_fsid,
                        f_namelen,
                        f_frsize,
                        f_flags,
                    }
                );
                put(&kernel, out, &bytes).map(|()| 0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_fpathconf",
        |kernel: Kernel<'_>, handle: i64, name: i32, out: u32| -> i32 {
            done32((|| {
                kernel.data().directories.fd(handle)?;
                // What the kernel does not know by itself. -1 is no answer.
                let value: i64 = match name {
                    pathconf::POSIX2_SYMLINKS => 1,
                    pathconf::TIMESTAMP_RESOLUTION => -1,
                    _ => return Err(Errno::ENOSYS),
                };
                put(&kernel, out, &value.to_le_bytes()).map(|()| 0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_readdir",
        |mut kernel: Kernel<'_>, handle: i64, out: u32, name_at: u32, capacity: u32| -> i32 {
            done32((|| {
                let capacity = capacity as usize;
                let Some((entry, name)) =
                    kernel.data_mut().directories.next_entry(handle, capacity)?
                else {
                    return Ok(0);
                };
                put(
                    &kernel,
                    out,
                    &wire!(
                        entry,
                        WasmDirent {
                            d_ino,
                            d_type,
                            d_namlen
                        }
                    ),
                )?;
                put(&kernel, name_at, &name).map(|()| 1)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_mkdirat",
        |kernel: Kernel<'_>, dir: i64, at: u32, len: u32, mode: u32| -> i32 {
            done32((|| {
                let name = name(&kernel, at, len)?;
                // The guest's own mode may shut this program out.
                let mode = Mode::from_raw_mode((mode & 0o777 | 0o700) as native::RawMode);
                native::mkdirat(kernel.data().directories.fd(dir)?, &*name, mode).map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_unlinkat",
        |kernel: Kernel<'_>, dir: i64, at: u32, len: u32, flags: u32| -> i32 {
            done32((|| {
                let name = name(&kernel, at, len)?;
                let flags = if flags & AT_REMOVEDIR != 0 {
                    AtFlags::REMOVEDIR
                } else {
                    AtFlags::empty()
                };
                let dir = kernel.data().directories.fd(dir)?;
                native::unlinkat(dir, &*name, flags).map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_renameat",
        |kernel: Kernel<'_>,
         from_dir: i64,
         from_at: u32,
         from_len: u32,
         to_dir: i64,
         to_at: u32,
         to_len: u32|
         -> i32 {
            done32((|| {
                let from = name(&kernel, from_at, from_len)?;
                let to = name(&kernel, to_at, to_len)?;
                let open = &kernel.data().directories;
                native::renameat(open.fd(from_dir)?, &*from, open.fd(to_dir)?, &*to)
                    .map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_linkat",
        |kernel: Kernel<'_>,
         from_dir: i64,
         from_at: u32,
         from_len: u32,
         to_dir: i64,
         to_at: u32,
         to_len: u32,
         _flags: u32|
         -> i32 {
            done32((|| {
                let from = name(&kernel, from_at, from_len)?;
                let to = name(&kernel, to_at, to_len)?;
                let open = &kernel.data().directories;
                let (from_dir, to_dir) = (open.fd(from_dir)?, open.fd(to_dir)?);
                native::linkat(from_dir, &*from, to_dir, &*to, AtFlags::empty()).map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_symlinkat",
        |kernel: Kernel<'_>, target_at: u32, target_len: u32, dir: i64, at: u32, len: u32| -> i32 {
            done32((|| {
                // Kept as it is. No host resolves it.
                let target = bytes(&kernel, target_at, target_len)?;
                let name = name(&kernel, at, len)?;
                let dir = kernel.data().directories.fd(dir)?;
                native::symlinkat(&*target, dir, &*name).map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_readlinkat",
        |kernel: Kernel<'_>, dir: i64, at: u32, len: u32, out: u32, capacity: u32| -> i32 {
            done32((|| {
                let name = name(&kernel, at, len)?;
                let dir = kernel.data().directories.fd(dir)?;
                let target = native::readlinkat(dir, &*name, Vec::new()).map_err(errno)?;
                let target = target.to_bytes();
                let target = &target[..target.len().min(capacity as usize)];
                put(&kernel, out, target).map(|()| target.len() as i32)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_fchmodat",
        |kernel: Kernel<'_>, dir: i64, at: u32, len: u32, _mode: u32| -> i32 {
            done32((|| {
                let name = name(&kernel, at, len)?;
                let dir = kernel.data().directories.fd(dir)?;
                let stat = lstat(dir, &name)?;
                Ok(stamp(&stat, |same| {
                    native::chmodat(dir, &*name, same, AtFlags::empty())
                }))
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_fchmod",
        |kernel: Kernel<'_>, handle: i64, _mode: u32| -> i32 {
            done32((|| {
                let file = kernel.data().directories.fd(handle)?;
                let stat = guest_stat(&native::fstat(file).map_err(errno)?);
                Ok(stamp(&stat, |same| native::fchmod(file, same)))
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_utimensat",
        |kernel: Kernel<'_>,
         dir: i64,
         at: u32,
         len: u32,
         atime: i64,
         atime_ns: i64,
         mtime: i64,
         mtime_ns: i64,
         _flags: u32|
         -> i32 {
            done32((|| {
                let name = name(&kernel, at, len)?;
                let times = timestamps(atime, atime_ns, mtime, mtime_ns);
                let dir = kernel.data().directories.fd(dir)?;
                native::utimensat(dir, &*name, &times, AtFlags::SYMLINK_NOFOLLOW).map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_futimens",
        |kernel: Kernel<'_>, handle: i64, atime: i64, atime_ns: i64, mtime: i64, mtime_ns: i64| -> i32 {
            done32((|| {
                let file = kernel.data().directories.fd(handle)?;
                native::futimens(file, &timestamps(atime, atime_ns, mtime, mtime_ns)).map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_append",
        |kernel: Kernel<'_>, handle: i64, at: u32, len: u32| -> i32 {
            done32((|| {
                let bytes = bytes(&kernel, at, len)?;
                Ok(kernel.data().directories.append(handle, &bytes)? as i32)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_pwrite",
        |kernel: Kernel<'_>, handle: i64, at: u32, len: u32, lo: u32, hi: i32| -> i32 {
            done32((|| {
                let bytes = bytes(&kernel, at, len)?;
                let file = kernel.data().directories.file(handle)?;
                Ok(file.write_at(&bytes, position(lo, hi)?).map_err(errno)? as i32)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_ftruncate",
        |kernel: Kernel<'_>, handle: i64, length: i64| -> i32 {
            done32((|| {
                let length = u64::try_from(length).map_err(|_| Errno::EINVAL)?;
                kernel
                    .data()
                    .directories
                    .file(handle)?
                    .set_len(length)
                    .map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    linker.func_wrap(
        "env",
        "host_fsync",
        |kernel: Kernel<'_>, handle: i64| -> i32 {
            done32((|| {
                kernel
                    .data()
                    .directories
                    .file(handle)?
                    .sync_all()
                    .map_err(errno)?;
                Ok(0)
            })())
        },
    )?;
    Ok(())
}

fn timestamps(atime: i64, atime_ns: i64, mtime: i64, mtime_ns: i64) -> Timestamps {
    let time = |tv_sec, tv_nsec: i64| Timespec { tv_sec, tv_nsec: tv_nsec as _ };
    Timestamps { last_access: time(atime, atime_ns), last_modification: time(mtime, mtime_ns) }
}

pub fn fstat(kernel: &Kernel<'_>, handle: i64, out: u32) -> i32 {
    done32((|| {
        let stat = native::fstat(kernel.data().directories.fd(handle)?).map_err(errno)?;
        put(kernel, out, &stat_bytes(&guest_stat(&stat))).map(|()| 0)
    })())
}

pub fn pread(kernel: &Kernel<'_>, handle: i64, out: u32, len: u32, lo: u32, hi: i32) -> i32 {
    done32((|| {
        let mut bytes = vec![0; len as usize];
        let file = kernel.data().directories.file(handle)?;
        let count = file.read_at(&mut bytes, position(lo, hi)?).map_err(errno)?;
        put(kernel, out, &bytes[..count]).map(|()| count as i32)
    })())
}

pub fn close(kernel: &mut Kernel<'_>, handle: i64) -> i32 {
    match kernel.data_mut().directories.open.remove(&handle) {
        Some(_) => 0,
        None => -(Errno::EBADF as i32),
    }
}
